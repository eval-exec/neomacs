use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, IntoRawHandle};
use std::ptr::null_mut;
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;

use neovm_eval::emacs_core::eval::data::process_state::{
    ChildOutputReader, PollRegistration, Process, ProcessReadScratch, READ_SCRATCH_RETAIN_CAP,
    ReadScratchGuard, SchedulerWithholdTable,
};
use neovm_value::heap_types::ProcessId;
use neovm_value::tagged::value::SymbolMode;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED, GetLastError,
};

#[cfg(any(test, feature = "test-support"))]
use super::super::reap::ChildOwnershipIo;
use super::super::{
    ProcessBytesRead, ProcessOutputDestination, ProcessReadOutcome,
    process_output_read_from_io_result,
};

/// Duplicate a pipe writer as a CRT file descriptor for `open_channel`.
///
/// On Windows the executable resolves these CRT calls through the OS-supplied
/// dynamic UCRT (`.cargo/config.toml` excludes static `libucrt.lib` and links
/// `ucrt.lib`). The returned descriptor must live in the shared UCRT table so
/// native modules can write to it through `ucrtbase.dll`, and the executable's
/// PE imports must advertise `_dup` so modules such as Ghostel can detect the
/// host CRT family (issue #994). Do not switch these to a statically linked
/// CRT.
pub(in super::super) fn duplicate_module_pipe_writer(
    writer: &os_pipe::PipeWriter,
) -> Option<std::ffi::c_int> {
    unsafe extern "C" {
        fn _open_osfhandle(os_handle: isize, flags: std::ffi::c_int) -> std::ffi::c_int;
        fn _dup(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn _close(fd: std::ffi::c_int) -> std::ffi::c_int;
    }

    const O_WRONLY: std::ffi::c_int = 0x0001;
    const O_BINARY: std::ffi::c_int = 0x8000;

    let handle = writer.try_clone().ok()?.into_raw_handle();
    let fd = unsafe { _open_osfhandle(handle as isize, O_WRONLY | O_BINARY) };
    if fd == -1 {
        unsafe {
            CloseHandle(handle as windows_sys::Win32::Foundation::HANDLE);
        }
        return None;
    }

    let duplicate = unsafe { _dup(fd) };
    unsafe {
        _close(fd);
    }
    (duplicate != -1).then_some(duplicate)
}

fn peek_child_output_readiness(stdout: &ChildOutputReader) -> std::io::Result<Option<usize>> {
    unsafe extern "system" {
        fn PeekNamedPipe(
            named_pipe: *mut c_void,
            buffer: *mut c_void,
            buffer_size: u32,
            bytes_read: *mut u32,
            total_bytes_available: *mut u32,
            bytes_left_this_message: *mut u32,
        ) -> i32;
    }

    let mut available = 0u32;
    let ok = unsafe {
        PeekNamedPipe(
            stdout.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if ok != 0 {
        return Ok(Some(available as usize));
    }

    let error = unsafe { GetLastError() };
    match error {
        ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED => Ok(None),
        ERROR_NO_DATA => Ok(Some(0)),
        error => Err(std::io::Error::from_raw_os_error(error as i32)),
    }
}

pub(in super::super) fn enlarge_child_output_pipe<F>(_pipe: &F, _readmax: usize) {}

pub(in super::super) fn register_child_stdout_with_poller(
    _poller: &Arc<polling::Poller>,
    _withhold: &Arc<SchedulerWithholdTable>,
    _stdout: &PollRegistration<ChildOutputReader>,
    _id: ProcessId,
) {
    // GNU Emacs does not pass Windows subprocess pipe handles to Winsock
    // select. Its w32 layer uses a reader thread plus event objects. Until
    // Neomacs has the same backend, child pipe output is serviced by the
    // regular non-blocking wait pass instead of the socket poller.
}

pub(in super::super) fn register_child_stdin_writable_with_poller(
    _poller: &Arc<polling::Poller>,
    _withhold: &Arc<SchedulerWithholdTable>,
    _stdin: &PollRegistration<std::fs::File>,
    _id: ProcessId,
) {
    // Windows subprocess stdin is not integrated into the poller yet.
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
    let Some(stdout) = proc.live_io_mut().child_stdout_mut() else {
        return ProcessBytesRead::NoSource;
    };

    match peek_child_output_readiness(stdout) {
        Ok(Some(0)) => process_output_read_from_io_result(
            proc,
            coding_systems,
            destination,
            ProcessReadOutcome::WouldBlock,
            &[],
            read_len,
            mode,
            global_null_inhibition,
        ),
        Ok(Some(available)) => {
            let target_len = available.min(read_len);
            let mut buf = ReadScratchGuard::acquire(scratch, target_len);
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
        Ok(None) => process_output_read_from_io_result(
            proc,
            coding_systems,
            destination,
            ProcessReadOutcome::EndOfStream,
            &[],
            read_len,
            mode,
            global_null_inhibition,
        ),
        Err(error) => process_output_read_from_io_result(
            proc,
            coding_systems,
            destination,
            ProcessReadOutcome::from_stream_read(&Err(error)),
            &[],
            read_len,
            mode,
            global_null_inhibition,
        ),
    }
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
    let init_len = read_len.min(READ_SCRATCH_RETAIN_CAP);
    let mut buf = ReadScratchGuard::acquire(scratch, init_len);
    let result = port.read(&mut buf);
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

#[cfg(any(test, feature = "test-support"))]
pub(in super::super) fn wait_child_stdout_ready_for_test(
    process: &Process,
    stdout: &PollRegistration<ChildOutputReader>,
    timeout: Duration,
) -> std::io::Result<()> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    let pid = process.live_io().child().pid_if_unreaped().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "readiness child ownership missing",
        )
    })?;
    // The still-owned Windows child handle pins this process object
    // and PID during the shared ProcessManager borrow. This opens only
    // SYNCHRONIZE access, never termination or status/reap authority.
    // SAFETY: native scalar arguments; the returned handle is checked.
    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned one successful, exclusively owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let milliseconds = u32::try_from(timeout.as_millis()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "readiness bound exceeds Windows wait domain",
        )
    })?;
    // SAFETY: handle stays owned through this bounded, non-reaping wait.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), milliseconds) } {
        WAIT_OBJECT_0 => {}
        WAIT_TIMEOUT => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "child exit/readiness witness missing",
            ));
        }
        WAIT_FAILED => return Err(std::io::Error::last_os_error()),
        _ => {
            return Err(std::io::Error::other(
                "unexpected process-object wait result",
            ));
        }
    }
    match peek_child_output_readiness(stdout)? {
        Some(available) if available > 0 => Ok(()),
        Some(_) | None => Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "completed child had no buffered stdout",
        )),
    }
}
