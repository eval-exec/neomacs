use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::io::RawFd;
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::time::{Duration, Instant};

use neovm_eval::emacs_core::eval::data::process_state::{
    ChildOutputReader, PollRegistration, Process, ProcessReadScratch, READ_SCRATCH_RETAIN_CAP,
    ReadScratchGuard, SchedulerWithholdTable, UninitReadScratchGuard,
};
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::heap_types::ProcessId;
use neovm_value::tagged::value::SymbolMode;

use super::super::super::sys;
use super::super::{
    ProcessBytesRead, ProcessOutputDestination, ProcessReadOutcome,
    process_output_read_from_io_result,
};

pub(in super::super) fn duplicate_module_pipe_writer(
    writer: &os_pipe::PipeWriter,
) -> Option<std::ffi::c_int> {
    sys::dup_fd(writer.as_raw_fd())
}

#[inline]
pub(in super::super) fn raw_fd_read_target_len(fd: RawFd, read_len: usize) -> usize {
    sys::raw_fd_read_target_len(fd, read_len, READ_SCRATCH_RETAIN_CAP)
}

#[inline]
pub(in super::super) fn unix_datagram_read_target_len(fd: RawFd, read_len: usize) -> usize {
    sys::unix_datagram_read_target_len(fd, read_len, READ_SCRATCH_RETAIN_CAP)
}

#[inline]
pub(in super::super) fn fd_poll_ready_for_read(fd: RawFd) -> bool {
    sys::fd_poll_ready_for_read(fd)
}

#[inline]
pub(in super::super) fn fd_poll_ready_for_write(fd: RawFd) -> bool {
    sys::fd_poll_ready_for_write(fd)
}

#[inline]
pub(in super::super) fn read_raw_fd_uninit(
    fd: RawFd,
    buf: &mut [std::mem::MaybeUninit<u8>],
) -> std::io::Result<usize> {
    sys::read_raw_fd_uninit(fd, buf)
}

#[inline]
pub(in super::super) fn enlarge_child_output_pipe<F: AsRawFd>(pipe: &F, readmax: usize) {
    sys::enlarge_pipe_fd(pipe.as_raw_fd(), readmax);
}

/// GNU's `initial_argv0`: the name Emacs was invoked as, which `emacs_perror`
/// prefixes to every diagnostic (src/sysdep.c:2870-2871, "emacs" when unset).
fn emacs_invocation_argv0() -> ForeignBytes {
    std::env::args_os()
        .next()
        .map_or_else(|| "emacs".into(), |arg| ForeignBytes::from_os_str(&arg))
}

/// Write the line GNU's failed child writes, to the file its stderr would
/// have been (`exec_failed` -> `emacs_perror`, `src/sysdep.c:2867-2887`).
pub(in super::super) fn write_exec_failure_diagnostic_to_tty(
    tty: &std::path::Path,
    program: &std::ffi::OsStr,
    errno: i32,
) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    use std::os::unix::ffi::OsStrExt;

    let message = [
        emacs_invocation_argv0().as_bytes(),
        b": ",
        program.as_bytes(),
        b": ",
        sys::errno_description(errno).as_bytes(),
        b"\n",
    ]
    .concat();
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    if let Ok(mut slave) = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(tty)
    {
        let _ = slave.write_all(&message);
        let _ = slave.flush();
    }
}

pub(in super::super) fn register_child_stdout_with_poller(
    poller: &Arc<polling::Poller>,
    withhold: &Arc<SchedulerWithholdTable>,
    stdout: &PollRegistration<ChildOutputReader>,
    id: ProcessId,
) {
    let _ = sys::set_fd_nonblocking(stdout.as_raw_fd());
    let _ = stdout.register_with_withhold(
        poller,
        withhold,
        id,
        polling::Event::readable(id as usize),
        polling::PollMode::Level,
    );
}

pub(in super::super) fn register_child_stdin_writable_with_poller(
    poller: &Arc<polling::Poller>,
    withhold: &Arc<SchedulerWithholdTable>,
    stdin: &PollRegistration<std::fs::File>,
    id: ProcessId,
) {
    let _ = sys::set_fd_nonblocking(stdin.as_raw_fd());
    let _ = stdin.register_with_withhold(
        poller,
        withhold,
        id,
        polling::Event::writable(id as usize),
        polling::PollMode::Level,
    );
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn read_child_stdout_output(
    proc: &mut Process,
    scratch: &mut ProcessReadScratch,
    read_len: usize,
    destination: ProcessOutputDestination,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    mode: SymbolMode,
    global_null_inhibition: bool,
) -> ProcessBytesRead {
    if !proc.live_io().is_child_stdout_nonblocking() {
        let Some(stdout) = proc.live_io().child_stdout() else {
            return ProcessBytesRead::NoSource;
        };
        let fd = stdout.as_raw_fd();
        if sys::set_fd_nonblocking(fd).is_ok() {
            proc.live_io_mut().mark_child_stdout_nonblocking();
        }
    }

    let Some(stdout) = proc.live_io_mut().child_stdout_mut() else {
        return ProcessBytesRead::NoSource;
    };

    if let Some(fd) = stdout.raw_os_fd() {
        if !fd_poll_ready_for_read(fd) {
            return ProcessBytesRead::WouldBlock;
        }
        let target_len = raw_fd_read_target_len(fd, read_len);
        let mut buf = UninitReadScratchGuard::acquire(scratch, target_len);
        let result = read_raw_fd_uninit(fd, buf.uninit_slice_mut());
        let outcome = ProcessReadOutcome::from_stream_read(&result);
        let bytes = match outcome {
            ProcessReadOutcome::Bytes(n) => {
                // SAFETY: `read_raw_fd_uninit` returned `Ok(n)`, so the kernel
                // initialized the first `n <= buf.capacity_len()` bytes.
                unsafe { buf.assume_init_prefix(n) }
            }
            _ => &[],
        };
        return process_output_read_from_io_result(
            proc,
            coding_systems,
            destination,
            outcome,
            bytes,
            read_len,
            mode,
            global_null_inhibition,
        );
    }

    let init_len = read_len.min(READ_SCRATCH_RETAIN_CAP);
    let mut buf = ReadScratchGuard::acquire(scratch, init_len);
    let result = stdout.read(&mut buf);
    process_output_read_from_io_result(
        proc,
        coding_systems,
        destination,
        ProcessReadOutcome::from_stream_read(&result),
        &buf,
        read_len,
        mode,
        global_null_inhibition,
    )
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn read_serial_output(
    proc: &mut Process,
    scratch: &mut ProcessReadScratch,
    read_len: usize,
    destination: ProcessOutputDestination,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    mode: SymbolMode,
    global_null_inhibition: bool,
) -> ProcessBytesRead {
    let Some(port) = proc.live_io_mut().serial_port_mut() else {
        return ProcessBytesRead::NoSource;
    };
    let fd = port.0.fd.as_raw_fd();
    if !fd_poll_ready_for_read(fd) {
        return ProcessBytesRead::WouldBlock;
    }
    let target_len = raw_fd_read_target_len(fd, read_len);
    let mut buf = UninitReadScratchGuard::acquire(scratch, target_len);
    let result = read_raw_fd_uninit(fd, buf.uninit_slice_mut());
    let outcome = ProcessReadOutcome::from_stream_read(&result);
    let bytes = match outcome {
        ProcessReadOutcome::Bytes(n) => {
            // SAFETY: `read_raw_fd_uninit` returned `Ok(n)`, so the kernel
            // initialized the first `n <= buf.capacity_len()` bytes.
            unsafe { buf.assume_init_prefix(n) }
        }
        _ => &[],
    };
    process_output_read_from_io_result(
        proc,
        coding_systems,
        destination,
        outcome,
        bytes,
        read_len,
        mode,
        global_null_inhibition,
    )
}

#[cfg(any(test, feature = "test-support"))]
pub(in super::super) fn wait_child_stdout_ready_for_test(
    _process: &Process,
    stdout: &PollRegistration<ChildOutputReader>,
    timeout: Duration,
) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child stdout readiness witness missing",
            ));
        }
        let milliseconds = i32::try_from(remaining.as_millis()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "readiness bound exceeds poll domain",
            )
        })?;
        let mut descriptor = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: stdout remains borrowed from its owner for the full
        // poll; descriptor is initialized, exclusive local storage.
        let result = unsafe { libc::poll(&mut descriptor, 1, milliseconds) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child stdout readiness witness missing",
            ));
        }
        if descriptor.revents & libc::POLLIN == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "child pipe closed or failed without readable output",
            ));
        }
        let mut available: libc::c_int = 0;
        // SAFETY: the same owned live pipe is borrowed; available is
        // writable native integer storage. FIONREAD consumes no bytes.
        if unsafe { libc::ioctl(stdout.as_raw_fd(), libc::FIONREAD, &mut available) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        return if available > 0 {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "readable child pipe contained no buffered output",
            ))
        };
    }
}
