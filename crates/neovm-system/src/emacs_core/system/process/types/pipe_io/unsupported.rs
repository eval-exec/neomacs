use std::io::Read;
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;

use neovm_eval::emacs_core::eval::data::process_state::{
    ChildOutputReader, PollRegistration, Process, ProcessReadScratch, READ_SCRATCH_RETAIN_CAP,
    ReadScratchGuard, SchedulerWithholdTable,
};
use neovm_value::heap_types::ProcessId;
use neovm_value::tagged::value::SymbolMode;

use super::super::{
    ProcessBytesRead, ProcessOutputDestination, ProcessReadOutcome,
    process_output_read_from_io_result,
};

pub(in super::super) fn duplicate_module_pipe_writer(
    _writer: &os_pipe::PipeWriter,
) -> Option<std::ffi::c_int> {
    None
}

pub(in super::super) fn enlarge_child_output_pipe<F>(_pipe: &F, _readmax: usize) {}

pub(in super::super) fn register_child_stdout_with_poller(
    _poller: &Arc<polling::Poller>,
    _withhold: &Arc<SchedulerWithholdTable>,
    _stdout: &PollRegistration<ChildOutputReader>,
    _id: ProcessId,
) {
}

pub(in super::super) fn register_child_stdin_writable_with_poller(
    _poller: &Arc<polling::Poller>,
    _withhold: &Arc<SchedulerWithholdTable>,
    _stdin: &PollRegistration<std::fs::File>,
    _id: ProcessId,
) {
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
    _process: &Process,
    _stdout: &PollRegistration<ChildOutputReader>,
    _timeout: Duration,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no native child-output readiness witness on this platform",
    ))
}
