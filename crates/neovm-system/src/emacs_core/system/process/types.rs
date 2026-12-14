//! Process types: the process struct and handle, I/O endpoints, sockets, exit dispositions, wait/service request and outcome types, and their impls (GNU src/process.c's Lisp_Process and the neomacs process reactor's records).
//!
//! Moved out of `mod.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

pub use neovm_eval::emacs_core::eval::data::process_state::*;

use super::*;
use neovm_eval::host_effect::wake::NotificationLatch;
use neovm_text::encoding::RuntimeCodingSystem;
use neovm_value::intern::{SymId, intern};
use neovm_value::tagged::value::SymbolMode;

#[inline]
fn sym_inhibit_quit() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("inhibit-quit"))
}

#[inline]
fn sym_last_nonmenu_event() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("last-nonmenu-event"))
}

#[inline]
fn sym_inhibit_null_byte_detection() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("inhibit-null-byte-detection"))
}

#[inline]
fn sym_nil() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("nil"))
}

#[inline]
fn sym_undecided() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("undecided"))
}

/// Whether `service_process_output_for_ids` needs to probe `waitpid(WNOHANG)`
/// for a child process whose pipe is still open. When `note_child_signal` is
/// installed on `SIGCHLD` (without `SA_NOCLDSTOP`), every child exit, stop, or
/// continue sets `CHILD_SIGNAL_SEEN` before the status is visible to `waitpid`.
#[inline]
fn child_status_poll_needed() -> bool {
    !crate::emacs_core::os_signal::child_signal_handler_installed()
        || crate::emacs_core::os_signal::child_signal_seen()
}

use super::NetworkSocketIo;
use super::reap::ChildOwnershipIo;
use super::sys::ChildStatusSourceIo;
use super::sys::serial::SerialPortIo;
use crate::emacs_core::wait::{WaitContextExt, WaitMinimumDrain};
use neovm_edit::emacs_core::edit_host::EditHost;
/// Unique identifier for a process.
pub use neovm_value::heap_types::ProcessId;

/// Look up a process name for printing `#<process NAME>`.
///
/// Returns `None` only for an id that was never registered (it then prints as a
/// bare `#<process>` fallback).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum ProcessOutputWaitTiming {
    Poll,
    For(Duration),
    Forever,
}

impl ProcessOutputWaitTiming {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn is_poll(self) -> bool {
        matches!(self, Self::Poll)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn is_finite(self) -> bool {
        matches!(self, Self::For(_))
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) fn is_forever(self) -> bool {
        matches!(self, Self::Forever)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ProcessOutputWaitRequest {
    pub(super) timing: ProcessOutputWaitTiming,
    pub(super) target_process: Option<ProcessId>,
    pub(super) just_this_one: bool,
    pub(super) allow_timers: bool,
}

impl ProcessOutputWaitRequest {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn new(
        timing: ProcessOutputWaitTiming,
        target_process: Option<ProcessId>,
        just_this_one: bool,
        allow_timers: bool,
    ) -> Self {
        Self {
            timing,
            target_process,
            just_this_one,
            allow_timers,
        }
    }

    pub(crate) fn timing(self) -> ProcessOutputWaitTiming {
        self.timing
    }

    pub(crate) fn target_process(self) -> Option<ProcessId> {
        self.target_process
    }

    pub(crate) fn just_this_one(self) -> bool {
        self.just_this_one
    }

    pub(crate) fn allow_timers(self) -> bool {
        self.allow_timers
    }
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ProcessOutputServiceRequest {
    scope: ProcessOutputServiceScope,
    minimum_drain: Option<WaitMinimumDrain>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessOutputServiceScope {
    None,
    Any { target: Option<ProcessId> },
    TargetOnly(ProcessId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProcessOutputServicePass<'a> {
    Readiness(Option<&'a WaitMinimumDrain>),
    StatusNotification,
}

impl ProcessOutputServiceRequest {
    fn with_scope(scope: ProcessOutputServiceScope) -> Self {
        Self {
            scope,
            minimum_drain: None,
        }
    }

    pub(in crate::emacs_core) fn with_minimum_drain(mut self, drain: WaitMinimumDrain) -> Self {
        self.minimum_drain = Some(drain);
        self
    }

    pub(in crate::emacs_core) fn minimum_drain(&self) -> Option<&WaitMinimumDrain> {
        self.minimum_drain.as_ref()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn none() -> Self {
        Self::with_scope(ProcessOutputServiceScope::None)
    }

    pub(crate) fn any(target: Option<ProcessId>) -> Self {
        Self::with_scope(ProcessOutputServiceScope::Any { target })
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn target_only(target: ProcessId) -> Self {
        Self::with_scope(ProcessOutputServiceScope::TargetOnly(target))
    }

    pub(super) fn target_process(&self) -> Option<ProcessId> {
        match self.scope {
            ProcessOutputServiceScope::None => None,
            ProcessOutputServiceScope::Any { target } => target,
            ProcessOutputServiceScope::TargetOnly(target) => Some(target),
        }
    }

    pub(super) fn just_this_one_target(&self) -> Option<ProcessId> {
        match self.scope {
            ProcessOutputServiceScope::TargetOnly(target) => Some(target),
            ProcessOutputServiceScope::None | ProcessOutputServiceScope::Any { .. } => None,
        }
    }

    pub(super) fn live_processes(&self, live_processes: Vec<ProcessId>) -> Vec<ProcessId> {
        match self.scope {
            ProcessOutputServiceScope::None => Vec::new(),
            ProcessOutputServiceScope::Any { .. } => live_processes,
            ProcessOutputServiceScope::TargetOnly(target) => vec![target],
        }
    }

    pub(super) fn ready_processes(&self, ready_processes: Vec<ProcessId>) -> Vec<ProcessId> {
        match self.scope {
            ProcessOutputServiceScope::None => Vec::new(),
            ProcessOutputServiceScope::Any { .. } => dedupe_process_ids(ready_processes),
            ProcessOutputServiceScope::TargetOnly(target) => ready_processes
                .contains(&target)
                .then_some(target)
                .into_iter()
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ProcessOutputServiceActivity {
    #[default]
    None,
    Any,
    Target,
}

impl ProcessOutputServiceActivity {
    pub(super) fn record(self, target: bool) -> Self {
        if target || matches!(self, Self::Target) {
            Self::Target
        } else {
            Self::Any
        }
    }

    pub(super) fn any(self) -> bool {
        matches!(self, Self::Any | Self::Target)
    }

    pub(super) fn target(self) -> bool {
        matches!(self, Self::Target)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct ProcessOutputServiceOutcome {
    pub(super) activity: ProcessOutputServiceActivity,
    /// Non-output servicing happened: a connect completed, a server accepted a
    /// connection, a sentinel/status notification ran, or an EOF was handled.
    /// GNU's `wait_reading_process_output` services all of these inside the
    /// wait WITHOUT terminating it — only actual output bytes make
    /// `got_some_output` positive (process.c:5588/6018), so only reads may
    /// complete an `accept-process-output`.
    pub(super) serviced: bool,
}

impl ProcessOutputServiceOutcome {
    /// Record output read from a process (GNU `got_some_output = nread`).
    /// This is the only activity class that completes a process wait.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn record_activity(&mut self, target: bool) {
        self.activity = self.activity.record(target);
    }

    /// Record non-output servicing (connects, accepts, sentinels, EOF).
    /// Keeps the wait running, exactly like GNU.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn record_serviced(&mut self) {
        self.serviced = true;
    }

    pub(crate) fn absorb(&mut self, other: Self) {
        if other.has_target_process_activity() {
            self.record_activity(true);
        } else if other.has_any_process_activity() {
            self.record_activity(false);
        }
        if other.has_serviced_activity() {
            self.record_serviced();
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn has_any_process_activity(self) -> bool {
        self.activity.any()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn has_target_process_activity(self) -> bool {
        self.activity.target()
    }

    pub(crate) fn has_serviced_activity(self) -> bool {
        self.serviced
    }
}

/// The process kinds whose record can be brought into existence with no OS
/// device in hand.
///
/// `Serial` is deliberately absent.  GNU's `Fmake_serial_process` opens the
/// port at src/process.c:3212 -- before the buffer, before the coding chain and
/// before `serial_process_configure` -- and unwinds the whole record if that
/// open fails.  So a serial process record and an open device are the same
/// event, and the only constructor that can produce one takes the opened
/// [`sys::SerialPort`] by value: [`ProcessManager::create_serial_process`].
/// Before DIVERGENCES.md entry 147 `ProcessKind::Serial` could simply be passed
/// to the generic constructor, and it was -- which is exactly how
/// `make-serial-process` came to build process records for ports that were
/// never opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessKindWithoutDevice {
    Real,
    Network,
    Pipe,
}

impl From<ProcessKindWithoutDevice> for ProcessKind {
    fn from(kind: ProcessKindWithoutDevice) -> Self {
        match kind {
            ProcessKindWithoutDevice::Real => Self::Real,
            ProcessKindWithoutDevice::Network => Self::Network,
            ProcessKindWithoutDevice::Pipe => Self::Pipe,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) enum ProcessTtyStream {
    Stdin,
    Stdout,
    Stderr,
}

impl ProcessTtyStream {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn from_value(value: &Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn name(self) -> &'static str {
        self.into()
    }
}

pub(super) fn process_keyword_already_seen(
    seen: &mut Vec<ProcessKeyword>,
    keyword: ProcessKeyword,
) -> bool {
    if seen.contains(&keyword) {
        true
    } else {
        seen.push(keyword);
        false
    }
}

#[cfg(unix)]
pub(super) fn duplicate_module_pipe_writer(
    writer: &os_pipe::PipeWriter,
) -> Option<std::ffi::c_int> {
    use std::os::fd::AsRawFd;

    sys::dup_fd(writer.as_raw_fd())
}

#[cfg(windows)]
pub(super) fn duplicate_module_pipe_writer(
    writer: &os_pipe::PipeWriter,
) -> Option<std::ffi::c_int> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;

    unsafe extern "C" {
        fn _open_osfhandle(os_handle: isize, flags: std::ffi::c_int) -> std::ffi::c_int;
        fn _dup(fd: std::ffi::c_int) -> std::ffi::c_int;
        fn _close(fd: std::ffi::c_int) -> std::ffi::c_int;
    }

    pub(super) const O_WRONLY: std::ffi::c_int = 0x0001;
    pub(super) const O_BINARY: std::ffi::c_int = 0x8000;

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

#[cfg(windows)]
pub(super) fn peek_child_output_readiness(
    stdout: &ChildOutputReader,
) -> std::io::Result<Option<usize>> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED, GetLastError,
    };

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

/// Transactional ownership of a `make-pipe-process` writer while a child is
/// being spawned.
///
/// Until `commit` records the child that inherited the writer, dropping this
/// guard restores the endpoint to the pipe process.  Every `?` and early return
/// in the pipe and PTY spawn paths therefore has the same recovery behavior.
pub(super) struct StderrPipeWriterTransfer<'a> {
    pub(super) processes: &'a mut ProcessManager,
    pub(super) owner_id: ProcessId,
    pub(super) stderr_pipe_id: Option<ProcessId>,
    pub(super) writer: Option<os_pipe::PipeWriter>,
    pub(super) committed: bool,
}

impl StderrPipeWriterTransfer<'_> {
    pub(super) fn pipe_id(&self) -> Option<ProcessId> {
        self.stderr_pipe_id
    }

    pub(super) fn writer(&self) -> Option<&os_pipe::PipeWriter> {
        self.writer.as_ref()
    }

    pub fn commit(&mut self) {
        if let Some(stderr_id) = self.stderr_pipe_id
            && let Some(stderr_proc) = self.processes.get_mut(stderr_id)
        {
            stderr_proc.set_stderr_pipe_owner(Some(self.owner_id));
        }
        drop(self.writer.take());
        self.committed = true;
    }
}

impl std::ops::Deref for StderrPipeWriterTransfer<'_> {
    type Target = ProcessManager;

    fn deref(&self) -> &Self::Target {
        self.processes
    }
}

impl std::ops::DerefMut for StderrPipeWriterTransfer<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.processes
    }
}

impl Drop for StderrPipeWriterTransfer<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let Some(stderr_id) = self.stderr_pipe_id else {
            return;
        };
        let Some(writer) = self.writer.take() else {
            return;
        };
        let Some(stderr_proc) = self.processes.get_mut(stderr_id) else {
            return;
        };
        if stderr_proc.live_io().module_pipe_writer().is_none() {
            stderr_proc.set_module_pipe_writer(Some(writer));
        }
    }
}

static_assertions::assert_eq_size!(WaitNotifier, [usize; 2]);

// Frozen x86-64 Linux baseline: replacing only the Arc pointee must not
// enlarge the process manager reserved inside Context/World storage.
//
// `test-support` is dev-only (A2 guard), and it enables eval's per-backend
// wait-gate/observer fields, which changes this layout in the same way
// `cfg(test)` does.  The lower crate exports whether those fields are
// compiled (`process_state::TEST_SUPPORT_LAYOUT`): the upper crate cannot
// evaluate the lower crate's feature, and under `--all-targets` Cargo unifies
// dev-dependency features across targets, so keying on our own `cfg(test)` or
// feature alone would pin the product size while a test-layout dependency is
// linked.
const EXPECTED_PROCESS_WAIT_BACKEND_SIZE: usize =
    if neovm_eval::emacs_core::eval::data::process_state::TEST_SUPPORT_LAYOUT {
        88
    } else {
        24
    };
const EXPECTED_PROCESS_MANAGER_SIZE: usize =
    if neovm_eval::emacs_core::eval::data::process_state::TEST_SUPPORT_LAYOUT {
        264
    } else {
        200
    };
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
static_assertions::const_assert_eq!(
    std::mem::size_of::<ProcessWaitBackend>(),
    EXPECTED_PROCESS_WAIT_BACKEND_SIZE
);
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
static_assertions::const_assert_eq!(
    std::mem::size_of::<ProcessManager>(),
    EXPECTED_PROCESS_MANAGER_SIZE
);

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(BackendWaitEntry: Send, Sync, Copy, std::fmt::Debug);

static_assertions::assert_impl_all!(ProcessWaitDeadline: Send, Sync);

// The process backend is the control source's lifetime authority. A notifier
// or temporary Green selector may outlive it, but cannot reopen its session.

/// Buffer work that GNU performs specifically for an accepted connection.
///
/// This is a plan rather than a raw `Value`: the listener's buffer object is
/// never itself a valid accepted-client buffer.  A default-filter client gets
/// a separately named buffer; a custom-filter client gets no buffer.
pub(super) enum AcceptedClientBuffer {
    None,
    CreateNamed(String),
}

impl AcceptedClientBuffer {
    pub(super) fn from_server(
        buffers: &BufferManager,
        server_buffer: Value,
        server_filter: Value,
        server_name: &str,
        client_name: &str,
    ) -> Self {
        if !server_filter.is_bare_symbol_named(DEFAULT_PROCESS_FILTER_SYMBOL)
            && server_filter != Value::T
        {
            return Self::None;
        }

        let base_name = if server_buffer.is_nil() {
            Some(server_name.to_string())
        } else {
            server_buffer
                .as_buffer_id()
                .and_then(|id| buffers.get(id))
                .map(|buffer| buffer.name_runtime_string_owned())
        };
        let Some(base_name) = base_name else {
            // GNU's `buffer-name` returns nil for a dead listener buffer.
            return Self::None;
        };
        let Some(caller_suffix) = client_name.strip_prefix(server_name) else {
            return Self::None;
        };
        Self::CreateNamed(format!("{base_name}{caller_suffix}"))
    }

    pub(super) fn materialize(
        self,
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    ) -> Value {
        match self {
            Self::None => Value::NIL,
            Self::CreateNamed(name) => {
                let id = buffers
                    .find_buffer_by_name(&name)
                    .unwrap_or_else(|| buffers.create_buffer(&name));
                Value::make_buffer(id)
            }
        }
    }
}

/// The complete allow-list of listener state inherited by an accepted client.
///
/// Deliberately absent: listener identity, log callback, buffer object, live
/// I/O, status, and [`ExitQueryPolicy`].  Adding one of those behaviors now
/// requires changing this type instead of accidentally growing a field-copy
/// block.  This mirrors GNU `server_accept_connection` rather than treating a
/// client as a clone of its server.
#[derive(Clone, Copy)]
pub(super) struct AcceptedNetworkClientInheritance {
    pub(super) filter: Value,
    pub(super) sentinel: Value,
    pub(super) plist: Value,
    pub(super) coding: ProcessCodingSystems,
    pub(super) inherit_coding_system_flag: bool,
    pub(super) thread: Value,
}

/// Everything consumed to create one accepted network client.
pub(super) struct AcceptedNetworkClientSpec {
    pub(super) name: String,
    pub(super) buffer: AcceptedClientBuffer,
    pub(super) contact: Value,
    pub(super) socket: NetworkSocket,
    pub(super) inheritance: AcceptedNetworkClientInheritance,
}

pub(super) struct AcceptedNetworkConnection {
    pub(super) server_id: ProcessId,
    pub(super) client_id: ProcessId,
    pub(super) log: Value,
    pub(super) sentinel: Value,
    pub(super) log_message: String,
    pub(super) sentinel_message: String,
}

pub(super) fn accepted_network_process_name(server_name: &str, addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V4(v4) => format!("{} <{}:{}>", server_name, v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!("{} <[{}]:{}>", server_name, v6.ip(), v6.port()),
    }
}

pub(super) fn process_is_datagram_network(proc: &Process) -> bool {
    let is_datagram = matches!(
        proc.live_io().network_socket().map(|s| &**s),
        Some(NetworkSocket::UdpSocket(_))
    );
    #[cfg(unix)]
    let is_datagram = is_datagram
        || matches!(
            proc.live_io().network_socket().map(|s| &**s),
            Some(NetworkSocket::UnixDatagram(_))
        );
    is_datagram
}

/// Durable GNU `DATAGRAM_CONN_P` semantics for cold control paths.
///
/// The live-resource check keeps low-level fixtures working; the contact type
/// remains after native I/O teardown. Keeping the plist lookup out of
/// [`process_is_datagram_network`] avoids adding a linear scan to the hot
/// datagram read path.
pub(super) fn process_has_datagram_semantics(proc: &Process) -> bool {
    process_is_datagram_network(proc)
        || (proc.kind == ProcessKind::Network
            && process_contact_plist_get(proc.childp, ProcessKeyword::Type.value())
                == Value::symbol("datagram"))
}

pub(super) fn process_command_lisp_argv(command: Value) -> Option<Vec<LispString>> {
    let items = list_to_vec(&command)?;
    items
        .iter()
        .map(|value| value.as_lisp_string().cloned())
        .collect::<Option<Vec<_>>>()
}

pub(super) fn process_spawn_lisp_argv(proc: &Process) -> Option<Vec<LispString>> {
    let mut argv = process_command_lisp_argv(proc.command)?;
    if let (Some(executable), Some(program)) = (&proc.executable, argv.first_mut()) {
        *program = executable.clone();
    }
    Some(argv)
}

pub(super) fn lisp_bytes_to_os_string(bytes: &[u8], _multibyte: bool) -> OsString {
    // Issue #131: on Unix the OS path is the string's bytes verbatim — for a
    // unibyte string those are the raw bytes, for a multibyte string they are the
    // Emacs internal encoding (valid UTF-8 for ordinary text), matching the
    // byte-faithful boundary in `fileio::lisp_file_name_to_path_buf`. A raw
    // eight-bit byte therefore reaches the kernel as itself rather than as an
    // in-Unicode storage sentinel.
    #[cfg(unix)]
    {
        OsString::from_vec(bytes.to_vec())
    }

    #[cfg(not(unix))]
    {
        OsString::from(neovm_value::emacs_char::to_utf8_lossy(bytes))
    }
}

pub(super) fn lisp_string_to_os_string(string: &LispString) -> OsString {
    lisp_bytes_to_os_string(string.as_bytes(), string.is_multibyte())
}

pub(super) fn visible_default_directory_lisp(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> Option<LispString> {
    let visible = eval.visible_variable_value_or_nil("default-directory");
    if let Some(string) = visible.as_lisp_string() {
        return Some(string.clone());
    }
    super::super::fileio::default_directory_lisp_in_state(eval.variables(), &[], &eval.edit.buffers)
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn process_coding_symbol_name(value: Value) -> &'static str {
    match value.as_bare_symbol_name() {
        Some(name) => name,
        None => "utf-8-unix",
    }
}

/// The codings that convert NOTHING -- neither the character code nor the end
/// of line.
///
/// `raw-text` is deliberately absent.  It drops character conversion like
/// `binary` does, but its eol_type is a VECTOR, so GNU's `decode_eol` DETECTS
/// the child's line endings for it (src/coding.c:6783-6806); measured under GNU
/// 31.0.90, a child writing `a\r\nb\r\n` read with `coding-system-for-read`
/// bound to `raw-text` lands as `(97 10 98 10)` while the same child read as
/// The ENCODE-side twin, where `raw-text` DOES belong.
///
/// The two axes are not symmetric: encoders never detect.  `consume_chars`
/// (src/coding.c:7623-7625) resolves a VECTOR eol_type to `Qunix` before any
/// encoder sees a character, so `raw-text`'s undecided end-of-line writes bare
/// LF -- which is what "convert nothing" means on this side.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn process_encode_coding_converts_nothing(coding: Value) -> bool {
    coding.is_nil()
        || matches!(
            coding.as_bare_symbol_name(),
            Some("binary" | "no-conversion" | "raw-text")
        )
}

/// The decode half of a subprocess's coding system, reduced to the single
/// decision the "bytes become buffer text" step actually needs.
///
/// GNU resolves this once per subprocess — `setup_coding_system (val,
/// &process_coding)` in `Fcall_process` (src/callproc.c:760) for a synchronous
/// child, `setup_process_coding_systems` (src/process.c:2573) for an
/// asynchronous one — and every byte the child writes afterwards goes through
/// that one `struct coding_system`.  Making the choice a value that the
/// insertion path *takes as an argument* is what keeps a decoder from being
/// invented at the point of insertion: there is no way to write subprocess
/// output into a buffer without first naming, in the type, how it is decoded.
///
/// (The hard-coded `utf-8-unix` that this type replaced made `call-process`
/// ignore `coding-system-for-read` entirely; see DIVERGENCES.md entry 128.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessOutputDecoding {
    /// `binary` / `no-conversion`: the child's bytes reach the buffer
    /// unchanged (raw bytes become eight-bit characters in a multibyte
    /// buffer).  Both halves of the coding system are nil here -- the character
    /// code AND the end of line -- which is what separates these two from
    /// `raw-text`, whose eol_type is undecided and therefore detects.
    ///
    /// The name is carried because the decode still REPORTS: GNU sets
    /// `Vlast_coding_system_used` from `CODING_ID_NAME (coding->id)` after every
    /// run of process output (src/process.c:6421), `binary` included.
    Bytes(RuntimeCodingSystem),
    /// Decode under this coding system, which is fully specified: GNU's
    /// `setup_coding_system` left `CODING_REQUIRE_DETECTION` clear, so the
    /// decoder is chosen and `coding->id` will not move under it.
    Coding(RuntimeCodingSystem),
    /// `CODING_REQUIRE_DETECTION` (src/coding.h:553): the name here is a
    /// REQUEST, not an answer.
    ///
    /// `decode_coding_object` calls `detect_coding` before any decoder runs
    /// (src/coding.c:8129-8130), and `detect_coding` REPLACES the whole coding
    /// system with the one it found -- `setup_coding_system (found, coding)`,
    /// :6751.  So the bytes are not decoded under this name and must not be
    /// reported under it either: measured under GNU 31.0.90, a subprocess whose
    /// chain answers nil and whose child writes `caf <c3> <a9> CR LF x CR LF`
    /// ends with `(process-coding-system P)` = `(utf-8-dos . utf-8-dos)`, never
    /// `(undecided-dos . undecided-dos)`.
    ///
    /// The variant exists so that name cannot reach a decoder: the only way out
    /// of it is [`ProcessOutputDecoding::detected`], which needs the bytes and
    /// the `CodingSystemManager` and answers a [`ResolvedProcessDecoding`],
    /// which is the only thing that has a `decode`.
    Detect(RuntimeCodingSystem),
}

impl ProcessOutputDecoding {
    /// Reduce a resolved decode coding-system value the way GNU's
    /// `setup_coding_system` (src/coding.c:5668-5676) does.
    ///
    /// Note the nil case: GNU rewrites a nil coding system to `undecided`,
    /// i.e. DETECT the coding — it does NOT mean "copy the bytes".  Measured,
    /// `(let ((default-process-coding-system nil)) (call-process "printf" nil t
    /// nil "caf\\303\\251"))` leaves GNU with four characters, not five.
    pub(crate) fn for_coding(
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        coding: Value,
    ) -> Self {
        if coding.is_nil() {
            return Self::for_name(coding_systems, "undecided");
        }
        Self::for_runtime(
            coding_systems,
            RuntimeCodingSystem::from_symbol(
                coding
                    .as_bare_symbol_id()
                    .unwrap_or_else(|| intern("utf-8-unix")),
            ),
        )
    }

    /// The three states `setup_coding_system` can leave a `struct coding_system`
    /// in, from the coding system's registered type and attributes.
    ///
    /// This is the one place the "does it still detect?" question is answered,
    /// which is what keeps the answer from drifting between the slot a process
    /// was created with and the slot the write-back later replaced it with:
    /// both go through here.
    pub(crate) fn for_name(
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        name: &'static str,
    ) -> Self {
        Self::for_runtime(
            coding_systems,
            RuntimeCodingSystem::from_symbol(intern(name)),
        )
    }

    pub(crate) fn for_runtime(
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        coding: RuntimeCodingSystem,
    ) -> Self {
        if coding.read_converts_nothing(coding_systems) {
            Self::Bytes(coding)
        } else if coding.requires_detection(coding_systems) {
            Self::Detect(coding)
        } else {
            Self::Coding(coding)
        }
    }

    /// GNU's `detect_coding` (src/coding.c:6503-6759) as the step that turns a
    /// decoding into one that can actually decode.
    ///
    /// It runs BEFORE the decoder in GNU and it has to run before it here too,
    /// for a reason beyond the reported name: the coding system it picks is the
    /// one whose decoder decides how many trailing bytes are incomplete, so a
    /// chunk ending mid-sequence is held back only if the DETECTED coding would
    /// hold it back.  A `utf-8` answer keeps a truncated multibyte tail; an
    /// `iso-latin-1` answer -- GNU's answer for bytes that are not valid UTF-8
    /// -- keeps nothing, because every byte is a character.
    ///
    /// BLOCK is why those two do not collapse into a chicken and egg.  It is
    /// GNU's `CODING_MODE_LAST_BLOCK`, and with it the detector can tell a
    /// truncated tail from a malformed one without knowing the answer first
    /// (src/coding.c:1215).
    ///
    /// GLOBAL_NULL_INHIBITION is the evaluator's dynamic C-level flag at this
    /// detection, or its default false when no evaluator is available.
    pub(crate) fn detected(
        self,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        bytes: &[u8],
        block: neovm_text::emacs_core::coding::SourceBlock,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ResolvedProcessDecoding {
        match self {
            Self::Bytes(name) => ResolvedProcessDecoding::Bytes(name),
            Self::Coding(name) => ResolvedProcessDecoding::Coding(
                neovm_text::encoding::CodingReadSelection::Existing(name),
            ),
            Self::Detect(requested) => {
                // No selected category leaves the previous setup alone. A
                // selected category with a nil target changes only its id;
                // the typed selection preserves that distinction for decoding.
                let found = neovm_text::encoding::detected_coding_with_null_policy(
                    coding_systems,
                    requested,
                    bytes,
                    block,
                    mode,
                    global_null_inhibition,
                )
                .unwrap_or(neovm_text::encoding::CodingReadSelection::Existing(
                    requested,
                ));
                let name = match found {
                    neovm_text::encoding::CodingReadSelection::Existing(name)
                    | neovm_text::encoding::CodingReadSelection::Rebase(name)
                    | neovm_text::encoding::CodingReadSelection::IdentityOnly(name) => name,
                };
                if name.read_converts_nothing(coding_systems) {
                    ResolvedProcessDecoding::Bytes(name)
                } else {
                    ResolvedProcessDecoding::Coding(found)
                }
            }
        }
    }

    /// The same decoding with character-code conversion removed but the
    /// end-of-line conversion kept — GNU's `raw_text_coding_system` (src/coding.c),
    /// which returns the `raw-text` subsidiary carrying CODING's own EOL type.
    ///
    /// `Fcall_process` applies this when the destination buffer is unibyte
    /// (src/callproc.c:754-759).  Measured into a unibyte buffer: a child
    /// writing CR LF under `utf-8-dos` still lands as bare LF, while the same
    /// child under `utf-8-unix` keeps its CR — so dropping the EOL half here
    /// would be as wrong as keeping the character half.
    pub(crate) fn without_character_conversion(
        self,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    ) -> Self {
        let coding = match self {
            // Already byte-faithful.
            Self::Bytes(_) => return self,
            Self::Coding(name) | Self::Detect(name) => name,
        };
        // Every answer below is a `raw-text` subsidiary, and `raw-text` does
        // NOT detect (GNU raises `CODING_REQUIRE_DETECTION` for the `undecided`
        // TYPE, not for an undecided end of line), so the downgrade closes the
        // detection question rather than carrying it: measured under GNU
        // 31.0.90, a subprocess with a unibyte buffer and a nil chain reports
        // `raw-text-dos` for `caf <c3> <a9> CR LF`, not `utf-8-dos`.
        Self::Coding(coding.raw_text_equivalent(coding_systems))
    }

    /// GNU's `setup_process_coding_systems` (src/process.c:8380-8409): turn the
    /// coding system STORED on an asynchronous process into the decoder its
    /// bytes actually go through.
    ///
    /// This is the second of GNU's two stages, and it is the only part the five
    /// creation-time resolvers share.  `Fmake_process` says so in its own
    /// comment (src/process.c:1942-1944): "Here we don't setup the structure
    /// coding_system nor pay attention to unibyte mode.  They are done in
    /// create_process."
    pub(crate) fn for_process(
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        decode_coding: Value,
        sink: ProcessOutputSink,
    ) -> Self {
        let decoding = Self::for_coding(coding_systems, decode_coding);
        match sink {
            ProcessOutputSink::DecodedText => decoding,
            // src/process.c:8398-8399, the same `raw_text_coding_system` call
            // `Fcall_process` makes inline at src/callproc.c:757-759.
            ProcessOutputSink::UnibyteProcessBuffer => {
                decoding.without_character_conversion(coding_systems)
            }
        }
    }
}

/// A process decoding after detection for this read: GNU's `struct coding_system`
/// at the moment `detect_coding` returns and the decoder is about to run.
///
/// The type exists to make one thing unrepresentable: decoding, or reporting,
/// under a name that `detect_coding` would have replaced.  A
/// [`ProcessOutputDecoding`] has no `decode`; the only bridge is
/// [`ProcessOutputDecoding::detected`], which takes the bytes and the
/// `CodingSystemManager` -- GNU's `coding_categories` / `coding_priorities`
/// globals, which cannot be globals here (entry 143's reason: the obarray is
/// owned by a `Context` and the unit suite runs many `Context`s on parallel
/// threads), so the tables have to travel as a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedProcessDecoding {
    /// `binary` / `no-conversion`: the child's bytes reach the buffer
    /// unchanged.  Reachable from `Detect` too -- GNU answers `Qno_conversion`
    /// for a source with a null byte in it (src/coding.c:6688).
    Bytes(RuntimeCodingSystem),
    /// The identity and setup operation left by this read's detection.
    Coding(neovm_text::encoding::CodingReadSelection),
}

impl ResolvedProcessDecoding {
    /// Turn a run of child output bytes into the text that is inserted, and
    /// keep the coding system the decode ENDED on while doing it.
    ///
    /// GNU cannot lose that answer: the decode runs through the process's own
    /// `struct coding_system`, so `detect_coding`'s and
    /// `adjust_coding_eol_type`'s rewrites of `coding->id` ARE the record.
    /// Here each run is a separate call, so the answer has to be returned, and
    /// [`ProcessRunCoding`] is what the caller must then do something with.
    ///
    /// It takes a `&mut Context` because GNU's decoder does.  There is no
    /// restricted process decoder in GNU to mirror: `read_and_insert_process_output`
    /// (src/process.c:6502), the filter branch (:6562) and `Fcall_process`
    /// (src/callproc.c:856) all expand `decode_coding_c_string`, whose body is
    /// `decode_coding_object` (src/coding.h:750-755) -- the function
    /// `decode-coding-string` reaches -- and `decode_coding_object` evaluates
    /// the coding system's `:post-read-conversion` at :8180-8194.
    pub(crate) fn decode_in_context(
        self,
        ctx: &mut neovm_eval::emacs_core::eval::Context,
        bytes: &[u8],
        state: &mut neovm_text::encoding::CodingDecoderState,
        block: neovm_text::emacs_core::coding::SourceBlock,
    ) -> Result<ProcessDecodedRun, Flow> {
        match self {
            // `binary` and `no-conversion` have a CONCRETE `Qunix` eol type
            // (GNU gives them `:eol-type unix` outright), so `decode_eol`
            // returns immediately and never adjusts the name -- and they have
            // no decoder to share, because `setup_coding_system` gives them
            // `decode_coding_raw_text`, which is a copy.  GNU's own buffer
            // branch skips the conversion engine outright for this case
            // (`! CODING_MAY_REQUIRE_DECODING`, src/process.c:6478-6484).
            // Nothing is lost by not routing them through the engine: a coding
            // system with no character-code conversion cannot carry a
            // `:post-read-conversion` either, since GNU attaches those to the
            // coding system's attributes and `binary`/`no-conversion` are
            // defined without one (lisp/international/mule-conf.el).
            Self::Bytes(name) => Ok(ProcessDecodedRun {
                text: LispString::from_unibyte(bytes.to_vec()),
                coding: ProcessRunCoding { used: name },
                // `decode_coding_raw_text` copies its source, so every byte is
                // consumed and `coding->carryover_bytes` stays zero.
                carryover: Vec::new(),
            }),
            Self::Coding(name) => {
                let run = neovm_text::encoding::decode_process_run_in_context(
                    ctx, bytes, name, state, block,
                )?;
                let (text, used, carryover) = run.into_parts();
                Ok(ProcessDecodedRun {
                    text,
                    coding: ProcessRunCoding { used },
                    carryover,
                })
            }
        }
    }
}

/// One run of a subprocess's output as the READ leaves it: the bytes the
/// decoder is about to be given, the coding system `detect_coding` has already
/// settled on, and the tail the read boundary held back.
///
/// GNU has no such object because GNU decodes inside `read_process_output`
/// with `p` in hand.  Here the decoder is the evaluator's --
/// `decode_coding_object` evaluates `:post-read-conversion` Lisp
/// (src/coding.c:8180-8194) -- and the evaluator OWNS the `ProcessManager`
/// (`Context.processes`), so the read has to let go of the process before the
/// decode can run.  This type is that hand-off.
///
/// What it makes unrepresentable is "subprocess output decoded by some other
/// decoder": it carries no text and has no way to make any.  The only way out
/// of it is [`Context::read_process_output_recording_coding`], which decodes
/// through [`neovm_text::encoding::decode_process_run_in_context`] and then runs the
/// write-back.
#[derive(Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub struct PendingProcessRun {
    pub(super) coding: ResolvedProcessDecoding,
    /// The previous read's carryover followed by this read's bytes, which is
    /// GNU's `chars` buffer after `nbytes += carryover` (src/process.c:6331).
    ///
    /// It is the WHOLE thing and not a prefix.  Where the last complete
    /// character ends is the decoder's answer -- `coding->consumed`,
    /// src/coding.c:7477 -- and the decoder has not run yet, so a read that
    /// split this buffer here would be guessing.  Entry 159 handed that guess
    /// over as a residual and it was a table of byte-length rules keyed on the
    /// coding system's NAME.
    pub(super) bytes: Vec<u8>,
    /// GNU `coding->spec`, including designation/signature state and a retained
    /// undecided decoder, carried across the hand-off; see
    /// [`ProcessCodingState::store_decoder`].
    pub(super) decoder: neovm_text::encoding::CodingDecoderState,
    /// GNU `coding->mode & CODING_MODE_LAST_BLOCK` as this read left it, which
    /// the decode needs as well as the detection did: with it set the tail no
    /// decoder could consume is flushed as eight-bit characters
    /// (src/coding.c:7434-7462) instead of becoming the next read's carryover.
    pub(super) block: neovm_text::emacs_core::coding::SourceBlock,
}

impl PendingProcessRun {
    /// The undecoded bytes, for the one caller that must not decode: a unit
    /// fixture with no `Context` in reach.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn undecoded_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// What one decoded run of process output has to be reported as.
///
/// GNU keeps this in the process's own `struct coding_system` and reads it back
/// out in `read_process_output_set_last_coding_system` (src/process.c:6417-6425),
/// which does TWO writes with it: `Vlast_coding_system_used`, and -- when the
/// decode ended up on a different coding system than it started from --
/// `p->decode_coding_system` itself.  The second write is what makes both a
/// detected character code and a detected end-of-line type sticky for the rest
/// of the process's life.
///
/// It is ONE name and not a name plus an adjustment, because in GNU it is one
/// field: `coding->id`, which `setup_coding_system (found, coding)`
/// (src/coding.c:6751) and `adjust_coding_eol_type` (:6805) both overwrite, and
/// which `CODING_ID_NAME` then reads back.  Keeping the two rewrites apart here
/// is what let the first one go unreported while the second one moved.
///
/// It is a separate value from the decoded text because the only way to be
/// sticky in a per-read decoder is to hand the answer back; see
/// [`Context::read_process_output_recording_coding`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessRunCoding {
    /// GNU `CODING_ID_NAME (coding->id)` after the decode, already carrying the
    /// unibyte-buffer `raw_text_coding_system` downgrade
    /// (`ProcessOutputDecoding::for_process`), the detected character code and
    /// the resolved end-of-line type.
    pub(super) used: RuntimeCodingSystem,
}

/// The text one run of process output decoded to, together with
/// [`ProcessRunCoding`].
#[derive(Debug)]
pub(crate) struct ProcessDecodedRun {
    pub(crate) text: LispString,
    pub(crate) coding: ProcessRunCoding,
    /// GNU `coding->carryover`: what the DECODER could not consume.  It
    /// arrives with the text rather than with the read, because until the
    /// decoder has run nobody knows where the last complete character ended --
    /// see `neovm_text::encoding::SourceConsumed`.
    pub(crate) carryover: Vec<u8>,
}

impl ProcessDecodedRun {
    /// The coding system the run is reported as having used.
    pub(crate) fn coding_used(&self) -> RuntimeCodingSystem {
        self.coding.used
    }
}

/// Where an asynchronous process's bytes land, reduced to the single
/// distinction GNU's `setup_process_coding_systems` draws
/// (src/process.c:8395-8400).
///
/// GNU re-runs that function on every `set-process-buffer`
/// (src/process.c:1312), `set-process-filter` (:1404) and
/// `set-process-coding-system` (:8036), so the answer is a function of the
/// process's CURRENT buffer and filter, never of the ones it happened to be
/// created with -- measured: a process created against a multibyte buffer and
/// then handed a unibyte one by `set-process-buffer` decodes as `raw-text-dos`.
/// Deriving it at read time, as this type does, is that same function with no
/// cache left to invalidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessOutputSink {
    /// The internal default filter is inserting into a live UNIBYTE buffer, so
    /// character-code conversion is dropped and only the EOL conversion of the
    /// resolved coding survives.
    UnibyteProcessBuffer,
    /// Everything else: a multibyte process buffer, no process buffer at all,
    /// or a Lisp filter -- a filter is handed a decoded string, so GNU leaves
    /// the coding system alone for it (`EQ (p->filter,
    /// Qinternal_default_process_filter)`, src/process.c:8395).
    DecodedText,
}

impl ProcessOutputSink {
    pub(super) fn of(proc: &Process, buffers: &BufferManager) -> Self {
        if !matches!(
            ProcessFilterDispatch::from_lisp(proc.filter),
            ProcessFilterDispatch::Default
        ) {
            return Self::DecodedText;
        }
        let Some(buffer_id) = proc.buffer.as_buffer_id() else {
            return Self::DecodedText;
        };
        match buffers.get(buffer_id) {
            Some(buffer) if !buffer.get_multibyte() => Self::UnibyteProcessBuffer,
            _ => Self::DecodedText,
        }
    }
}

/// What `read_and_dispose_of_process_output` does with one read
/// (src/process.c:6518-6585).
///
/// GNU writes two branches (:6557-6559) and then splits the first one again
/// with an early return, so there are three outcomes and this has three
/// variants.  It is a DIFFERENT question from [`ProcessOutputSink`], and the
/// two are answered from the same two facts in two different C functions,
/// which is why they are two types: the sink says what a decode PRODUCES
/// (`setup_process_coding_systems`, :8380-8400, which does not consult
/// `fast-read-process-output' at all), this says whether the decode happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessReadBranch {
    /// `read_and_insert_process_output` (src/process.c:6459-6460) reached with a
    /// LIVE buffer to insert into, which is where `fast-read-process-output'
    /// and the default filter send a read (:6557-6558).
    InsertIntoBuffer,
    /// The same function reached with no live buffer, where its first
    /// statement returns before `decode_coding_c_string` (:6502) and before
    /// `read_process_output_set_last_coding_system` (:6506):
    ///
    /// ```c
    ///   if (!nread || NILP (p->buffer) || !BUFFER_LIVE_P (XBUFFER (p->buffer)))
    ///     return;
    /// ```
    ///
    /// (:6464-6465.)  The bytes were read -- `read_process_output` still
    /// returns `nbytes` and its caller still counts it as activity (:6345,
    /// :6027) -- and are then dropped undecoded, so no `:post-read-conversion'
    /// runs, `last-coding-system-used' is not written and the process's own
    /// decode coding system is not made sticky.
    DiscardUndecoded,
    /// The filter branch (:6560-6575): `decode_coding_c_string` runs
    /// unconditionally -- zero bytes included -- and the filter is called only
    /// for a non-empty result (`SBYTES (text) > 0`, :6567).
    CallFilter,
}

impl ProcessReadBranch {
    /// GNU's choice of branch, taken from the process's CURRENT filter and
    /// buffer because GNU re-runs `setup_process_coding_systems` on every
    /// `set-process-buffer` (src/process.c:1312) and `set-process-filter`
    /// (:1404) and asks `p->buffer` again inside the read itself.
    pub(super) fn of(
        proc: &Process,
        buffers: &BufferManager,
        fast_read_process_output: bool,
    ) -> Self {
        // `fast_read_process_output && EQ (p->filter,
        // Qinternal_default_process_filter)` (src/process.c:6557-6558): both
        // conjuncts, because a user who sets `fast-read-process-output' to nil
        // is asking for the filter branch even with the default filter.
        if !fast_read_process_output
            || !matches!(
                ProcessFilterDispatch::from_lisp(proc.filter),
                ProcessFilterDispatch::Default
            )
        {
            return Self::CallFilter;
        }
        // `NILP (p->buffer) || !BUFFER_LIVE_P (XBUFFER (p->buffer))`, the two
        // disjuncts of :6464 that are properties of the process rather than of
        // the read.  A process whose buffer was killed answers the second one,
        // which is why this cannot be settled once at `make-process` time.
        match proc.buffer.as_buffer_id().and_then(|id| buffers.get(id)) {
            Some(_) => Self::InsertIntoBuffer,
            None => Self::DiscardUndecoded,
        }
    }
}

/// Whether one read's bytes are converted at all -- GNU's
/// `read_and_insert_process_output` first statement, whole
/// (src/process.c:6464-6465).
///
/// It exists so that the three disjuncts of that one `if` are asked in one
/// place.  Two of them are properties of the process and are already spent by
/// [`ProcessReadBranch::of`]; the third, `!nread`, is a property of the read
/// and is only known here.  Splitting them across two call sites is how this
/// area drifted before: entry 166 closed `!nread` with an inline test next to
/// the read and left the other two unasked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProcessRunDisposition {
    /// `decode_coding_c_string` runs (:6502 on the buffer branch, :6562 on the
    /// filter branch), and `read_process_output_set_last_coding_system` with
    /// it (:6506, :6565).
    Decode,
    /// GNU returns before either, and the bytes are dropped where they lie.
    Discard,
}

/// Everything a read has to know about where its output is going.
///
/// GNU derives both halves from the process's CURRENT filter and buffer, and
/// re-derives them on every `set-process-filter` / `set-process-buffer`; this
/// type is that derivation with no cache left to invalidate.  It is one
/// parameter rather than two because a read that had one and not the other
/// could decode into the wrong shape or skip a decode GNU makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessOutputDestination {
    pub(super) sink: ProcessOutputSink,
    pub(super) branch: ProcessReadBranch,
}

impl ProcessOutputDestination {
    /// GNU's two decisions for one read: `setup_process_coding_systems`
    /// (src/process.c:8380-8409) and `read_and_dispose_of_process_output`'s
    /// branch (:6557-6559).  They are taken together because they are taken
    /// from the same two facts, and separately because GNU asks them in two
    /// functions with two different rules -- the sink ignores
    /// `fast-read-process-output' and the branch does not, so a unibyte
    /// process buffer can reach the FILTER branch.
    pub(super) fn of(
        proc: &Process,
        buffers: &BufferManager,
        fast_read_process_output: bool,
    ) -> Self {
        Self {
            sink: ProcessOutputSink::of(proc, buffers),
            branch: ProcessReadBranch::of(proc, buffers, fast_read_process_output),
        }
    }

    /// The destination a Lisp filter gives: GNU's filter branch, and a decoded
    /// (multibyte unless the coding system is `CODING_FOR_UNIBYTE`) string.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_filter() -> Self {
        Self {
            sink: ProcessOutputSink::DecodedText,
            branch: ProcessReadBranch::CallFilter,
        }
    }

    pub(super) fn sink(self) -> ProcessOutputSink {
        self.sink
    }

    /// GNU's `if (!nread || NILP (p->buffer) || !BUFFER_LIVE_P (...)) return;`
    /// (src/process.c:6464-6465), with `nbytes` supplying the disjunct the
    /// branch could not know.  `nbytes` is GNU's `nread`, i.e. this read's
    /// bytes plus the carryover it was prepended to (`nbytes += carryover`,
    /// :6331) -- not the raw `emacs_read` return.
    pub(super) fn disposition_for(self, nbytes: usize) -> ProcessRunDisposition {
        match self.branch {
            // The filter branch has no such statement: it decodes zero bytes
            // as readily as a thousand (:6562), which is entry 166's last
            // block.
            ProcessReadBranch::CallFilter => ProcessRunDisposition::Decode,
            ProcessReadBranch::DiscardUndecoded => ProcessRunDisposition::Discard,
            ProcessReadBranch::InsertIntoBuffer if nbytes == 0 => ProcessRunDisposition::Discard,
            ProcessReadBranch::InsertIntoBuffer => ProcessRunDisposition::Decode,
        }
    }
}

/// Encode the data passed to `process-send-string`/`process-send-region`
/// through a process's ENCODE coding system, mirroring GNU `send_process`
/// (src/process.c).  A `binary`/`raw-text`/`no-conversion`/nil encode coding
/// (or an unset one) leaves the bytes untouched; every other coding goes through
/// the shared string encoder, which performs character-code conversion and the
/// EOL conversion the coding's eol_type requests.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn encode_process_send_input(
    processes: &ProcessManager,
    id: ProcessId,
    input: &LispString,
    eol_conversion: neovm_text::emacs_core::coding::EolConversion,
) -> LispString {
    let coding = processes
        .get_any(id)
        .map(|proc| proc.coding_encode)
        .unwrap_or(Value::NIL);
    if process_encode_coding_converts_nothing(coding) {
        return input.clone();
    }
    let bytes = neovm_text::encoding::encode_lisp_string(
        input,
        process_coding_symbol_name(coding),
        eol_conversion,
    );
    LispString::from_unibyte(bytes)
}

/// Detect, and choose the read boundary for, one run of an asynchronous
/// process's output -- everything GNU does inside `read_process_output` that
/// does NOT need the evaluator.
///
/// It stops one step short of GNU, and the step it stops short of is the decode
/// itself: that runs Lisp (`:post-read-conversion`, src/coding.c:8180-8194) and
/// so cannot happen while the `ProcessManager` is borrowed out of the `Context`
/// that owns it.  What comes back is a [`PendingProcessRun`], which has no text
/// and no way to make any.
///
/// SINK is a required parameter, not something this function may work out for
/// itself: GNU decides it in `setup_process_coding_systems` against the
/// process's live buffer and filter, and the answer changes under
/// `set-process-buffer` / `set-process-filter`.  Naming it at the call site is
/// what keeps the two stages of GNU's decision from collapsing into one
/// invented rule here -- the previous code read `proc.coding_decode` and
/// classified it inline, which is how `nil` came to mean "copy the bytes"
/// (GNU's `setup_coding_system` rewrites nil to `undecided`, i.e. DETECT,
/// src/coding.c:5675-5676) and how the unibyte rule went missing entirely.
pub(super) fn pending_process_output_run(
    proc: &mut Process,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    sink: ProcessOutputSink,
    bytes: &[u8],
    block: neovm_text::emacs_core::coding::SourceBlock,
    mode: SymbolMode,
    global_null_inhibition: bool,
) -> PendingProcessRun {
    let decoding = ProcessOutputDecoding::for_process(coding_systems, proc.coding_decode, sink);
    // GNU's `p->decoding_carryover = 0` (src/process.c:6312) followed by
    // `memcpy (chars, SDATA (p->decoding_buf), carryover)` (:6255) and
    // `nbytes += carryover` (:6331).  Taking the tail rather than copying it is
    // what makes the clear and the prepend one act: a
    // `:post-read-conversion` may call `accept-process-output` on this very
    // process, and GNU's re-entrant read finds the carryover at zero.
    let mut combined = proc.coding_state.take_carryover();
    combined.reserve(bytes.len());
    combined.extend_from_slice(bytes);
    if let ProcessOutputDecoding::Bytes(name) = decoding {
        return PendingProcessRun {
            coding: ResolvedProcessDecoding::Bytes(name),
            bytes: combined,
            decoder: neovm_text::encoding::CodingDecoderState::default(),
            block,
        };
    }

    // Detection sees the WHOLE buffer that is about to be decoded, carryover
    // included.  Both halves are GNU's: `coding->src_bytes` is the carryover
    // plus this read (src/process.c:6243-6254, `nbytes += carryover` at :6331),
    // and `detect_coding` runs before the decoder that reports
    // `coding->consumed` (src/coding.c:8129-8130).
    //
    // BLOCK is GNU's `CODING_MODE_LAST_BLOCK`, which `read_process_output`
    // raises only at EOF (src/process.c:6321).  Detection needs it to tell
    // "these bytes are not UTF-8" from "this chunk stopped in the middle of a
    // character" (src/coding.c:1215), and the decode needs it to decide what to
    // do with the tail -- so the one flag is spent twice here exactly as GNU
    // spends its one flag twice.
    let resolved = decoding.detected(
        coding_systems,
        &combined,
        block,
        mode,
        global_null_inhibition,
    );
    PendingProcessRun {
        coding: resolved,
        bytes: combined,
        decoder: proc.coding_state.decoder(),
        block,
    }
}

pub(super) fn process_read_buffer_len(proc: &Process) -> usize {
    proc.readmax.clamp(1, READ_PROCESS_OUTPUT_MAX_CEILING)
}

/// Choose the uninitialized buffer size for a raw-fd Unix read of up to
/// `read_len` bytes.
///
/// For `read_len <= READ_SCRATCH_RETAIN_CAP` (1 MiB), returns `read_len`
/// directly so normal reads incur no extra syscall and reuse the retained
/// scratch buffer in place. For huge `read-process-output-max` settings
/// (`read_len > READ_SCRATCH_RETAIN_CAP`, up to `i32::MAX`), queries
/// `FIONREAD` so small/normal chunks reuse the retained 1 MiB scratch instead
/// of mapping/unmapping up to 2 GiB on every read, while a genuine multi-MiB
/// burst still drains up to `avail.clamp(READ_SCRATCH_RETAIN_CAP, read_len)`
/// in a single `read(2)` syscall (#896).
#[cfg(unix)]
fn raw_fd_read_target_len(fd: std::os::unix::io::RawFd, read_len: usize) -> usize {
    if read_len <= READ_SCRATCH_RETAIN_CAP {
        return read_len;
    }
    let mut avail: libc::c_int = 0;
    // SAFETY: `FIONREAD` writes one `c_int` byte count into `avail` for an open fd.
    let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) };
    if rc == 0 {
        let avail = avail.max(0) as usize;
        avail.clamp(READ_SCRATCH_RETAIN_CAP, read_len)
    } else {
        read_len
    }
}

/// Choose the initialized buffer size for a Unix datagram `recv_from`.
///
/// Unlike [`raw_fd_read_target_len`] (which feeds uninitialized `libc::read`),
/// `UnixDatagram::recv_from` takes an initialized `&mut [u8]` from
/// `ReadScratchGuard::acquire`. If `FIONREAD` fails, fall back to
/// `READ_SCRATCH_RETAIN_CAP` rather than zero-filling `read_len` (up to 2 GiB).
#[cfg(unix)]
fn unix_datagram_read_target_len(fd: std::os::unix::io::RawFd, read_len: usize) -> usize {
    if read_len <= READ_SCRATCH_RETAIN_CAP {
        return read_len;
    }
    let mut avail: libc::c_int = 0;
    // SAFETY: `FIONREAD` writes one `c_int` byte count into `avail` for an open fd.
    let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) };
    if rc == 0 {
        let avail = avail.max(0) as usize;
        avail.clamp(READ_SCRATCH_RETAIN_CAP, read_len)
    } else {
        READ_SCRATCH_RETAIN_CAP
    }
}

/// Non-blocking readiness check (`poll(fd, POLLIN, 0)`) matching GNU's
/// `FD_ISSET(channel, &Available)` gate (`src/process.c:5993`) before
/// allocating/acquiring the read scratch or invoking `accept`/`read` on an
/// idle descriptor (#897).
///
/// Returns `false` only when `poll` returns `0` (definitively idle). Any
/// readiness/hangup/error bit (`revents != 0`) or a `poll` error (e.g.
/// `EINTR`) returns `true` so real data, EOF, or errors are never suppressed.
#[cfg(unix)]
fn fd_poll_ready_for_read(fd: std::os::unix::io::RawFd) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` is a valid single-element `pollfd` and `timeout == 0`
    // never blocks.
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    rc != 0
}

#[cfg(unix)]
fn fd_poll_ready_for_write(fd: std::os::unix::io::RawFd) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `pfd` is a valid single-element `pollfd` and `timeout == 0`
    // never blocks.
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    rc > 0 && (pfd.revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0
}

fn process_pending_connect_ready_for_poll(proc: &Process) -> bool {
    let Some(pending) = proc.live_io().pending_network_connect() else {
        return false;
    };
    if matches!(pending, PendingNetworkConnect::Dns(_)) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = if let Some(socket) = proc.live_io().network_socket() {
            match &**socket {
                NetworkSocket::TcpStream(stream) => Some(stream.as_raw_fd()),
                NetworkSocket::UnixStream(stream) => Some(stream.as_raw_fd()),
                NetworkSocket::SeqpacketStream(sock) => Some(sock.as_raw_fd()),
                _ => None,
            }
        } else {
            proc.live_io()
                .tls_stream()
                .map(|tls| tls.tcp_stream().as_raw_fd())
        };
        fd.is_some_and(fd_poll_ready_for_write)
    }
    #[cfg(not(unix))]
    {
        // Do not complete `:nowait` connects when nonblocking writability
        // cannot be probed; calling `complete_pending_network_connect` on an
        // in-progress connect could observe `SO_ERROR == 0` and mark it open
        // prematurely.
        false
    }
}

/// Read up to `buf.len()` bytes from `fd` into uninitialized memory via `libc::read`.
///
/// Retries on `EINTR` to match GNU `emacs_read` (`src/sysdep.c:2764-2790`) so
/// signals (`SIGCHLD`, `SIGALRM`, `SIGWINCH`, `SIGPROF`) cannot be misclassified
/// as terminal read errors that retire the process and drop unread bytes.
///
/// On `Ok(n)`, the OS initialized the first `n <= buf.len()` bytes of `buf`.
#[cfg(unix)]
fn read_raw_fd_uninit(
    fd: std::os::unix::io::RawFd,
    buf: &mut [std::mem::MaybeUninit<u8>],
) -> std::io::Result<usize> {
    #[cfg(target_os = "macos")]
    let max_count = (i32::MAX as usize).min(buf.len());
    #[cfg(not(target_os = "macos"))]
    let max_count = (isize::MAX as usize).min(buf.len());
    loop {
        // SAFETY: `buf.as_mut_ptr()` is valid for writes of `max_count` bytes and
        // `libc::read` never reads uninitialized buffer memory.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), max_count) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(n as usize);
    }
}

/// GNU `create_process` enlarges the child's stdout pipe to the process's
/// `readmax` (`src/process.c:2223-2227`) so that a single `read_process_output`
/// read can fill the whole `read-process-output-max` buffer.
///
/// Linux caps a pipe at 64 KiB by default.  Without this, a consumer that
/// raises `read-process-output-max` (consult sets it to 1 MiB for its async
/// pipeline) still gets one process-filter call per 64 KiB instead of one per
/// buffer: for the same `rg` output, consult's filter, refresh and vertico
/// re-filtering run 16 times as often, which is the difference between a
/// bounded search and an unusably slow, memory-hungry one (#625).
///
/// GNU ignores both `fcntl` results: the pipe is usable at its old size, and
/// requests above `/proc/sys/fs/pipe-max-size` are allowed to fail.  Platforms
/// without `F_SETPIPE_SZ` keep the default capacity in GNU too.
#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
fn enlarge_child_output_pipe<F: std::os::unix::io::AsRawFd>(pipe: &F, readmax: usize) {
    let fd = pipe.as_raw_fd();
    // SAFETY: `fd` is an open pipe descriptor owned by `pipe`, and both
    // commands only inspect/resize that pipe's capacity; neither retains the
    // descriptor.  Both results are ignored, exactly as GNU ignores them.
    let current = unsafe { libc::fcntl(fd, libc::F_GETPIPE_SZ) };
    // GNU's condition is `readmax > fcntl (fd, F_GETPIPE_SZ)` with no success
    // test, so a failed query (-1) still attempts the resize; keep that shape.
    if readmax as i64 > current as i64 {
        unsafe { libc::fcntl(fd, libc::F_SETPIPE_SZ, readmax as libc::c_int) };
    }
}

#[cfg(not(all(unix, any(target_os = "linux", target_os = "android"))))]
fn enlarge_child_output_pipe<F>(_pipe: &F, _readmax: usize) {}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn update_process_adaptive_read_buffering(
    proc: &mut Process,
    nbytes: usize,
    full_read: bool,
) {
    if nbytes == 0 || proc.adaptive_read_buffering == 0 {
        return;
    }

    let mut delay_ms = proc.read_output_delay.as_millis().min(u64::MAX as u128) as u64;
    if nbytes < 256 {
        delay_ms =
            (delay_ms + 2 * READ_OUTPUT_DELAY_INCREMENT_MS).min(READ_OUTPUT_DELAY_MAX_MAX_MS);
    } else if delay_ms > 0 && full_read {
        delay_ms = delay_ms.saturating_sub(READ_OUTPUT_DELAY_INCREMENT_MS);
    }

    proc.read_output_delay = Duration::from_millis(delay_ms);
    proc.read_output_skip = delay_ms > 0;
}

pub(super) fn reset_adaptive_read_delay_after_process_write(proc: &mut Process) {
    if proc.read_output_delay > Duration::ZERO && proc.adaptive_read_buffering == 1 {
        proc.read_output_delay = Duration::ZERO;
        proc.read_output_skip = false;
    }
}

/// GNU's `read_process_output` from the `emacs_read` call down to the
/// `read_and_dispose_of_process_output` hand-off (src/process.c:6281-6339),
/// which is three decisions and not one:
///
/// ```c
///   p->decoding_carryover = 0;
///   if (nbytes <= 0)
///     {
///       if (nbytes < 0 || coding->mode & CODING_MODE_LAST_BLOCK)
///         { SAFE_FREE_UNBIND_TO (count, Qnil); return nbytes; }
///       coding->mode |= CODING_MODE_LAST_BLOCK;
///     }
///   ...
///   nbytes += carryover;
///   read_and_dispose_of_process_output (p, chars, nbytes, coding);
///   ...
///   return nbytes;
/// ```
///
/// A read ERROR returns without raising the flag -- which is not a corner
/// case: when the child on the far end of a PTY exits, Linux answers the
/// master with `EIO` rather than with a zero-byte read, so a pty process never
/// has a last block at all.  A zero-byte read on a PIPE does raise it, and
/// then falls THROUGH to a decode of `0 + carryover` bytes.  When that total is
/// zero the decode still happens (on the filter branch) and the function still
/// returns 0, which is what its caller reads as end of file -- one read, both
/// facts, which is why [`ProcessBytesRead::EofAfterLastBlock`] is one variant.
/// What one `emacs_read` answered, in the three cases GNU's
/// `if (nbytes < 0 || ...)` distinguishes (src/process.c:6315).
///
/// `std::io::Result<usize>` is NOT that type, and the difference is not
/// academic.  `portable_pty` deliberately rewrites a pty master's `EIO` --
/// which is how Linux reports that the slave side is gone -- into `Ok(0)`:
///
/// ```text
///   Err(ref e) if e.raw_os_error() == Some(libc::EIO) => {
///       // EIO indicates that the slave pty has been closed.
///       // Treat this as EOF so that std::io::Read::read_to_string
///       // and similar functions gracefully terminate ...
///       Ok(0)
///   }
/// ```
///
/// (portable-pty-0.9.0/src/unix.rs:93-103.)  That rewrite erases exactly the
/// bit `CODING_MODE_LAST_BLOCK` turns on, so a source has to say which of the
/// three it means rather than hand over an `io::Result` and let the coding
/// layer guess.  Measured under GNU Emacs 31.0.90: a `:connection-type 'pty`
/// process runs its `:post-read-conversion` once per chunk, a
/// `:connection-type 'pipe` process runs it once more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) enum ProcessReadOutcome {
    /// `nbytes > 0`.
    Bytes(usize),
    /// `nbytes == 0` on a source that can have one: a pipe, a socket, a serial
    /// device.  GNU raises `CODING_MODE_LAST_BLOCK` for it and falls through
    /// to a decode of zero bytes.
    EndOfStream,
    /// A PTY slave closure.  `portable_pty` reports the platform's `EIO` as
    /// `Ok(0)`, but GNU sees the original read error: it does not raise the
    /// decoder's last-block flag, while the wait loop still treats the source
    /// as closed rather than as a broken pipe connection.
    PtyClosed,
    /// GNU's `nbytes < 0`: `read_process_output` returns without raising the
    /// flag and without decoding anything (src/process.c:6315-6318).
    Failed,
    /// `EWOULDBLOCK`, which GNU's caller passes over (:6045).
    WouldBlock,
}

impl ProcessReadOutcome {
    /// A source whose end of file really is a zero-byte read: a pipe, a
    /// socket, a serial device.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn from_stream_read(result: &std::io::Result<usize>) -> Self {
        match result {
            Ok(0) => Self::EndOfStream,
            Ok(n) => Self::Bytes(*n),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Self::WouldBlock,
            Err(_) => Self::Failed,
        }
    }

    /// A pty master, where `portable_pty` has already spent the `EIO` this
    /// port needs.  Its `Ok(0)` is GNU's `nbytes < 0`, so there is no last
    /// block on a pty.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) fn from_pty_read(result: &std::io::Result<usize>) -> Self {
        match Self::from_stream_read(result) {
            Self::EndOfStream => Self::PtyClosed,
            other => other,
        }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_output_read_from_io_result(
    proc: &mut Process,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    destination: ProcessOutputDestination,
    outcome: ProcessReadOutcome,
    bytes: &[u8],
    full_read_len: usize,
    mode: SymbolMode,
    global_null_inhibition: bool,
) -> ProcessBytesRead {
    match outcome {
        ProcessReadOutcome::EndOfStream => match proc.coding_state.reach_last_block() {
            LastBlockArrival::AlreadyRaised => ProcessBytesRead::Eof,
            LastBlockArrival::JustRaised => {
                // `nbytes += carryover` (:6331).  GNU returns that total, so a
                // non-empty carryover is still a READ as far as the caller is
                // concerned, and only an empty one is the end of file.
                let bytes_read = proc.coding_state.carryover_len();
                match destination.disposition_for(bytes_read) {
                    ProcessRunDisposition::Discard => {
                        discard_process_run_undecoded(proc);
                        if bytes_read == 0 {
                            ProcessBytesRead::Eof
                        } else {
                            ProcessBytesRead::Discarded { bytes_read }
                        }
                    }
                    ProcessRunDisposition::Decode => {
                        let run = pending_process_output_run(
                            proc,
                            coding_systems,
                            destination.sink(),
                            &[],
                            neovm_text::emacs_core::coding::SourceBlock::Last,
                            mode,
                            global_null_inhibition,
                        );
                        if bytes_read > 0 {
                            ProcessBytesRead::Data { run, bytes_read }
                        } else {
                            ProcessBytesRead::EofAfterLastBlock { run }
                        }
                    }
                }
            }
        },
        ProcessReadOutcome::Bytes(n) => {
            update_process_adaptive_read_buffering(proc, n, n == full_read_len);
            process_run_from_bytes(
                proc,
                coding_systems,
                destination,
                &bytes[..n],
                mode,
                global_null_inhibition,
            )
        }
        ProcessReadOutcome::WouldBlock => ProcessBytesRead::WouldBlock,
        ProcessReadOutcome::PtyClosed => ProcessBytesRead::Eof,
        ProcessReadOutcome::Failed => ProcessBytesRead::Failed,
    }
}

/// The one thing GNU still does to the process for a read it will not decode.
///
/// `p->decoding_carryover = 0` is at src/process.c:6312, ABOVE both the
/// zero-byte test and the branch, so it is spent on every read that reaches
/// `read_and_dispose_of_process_output` -- and the only place a new carryover
/// is written is `read_process_output_set_last_coding_system` (:6449-6455),
/// which a discarded read never reaches.  So a process whose buffer is killed
/// mid-stream loses the tail its last decode held back, exactly as GNU does.
///
/// Nothing else on the process is touched: `coding->spec` is the decoder's and
/// no decoder ran, and `CODING_MODE_LAST_BLOCK` was already raised at :6321,
/// above the branch, by [`ProcessCodingState::reach_last_block`].
pub(super) fn discard_process_run_undecoded(proc: &mut Process) {
    drop(proc.coding_state.take_carryover());
}

/// One non-final read's bytes, routed through GNU's
/// `read_and_dispose_of_process_output` (src/process.c:6518-6585).
///
/// Every door into that function goes through here: the `io::Result` one and
/// the datagram one, which has to record the sender's address before it can
/// hand the bytes on.  Sharing it is the point -- a second place that built a
/// [`PendingProcessRun`] itself would be a second place deciding whether a run
/// is decoded, and that decision has drifted every time this area has grown
/// one.
pub(super) fn process_run_from_bytes(
    proc: &mut Process,
    coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    destination: ProcessOutputDestination,
    bytes: &[u8],
    mode: SymbolMode,
    global_null_inhibition: bool,
) -> ProcessBytesRead {
    let bytes_read = bytes.len();
    // GNU's `nread`: this read plus the carryover it is prepended to
    // (`nbytes += carryover`, :6331).
    let nread = bytes_read + proc.coding_state.carryover_len();
    match destination.disposition_for(nread) {
        ProcessRunDisposition::Discard => {
            discard_process_run_undecoded(proc);
            ProcessBytesRead::Discarded { bytes_read }
        }
        ProcessRunDisposition::Decode => ProcessBytesRead::Data {
            run: pending_process_output_run(
                proc,
                coding_systems,
                destination.sink(),
                bytes,
                neovm_text::emacs_core::coding::SourceBlock::More,
                mode,
                global_null_inhibition,
            ),
            bytes_read,
        },
    }
}

pub(super) fn env_var_name_bytes_eq(left: &[u8], right: &[u8]) -> bool {
    #[cfg(windows)]
    {
        left.eq_ignore_ascii_case(right)
    }

    #[cfg(not(windows))]
    {
        left == right
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_status_connect_value() -> Value {
    Value::symbol("connect")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessWriteFlush {
    Drained,
    Blocked,
    NoSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessWriteAttempt {
    Written(usize),
    WouldBlock,
    NoSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProcessWriteInterest {
    Readable,
    ReadableAndWritable,
}

pub(super) fn parse_make_network_tls_parameters(
    value: Value,
    mode: SymbolMode,
) -> Result<Option<super::super::tls::GnutlsBootParameters>, Flow> {
    if value.is_nil() {
        return Ok(None);
    }
    let items = list_to_vec(&value).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), value],
        )
    })?;
    let Some((&credential_type, rest)) = items.split_first() else {
        return Ok(None);
    };
    parse_gnutls_boot_parameters(credential_type, Value::list(rest.to_vec()), mode).map(Some)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_status_stop_value(signal_num: i64) -> Value {
    Value::list(vec![Value::symbol("stop"), Value::fixnum(signal_num)])
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_status_exit_value(code: i32) -> Value {
    Value::list(vec![Value::symbol("exit"), Value::fixnum(code as i64)])
}

pub(super) fn process_status_failed_value(code: i32) -> Value {
    Value::list(vec![Value::symbol("failed"), Value::fixnum(code as i64)])
}

pub(super) fn process_status_failed_message_value(message: String) -> Value {
    Value::list(vec![Value::symbol("failed"), Value::string(message)])
}

/// Convert a finished `std::process::ExitStatus` to an Emacs process status:
/// `(exit CODE)` for a normal exit, `(signal N ...)` for signal death (GNU
/// distinguishes the two via `WIFSIGNALED`/`WTERMSIG`).
///
/// Unix reaps through `sys::poll_child_status`, which decodes the raw status
/// word itself and carries `WUNTRACED | WCONTINUED` with it; this is the
/// non-Unix arm of `ReapableChild::probe`.
#[cfg(not(unix))]
pub(super) fn process_status_from_exit(status: &std::process::ExitStatus) -> Value {
    if let Some(code) = status.code() {
        return process_status_exit_value(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return process_status_signal_value_with_core(sig, status.core_dumped());
        }
    }
    process_status_exit_value(1)
}

/// Map a `sys::ChildWait` (the outcome of a non-blocking child-status probe, or
/// a decoded `waitpid` status) to an Emacs process-status value, or `None` when
/// there is no state change to report.
#[cfg(unix)]
/// Classify one `waitpid` answer the way GNU's `handle_child_signal` does:
/// nothing to record, a change that leaves `p->alive` set, or the
/// `WIFSIGNALED (status) || WIFEXITED (status)` that clears it
/// (src/process.c:7750-7752).
///
/// `NoChild` is `ECHILD` -- nobody has that child -- and it is REAPED rather
/// than "no change".  It used to be `None`, which meant a child some other
/// reaper had taken stayed `run` in this port forever, and meant the delete
/// path then signalled its pid; see `process/reap.rs`.
#[cfg(unix)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_child_status_change_from_wait(wait: sys::ChildWait) -> ChildStatusChange {
    match wait {
        sys::ChildWait::Running | sys::ChildWait::Undecoded => ChildStatusChange::NoChange,
        sys::ChildWait::NoChild => ChildStatusChange::Gone,
        sys::ChildWait::Exited(code) => ChildStatusChange::Reaped(process_status_exit_value(code)),
        sys::ChildWait::Signaled { sig, core } => {
            ChildStatusChange::Reaped(process_status_signal_value_with_core(sig, core))
        }
        sys::ChildWait::Stopped(sig) => {
            ChildStatusChange::StillOurs(process_status_stop_value(sig as i64))
        }
        // GNU only ever sees a continuation through the `SIGCHLD` its handler
        // runs on (src/process.c:7691-7749).  A kernel that does not signal
        // continuations -- Darwin, which also reports a spurious
        // `WCONTINUED` for a bare `SIGCONT` -- would have GNU stay silent,
        // so the poll-driven port must stay silent too or every
        // `continue-process` runs the sentinel twice.
        sys::ChildWait::Continued
            if !crate::emacs_core::platform_facts::SIGCHLD_ON_CHILD_CONTINUE =>
        {
            ChildStatusChange::NoChange
        }
        sys::ChildWait::Continued => ChildStatusChange::StillOurs(process_status_run_value()),
        sys::ChildWait::Error => ChildStatusChange::Reaped(process_status_exit_value(1)),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_status_signal_value(signal_num: i32) -> Value {
    process_status_signal_value_with_core(signal_num, false)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_status_signal_value_with_core(signal_num: i32, core_dumped: bool) -> Value {
    Value::list(vec![
        Value::symbol("signal"),
        Value::fixnum(signal_num as i64),
        if core_dumped { Value::T } else { Value::NIL },
    ])
}

/// Convert a finished `portable_pty::ExitStatus` (PTY child) to an Emacs process
/// status. GNU distinguishes signal death from a normal exit via
/// `WIFSIGNALED`/`WTERMSIG`; portable_pty preserves this as `signal()`/`exit_code()`.
#[cfg(unix)]
pub(super) fn process_status_from_pty_exit(status: &portable_pty::ExitStatus) -> Value {
    if let Some(sig_name) = status.signal() {
        let signum = sys::signal_number_from_description(sig_name).unwrap_or(0);
        return process_status_signal_value(signum);
    }
    process_status_exit_value(status.exit_code() as i32)
}

#[cfg(not(unix))]
pub(super) fn process_status_from_pty_exit(status: &portable_pty::ExitStatus) -> Value {
    if status.success() {
        process_status_exit_value(0)
    } else {
        process_status_exit_value(status.exit_code() as i32)
    }
}

/// GNU `status_message` (process.c): the human-readable sentinel/buffer message
/// for a finished process status. Signal/stop death reports the `strsignal`
/// description with its first character down-cased; a non-zero exit reports
/// "exited abnormally with code N"; a zero exit reports "finished".
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn gnu_process_status_message(status: Value) -> String {
    match ProcessStatusSymbol::from_status_value(status) {
        Some(ProcessStatusSymbol::Exit) => {
            let code = process_status_code_value(status);
            if code == 0 {
                "finished\n".to_string()
            } else {
                format!("exited abnormally with code {code}\n")
            }
        }
        Some(ProcessStatusSymbol::Failed) => {
            if let Some(code) = process_status_code_lisp_value(status) {
                format!("failed with code {}\n", process_status_code_message(code))
            } else {
                "failed with code 0\n".to_string()
            }
        }
        Some(ProcessStatusSymbol::Signal) | Some(ProcessStatusSymbol::Stop) => {
            let code = process_status_code_value(status);
            let desc = sys::signal_description(code as i32);
            let suffix = if process_status_core_dumped_value(status) {
                " (core dumped)\n"
            } else {
                "\n"
            };
            format!("{desc}{suffix}")
        }
        Some(symbol) => symbol.name().to_string(),
        None => "finished\n".to_string(),
    }
}

pub(super) fn gnu_process_status_message_for_process(proc: &Process) -> String {
    gnu_process_status_message_for_status(proc, proc.status)
}

/// GNU `status_message (p)` for a status that is not (yet) in `p->status`.
///
/// Every GNU caller of `status_message` runs `update_status` on the line
/// above it (:1143/:1189/:6726/:7453/:7915), so the message is always built
/// from the SETTLED status.  This port settles at some of those sites and
/// only records at others, so the status travels as an argument.
pub(super) fn gnu_process_status_message_for_status(proc: &Process, status: Value) -> String {
    if proc.kind == ProcessKind::Network
        && ProcessStatusSymbol::from_status_value(status) == Some(ProcessStatusSymbol::Exit)
    {
        return if process_status_code_value(status) == 0 {
            "deleted\n".to_string()
        } else {
            "connection broken by remote peer\n".to_string()
        };
    }
    gnu_process_status_message(status)
}

/// What became of the child `spawn_child_with_environment` tried to start.
///
/// GNU's parent never learns that the exec failed.  `child_setup` runs in the
/// forked child; when `execvp` fails it calls `exec_failed`
/// (src/callproc.c:1206-1216), which writes `emacs_perror`'s diagnostic to its
/// own STDERR and `_exit`s with `EXIT_ENOENT` (127) for `ENOENT` and
/// `EXIT_CANNOT_INVOKE` (126) otherwise (src/process.h:273-274).  A failed exec
/// is therefore a STATE of the process -- some output, then an exit status --
/// and not an error of the launcher.
///
/// Modelling it as `Err(String)` is what made the caller recover the exit code
/// by searching the message text for `"os error 2"`.  The errno travels here
/// instead, so the 127/126 split is GNU's comparison rather than a substring
/// match on a platform's phrasing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ChildSpawnOutcome {
    /// The child exists and its fds are installed on the process record.
    Spawned,
    /// No child exists: `execvp` failed with this errno.
    ExecFailed(i32),
}

impl ChildSpawnOutcome {
    /// GNU's `exec_failed` exit code (src/callproc.c:1215).
    pub(super) fn exec_failure_exit_code(errno: i32) -> i32 {
        if errno == libc::ENOENT { 127 } else { 126 }
    }
}

/// Failure of a `SystemProcessExt` launch or host operation.
///
/// The OS code is carried as an [`Errno`](crate::emacs_core::errno::Errno),
/// never as a formatted `io::Error`: the condition is chosen from the errno
/// (`src/fileio.c:265-290`) and Rust's "(os error N)" suffix cannot reach
/// Lisp. There is no `io::Error` field by construction; the architecture row
/// forbids one from reappearing.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ProcessHostError {
    /// The OS refused to start the child after the parent's program search
    /// (`src/callproc.c:704`, `src/process.c:2307`: "Doing vfork").
    Spawn(LaunchFailure),
    /// A launcher resource operation (pipe/pty setup) failed. GNU reports
    /// these through `report_file_errno` (`src/fileio.c:265-290`).
    File {
        operation: &'static str,
        errno: crate::emacs_core::errno::Errno,
    },
    /// An internal invariant failed before any OS call; the message is
    /// Neomacs text, not an OS error (unreachable in practice, preserved so
    /// the old `Err(String)` flow does not change).
    Internal(&'static str),
}

impl ProcessHostError {
    /// Wrap a spawn/exec failure captured at the syscall.
    pub(super) fn child_setup(error: &std::io::Error) -> Self {
        Self::Spawn(LaunchFailure::child_setup(error))
    }

    /// Wrap a pipe/pty resource failure captured at the syscall.
    pub(super) fn file(operation: &'static str, error: &std::io::Error) -> Self {
        Self::File {
            operation,
            errno: crate::emacs_core::errno::Errno::from_io(error),
        }
    }

    /// The one Lisp mapping for a host failure.
    pub(crate) fn into_flow(self) -> Flow {
        match self {
            Self::Spawn(failure) => signal_launch_failure(failure),
            Self::File { operation, errno } => {
                signal_file_errno(operation, Value::NIL, errno.get())
            }
            // Keep the flow the stringly host produced for these invariant
            // failures (`Err(String)` in the old signature).
            Self::Internal(message) => signal(
                LispCondition::FileMissing,
                vec![Value::string("Doing vfork"), Value::string(message)],
            ),
        }
    }
}

/// GNU's `initial_argv0`: the name Emacs was invoked as, which `emacs_perror`
/// prefixes to every diagnostic (src/sysdep.c:2870-2871, "emacs" when unset).
pub(super) fn emacs_invocation_argv0() -> String {
    std::env::args_os()
        .next()
        .map(|arg| std::path::Path::new(&arg).display().to_string())
        .unwrap_or_else(|| "emacs".to_string())
}

/// Write the line GNU's failed child writes, to the file its stderr would
/// have been.
///
/// `exec_failed` reaches `emacs_perror` (src/sysdep.c:2867-2887), which writes
/// `"<argv0>: <program>: <strerror>\n"` to STDERR.  For a pty process that
/// STDERR is the pty slave, so the parent reads the line as ordinary process
/// output before the exit status arrives.  No child ever exists here --
/// `Command::spawn` reports the exec failure to the parent and reaps it -- so
/// the parent opens the slave under the same name the child would have had on
/// fd 2 and writes the same bytes.  `O_NOCTTY` keeps that open from claiming a
/// controlling terminal for the editor.
#[cfg(unix)]

pub(super) fn write_exec_failure_diagnostic_to_tty(
    tty: &std::path::Path,
    program: &std::ffi::OsStr,
    errno: i32,
) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let message = format!(
        "{}: {}: {}\n",
        emacs_invocation_argv0(),
        std::path::Path::new(program).display(),
        sys::errno_description(errno)
    );
    #[expect(
        clippy::disallowed_methods,
        reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
    )]
    if let Ok(mut slave) = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(tty)
    {
        let _ = slave.write_all(message.as_bytes());
        let _ = slave.flush();
    }
}

pub(super) fn process_status_core_dumped_value(status: Value) -> bool {
    list_to_vec(&status)
        .and_then(|items| items.get(2).copied())
        .is_some_and(|value| value.is_truthy())
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(super) fn process_status_code_value(status: Value) -> i64 {
    process_status_code_lisp_value(status)
        .and_then(|value| value.as_fixnum())
        .unwrap_or(0)
}

pub(super) fn process_status_code_lisp_value(status: Value) -> Option<Value> {
    list_to_vec(&status).and_then(|items| items.get(1).copied())
}

pub(super) fn process_status_code_message(code: Value) -> String {
    code.as_fixnum()
        .map(|value| value.to_string())
        .or_else(|| code.as_utf8_str().map(str::to_string))
        .unwrap_or_else(|| "0".to_string())
}

/// The multibyteness of the two buffers GNU's connection-process coding
/// resolvers ask about.
///
/// Two fields rather than one, because GNU asks a DIFFERENT buffer for the two
/// halves of the pair.  Measured under GNU Emacs 31.0.90: `make-pipe-process`
/// with a unibyte CURRENT buffer and a multibyte process buffer answers
/// `(utf-8-unix . nil)` -- the encode half short-circuited and the decode half
/// did not.  A single "the buffer is unibyte" flag cannot express that row.
///
/// `Fmake_serial_process` asks the process buffer for both halves
/// (:3258-3260, :3272-3274), which is a third combination, but it cannot be
/// observed: serial's fallthrough is nil too.  That is why
/// `SerialProcessCodingEnvironment` has no short-circuit field and this type
/// never reaches it.
#[derive(Clone, Copy, Debug)]
pub(super) struct ProcessBufferMultibyteness {
    /// The process's own buffer, or -- when it has none -- `buffer-defaults`,
    /// which is the fallback GNU spells out in every one of the three
    /// primitives (`NILP (buffer) && NILP (BVAR (&buffer_defaults, ...))`,
    /// src/process.c:2534, :3259, :3316-3317).
    pub(super) process_buffer: bool,
    /// The buffer that was current when the primitive ran.
    pub(super) current_buffer: bool,
}

/// Whether each half of a connection process's chain takes GNU's
/// unibyte-buffer short circuit -- the `val = Qnil` arm that skips the alist
/// and the process default outright.
///
/// GNU's comment says why the arm exists at all (src/process.c:2535-2538):
///
/// ```text
///   /* We dare not decode end-of-line format by setting VAL to
///      Qraw_text, because the existing Emacs Lisp libraries
///      assume that they receive bare code including a sequence of
///      CR LF.  */
/// ```
///
/// It is NOT `Fcall_process`'s unibyte rule with the opposite sign.  That one
/// downgrades to `raw_text_coding_system (val)` and belongs to the SECOND
/// stage, `setup_process_coding_systems` (src/process.c:8395-8399), which every
/// asynchronous process still runs -- see entry 131.  This one only decides
/// what the user-visible `process-coding-system` slot holds.
///
/// The constructors are the two primitives that can observe it, because
/// choosing which buffer answers for which half is the whole content of this
/// type.
#[derive(Clone, Copy, Debug)]
pub(super) struct ConnectionProcessUnibyteShortCircuit {
    pub(super) decode: bool,
    pub(super) encode: bool,
}

impl ConnectionProcessUnibyteShortCircuit {
    /// `Fmake_pipe_process`: decode asks the process buffer
    /// (src/process.c:2533-2534), encode asks `current_buffer`
    /// (src/process.c:2559-2560).
    pub(super) fn pipe(multibyte: ProcessBufferMultibyteness) -> Self {
        Self {
            decode: !multibyte.process_buffer,
            encode: !multibyte.current_buffer,
        }
    }

    /// `set_network_socket_coding_system`: decode asks the process buffer
    /// (src/process.c:3314-3317), encode asks `current_buffer`
    /// (src/process.c:3348-3349).
    pub(super) fn network(multibyte: ProcessBufferMultibyteness) -> Self {
        Self {
            decode: !multibyte.process_buffer,
            encode: !multibyte.current_buffer,
        }
    }

    pub(super) fn takes(self, half: ProcessCodingHalf) -> bool {
        match half {
            ProcessCodingHalf::Decode => self.decode,
            ProcessCodingHalf::Encode => self.encode,
        }
    }
}

/// The dynamic Lisp variables the connection primitives can consult, captured
/// before the primitive starts creating anything.
///
/// It exists because `builtin_make_pipe_process_impl` and
/// `builtin_make_serial_process_impl` run below the evaluator, on split
/// `&mut ProcessManager` / `&mut BufferManager` borrows, and so cannot read a
/// dynamic variable themselves.  Making it a REQUIRED parameter of both is
/// what stops a pipe or serial process from being created without its ambient
/// coding environment being supplied -- the same hole entry 131 closed for
/// `make-process` and left open here.
///
/// The per-primitive environments are built from it, and each drops what its
/// resolver may not see.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct ConnectionProcessCodingVariables {
    pub(super) coding_system_for_read: Value,
    pub(super) coding_system_for_write: Value,
    pub(super) default_process_coding_system: Value,
}

impl ConnectionProcessCodingVariables {
    /// The environment of an editor in which none of the coding variables is
    /// set.  Only for callers that have no evaluator to read them from; a real
    /// `make-pipe-process` / `make-serial-process` always goes through the
    /// `builtin_make_*` wrapper.  Nothing outside the tests has one, and the
    /// `cfg` says so rather than leaving a way to create a pipe process with a
    /// blank environment by accident.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unbound() -> Self {
        Self {
            coding_system_for_read: Value::NIL,
            coding_system_for_write: Value::NIL,
            default_process_coding_system: Value::NIL,
        }
    }

    pub(super) fn pipe(
        self,
        multibyte: ProcessBufferMultibyteness,
    ) -> PipeProcessCodingEnvironment {
        PipeProcessCodingEnvironment {
            coding_system_for_read: self.coding_system_for_read,
            coding_system_for_write: self.coding_system_for_write,
            default_process_coding_system: self.default_process_coding_system,
            short_circuit: ConnectionProcessUnibyteShortCircuit::pipe(multibyte),
        }
    }

    /// `default-process-coding-system` is dropped here, and no buffer is asked
    /// about: `Fmake_serial_process`'s chain has neither step.
    pub(super) fn serial(self) -> SerialProcessCodingEnvironment {
        SerialProcessCodingEnvironment {
            coding_system_for_read: self.coding_system_for_read,
            coding_system_for_write: self.coding_system_for_write,
        }
    }
}

/// The ambient inputs GNU's `Fmake_pipe_process` coding resolver reads
/// (src/process.c:2517-2570).
///
/// There is deliberately no `operation_coding_system` field.  A pipe process
/// can never reach `process-coding-system-alist`: GNU initialises
/// `coding_systems` to `Qt` at src/process.c:2520 and never assigns it, so the
/// `CONSP (coding_systems)` arm at :2542 and :2563 is dead code.  Measured --
/// `(let ((process-coding-system-alist '(("pw137" binary . binary)))) ...)`
/// leaves GNU at `(utf-8-unix . utf-8-unix)`.  Leaving the field out is what
/// stops the dead arm from being revived by a well-meaning reader who noticed
/// that `Fmake_process` has one.
#[derive(Clone, Copy, Debug)]
pub(super) struct PipeProcessCodingEnvironment {
    pub(super) coding_system_for_read: Value,
    pub(super) coding_system_for_write: Value,
    pub(super) default_process_coding_system: Value,
    pub(super) short_circuit: ConnectionProcessUnibyteShortCircuit,
}

/// The ambient inputs GNU's `Fmake_serial_process` coding resolver reads
/// (src/process.c:3247-3275) -- which is to say, the two dynamic overrides and
/// nothing else.
///
/// Three fields the other two environments carry are missing, and each omission
/// is load-bearing:
///
/// * no `operation_coding_system`: there is not even a `coding_systems`
///   variable in `Fmake_serial_process` to make an alist lookup out of, so a
///   serial process can never reach `process-coding-system-alist`;
/// * no `default_process_coding_system`: the chain has no tail at all.  After
///   the overrides `val` is simply left at the `Qnil` it was initialised to at
///   src/process.c:3249 and :3263.  Measured -- with
///   `default-process-coding-system` bound to `(latin-1 . koi8-r)` GNU still
///   answers `(nil . nil)`;
/// * no `short_circuit`: GNU does spell the unibyte-buffer arm out for both
///   halves (:3258-3260, :3272-3274), but since the fallthrough is also `Qnil`
///   the arm cannot change the answer.  It is unobservable, and a field that
///   cannot change an answer is a field a reader will eventually key something
///   real off.  Measured: a unibyte process buffer and a multibyte one give
///   the same `(nil . nil)`.
#[derive(Clone, Copy, Debug)]
pub(super) struct SerialProcessCodingEnvironment {
    pub(super) coding_system_for_read: Value,
    pub(super) coding_system_for_write: Value,
}

/// The ambient inputs GNU's `set_network_socket_coding_system` consults
/// (src/process.c:3291-3367).  Keeping them together prevents a connection path
/// (TCP, local, datagram, deferred DNS/TLS) from silently omitting one level of
/// the precedence chain.
///
/// This is the only one of the three with an `operation_coding_system` field:
/// the network resolver really does call `find-operation-coding-system`, with
/// `open-network-stream` and only when HOST and SERVICE are both non-nil
/// (src/process.c:3325-3330).  `open-network-stream`'s `target-idx` is 3
/// (src/coding.c:11788), so `network-coding-system-alist` is matched against
/// the SERVICE, not the process name.
#[derive(Clone, Copy, Debug)]
pub(super) struct NetworkProcessCodingEnvironment {
    pub(super) coding_system_for_read: Value,
    pub(super) coding_system_for_write: Value,
    pub(super) operation_coding_system: Value,
    pub(super) default_process_coding_system: Value,
    pub(super) short_circuit: ConnectionProcessUnibyteShortCircuit,
}

/// What step one of a connection primitive's chain answered, and whether the
/// chain goes on.
///
/// The distinction is not decoration: it is where `Fmake_process` and the three
/// connection primitives genuinely part company, and the difference is
/// invisible unless the two states are separated.  GNU writes the connection
/// primitives as ONE `else if` chain, so a non-nil `tem` skips every later arm
/// and a `:coding` whose half is nil answers NIL:
///
/// ```c
///     if (!NILP (tem))            { val = tem; if (CONSP (val)) val = XCAR (val); }
///     else if (!NILP (Vcoding_system_for_read))  val = Vcoding_system_for_read;
///     else if (/* unibyte buffer */)             val = Qnil;
///     else                        { /* alist, default */ }        /* :2523-2548 */
/// ```
///
/// `Fmake_process` writes the same first two arms and then a SEPARATE
/// `if (NILP (val))` for the tail (src/process.c:1950-1976), so there a
/// `:coding` whose half is nil falls through to the alist and the default.
/// Measured, both under GNU 31.0.90, with `coding-system-for-read` bound to
/// `binary` and `:coding '(nil . latin-1)`:
///
/// ```text
/// make-pipe-process    => (nil . latin-1)
/// make-serial-process  => (nil . latin-1)
/// make-network-process => (nil . latin-1)
/// make-process         => (utf-8-unix . latin-1)     ; the tail ran
/// ```
///
/// A helper that returned a bare `Value` could not say which of those two it
/// meant, and the first thing built on one that did was wrong in exactly this
/// row.
pub(super) enum ConnectionCodingStep {
    /// The chain is over.  A supplied `:coding` ends it whatever its half holds;
    /// a non-nil dynamic override ends it too.
    Answered(Value),
    /// Nothing has answered yet, so the rest of THIS primitive's chain runs.
    Continue,
}

/// Step one of a connection primitive's chain, for one direction
/// (src/process.c:2523-2532, :3247-3257, :3301-3313).
pub(super) fn connection_process_coding_step(
    coding: Value,
    half: ProcessCodingHalf,
    read_override: Value,
    write_override: Value,
) -> ConnectionCodingStep {
    if !coding.is_nil() {
        return ConnectionCodingStep::Answered(half.of(coding));
    }
    let dynamic = match half {
        ProcessCodingHalf::Decode => read_override,
        ProcessCodingHalf::Encode => write_override,
    };
    if dynamic.is_nil() {
        ConnectionCodingStep::Continue
    } else {
        ConnectionCodingStep::Answered(dynamic)
    }
}

/// The two buffers a connection primitive's short circuit can ask about, read
/// out of the buffer table.
///
/// A process with no buffer answers GNU's `buffer_defaults` arm, which is
/// multibyte in every editor this runs in.
pub(super) fn process_buffer_multibyteness(
    buffers: &BufferManager,
    process_buffer: Value,
) -> ProcessBufferMultibyteness {
    ProcessBufferMultibyteness {
        process_buffer: process_buffer
            .as_buffer_id()
            .and_then(|id| buffers.get(id))
            .map(|buffer| buffer.get_multibyte())
            .unwrap_or(true),
        current_buffer: buffers
            .current_buffer()
            .map(|buffer| buffer.get_multibyte())
            .unwrap_or(true),
    }
}

/// GNU validates a connection process's coding systems where it INSTALLS them,
/// not where it parses `:coding`: `setup_process_coding_systems` runs
/// `setup_coding_system` on each half, and that is what signals
/// `coding-system-error` for an undefined name (src/coding.c:5678, reached from
/// src/process.c:2573, :3277).  So the value that has to be checked is the one
/// the chain produced -- a bad `coding-system-for-read` signals for
/// `make-pipe-process` exactly as a bad `:coding` does.  Measured under GNU
/// 31.0.90.
pub(super) fn validate_resolved_process_coding_systems(
    coding_systems: Option<&neovm_text::emacs_core::coding::CodingSystemManager>,
    resolved: ProcessCodingSystems,
    mode: SymbolMode,
) -> Result<(), Flow> {
    validate_process_coding_component(coding_systems, resolved.decode, mode)?;
    validate_process_coding_component(coding_systems, resolved.encode, mode)
}

/// GNU `Fmake_pipe_process`'s coding resolver, src/process.c:2517-2570.
pub(super) fn resolve_pipe_process_coding_systems(
    coding: Value,
    env: PipeProcessCodingEnvironment,
) -> ProcessCodingSystems {
    let resolve = |half: ProcessCodingHalf| {
        match connection_process_coding_step(
            coding,
            half,
            env.coding_system_for_read,
            env.coding_system_for_write,
        ) {
            ConnectionCodingStep::Answered(value) => value,
            ConnectionCodingStep::Continue if env.short_circuit.takes(half) => Value::NIL,
            // src/process.c:2542-2547 (decode) and :2563-2568 (encode); the
            // `CONSP (coding_systems)` arm above each is dead, so what is left
            // is `default-process-coding-system` and then nil.
            ConnectionCodingStep::Continue if env.default_process_coding_system.is_cons() => {
                half.of(env.default_process_coding_system)
            }
            ConnectionCodingStep::Continue => Value::NIL,
        }
    };
    ProcessCodingSystems {
        decode: resolve(ProcessCodingHalf::Decode),
        encode: resolve(ProcessCodingHalf::Encode),
    }
}

/// GNU `Fmake_serial_process`'s coding resolver, src/process.c:3247-3275.
///
/// The whole chain is the override.  Everything after it in GNU's C lands on
/// the `Qnil` the variable already held, so `nil` -- which
/// `setup_coding_system` reads as `undecided`, i.e. DETECT (src/coding.c:
/// 5675-5676) -- is a serial process's normal answer, not an omission.
pub(super) fn resolve_serial_process_coding_systems(
    coding: Value,
    env: SerialProcessCodingEnvironment,
) -> ProcessCodingSystems {
    let resolve = |half: ProcessCodingHalf| match connection_process_coding_step(
        coding,
        half,
        env.coding_system_for_read,
        env.coding_system_for_write,
    ) {
        ConnectionCodingStep::Answered(value) => value,
        ConnectionCodingStep::Continue => Value::NIL,
    };
    ProcessCodingSystems {
        decode: resolve(ProcessCodingHalf::Decode),
        encode: resolve(ProcessCodingHalf::Encode),
    }
}

/// Create a network process record, running GNU's check on its coding pair at
/// GNU's moment: after the socket exists.
///
/// Every one of the socket strategies reaches this after its connect, listen or
/// bind has succeeded, which is where `connect_network_socket` calls
/// `setup_process_coding_systems` (src/process.c:3761).  The ordering is
/// measurable and it is the reason the check is not done up front with the
/// resolution: against a refused port, with `coding-system-for-read` bound to
/// an undefined name, GNU reports `(file-error "make client process failed")`
/// and never gets as far as the coding system.
pub(super) fn create_network_process_record(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: LispString,
    buffer: Value,
    coding: ProcessCodingSystems,
) -> Result<ProcessId, Flow> {
    let symbol_mode = eval.symbol_mode();
    validate_resolved_process_coding_systems(Some(&eval.coding_systems()), coding, symbol_mode)?;
    let id = eval.processes_mut().create_process_with_kind_lisp(
        name,
        buffer,
        LispString::from_utf8("network"),
        Vec::new(),
        ProcessKindWithoutDevice::Network,
        coding,
    );
    eval.setup_process_output_descriptor(id)?;
    Ok(id)
}

/// GNU `set_network_socket_coding_system`'s resolver, src/process.c:3291-3367.
///
/// `url-open-stream` dynamically binds `coding-system-for-read` to `binary`;
/// losing that binding decodes response bytes as UTF-8 and makes the URL buffer
/// shorter than its HTTP Content-Length.
pub(super) fn resolve_network_process_coding_systems(
    coding: Value,
    env: NetworkProcessCodingEnvironment,
) -> ProcessCodingSystems {
    let resolve = |half: ProcessCodingHalf| {
        match connection_process_coding_step(
            coding,
            half,
            env.coding_system_for_read,
            env.coding_system_for_write,
        ) {
            ConnectionCodingStep::Answered(value) => value,
            ConnectionCodingStep::Continue if env.short_circuit.takes(half) => Value::NIL,
            // src/process.c:3325-3336 (decode) and :3352-3366 (encode).
            ConnectionCodingStep::Continue if env.operation_coding_system.is_cons() => {
                half.of(env.operation_coding_system)
            }
            ConnectionCodingStep::Continue if env.default_process_coding_system.is_cons() => {
                half.of(env.default_process_coding_system)
            }
            ConnectionCodingStep::Continue => Value::NIL,
        }
    };
    ProcessCodingSystems {
        decode: resolve(ProcessCodingHalf::Decode),
        encode: resolve(ProcessCodingHalf::Encode),
    }
}

pub(super) fn find_network_operation_coding_system(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &LispString,
    buffer: Value,
    host: Value,
    service: Value,
) -> EvalResult {
    if host.is_nil()
        || service.is_nil()
        || eval
            .visible_variable_value_or_nil("network-coding-system-alist")
            .is_nil()
    {
        return Ok(Value::NIL);
    }

    // GNU calls `(find-operation-coding-system 'open-network-stream NAME
    // BUFFER HOST SERVICE)`.  Root every heap value because a user-supplied
    // network-coding callback can run arbitrary Lisp and trigger GC.
    let args = vec![
        Value::symbol("open-network-stream"),
        Value::heap_string(name.clone()),
        buffer,
        host,
        service,
    ];
    let roots = eval.save_specpdl_roots();
    for value in &args {
        eval.push_specpdl_root(*value);
    }
    let result = neovm_eval::emacs_core::builtins::builtin_find_operation_coding_system(eval, args);
    eval.restore_specpdl_roots(roots);
    result
}

/// Which direction of a coding pair a resolution step is answering.
///
/// GNU writes the two directions out twice, as near-mirror blocks
/// (src/process.c:1950-1977 and :1979-2008), and the only differences are which
/// half of a cons is taken and which dynamic variable acts as the override.
/// Naming the direction lets the one function stand for both blocks without
/// inviting the far more dangerous kind of sharing -- between the five
/// different per-caller resolvers, which genuinely disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProcessCodingHalf {
    Decode,
    Encode,
}

impl ProcessCodingHalf {
    pub(super) fn of(self, pair: Value) -> Value {
        if !pair.is_cons() {
            return pair;
        }
        match self {
            Self::Decode => pair.cons_car(),
            Self::Encode => pair.cons_cdr(),
        }
    }
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait ProcessCodingSystemsExt {
    #[cfg(any(test, feature = "test-support"))]
    fn gnu_make_process_initial() -> Self;

    fn inherited_from_server(decode: Value, encode: Value) -> Self;
}

impl ProcessCodingSystemsExt for ProcessCodingSystems {
    /// The pair GNU's `make_process` leaves behind before any of the five
    /// resolvers has run: both slots nil, which `setup_coding_system` reads as
    /// `undecided` -- DETECT (src/coding.c:5675-5676).
    ///
    /// This is for process records that are not one of GNU's five primitives:
    /// internal bookkeeping records and unit-test fixtures that never carry
    /// bytes.  It is not a fallback for a resolver that was not written; that
    /// mistake is what entries 128, 131 and 137 are about, and the reason this
    /// constructor is named after GNU's initial state rather than after a
    /// default is so that using it says which claim is being made.  Today only
    /// test fixtures make that claim, and the `cfg` keeps it that way until
    /// something in the runtime has a reason to.
    #[cfg(any(test, feature = "test-support"))]
    fn gnu_make_process_initial() -> Self {
        Self {
            decode: Value::NIL,
            encode: Value::NIL,
        }
    }

    /// The pair an accepted connection takes from its server.
    ///
    /// `server_accept_connection` does NOT re-run the network resolver: it
    /// copies the listening process's slots, "as the coding system of the new
    /// process should reflect the settings at the time the server socket was
    /// opened; not the current settings" (src/process.c:5152-5158).
    fn inherited_from_server(decode: Value, encode: Value) -> Self {
        Self { decode, encode }
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

/// The ambient inputs GNU's `Fmake_process` coding resolver reads
/// (src/process.c:1950-2008).
///
/// It is a bundle rather than four arguments because the resolution has to run
/// at GNU's point in the creation sequence -- after the executable search, so
/// that a missing program still signals `file-missing` before a bad coding
/// system signals `coding-system-error` (measured on both editors) -- while
/// `find-operation-coding-system` can run arbitrary Lisp and therefore cannot
/// run under the split `&mut ProcessManager` / `&mut BufferManager` borrows the
/// creator holds.  Making it a REQUIRED parameter of the creator is what stops
/// a real subprocess from being created with a coding system nobody resolved.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MakeProcessCodingEnvironment {
    pub(super) coding_system_for_read: Value,
    pub(super) coding_system_for_write: Value,
    pub(super) default_process_coding_system: Value,
    /// What `(find-operation-coding-system 'start-process NAME BUFFER
    /// COMMAND...)` answered, or nil when GNU would not have asked -- see
    /// `make_process_consults_coding_alist`.
    pub(super) operation_coding_system: Value,
}

impl MakeProcessCodingEnvironment {
    /// The environment of an editor in which none of the coding variables is
    /// set.  Only for callers that have no evaluator to read them from; a real
    /// `make-process` always goes through `builtin_make_process`.
    pub(super) fn unbound() -> Self {
        Self {
            coding_system_for_read: Value::NIL,
            coding_system_for_write: Value::NIL,
            default_process_coding_system: Value::NIL,
            operation_coding_system: Value::NIL,
        }
    }

    /// What `Fmake_process` hands on when `:stderr` is a BUFFER and it builds a
    /// pipe process for it with `CALLN (Fmake_pipe_process, ...)`
    /// (src/process.c:1883): the ambient variables, not its own answer.  The
    /// operation coding is dropped because `Fmake_pipe_process` cannot reach
    /// `find-operation-coding-system` at all.
    pub(super) fn connection_variables(self) -> ConnectionProcessCodingVariables {
        ConnectionProcessCodingVariables {
            coding_system_for_read: self.coding_system_for_read,
            coding_system_for_write: self.coding_system_for_write,
            default_process_coding_system: self.default_process_coding_system,
        }
    }
}

/// GNU consults `process-coding-system-alist` only when the chain reaches it:
/// `:coding` did not answer this half AND the matching `coding-system-for-*`
/// override is nil (src/process.c:1959 for decode, :1987 for encode).  Keeping
/// the predicate beside the resolver is what stops a function-valued alist
/// entry from running when GNU would never have called it -- measured: with
/// `:command nil` GNU skips the lookup entirely (src/process.c:1970), and with
/// `:coding 'utf-8` bound over a matching alist entry it never asks.
pub(super) fn make_process_consults_coding_alist(
    coding: Value,
    env: MakeProcessCodingEnvironment,
) -> bool {
    [ProcessCodingHalf::Decode, ProcessCodingHalf::Encode]
        .into_iter()
        .any(|half| make_process_coding_override(coding, half, env).is_nil())
}

/// Step one of GNU's `Fmake_process` chain, for one direction: the `:coding`
/// keyword when it was supplied at all (its car for decode, its cdr for encode,
/// itself when it is not a cons), else the dynamic
/// `coding-system-for-read`/`-write` override (src/process.c:1950-1957 and
/// :1978-1985).
///
/// A SUPPLIED `:coding` shuts the dynamic override out even when its own half
/// is nil -- GNU's `else` at :1956 is only reached when `tem` itself is nil.
/// But unlike the three connection primitives, `Fmake_process` then runs its
/// tail from a SEPARATE `if (NILP (val))` at :1958, so a nil half does fall
/// through to the alist and the default.  It returns a bare `Value` rather than
/// a `ConnectionCodingStep` precisely because "nil" and "nothing answered" are
/// the same thing here and are NOT the same thing there.  Measured:
/// `:coding '(nil . latin-1)` under `coding-system-for-read` bound to `binary`
/// decodes as `utf-8-unix` for `make-process` and as nil for the other three.
pub(super) fn make_process_coding_override(
    coding: Value,
    half: ProcessCodingHalf,
    env: MakeProcessCodingEnvironment,
) -> Value {
    if coding.is_nil() {
        match half {
            ProcessCodingHalf::Decode => env.coding_system_for_read,
            ProcessCodingHalf::Encode => env.coding_system_for_write,
        }
    } else {
        half.of(coding)
    }
}

/// GNU `Fmake_process`'s coding resolver, src/process.c:1950-2008.
///
/// This is `Fmake_process`'s chain and no other's.  `Fcall_process` has no
/// `:coding` step and validates its answer on the spot (src/callproc.c:732,
/// :753); `Fmake_pipe_process` and `Fmake_serial_process` never reach
/// `find-operation-coding-system` at all -- their `coding_systems` is
/// initialised to `Qt` and never assigned (src/process.c:2520, :3298), so the
/// `CONSP (coding_systems)` arm is dead code there -- and they, like
/// `set_network_socket_coding_system`, short-circuit the whole tail to nil when
/// the buffer is unibyte, deliberately, so that "the existing Emacs Lisp
/// libraries ... receive bare code including a sequence of CR LF"
/// (src/process.c:2535-2539).  `Fmake_process` has no such short-circuit: its
/// comment at :1942-1944 says the unibyte question is settled later, in
/// `create_process`.  Sharing one implementation between them would have to
/// parameterise every one of those differences, which is another way of saying
/// there is nothing left to share.
pub(super) fn resolve_make_process_coding_systems(
    coding: Value,
    env: MakeProcessCodingEnvironment,
) -> ProcessCodingSystems {
    let resolve = |half: ProcessCodingHalf| {
        let chosen = make_process_coding_override(coding, half, env);
        if !chosen.is_nil() {
            return chosen;
        }
        // src/process.c:1972-1975 (decode) and :2003-2006 (encode).
        if env.operation_coding_system.is_cons() {
            half.of(env.operation_coding_system)
        } else if env.default_process_coding_system.is_cons() {
            half.of(env.default_process_coding_system)
        } else {
            Value::NIL
        }
    };
    ProcessCodingSystems {
        decode: resolve(ProcessCodingHalf::Decode),
        encode: resolve(ProcessCodingHalf::Encode),
    }
}

pub(super) fn validate_process_coding_component(
    coding_systems: Option<&neovm_text::emacs_core::coding::CodingSystemManager>,
    value: Value,
    mode: SymbolMode,
) -> Result<(), Flow> {
    if let Some(coding_systems) = coding_systems {
        neovm_text::emacs_core::coding::builtin_check_coding_system(
            coding_systems,
            vec![value],
            mode,
        )
        .map(|_| ())
    } else if value.is_nil() || value.as_symbol_name(mode).is_some() {
        Ok(())
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), value],
        ))
    }
}

pub(super) fn copy_process_plist(plist: Value) -> EvalResult {
    neovm_eval::emacs_core::builtins::builtin_copy_sequence(vec![plist])
}

pub(super) fn apply_connection_process_flags(proc: &mut Process, noquery: bool, stop: bool) {
    if noquery {
        proc.exit_query_policy = ExitQueryPolicy::NoQuery;
    }
    if stop {
        proc.command = Value::T;
    }
}

pub(super) fn serial_contact_value(
    contact: Value,
    current: Value,
    keyword: ProcessKeyword,
) -> Value {
    let key = keyword.value();
    if !process_contact_plist_member(contact, key).is_nil() {
        process_contact_plist_get(contact, key)
    } else {
        process_contact_plist_get(current, key)
    }
}

pub(super) fn serial_expect_fixnum(value: Value) -> Result<i64, Flow> {
    value.as_fixnum().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), value],
        )
    })
}

pub(super) fn serial_value_eq_symbol(value: Value, symbol: &str) -> bool {
    neovm_value::value::eq_value(&value, &Value::from_sym_id(intern(symbol)))
}

/// GNU `serial_open`, src/sysdep.c:2980-2990 (termios) / src/w32.c:11098
/// (COM handle), plus its error boundary.
///
/// The two sources disagree on the error SHAPE, so the boundary is the sys
/// layer's: sysdep.c's `report_file_error ("Opening serial port", port)`
/// (:2984) is the errno classification every other failed open in Emacs gets
/// (a missing device is `file-missing`, an unreadable one is
/// `permission-denied`, anything else is `file-error` -- all three measured
/// against GNU 31.0.90), while w32.c raises plain `error ("Could not open
/// %s", port)` (:11102).
pub(super) fn open_serial_port(
    port: Value,
    port_name: &LispString,
) -> Result<sys::SerialPort, Flow> {
    let port_os = lisp_string_to_os_string(port_name);
    sys::SerialPort::open(&port_os)
        .map_err(|failure| failure.into_lisp_error(port, &port_os.to_string_lossy()))
}

/// GNU `serial_configure`, src/sysdep.c:3151-3309: the keyword half, run in the
/// window [`sys::SerialPort::configure`] opens between `tcgetattr` and
/// `tcsetattr`.
///
/// Returns the new `childp` plist -- GNU's `childp2`, which it writes back only
/// at the very end (:3308), so a rejected keyword leaves both the device and
/// the process contact exactly as they were.
///
/// The three failure classes are three different Lisp errors and they are
/// ordered, which is the whole reason this runs inside a closure rather than
/// before or after the device work:
///
/// ```text
/// :port "/dev/null" :speed 9600 :bytesize 5
///   GNU => (file-error "Failed tcgetattr" "Inappropriate ioctl for device")
/// ```
///
/// The `:bytesize` message never appears, because the read failed first.
pub(super) fn configure_serial_device(
    device: &sys::SerialPort,
    current: Value,
    contact: Value,
) -> EvalResult {
    let mut childp = Value::NIL;
    let outcome = device.configure(|attributes| -> Result<(), Flow> {
        childp = apply_serial_settings(attributes, current, contact)?;
        Ok(())
    });
    match outcome {
        Ok(()) => Ok(childp),
        Err(sys::SerialConfigureFailure::Settings(flow)) => Err(flow),
        Err(sys::SerialConfigureFailure::Device(failure)) => Err(failure.into_lisp_error()),
    }
}

/// GNU's five keyword arms, src/sysdep.c:3175-3300, each applied to the local
/// attribute copy as it is validated -- exactly GNU's interleaving, so an
/// invalid `:stopbits` still leaves the speed and byte size already applied to
/// the copy and still never reaches the device.
pub(super) fn apply_serial_settings(
    attributes: &mut sys::SerialAttributes,
    current: Value,
    contact: Value,
) -> EvalResult {
    let mut childp = copy_process_plist(current)?;

    let speed = serial_contact_value(contact, current, ProcessKeyword::Speed);
    let speed_num = serial_expect_fixnum(speed)?;
    attributes
        .set_speed(speed_num)
        // GNU's only step whose error names the offending value:
        // `report_file_error ("Failed cfsetspeed", tem)`, src/sysdep.c:3183.
        .map_err(|err| signal_file_errno("Failed cfsetspeed", speed, err.errno))?;
    childp = process_contact_plist_put(childp, ProcessKeyword::Speed.value(), speed)?;

    let mut bytesize = serial_contact_value(contact, current, ProcessKeyword::Bytesize);
    if bytesize.is_nil() {
        bytesize = Value::fixnum(8);
    }
    let bytesize_num = serial_expect_fixnum(bytesize)?;
    let byte_size = match bytesize_num {
        7 => sys::SerialByteSize::Seven,
        8 => sys::SerialByteSize::Eight,
        _ => {
            return Err(signal(
                "error",
                vec![Value::string(":bytesize must be nil (8), 7, or 8")],
            ));
        }
    };
    attributes.set_byte_size(byte_size);
    childp = process_contact_plist_put(childp, ProcessKeyword::Bytesize.value(), bytesize)?;

    let parity_value = serial_contact_value(contact, current, ProcessKeyword::Parity);
    let parity = if parity_value.is_nil() {
        sys::SerialParity::None
    } else if serial_value_eq_symbol(parity_value, "even") {
        sys::SerialParity::Even
    } else if serial_value_eq_symbol(parity_value, "odd") {
        sys::SerialParity::Odd
    } else {
        return Err(signal(
            "error",
            vec![Value::string(
                ":parity must be nil (no parity), `even', or `odd'",
            )],
        ));
    };
    attributes.set_parity(parity);
    childp = process_contact_plist_put(childp, ProcessKeyword::Parity.value(), parity_value)?;

    let mut stopbits = serial_contact_value(contact, current, ProcessKeyword::Stopbits);
    if stopbits.is_nil() {
        stopbits = Value::fixnum(1);
    }
    let stopbits_num = serial_expect_fixnum(stopbits)?;
    let stop_bits = match stopbits_num {
        1 => sys::SerialStopBits::One,
        2 => sys::SerialStopBits::Two,
        _ => {
            return Err(signal(
                "error",
                vec![Value::string(":stopbits must be nil (1 stopbit), 1, or 2")],
            ));
        }
    };
    attributes.set_stop_bits(stop_bits);
    childp = process_contact_plist_put(childp, ProcessKeyword::Stopbits.value(), stopbits)?;

    let flowcontrol_value = serial_contact_value(contact, current, ProcessKeyword::Flowcontrol);
    let flow_control = if flowcontrol_value.is_nil() {
        sys::SerialFlowControl::None
    } else if serial_value_eq_symbol(flowcontrol_value, "hw") {
        sys::SerialFlowControl::Hardware
    } else if serial_value_eq_symbol(flowcontrol_value, "sw") {
        sys::SerialFlowControl::Software
    } else {
        return Err(signal(
            "error",
            vec![Value::string(
                ":flowcontrol must be nil (no flowcontrol), `hw', or `sw'",
            )],
        ));
    };
    attributes.set_flow_control(flow_control);
    childp = process_contact_plist_put(
        childp,
        ProcessKeyword::Flowcontrol.value(),
        flowcontrol_value,
    )?;

    // GNU's `summary` is built one character at a time as each arm validates
    // (`summary[0]`, `[1]`, `[2]`), and put into the contact last (:3307).
    let parity_summary = match parity {
        sys::SerialParity::None => "N",
        sys::SerialParity::Even => "E",
        sys::SerialParity::Odd => "O",
    };
    let summary = format!("{bytesize_num}{parity_summary}{stopbits_num}");
    process_contact_plist_put(
        childp,
        ProcessKeyword::Summary.value(),
        Value::string(&summary),
    )
}

/// What a read off a process's file descriptor produced, BEFORE it has been
/// decoded and before GNU's `read_process_output_set_last_coding_system` has
/// run on it.
///
/// The [`PendingProcessRun`] in `Data` is the thing that still has to be
/// decoded -- through the shared engine, which needs the evaluator -- and then
/// written back onto the process and into `last-coding-system-used`.  The only
/// way to get rid of it is [`Context::read_process_output_recording_coding`],
/// which does both.  So a caller that wants the TEXT can reach neither a second
/// decoder nor a missing write-back: the stages are separated by types, not by
/// a convention.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessBytesRead {
    Data {
        run: PendingProcessRun,
        bytes_read: usize,
    },
    /// GNU's EOF read on the filter branch of a pipe: `emacs_read` returned
    /// nothing with `CODING_MODE_LAST_BLOCK` not yet raised, so
    /// `read_process_output` raises it and falls THROUGH to a decode of zero
    /// bytes (src/process.c:6313-6321) before returning 0 -- which its caller
    /// reads as end of file (:6345, :6027).
    ///
    /// One read, both facts, so one variant.  The run still has to go through
    /// the decoder, because a zero-byte `decode_coding_object` still runs the
    /// coding system's `:post-read-conversion` (src/coding.c:8180-8194) and
    /// still writes `last-coding-system-used`
    /// (`read_process_output_set_last_coding_system`, src/process.c:6421) --
    /// and the hook may insert text of its own, which GNU counts into
    /// `coding->produced_char` (:8194) and hands to the filter like any other
    /// run.
    EofAfterLastBlock {
        run: PendingProcessRun,
    },
    /// GNU's `read_and_insert_process_output` early return
    /// (src/process.c:6464-6465) with bytes in hand: the read happened and its
    /// caller must count it (`read_process_output` returns `nbytes`, :6345),
    /// but nothing was converted, so there is no run to decode and nothing to
    /// report.  A variant rather than an empty [`PendingProcessRun`], because
    /// a discarded read has no coding system -- `detect_coding` never ran on
    /// it either.
    Discarded {
        bytes_read: usize,
    },
    WouldBlock,
    /// The descriptor read failed for a reason other than temporary
    /// unavailability.  GNU keeps this distinct from a zero-byte EOF so the
    /// wait loop can publish the connection-failure status instead of a
    /// successful close.
    Failed,
    Eof,
    NoSource,
}

/// A [`PendingProcessRun`] once the shared decoder has run on it: the text, the
/// coding system the decode ended on, and the two things the write-back still
/// owes the process record.
#[derive(Debug)]
pub(super) struct DecodedPendingProcessRun {
    pub(super) run: ProcessDecodedRun,
    pub(super) decoder: neovm_text::encoding::CodingDecoderState,
}

/// The same read, after the coding system it used has been recorded.
///
/// This is what every driver on the `Context` side sees, and it no longer
/// carries a coding system because the recording has already happened.
#[derive(Debug)]
pub(super) enum ProcessOutputRead {
    Data { data: LispString, bytes_read: usize },
    WouldBlock,
    Failed,
    Eof,
    NoSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessOutputDrainDisposition {
    Output,
    Blocked,
    Terminal,
}

/// Live streams yield after one read; terminal notification must preserve all
/// final output before the sentinel observes the process buffer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessOutputReadPolicy {
    Live,
    FinalDrain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProcessOutputSource {
    Pty,
    ChildStdout,
    Network,
    /// The `termios` device a `make-serial-process` opened.  GNU reads it
    /// through the same `read_process_output` as every other process
    /// (`p->infd` is the serial fd, src/process.c:3216).
    Serial,
}

pub(super) fn process_output_source(proc: &Process) -> Option<ProcessOutputSource> {
    if proc.live_io().pty_reader().is_some() {
        Some(ProcessOutputSource::Pty)
    } else if proc.live_io().child_stdout().is_some() {
        Some(ProcessOutputSource::ChildStdout)
    } else if proc.live_io().tls_stream().is_some() || proc.live_io().network_socket().is_some() {
        Some(ProcessOutputSource::Network)
    } else if proc.live_io().serial_port().is_some() {
        Some(ProcessOutputSource::Serial)
    } else {
        None
    }
}

/// GNU `wait_reading_process_output` ends a WAIT_PROC wait when the target's
/// INTERNAL status is neither `Qrun` nor a pending connect (process.c: the
/// `wait_proc && !EQ (wait_proc->status, Qrun) && !connecting_status` drain +
/// break). GNU's internal statuses differ from the `process-status`
/// projection: a listen server is stored as `Qlisten` (ends the wait —
/// verified empirically: `accept-process-output` on a server returns at
/// once), while an io-paused connection (`stop-process` on a netconn, GNU
/// `p->command = Qt`) stays internally `Qrun` and does NOT end the wait even
/// though `process-status` projects it as `stop`.
///
/// neomacs's storage model: connected netconns AND servers both store `run`
/// (projected to `open`/`listen` by `process_public_status_symbol` via
/// `process_contact_server_p`), io-pause is a separate flag
/// (`process_stopped_for_io`), and real children store their observed status
/// directly. Map GNU's internal-status rule onto that:
pub(crate) fn process_status_ends_target_wait(process: &Process) -> bool {
    match ProcessStatusSymbol::from_status_value(process.status) {
        // Stored `run`: GNU internal Qrun for real children and connected
        // netconns (keep waiting) -- but a server's GNU-internal status is
        // Qlisten, which ends the wait.
        Some(ProcessStatusSymbol::Run) => {
            process.kind == ProcessKind::Network && process_contact_server_p(process)
        }
        // Pending :nowait connect keeps waiting (GNU connecting_status).
        Some(ProcessStatusSymbol::Connect) => false,
        // Stored `open` (paths that store the projection directly) is GNU
        // internal Qrun for a connection.
        Some(ProcessStatusSymbol::Open) => false,
        // listen / stop (a genuinely stopped child) / exit / signal / failed /
        // closed all end the wait.
        Some(
            ProcessStatusSymbol::Listen
            | ProcessStatusSymbol::Stop
            | ProcessStatusSymbol::Exit
            | ProcessStatusSymbol::Signal
            | ProcessStatusSymbol::Failed
            | ProcessStatusSymbol::Closed,
        ) => true,
        None => false,
    }
}

pub(super) fn process_status_is_run(status: &Value) -> bool {
    ProcessStatusSymbol::from_status_value(*status) == Some(ProcessStatusSymbol::Run)
}

pub(super) fn process_status_allows_send(status: &Value) -> bool {
    matches!(
        ProcessStatusSymbol::from_status_value(*status),
        Some(ProcessStatusSymbol::Run | ProcessStatusSymbol::Open)
    )
}

pub(super) fn process_is_listening(proc: &Process) -> bool {
    ProcessStatusSymbol::from_status_value(process_public_status_symbol(proc))
        == Some(ProcessStatusSymbol::Listen)
}

/// GNU `send_process`'s gate (src/process.c:6725-6728) and
/// `Fprocess_send_eof`'s (:7451-7455).  Both read `p->status` on the line
/// AFTER `update_status` has written it, so the value they test is the
/// settled one -- which is why this reads `process_effective_status` and not
/// the raw field.  Reached only through `ObservedProcess::allows_send`, so
/// the recording has been made by then.
pub(super) fn process_allows_send(proc: &Process) -> bool {
    !process_is_listening(proc) && process_status_allows_send(&process_effective_status(proc))
}

pub(super) fn process_status_is_connect(status: &Value) -> bool {
    ProcessStatusSymbol::from_status_value(*status) == Some(ProcessStatusSymbol::Connect)
}

pub(super) fn process_status_is_terminal_for_notify(status: &Value) -> bool {
    matches!(
        ProcessStatusSymbol::from_status_value(*status),
        Some(ProcessStatusSymbol::Exit | ProcessStatusSymbol::Signal | ProcessStatusSymbol::Closed)
    )
}

pub(super) fn process_status_is_exit_or_signal(status: &Value) -> bool {
    matches!(
        ProcessStatusSymbol::from_status_value(*status),
        Some(ProcessStatusSymbol::Exit | ProcessStatusSymbol::Signal)
    )
}

pub(super) fn process_defers_pty_status_after_explicit_coding(proc: &Process) -> bool {
    proc.coding_explicitly_set
        && proc
            .live_io()
            .pty_reader()
            .is_some_and(PtyOutputReader::is_monitored)
}

pub(super) fn process_defers_status_poll_while_readable_pty(proc: &Process) -> bool {
    process_output_source(proc) == Some(ProcessOutputSource::Pty)
        && process_has_readable_process_io(proc)
        && process_command_is_shell_command(proc)
}

pub(super) fn process_command_is_shell_command(proc: &Process) -> bool {
    process_command_lisp_argv(proc.command).is_some_and(|argv| {
        argv.get(1)
            .is_some_and(|arg| arg.as_bytes() == b"-c" || arg.as_bytes() == b"/c")
    })
}

pub(super) fn process_publishes_status_after_ready_output(proc: &Process) -> bool {
    proc.eof_sent_to_process
        || matches!(
            process_output_source(proc),
            Some(ProcessOutputSource::ChildStdout)
        )
        || (proc
            .live_io()
            .pty_reader()
            .is_some_and(PtyOutputReader::is_monitored)
            && !process_command_is_shell_command(proc))
}

pub(super) fn process_should_defer_explicit_coding_status_after_output(
    proc: &Process,
    saw_output: bool,
) -> bool {
    saw_output
        && process_defers_pty_status_after_explicit_coding(proc)
        && !proc.explicit_coding_status_deferred_once
}

pub(super) fn process_is_harness_record_without_write_source(proc: &Process) -> bool {
    proc.os_pid.is_none()
        && !proc.live_io().child().has_pipe_child()
        && proc.live_io().pty_writer().is_none()
        && proc.live_io().tls_stream().is_none()
        && proc.live_io().network_socket().is_none()
        && proc.live_io().serial_port().is_none()
}

pub(super) fn pending_network_connect_id(
    processes: &ProcessManager,
    process: Value,
) -> Result<Option<ProcessId>, Flow> {
    let id = resolve_process_object_or_wrong_type_any_in_manager(processes, &process)?;
    Ok(processes
        .get(id)
        .is_some_and(|proc| {
            proc.kind == ProcessKind::Network && proc.live_io().pending_network_connect().is_some()
        })
        .then_some(id))
}

pub(super) fn process_uses_contact_plist(proc: &Process) -> bool {
    matches!(
        proc.kind,
        ProcessKind::Network | ProcessKind::Pipe | ProcessKind::Serial
    )
}

pub(super) fn process_contact_plist_get(contact: Value, key: Value) -> Value {
    neovm_eval::emacs_core::builtins::builtin_plist_get(vec![contact, key]).unwrap_or(Value::NIL)
}

pub(super) fn process_contact_plist_put(contact: Value, key: Value, value: Value) -> EvalResult {
    neovm_eval::emacs_core::builtins::builtin_plist_put(vec![contact, key, value])
}

pub(super) fn process_contact_plist_member(contact: Value, key: Value) -> Value {
    neovm_value::plist::plist_member(contact, &key)
}

#[derive(Debug)]
pub(super) struct PendingNetworkConnectStarted {
    pub(super) stream: TcpStream,
    pub(super) remote_addr: SocketAddr,
    pub(super) remaining_addrs: Vec<SocketAddr>,
}

#[derive(Debug)]
pub(super) enum PendingNetworkConnectStart {
    Started(PendingNetworkConnectStarted),
    Failed(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PendingNetworkConnectCompletion {
    None,
    Retrying,
    Connected { sentinel: Value },
    Failed { sentinel: Value, code: i32 },
    DnsFailed,
}

pub(super) fn network_socket_options_include(
    options: &[NetworkSocketOptionSpec],
    option: NetworkSocketOption,
) -> bool {
    options.iter().any(|spec| spec.option == option)
}

pub(super) fn collect_network_socket_options(args: &[Value]) -> Vec<NetworkSocketOptionSpec> {
    let mut options = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let key = &args[i];
        let value = args.get(i + 1).cloned().unwrap_or(Value::NIL);
        if let Some(keyword) = ProcessKeyword::from_value(key)
            && let Some(option) = NetworkSocketOption::from_keyword(keyword)
        {
            options.push(NetworkSocketOptionSpec {
                keyword,
                option,
                value,
            });
        }
        i += 2;
    }
    options
}

pub(super) fn network_server_backlog(server_value: Value) -> Result<i32, Flow> {
    if server_value == Value::T {
        return Ok(5);
    }
    match server_value.as_fixnum() {
        Some(backlog) => {
            i32::try_from(backlog).map_err(|_| signal_wrong_type_integerp(server_value))
        }
        None => Err(signal_wrong_type_integerp(server_value)),
    }
}

pub(super) fn signal_bad_network_option_value(keyword: ProcessKeyword) -> Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "Bad option value for {}",
            keyword.keyword()
        ))],
    )
}

pub(super) fn signal_network_option_io_error(
    keyword: ProcessKeyword,
    value: Value,
    err: std::io::Error,
) -> Flow {
    // GNU set_socket_option calls report_file_errno with (option value).
    // Reuse its shared error builder for condition category and DATA order.
    crate::emacs_core::fileio::signal_file_action_error_pair_values(
        err,
        "Cannot set network option",
        keyword.value(),
        value,
    )
}

pub(super) fn network_option_i32_value(keyword: ProcessKeyword, value: Value) -> Result<i32, Flow> {
    match value.as_fixnum().and_then(|n| i32::try_from(n).ok()) {
        Some(n) => Ok(n),
        None => Err(signal_bad_network_option_value(keyword)),
    }
}

#[cfg(any(unix, windows))]
pub(super) fn apply_network_socket_option_to_socket(
    socket: &Socket,
    spec: NetworkSocketOptionSpec,
) -> EvalResult {
    let value = spec.value;
    let result = match spec.option {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        NetworkSocketOption::Bindtodevice => {
            if value.is_nil() {
                socket.bind_device(None)
            } else if let Some(name) = value.as_lisp_string() {
                socket.bind_device(Some(name.as_bytes()))
            } else {
                return Err(signal_bad_network_option_value(spec.keyword));
            }
        }
        NetworkSocketOption::Broadcast => socket.set_broadcast(value.is_truthy()),
        NetworkSocketOption::Dontroute => sys::set_socket_dontroute(socket, value.is_truthy()),
        NetworkSocketOption::Keepalive => socket.set_keepalive(value.is_truthy()),
        NetworkSocketOption::Linger => {
            let onoff = !value.is_nil();
            let linger = value
                .as_fixnum()
                .and_then(|n| i32::try_from(n).ok())
                .unwrap_or(0);
            sys::set_socket_linger(socket, onoff, linger)
        }
        NetworkSocketOption::Oobinline => socket.set_out_of_band_inline(value.is_truthy()),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        NetworkSocketOption::Priority => {
            let priority = network_option_i32_value(spec.keyword, value)?;
            sys::set_socket_priority(socket.as_raw_fd(), priority)
        }
        NetworkSocketOption::Reuseaddr => socket.set_reuse_address(value.is_truthy()),
        NetworkSocketOption::Nodelay => socket.set_tcp_nodelay(value.is_truthy()),
    };

    result
        .map(|_| Value::T)
        .map_err(|err| signal_network_option_io_error(spec.keyword, value, err))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn apply_network_socket_option_to_socket(
    _socket: &Socket,
    spec: NetworkSocketOptionSpec,
) -> EvalResult {
    Err(signal(
        "error",
        vec![Value::string(format!(
            "Unsupported network option {}",
            spec.keyword.keyword()
        ))],
    ))
}

pub(super) fn apply_network_socket_options(
    socket: &Socket,
    options: &[NetworkSocketOptionSpec],
) -> Result<(), Flow> {
    for spec in options.iter().copied() {
        apply_network_socket_option_to_socket(socket, spec)?;
    }
    Ok(())
}

fn apply_server_socket_options(
    socket: &Socket,
    options: &[NetworkSocketOptionSpec],
) -> Result<(), Flow> {
    apply_network_socket_options(socket, options)?;
    // GNU process.c applies the implicit server default after caller options,
    // with a separate report_file_error action and an empty NAME tail.
    if !network_socket_options_include(options, NetworkSocketOption::Reuseaddr) {
        socket.set_reuse_address(true).map_err(|err| {
            network_socket_io_error("Cannot set reuse option on server socket", err)
        })?;
    }
    Ok(())
}

pub(super) fn apply_network_socket_option_to_process(
    proc: &mut Process,
    spec: NetworkSocketOptionSpec,
) -> EvalResult {
    if let Some(socket) = proc.live_io().network_socket() {
        return match &**socket {
            NetworkSocket::TcpStream(stream) => {
                apply_network_socket_option_to_socket(&SockRef::from(stream), spec)
            }
            NetworkSocket::TcpListener(listener) => {
                apply_network_socket_option_to_socket(&SockRef::from(listener), spec)
            }
            NetworkSocket::UdpSocket(socket) => {
                apply_network_socket_option_to_socket(&SockRef::from(socket), spec)
            }
            #[cfg(unix)]
            NetworkSocket::SeqpacketStream(socket) => {
                apply_network_socket_option_to_socket(&SockRef::from(socket), spec)
            }
            #[cfg(unix)]
            NetworkSocket::SeqpacketListener(socket) => {
                apply_network_socket_option_to_socket(&SockRef::from(socket), spec)
            }
            #[cfg(unix)]
            NetworkSocket::UnixStream(stream) => {
                apply_network_socket_option_to_socket(&SockRef::from(stream), spec)
            }
            #[cfg(unix)]
            NetworkSocket::UnixListener(listener) => {
                apply_network_socket_option_to_socket(&SockRef::from(listener), spec)
            }
            #[cfg(unix)]
            NetworkSocket::UnixDatagram(socket) => {
                apply_network_socket_option_to_socket(&SockRef::from(socket), spec)
            }
        };
    }

    if let Some(tls) = proc.live_io().tls_stream() {
        return apply_network_socket_option_to_socket(&SockRef::from(tls.tcp_stream()), spec);
    }

    Err(signal(
        "error",
        vec![Value::string("Process has no socket")],
    ))
}

pub(super) fn tcp_socket_domain(addr: SocketAddr) -> Domain {
    if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    }
}

pub(super) fn network_socket_io_error(message: &str, err: std::io::Error) -> Flow {
    network_socket_io_error_with_name(message, Value::NIL, err)
}

/// Translate a socket errno through the same boundary as GNU
/// `report_file_errno`.  NAME is the original network contact plist for
/// connection failures, so callers receive both libc's bare strerror text and
/// the keyword arguments that identify the failed connection.
pub(super) fn network_socket_io_error_with_name(
    message: &str,
    name: Value,
    err: std::io::Error,
) -> Flow {
    let errno = crate::emacs_core::errno::Errno::from_io(&err).get();
    signal_file_errno(message, name, errno)
}

pub(super) fn bind_tcp_listener_socket(
    addr: SocketAddr,
    backlog: i32,
    options: &[NetworkSocketOptionSpec],
) -> Result<TcpListener, Flow> {
    let socket = Socket::new(tcp_socket_domain(addr), Type::STREAM, Some(Protocol::TCP))
        .map_err(|err| network_socket_io_error("Cannot create server socket", err))?;
    apply_server_socket_options(&socket, options)?;
    let sock_addr = SockAddr::from(addr);
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .listen(backlog)
        .map_err(|err| network_socket_io_error("Cannot listen on server socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

pub(super) fn connect_tcp_stream_socket(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    addr: SocketAddr,
    options: &[NetworkSocketOptionSpec],
    contact: Value,
) -> Result<TcpStream, Flow> {
    let socket = Socket::new(tcp_socket_domain(addr), Type::STREAM, Some(Protocol::TCP))
        .map_err(|err| network_socket_io_error("Cannot create client socket", err))?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::from(addr);
    eval.with_reclaim_suspended_for_os_wait("connect_tcp_stream_socket", |_| {
        socket.connect(&sock_addr)
    })
    .map_err(|err| network_socket_io_error_with_name("make client process failed", contact, err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

pub(super) fn io_error_status_code(err: &std::io::Error) -> i32 {
    crate::emacs_core::errno::Errno::from_io(err).get()
}

pub(super) fn start_nonblocking_tcp_stream_socket(
    addr: SocketAddr,
    options: &[NetworkSocketOptionSpec],
) -> Result<Result<TcpStream, std::io::Error>, Flow> {
    let socket = Socket::new(tcp_socket_domain(addr), Type::STREAM, Some(Protocol::TCP))
        .map_err(|err| network_socket_io_error("Cannot create client socket", err))?;
    apply_network_socket_options(&socket, options)?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    let sock_addr = SockAddr::from(addr);
    match socket.connect(&sock_addr) {
        Ok(()) => Ok(Ok(socket.into())),
        Err(err) if sys::net::connect_is_pending(&err) => Ok(Ok(socket.into())),
        Err(err) => Ok(Err(err)),
    }
}

pub(super) fn start_pending_tcp_stream_connect(
    addrs: Vec<SocketAddr>,
    options: &[NetworkSocketOptionSpec],
) -> Result<PendingNetworkConnectStart, Flow> {
    let mut last_error_code = libc::ECONNREFUSED;
    let mut iter = addrs.into_iter();
    while let Some(addr) = iter.next() {
        match start_nonblocking_tcp_stream_socket(addr, options)? {
            Ok(stream) => {
                return Ok(PendingNetworkConnectStart::Started(
                    PendingNetworkConnectStarted {
                        stream,
                        remote_addr: addr,
                        remaining_addrs: iter.collect(),
                    },
                ));
            }
            Err(err) => {
                last_error_code = io_error_status_code(&err);
            }
        }
    }
    Ok(PendingNetworkConnectStart::Failed(last_error_code))
}

pub(super) fn bind_udp_server_socket(
    addr: SocketAddr,
    options: &[NetworkSocketOptionSpec],
) -> Result<UdpSocket, Flow> {
    let socket = Socket::new(tcp_socket_domain(addr), Type::DGRAM, Some(Protocol::UDP))
        .map_err(|err| network_socket_io_error("Cannot create datagram socket", err))?;
    apply_server_socket_options(&socket, options)?;
    bind_udp_socket(socket, addr)
}

fn bind_udp_socket(socket: Socket, addr: SocketAddr) -> Result<UdpSocket, Flow> {
    let sock_addr = SockAddr::from(addr);
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind datagram socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

pub(super) fn udp_unspecified_addr_for(remote: SocketAddr) -> SocketAddr {
    match remote {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    }
}

pub(super) fn datagram_zero_address_for(addr: SocketAddr) -> Value {
    let raw_len = match addr {
        SocketAddr::V4(_) => sys::net::sockaddr_in_payload_len(),
        SocketAddr::V6(_) => sys::net::sockaddr_in6_payload_len(),
    };
    Value::cons(Value::fixnum(0), int_vector(&vec![0_i64; raw_len]))
}

#[cfg(unix)]
pub(super) fn datagram_zero_unix_address() -> Value {
    let raw_len = sys::net::sockaddr_un_payload_len();
    Value::cons(Value::fixnum(0), int_vector(&vec![0_i64; raw_len]))
}

pub(super) fn bind_udp_client_socket(
    remote: SocketAddr,
    options: &[NetworkSocketOptionSpec],
) -> Result<UdpSocket, Flow> {
    let addr = udp_unspecified_addr_for(remote);
    let socket = Socket::new(tcp_socket_domain(addr), Type::DGRAM, Some(Protocol::UDP))
        .map_err(|err| network_socket_io_error("Cannot create datagram socket", err))?;
    apply_network_socket_options(&socket, options)?;
    bind_udp_socket(socket, addr)
}

pub(super) fn network_socket_type_addrinfo_socktype(socket_type: NetworkSocketType) -> i32 {
    use dns_lookup::SockType;

    match socket_type {
        NetworkSocketType::Stream => SockType::Stream.into(),
        NetworkSocketType::Datagram => SockType::DGram.into(),
        #[cfg(unix)]
        NetworkSocketType::Seqpacket => sys::net::sock_seqpacket(),
    }
}

pub(super) fn network_addrinfo_error_detail(err: dns_lookup::LookupError) -> String {
    let io_error: std::io::Error = err.into();
    let detail = io_error.to_string();
    detail
        .strip_prefix("failed to lookup address information: ")
        .unwrap_or(&detail)
        .to_string()
}

pub(super) fn network_addrinfo_item_error_detail(err: std::io::Error) -> String {
    err.to_string()
}

pub(super) fn resolve_network_socket_addrs_raw(
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
    socket_type: NetworkSocketType,
) -> Result<Vec<SocketAddr>, String> {
    use dns_lookup::AddrInfoHints;

    let normalized_host = host.split('\0').next().unwrap_or_default();
    let normalized_service = service.split('\0').next().unwrap_or_default();
    let hints = AddrInfoHints {
        address: family.addrinfo_family(),
        socktype: network_socket_type_addrinfo_socktype(socket_type),
        ..AddrInfoHints::default()
    };
    let iter =
        dns_lookup::getaddrinfo(Some(normalized_host), Some(normalized_service), Some(hints))
            .map_err(network_addrinfo_error_detail)?;
    let mut addrs = Vec::new();
    for info in iter {
        let info = info.map_err(network_addrinfo_item_error_detail)?;
        addrs.push(info.sockaddr);
    }
    if addrs.is_empty() {
        Err("No address associated with hostname".to_string())
    } else {
        Ok(addrs)
    }
}

pub(super) fn resolve_network_socket_addrs(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
    socket_type: NetworkSocketType,
) -> Result<Vec<SocketAddr>, Flow> {
    let normalized_host = host.split('\0').next().unwrap_or_default();
    let normalized_service = service.split('\0').next().unwrap_or_default();
    eval.with_reclaim_suspended_for_os_wait("resolve_network_socket_addrs", |_| {
        resolve_network_socket_addrs_raw(host, service, family, socket_type)
    })
    .map_err(|detail| {
        signal(
            "error",
            vec![Value::string(format!(
                "{normalized_host}/{normalized_service} {detail}"
            ))],
        )
    })
}

pub(super) fn start_async_network_dns_lookup(
    host: String,
    service: String,
    family: NetworkProcessFamily,
    socket_type: NetworkSocketType,
    socket_options: Vec<NetworkSocketOptionSpec>,
    notifier: Option<WaitNotifier>,
) -> PendingDnsRequest {
    let (sender, receiver) = mpsc::channel();
    let ready = Arc::new(AtomicBool::new(false));
    if hostname_fails_without_dns_lookup(&host) {
        let _ = sender.send(Err("Name or service not known".to_string()));
        ready.store(true, Ordering::Release);
        return PendingDnsRequest {
            host,
            receiver,
            ready,
            socket_options,
        };
    }
    let thread_ready = Arc::clone(&ready);
    let thread_host = host.clone();
    std::thread::spawn(move || {
        let result = resolve_network_socket_addrs_raw(&thread_host, &service, family, socket_type);
        let _ = sender.send(result);
        thread_ready.store(true, Ordering::Release);
        if let Some(notifier) = notifier
            && let Err(error) = notifier.notify()
        {
            tracing::error!(%error, "failed to wake evaluator after asynchronous DNS lookup");
        }
    });
    PendingDnsRequest {
        host,
        receiver,
        ready,
        socket_options,
    }
}

pub(super) fn hostname_fails_without_dns_lookup(host: &str) -> bool {
    let host = host.split('\0').next().unwrap_or_default();
    if host.is_empty() || host.len() > 253 || host.chars().any(char::is_whitespace) {
        return true;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() {
        return false;
    }
    host.split('.').any(|label| {
        label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
    })
}

pub(super) fn nowait_tcp_immediate_addrs(
    host_value: Value,
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
) -> Option<Vec<SocketAddr>> {
    let port = parse_network_numeric_service_port(service)?;
    if host_value.is_nil()
        || host_value.as_bare_symbol_name() == Some("local")
        || host == "localhost"
    {
        let ip = family.loopback_host().parse::<IpAddr>().ok()?;
        return Some(vec![SocketAddr::new(ip, port)]);
    }
    let ip = host.parse::<IpAddr>().ok()?;
    let family_matches = !matches!(
        (family, ip),
        (NetworkProcessFamily::Ipv4, IpAddr::V6(_)) | (NetworkProcessFamily::Ipv6, IpAddr::V4(_))
    );
    family_matches.then_some(vec![SocketAddr::new(ip, port)])
}

pub(super) fn bind_udp_server_socket_host(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
    options: &[NetworkSocketOptionSpec],
) -> Result<UdpSocket, Flow> {
    let mut last_error = None;
    for addr in
        resolve_network_socket_addrs(eval, host, service, family, NetworkSocketType::Datagram)?
    {
        match bind_udp_server_socket(addr, options) {
            Ok(socket) => return Ok(socket),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        signal(
            LispCondition::FileError,
            vec![Value::string("Cannot bind datagram socket")],
        )
    }))
}

pub(super) fn connect_udp_socket_host(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
    options: &[NetworkSocketOptionSpec],
) -> Result<(UdpSocket, SocketAddr), Flow> {
    let mut last_error = None;
    for addr in
        resolve_network_socket_addrs(eval, host, service, family, NetworkSocketType::Datagram)?
    {
        match bind_udp_client_socket(addr, options) {
            Ok(socket) => return Ok((socket, addr)),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        signal(
            LispCondition::FileError,
            vec![Value::string("make datagram process failed")],
        )
    }))
}

pub(super) fn bind_tcp_listener_host(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
    backlog: i32,
    options: &[NetworkSocketOptionSpec],
) -> Result<TcpListener, Flow> {
    let mut last_error = None;
    for addr in
        resolve_network_socket_addrs(eval, host, service, family, NetworkSocketType::Stream)?
    {
        match bind_tcp_listener_socket(addr, backlog, options) {
            Ok(listener) => return Ok(listener),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        signal(
            LispCondition::FileError,
            vec![Value::string("Cannot bind server socket")],
        )
    }))
}

pub(super) fn connect_tcp_stream_host(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    host: &str,
    service: &str,
    family: NetworkProcessFamily,
    options: &[NetworkSocketOptionSpec],
    contact: Value,
) -> Result<TcpStream, Flow> {
    let mut last_error = None;
    for addr in
        resolve_network_socket_addrs(eval, host, service, family, NetworkSocketType::Stream)?
    {
        match connect_tcp_stream_socket(eval, addr, options, contact) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        signal(
            LispCondition::FileError,
            vec![Value::string("make client process failed")],
        )
    }))
}

#[cfg(unix)]
pub(super) fn bind_unix_listener_socket(
    path: &Path,
    backlog: i32,
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixListener, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
        .map_err(|err| network_socket_io_error("Cannot create server socket", err))?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .listen(backlog)
        .map_err(|err| network_socket_io_error("Cannot listen on server socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

#[cfg(unix)]
pub(super) fn connect_unix_stream_socket(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    path: &Path,
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixStream, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
        .map_err(|err| network_socket_io_error("Cannot create client socket", err))?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("make client process failed", err))?;
    eval.with_reclaim_suspended_for_os_wait("connect_unix_stream_socket", |_| {
        socket.connect(&sock_addr)
    })
    .map_err(|err| network_socket_io_error("make client process failed", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

#[cfg(unix)]
pub(super) fn start_nonblocking_unix_stream_socket(
    path: &Path,
    options: &[NetworkSocketOptionSpec],
) -> Result<Result<UnixStream, std::io::Error>, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
        .map_err(|err| network_socket_io_error("Cannot create client socket", err))?;
    apply_network_socket_options(&socket, options)?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("make client process failed", err))?;
    match socket.connect(&sock_addr) {
        Ok(()) => Ok(Ok(socket.into())),
        Err(err) if sys::net::connect_is_pending(&err) => Ok(Ok(socket.into())),
        Err(err) => Ok(Err(err)),
    }
}

#[cfg(unix)]
pub(super) fn bind_unix_seqpacket_listener_socket(
    path: &Path,
    backlog: i32,
    options: &[NetworkSocketOptionSpec],
    contact: Value,
) -> Result<Socket, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::SEQPACKET, None).map_err(|err| {
        #[cfg(target_os = "macos")]
        {
            network_socket_io_error_with_name("make server process failed", contact, err)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = contact;
            network_socket_io_error("Cannot create server socket", err)
        }
    })?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind server socket", err))?;
    socket
        .listen(backlog)
        .map_err(|err| network_socket_io_error("Cannot listen on server socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket)
}

#[cfg(unix)]
pub(super) fn connect_unix_seqpacket_socket(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    path: &Path,
    options: &[NetworkSocketOptionSpec],
    contact: Value,
) -> Result<Socket, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::SEQPACKET, None).map_err(|err| {
        #[cfg(target_os = "macos")]
        {
            network_socket_io_error_with_name("make client process failed", contact, err)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = contact;
            network_socket_io_error("Cannot create client socket", err)
        }
    })?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("make client process failed", err))?;
    eval.with_reclaim_suspended_for_os_wait("connect_unix_seqpacket_socket", |_| {
        socket.connect(&sock_addr)
    })
    .map_err(|err| network_socket_io_error("make client process failed", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket)
}

#[cfg(unix)]
pub(super) fn bind_unix_datagram_socket(
    path: &Path,
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixDatagram, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::DGRAM, None)
        .map_err(|err| network_socket_io_error("Cannot create datagram socket", err))?;
    apply_network_socket_options(&socket, options)?;
    let sock_addr = SockAddr::unix(path)
        .map_err(|err| network_socket_io_error("Cannot bind datagram socket", err))?;
    socket
        .bind(&sock_addr)
        .map_err(|err| network_socket_io_error("Cannot bind datagram socket", err))?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

#[cfg(unix)]
pub(super) fn unbound_unix_datagram_socket(
    options: &[NetworkSocketOptionSpec],
) -> Result<UnixDatagram, Flow> {
    let socket = Socket::new(Domain::UNIX, Type::DGRAM, None)
        .map_err(|err| network_socket_io_error("Cannot create datagram socket", err))?;
    apply_network_socket_options(&socket, options)?;
    socket
        .set_nonblocking(true)
        .map_err(|err| network_socket_io_error("set_nonblocking", err))?;
    Ok(socket.into())
}

use super::child_status::{
    ObservedProcess, Recording, STATUS_NOTIFY_STAMPED, STATUS_NOTIFY_WALKS, SweepableChild,
    UpdateStatusSite,
};
/// Crate-internal poller registration helpers for child pipe descriptors.
///
/// Kept off `pub trait SystemProcessExt` and routed through `PollRegistration`
/// so every registered descriptor carries `Arc<Poller>` and unregisters itself
/// on drop (soundness B5).
pub(crate) trait ChildPipePollerExt {
    #[cfg(unix)]
    fn register_child_stdout_with_poller(
        poller: &Arc<polling::Poller>,
        withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        stdout: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<
            ChildOutputReader,
        >,
        id: ProcessId,
    );
    #[cfg(not(unix))]
    fn register_child_stdout_with_poller(
        _poller: &Arc<polling::Poller>,
        _withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        _stdout: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<
            ChildOutputReader,
        >,
        _id: ProcessId,
    );
    fn unregister_child_stdout_from_poller(
        stdout: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<
            ChildOutputReader,
        >,
    );
    #[cfg(unix)]
    fn register_child_stdin_writable_with_poller(
        poller: &Arc<polling::Poller>,
        withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        stdin: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<std::fs::File>,
        id: ProcessId,
    );
    #[cfg(not(unix))]
    fn register_child_stdin_writable_with_poller(
        _poller: &Arc<polling::Poller>,
        _withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        _stdin: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<std::fs::File>,
        _id: ProcessId,
    );
    fn unregister_child_stdin_writable_from_poller(
        stdin: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<std::fs::File>,
    );
    /// GNU `deactivate_process` translated into the Rust ownership model:
    /// drop `proc`'s live I/O (every `PollRegistration` unregisters on drop).
    fn deactivate_process_io(proc: &mut Process);
}

impl ChildPipePollerExt for ProcessManager {
    #[cfg(unix)]
    fn register_child_stdout_with_poller(
        poller: &Arc<polling::Poller>,
        withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        stdout: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<
            ChildOutputReader,
        >,
        id: ProcessId,
    ) {
        use std::os::unix::io::AsRawFd;
        let _ = sys::set_fd_nonblocking(stdout.as_raw_fd());
        let _ = stdout.register_with_withhold(
            poller,
            withhold,
            id,
            polling::Event::readable(id as usize),
            polling::PollMode::Level,
        );
    }

    #[cfg(not(unix))]
    fn register_child_stdout_with_poller(
        _poller: &Arc<polling::Poller>,
        _withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        _stdout: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<
            ChildOutputReader,
        >,
        _id: ProcessId,
    ) {
        // GNU Emacs does not pass Windows subprocess pipe handles to Winsock
        // select.  Its w32 layer uses a reader thread plus event objects.  Until
        // Neomacs has the same backend, child pipe output is serviced by the
        // regular non-blocking wait pass instead of the socket poller.
    }

    fn unregister_child_stdout_from_poller(
        stdout: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<
            ChildOutputReader,
        >,
    ) {
        stdout.unregister();
    }

    #[cfg(unix)]
    fn register_child_stdin_writable_with_poller(
        poller: &Arc<polling::Poller>,
        withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        stdin: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<std::fs::File>,
        id: ProcessId,
    ) {
        use std::os::unix::io::AsRawFd;
        let _ = sys::set_fd_nonblocking(stdin.as_raw_fd());
        let _ = stdin.register_with_withhold(
            poller,
            withhold,
            id,
            polling::Event::writable(id as usize),
            polling::PollMode::Level,
        );
    }

    #[cfg(not(unix))]
    fn register_child_stdin_writable_with_poller(
        _poller: &Arc<polling::Poller>,
        _withhold: &Arc<neovm_eval::emacs_core::eval::data::process_state::SchedulerWithholdTable>,
        _stdin: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<std::fs::File>,
        _id: ProcessId,
    ) {
        // Windows subprocess stdin is not integrated into the poller yet.
    }

    fn unregister_child_stdin_writable_from_poller(
        stdin: &neovm_eval::emacs_core::eval::data::process_state::PollRegistration<std::fs::File>,
    ) {
        stdin.unregister();
    }

    fn deactivate_process_io(proc: &mut Process) {
        proc.clear_live_io();
        // GNU `deactivate_process` (`src/process.c:4820`) calls
        // `emacs_gnutls_deinit`, which lowers `GNUTLS_INITSTAGE` to
        // `GNUTLS_STAGE_CALLBACKS` (3) when `>= GNUTLS_STAGE_INIT` (4) and
        // leaves stage 0 unchanged.
        if i64::from(proc.gnutls_initstage) >= i64::from(GnutlsInitStage::Init) {
            proc.gnutls_initstage = GnutlsInitStage::Callbacks;
        }
        proc.gnutls_boot_parameters = Value::NIL;
    }
}

#[doc(hidden)]
pub trait SystemProcessExt {
    /// Register `source` for level-triggered readable events on `poller`.
    ///
    /// # Safety
    /// The caller must delete `source` from `poller` (via `poller.delete`)
    /// before closing or dropping the underlying descriptor, matching
    /// `polling::Poller::add_with_mode`'s safety contract.
    unsafe fn register_readable_source(
        poller: &polling::Poller,
        source: impl polling::AsSource,
        id: ProcessId,
    ) -> Result<(), String>;
    /// Register `source` for level-triggered writable events on `poller`.
    ///
    /// # Safety
    /// The caller must delete `source` from `poller` (via `poller.delete`)
    /// before closing or dropping the underlying descriptor, matching
    /// `polling::Poller::add_with_mode`'s safety contract.
    unsafe fn register_writable_source(
        poller: &polling::Poller,
        source: impl polling::AsSource,
        id: ProcessId,
    ) -> Result<(), String>;
    fn modify_poll_source(
        poller: &polling::Poller,
        source: impl polling::AsSource,
        event: polling::Event,
    ) -> Result<(), String>;
    /// Register a borrowed Unix fd for readable events on `poller`.
    ///
    /// # Safety
    /// The caller must delete `fd` from `poller` before closing or dropping
    /// the descriptor that `fd` borrows.
    #[cfg(unix)]
    unsafe fn register_readable_raw_fd(
        poller: &polling::Poller,
        fd: std::os::unix::io::BorrowedFd<'_>,
        id: ProcessId,
    ) -> Result<(), String>;
    /// Register a borrowed Unix fd for writable events on `poller`.
    ///
    /// # Safety
    /// The caller must delete `fd` from `poller` before closing or dropping
    /// the descriptor that `fd` borrows.
    #[cfg(unix)]
    unsafe fn register_writable_raw_fd(
        poller: &polling::Poller,
        fd: std::os::unix::io::BorrowedFd<'_>,
        id: ProcessId,
    ) -> Result<(), String>;
    #[cfg(unix)]
    fn modify_raw_fd_interest(
        poller: &polling::Poller,
        fd: std::os::unix::io::BorrowedFd<'_>,
        event: polling::Event,
    ) -> Result<(), String>;
    fn set_process_output_read_interest(&self, id: ProcessId, enabled: bool);
    fn unregister_process_poll_sources(proc: &Process);
    fn deactivate_terminal_process_io(&mut self, id: ProcessId);
    #[cfg(any(test, feature = "test-support"))]
    fn create_process(
        &mut self,
        name: String,
        buffer: Value,
        command: String,
        args: Vec<String>,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    #[cfg(any(test, feature = "test-support"))]
    fn create_process_lisp(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    fn create_process_lisp_resolved(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        executable: Option<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    #[cfg(any(test, feature = "test-support"))]
    fn create_process_with_kind(
        &mut self,
        name: String,
        buffer: Value,
        command: String,
        args: Vec<String>,
        kind: ProcessKindWithoutDevice,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    fn create_process_with_kind_lisp(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        kind: ProcessKindWithoutDevice,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    #[allow(clippy::too_many_arguments)]
    fn create_process_with_kind_lisp_resolved(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        kind: ProcessKindWithoutDevice,
        executable: Option<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    fn create_serial_process(
        &mut self,
        name: LispString,
        buffer: Value,
        port: sys::SerialPort,
        coding: ProcessCodingSystems,
    ) -> ProcessId;
    fn spawn_child(&mut self, id: ProcessId, use_pty: bool) -> Result<(), ProcessHostError>;
    fn spawn_child_with_environment(
        &mut self,
        id: ProcessId,
        use_pty: bool,
        child_environment: Option<super::super::environment::ChildEnvironment>,
    ) -> Result<ChildSpawnOutcome, ProcessHostError>;
    fn spawn_child_pipe(
        &mut self,
        id: ProcessId,
        child_environment: Option<&super::super::environment::ChildEnvironment>,
        env_overrides: &[(LispString, Option<LispString>)],
    ) -> Result<ChildSpawnOutcome, ProcessHostError>;
    #[cfg(unix)]
    fn spawn_child_pty(
        &mut self,
        id: ProcessId,
        child_environment: Option<&super::super::environment::ChildEnvironment>,
        env_overrides: &[(LispString, Option<LispString>)],
    ) -> Result<ChildSpawnOutcome, ProcessHostError>;
    fn check_child_status_change(&mut self, id: ProcessId) -> bool;
    fn deactivate_child_status_source(&mut self, id: ProcessId);
    fn poll_child_status_change(&mut self, id: ProcessId) -> Option<Value>;
    fn read_child_stdout_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead;
    fn read_serial_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead;
    fn read_pty_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead;
    fn read_network_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead;
    #[cfg(any(test, feature = "test-support"))]
    fn wait_for_process_events(&self, timeout: std::time::Duration) -> ProcessWaitEvents;
    fn has_wait_notification_backend(&self) -> bool;
    fn needs_periodic_process_poll(&self) -> bool;
    fn wait_notifier(&self) -> Option<WaitNotifier>;
    fn host_control_latch(&self) -> Arc<NotificationLatch>;
    #[cfg(any(test, feature = "test-support"))]
    fn before_next_backend_wait_for_test(
        &mut self,
        hook: impl FnOnce(BackendWaitEntry) + Send + 'static,
    );
    fn wait_for_backend_events(
        &self,
        timeout: std::time::Duration,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents>;
    #[cfg(unix)]
    fn unlink_owned_unix_listener_for_exit(&mut self, id: ProcessId);
    fn deactivate_network_process_io(&mut self, id: ProcessId);
    fn deactivate_stderr_pipe_process_io(&mut self, id: ProcessId);
    fn retire_pipe_process_at_read_eof(&mut self, id: ProcessId);
    fn retire_process_at_read_failure(&mut self, id: ProcessId);
    fn stop_pty_process_read_monitoring(&mut self, id: ProcessId);
    fn deactivate_pty_process_read_io(&mut self, id: ProcessId);
    fn kill_process(&mut self, id: ProcessId) -> bool;
    fn stamp_process_for_delete(&mut self, id: ProcessId) -> bool;
    fn delete_process(&mut self, id: ProcessId) -> bool;
    fn hangup_real_process_for_buffer_kill(&mut self, id: ProcessId) -> bool;
    fn reap_exited_process(&mut self, id: ProcessId);
    #[cfg(any(test, feature = "test-support"))]
    fn after_next_native_connect_writable_for_test(
        &mut self,
        id: ProcessId,
        callback: impl FnOnce(NativeConnectWritable) + Send + 'static,
    );
    #[cfg(any(test, feature = "test-support"))]
    fn observe_native_connect_writable_for_test(&self, events: &ProcessWaitEvents);
    #[cfg(any(test, feature = "test-support"))]
    fn wait_for_child_stdout_readable_for_test(
        &self,
        id: ProcessId,
        timeout: Duration,
    ) -> std::io::Result<()>;
    fn open_channel_for_module(&self, process: Value) -> Result<std::ffi::c_int, Flow>;
    fn send_input(&mut self, id: ProcessId, input: &LispString) -> Result<bool, Flow>;
    fn flush_process_write_queue(&mut self, id: ProcessId) -> Result<ProcessWriteFlush, Flow>;
    fn write_process_input_once(
        &mut self,
        id: ProcessId,
        bytes: &[u8],
    ) -> Result<ProcessWriteAttempt, Flow>;
    fn has_pending_tls_handshake(&self, id: ProcessId) -> bool;
    fn tls_handshake_process_ids(&self) -> Vec<ProcessId>;
    fn refresh_pending_tls_interest(&self, id: ProcessId) -> bool;
    fn suspend_tls_handshake_polling(&mut self, id: ProcessId) -> bool;
    fn resume_tls_handshake_polling(&mut self, id: ProcessId);
    fn set_tls_handshake_interest(&self, id: ProcessId, interest: Option<TlsHandshakeInterest>);
    fn register_socket_fd(&self, id: ProcessId) -> Result<(), String>;
    fn register_serial_read_fd(&self, id: ProcessId);
    fn register_socket_writable_fd(&self, id: ProcessId) -> Result<(), String>;
    fn update_tcp_client_contact(
        proc: &mut Process,
        remote_addr: SocketAddr,
        local_addr: Option<SocketAddr>,
    ) -> Result<(), Flow>;
    fn start_next_pending_network_connect(
        &mut self,
        id: ProcessId,
        addrs: Vec<SocketAddr>,
        options: &[NetworkSocketOptionSpec],
    ) -> Result<Option<i32>, Flow>;
    fn read_process_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead;
    #[cfg(any(test, feature = "test-support"))]
    fn read_process_output_without_decoding(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    ) -> Option<PendingProcessRun>;
    fn finish_process_run(
        &mut self,
        id: ProcessId,
        carryover: Vec<u8>,
        decoder: neovm_text::encoding::CodingDecoderState,
    );

    // Methods declared beside their state files (A3b-3).
    /// GNU `handle_child_signal`'s `FOR_EACH_PROCESS` arm (src/process.c:
    /// 7734-7763), run at a safe point instead of in the handler.
    ///
    /// The walk order is GNU's: `FOR_EACH_PROCESS` is
    /// `FOR_EACH_ALIST_VALUE (Vprocess_alist, ...)` (:343) and `make_process`
    /// conses onto the front (:953), so the alist is newest-first and a
    /// descending `ProcessId` reproduces it -- the same identity
    /// `list_processes` and `live_process_ids` already use (ledger 175 §3).
    /// Order does not change what is recorded, since each child is harvested
    /// independently; it is matched so that a future reader does not have to
    /// wonder.
    ///
    /// `check_child_status_change` is GNU's per-process body: the
    /// `child_status_changed` probe (:7742), the `delete_read_fd` on a
    /// terminal status (:7760, spelled here as unregistering the child's
    /// status source from the poller), and the `raw_status`/`raw_status_new`
    /// stamp (:7746-7747, spelled `pending_status`/`status_notify_pending`).
    /// The `site` argument is the whole point, and it is not used at run time.
    /// See [`WaitStatusNotifySite`](crate::emacs_core::wait::WaitStatusNotifySite):
    /// it has no public constructor, so this walk is reachable only from
    /// `wait.rs` -- `Context::maybe_quit` cannot spell the call.
    ///
    /// Returns only a COUNT, for the engagement counters.  **Which processes
    /// `status_notify` then visits is not this walk's answer to give**: it is
    /// GNU's per-process tick pair, read by
    /// [`ProcessManager::processes_with_unnotified_status_change`], because
    /// seven of GNU's eight `p->tick = ++process_tick;` sites are not this walk
    /// (see [`StatusChangeSite`]).  Returning the stamped ids is what made the
    /// visit set the SIGCHLD record's, which is the defect this shape closes.
    fn record_child_status_changes(
        &mut self,
        site: crate::emacs_core::wait::WaitStatusNotifySite,
    ) -> usize;
    /// GNU's `handle_child_signal` body for ONE child, run at an observation
    /// because this port has no SIGCHLD handler: the per-pid
    /// `child_status_changed` probe and the record, never the notification.
    fn reap_observed_child(&mut self, id: ProcessId);
    /// The ProcessId whose live child has OS pid PID, if this World owns it.
    /// `process-attributes` and a numeric `signal-process` start from an OS
    /// pid; GNU's handler reached the process by `p->pid`.
    fn process_with_os_pid(&self, pid: i64) -> Option<ProcessId>;
    /// GNU `p->tick = ++process_tick;` at `site`.
    ///
    /// The `site` argument is not used at run time; it exists so the call
    /// cannot be written without naming which of GNU's eight lines it is.
    /// GNU `p->update_tick = p->tick;` (src/process.c:7894 and :7935).
    fn mark_status_change_notified(&mut self, id: ProcessId);
    /// GNU `status_notify`'s visit set: `FOR_EACH_PROCESS` filtered by
    /// `p->tick != p->update_tick` (src/process.c:7887-7892).
    ///
    /// The order is GNU's alist order -- `FOR_EACH_PROCESS` is
    /// `FOR_EACH_ALIST_VALUE (Vprocess_alist, ...)` (:343) and `make_process`
    /// conses onto the front (:953), so the list is newest-first and a
    /// descending [`ProcessId`] reproduces it.  That order is Lisp-visible for
    /// a split `:stderr` pipe, which is created BEFORE the process that owns
    /// it and therefore notified AFTER it (ledger 54).
    fn processes_with_unnotified_status_change(&self) -> Vec<ProcessId>;
}

pub(super) trait SystemProcessInternalExt {
    fn apply_process_io_teardown(&mut self, id: ProcessId, teardown: ProcessIoTeardown);
    fn take_stderr_pipe_writer(
        &mut self,
        main_id: ProcessId,
        stderr_pipe_id: Option<ProcessId>,
    ) -> StderrPipeWriterTransfer<'_>;
    fn update_process_write_interest(&self, id: ProcessId, interest: ProcessWriteInterest);
    fn complete_pending_network_connect(
        &mut self,
        id: ProcessId,
        mode: SymbolMode,
    ) -> Result<PendingNetworkConnectCompletion, Flow>;
    fn complete_pending_dns_network_connect(
        &mut self,
        id: ProcessId,
    ) -> Result<PendingNetworkConnectCompletion, Flow>;
    fn create_accepted_network_client(
        &mut self,
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        spec: AcceptedNetworkClientSpec,
    ) -> ProcessId;
    fn accept_network_server_connections(
        &mut self,
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        id: ProcessId,
    ) -> Result<Vec<AcceptedNetworkConnection>, Flow>;
    /// GNU's `update_status` at `site`, then the read.
    ///
    /// Returns `None` for an id that names no process at all, live or
    /// retired -- the analogue of `get_process` having answered `nil` before
    /// any of these sites was reached.
    fn observe(&mut self, site: UpdateStatusSite, id: ProcessId) -> Option<ObservedProcess<'_>>;
}

/// Drop read interest for skipping adaptive-read channels for one wait.
///
/// The poller is level-triggered, so leaving a readable skipped fd
/// registered makes `poller.wait` return immediately and the service loop
/// spins. Child-status and write sources stay registered: GNU `FD_CLR`s
/// only the process channel (src/process.c:5701). A filter of `t` is
/// already out of the read set; restoring interest must not put it back.
///
/// These are free functions because [`ProcessManager`] lives in `neovm-eval`
/// and the poller registration lives on [`SystemProcessExt`].
pub(crate) fn suspend_skipping_adaptive_reads(processes: &ProcessManager) -> Vec<ProcessId> {
    let ids = processes.skipping_adaptive_read_ids();
    for &id in &ids {
        let accepts = processes.get(id).is_some_and(process_filter_accepts_output);
        if accepts {
            processes.set_process_output_read_interest(id, false);
        }
    }
    ids
}

/// Put suspended read fds back and clear the skip flags. GNU clears
/// `read_output_skip` before `pselect` returns, so the next pass reads
/// whatever arrived during the one shared delay (src/process.c:5702-5709).
pub(crate) fn restore_skipping_adaptive_reads(processes: &mut ProcessManager, ids: &[ProcessId]) {
    for &id in ids {
        let accepts = processes.get(id).is_some_and(process_filter_accepts_output);
        if accepts {
            processes.set_process_output_read_interest(id, true);
        }
    }
    processes.clear_adaptive_read_skips(ids);
}

impl SystemProcessExt for ProcessManager {
    unsafe fn register_readable_source(
        poller: &polling::Poller,
        source: impl polling::AsSource,
        id: ProcessId,
    ) -> Result<(), String> {
        // SAFETY: `source` is a live `AsSource` and the caller guarantees it
        // will be deleted from `poller` before being closed or dropped.
        unsafe {
            poller
                .add_with_mode(
                    &source.source(),
                    polling::Event::readable(id as usize),
                    polling::PollMode::Level,
                )
                .map_err(|e| format!("Failed to register socket: {e}"))
        }
    }

    unsafe fn register_writable_source(
        poller: &polling::Poller,
        source: impl polling::AsSource,
        id: ProcessId,
    ) -> Result<(), String> {
        // SAFETY: `source` is a live `AsSource` and the caller guarantees it
        // will be deleted from `poller` before being closed or dropped.
        unsafe {
            poller
                .add_with_mode(
                    &source.source(),
                    polling::Event::writable(id as usize),
                    polling::PollMode::Level,
                )
                .map_err(|e| format!("Failed to register socket: {e}"))
        }
    }

    fn modify_poll_source(
        poller: &polling::Poller,
        source: impl polling::AsSource,
        event: polling::Event,
    ) -> Result<(), String> {
        poller
            .modify_with_mode(source, event, polling::PollMode::Level)
            .map_err(|e| format!("Failed to modify process fd interest: {e}"))
    }

    #[cfg(unix)]
    unsafe fn register_readable_raw_fd(
        poller: &polling::Poller,
        fd: std::os::unix::io::BorrowedFd<'_>,
        id: ProcessId,
    ) -> Result<(), String> {
        // SAFETY: forwarded from `register_readable_raw_fd`'s caller contract.
        unsafe { Self::register_readable_source(poller, fd, id) }
    }

    #[cfg(unix)]
    unsafe fn register_writable_raw_fd(
        poller: &polling::Poller,
        fd: std::os::unix::io::BorrowedFd<'_>,
        id: ProcessId,
    ) -> Result<(), String> {
        // SAFETY: forwarded from `register_writable_raw_fd`'s caller contract.
        unsafe { Self::register_writable_source(poller, fd, id) }
    }

    #[cfg(unix)]
    fn modify_raw_fd_interest(
        poller: &polling::Poller,
        fd: std::os::unix::io::BorrowedFd<'_>,
        event: polling::Event,
    ) -> Result<(), String> {
        Self::modify_poll_source(poller, fd, event)
    }

    /// Mirror GNU `set_process_filter_masks`: Lisp filter `t` removes only the
    /// process's read interest, leaving child-status and write sources active.
    /// Resuming the filter restores read interest without consuming bytes that
    /// accumulated while suspended.
    fn set_process_output_read_interest(&self, id: ProcessId, enabled: bool) {
        let Some(poller) = self.wait_backend.poller_arc() else {
            return;
        };
        let Some(proc) = self.get(id) else {
            return;
        };

        // EOF/EIO removed this PTY from the read set independently of its
        // filter. A filter change must not rearm a drain-only descriptor.
        // Nor may anything rearm a stopped connection: GNU adds a read
        // descriptor only while `p->command' is not t (src/process.c:1393-1397,
        // :3751, :6166) and `continue-process' clears it first.
        // A wait of a thread the process's read lock excludes saw it ready and
        // withheld it (see `ProcessIdState::lock_withheld_reads`); only a wait
        // that the lock admits puts it back.
        let withheld = self.read_withheld_for_lock(id);
        let enabled = enabled
            && !withheld
            && !process_stopped_for_io(proc)
            && proc
                .live_io()
                .pty_reader()
                .is_none_or(PtyOutputReader::is_monitored);

        if self.refresh_pending_tls_interest(id) {
            return;
        }

        if let Some(stdout) = proc.live_io().child_stdout() {
            if enabled {
                Self::register_child_stdout_with_poller(
                    &poller,
                    self.scheduler_withhold_table(),
                    stdout,
                    id,
                );
            } else {
                Self::unregister_child_stdout_from_poller(stdout);
            }
            return;
        }
        // GNU's `compute_write_mask` skips another thread's descriptors too
        // (src/process.c:665-676).
        let wants_write = !withheld
            && proc.input_disposition == ProcessInputDisposition::Connected
            && (proc.live_io().pending_network_connect().is_some() || !proc.write_queue.is_nil());
        let event = match (enabled, wants_write) {
            (true, true) => Some(polling::Event::all(id as usize)),
            (true, false) => Some(polling::Event::readable(id as usize)),
            (false, true) => Some(polling::Event::writable(id as usize)),
            (false, false) => None,
        };
        let withhold = self.scheduler_withhold_table();

        if let Some(tls) = proc.live_io().tls_stream() {
            match event {
                Some(event) => {
                    if tls
                        .modify(&poller, event, polling::PollMode::Level)
                        .is_err()
                    {
                        let _ = tls.register_with_withhold(
                            &poller,
                            withhold,
                            id,
                            event,
                            polling::PollMode::Level,
                        );
                    }
                }
                None => tls.unregister(),
            }
            return;
        }
        if let Some(socket) = proc.live_io().network_socket() {
            match event {
                Some(event) => {
                    let event = if socket.is_listener() {
                        polling::Event::readable(id as usize)
                    } else {
                        event
                    };
                    if socket
                        .modify(&poller, event, polling::PollMode::Level)
                        .is_err()
                    {
                        let _ = socket.register_with_withhold(
                            &poller,
                            withhold,
                            id,
                            event,
                            polling::PollMode::Level,
                        );
                    }
                }
                None => socket.unregister(),
            }
            return;
        }
        if let Some(port) = proc.live_io().serial_port() {
            match event {
                Some(event) => {
                    if port
                        .modify(&poller, event, polling::PollMode::Level)
                        .is_err()
                    {
                        let _ = port.register_with_withhold(
                            &poller,
                            withhold,
                            id,
                            event,
                            polling::PollMode::Level,
                        );
                    }
                }
                None => port.unregister(),
            }
            return;
        }
        #[cfg(unix)]
        if let Some(master) = proc.live_io().pty_master() {
            match event {
                Some(event) => {
                    if master
                        .modify(&poller, event, polling::PollMode::Level)
                        .is_err()
                    {
                        let _ = master.register_with_withhold(
                            &poller,
                            withhold,
                            id,
                            event,
                            polling::PollMode::Level,
                        );
                    }
                }
                None => master.unregister(),
            }
        }
    }

    fn unregister_process_poll_sources(proc: &Process) {
        if let Some(stdout) = proc.live_io().child_stdout() {
            stdout.unregister();
        }
        if let Some(stdin) = proc.live_io().child().stdin() {
            stdin.unregister();
        }
        if let Some(status_source) = proc.live_io().child_status_source() {
            status_source.unregister();
        }
        if let Some(tls) = proc.live_io().tls_stream() {
            tls.unregister();
        }
        if let Some(socket) = proc.live_io().network_socket() {
            socket.unregister();
        }
        if let Some(port) = proc.live_io().serial_port() {
            port.unregister();
        }
        if let Some(master) = proc.live_io().pty_master() {
            master.unregister();
        }
    }

    /// GNU `deactivate_process` translated into the Rust ownership model.
    ///
    /// Every poll-registered descriptor inside `LiveProcessIo` is wrapped in
    /// `PollRegistration` and unregisters on drop. Durable Lisp identity,
    /// status, callbacks, and captured output remain on `Process`.
    fn deactivate_terminal_process_io(&mut self, id: ProcessId) {
        if let Some(proc) = self.get_mut(id) {
            Self::deactivate_process_io(proc);
        }
        self.deactivate_process_fd_wait(id);
    }

    /// Create a new process record.  Returns the process id.
    #[cfg(any(test, feature = "test-support"))]
    fn create_process(
        &mut self,
        name: String,
        buffer: Value,
        command: String,
        args: Vec<String>,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        self.create_process_lisp(
            LispString::from_utf8(&name),
            buffer,
            LispString::from_utf8(&command),
            args.into_iter()
                .map(|arg| LispString::from_utf8(&arg))
                .collect(),
            coding,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    fn create_process_lisp(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        self.create_process_with_kind_lisp(
            name,
            buffer,
            command,
            args,
            ProcessKindWithoutDevice::Real,
            coding,
        )
    }

    fn create_process_lisp_resolved(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        executable: Option<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        self.create_process_with_kind_lisp_resolved(
            name,
            buffer,
            command,
            args,
            ProcessKindWithoutDevice::Real,
            executable,
            coding,
        )
    }

    /// Create a new process record with an explicit process kind.
    #[cfg(any(test, feature = "test-support"))]
    fn create_process_with_kind(
        &mut self,
        name: String,
        buffer: Value,
        command: String,
        args: Vec<String>,
        kind: ProcessKindWithoutDevice,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        self.create_process_with_kind_lisp(
            LispString::from_utf8(&name),
            buffer,
            LispString::from_utf8(&command),
            args.into_iter()
                .map(|arg| LispString::from_utf8(&arg))
                .collect(),
            kind,
            coding,
        )
    }

    fn create_process_with_kind_lisp(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        kind: ProcessKindWithoutDevice,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        self.create_process_with_kind_lisp_resolved(name, buffer, command, args, kind, None, coding)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_process_with_kind_lisp_resolved(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        kind: ProcessKindWithoutDevice,
        executable: Option<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        self.create_process_record(name, buffer, command, args, kind.into(), executable, coding)
    }

    /// GNU `Fmake_serial_process`'s record, which cannot exist without the
    /// device `serial_open` returned (src/process.c:3207-3217: `make_process`,
    /// then `serial_open`, then `p->infd = fd; p->outfd = fd`, with the whole thing
    /// under `record_unwind_protect (remove_process, proc)`).
    ///
    /// Taking the [`sys::SerialPort`] by value is the whole point: there is no
    /// other way to reach `ProcessKind::Serial`, and there is no other way to
    /// obtain a `SerialPort` than to have opened one.
    fn create_serial_process(
        &mut self,
        name: LispString,
        buffer: Value,
        port: sys::SerialPort,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        let id = self.create_process_record(
            name,
            buffer,
            LispString::from_utf8("serial"),
            Vec::new(),
            ProcessKind::Serial,
            None,
            coding,
        );
        if let Some(proc) = self.get_mut(id) {
            proc.live_io_mut().set_serial_port(Some(port));
            // GNU's `Fmake_serial_process` stores `open`, not `run`
            // (`process-status` on a live serial port is `open`, measured).
            proc.status = ProcessStatusSymbol::Open.value();
        }
        id
    }

    /// Spawn an OS child process for a tracked process record.
    ///
    /// When `use_pty` is true (and on Unix), the child is attached to a
    /// pseudo-terminal (opened via `portable-pty`, spawned via
    /// `ChildCommand::into_forking_command`). Otherwise the pipe-based
    /// `ChildCommand` path is used.
    fn spawn_child(&mut self, id: ProcessId, use_pty: bool) -> Result<(), ProcessHostError> {
        self.spawn_child_with_environment(id, use_pty, None)
            .map(|_| ())
    }

    fn spawn_child_with_environment(
        &mut self,
        id: ProcessId,
        use_pty: bool,
        child_environment: Option<super::super::environment::ChildEnvironment>,
    ) -> Result<ChildSpawnOutcome, ProcessHostError> {
        let proc = self
            .get_mut(id)
            .ok_or(ProcessHostError::Internal("Process not found"))?;

        if proc.live_io().child().has_child() {
            return Ok(ChildSpawnOutcome::Spawned); // Already spawned
        }

        // Don't spawn non-real processes
        if proc.kind != ProcessKind::Real {
            return Ok(ChildSpawnOutcome::Spawned);
        }

        let Some(argv) = process_spawn_lisp_argv(proc) else {
            return Ok(ChildSpawnOutcome::Spawned); // No program to run
        };
        if argv.is_empty()
            || argv[0].as_bytes().is_empty()
            || env_var_name_bytes_eq(argv[0].as_bytes(), b"nil")
        {
            return Ok(ChildSpawnOutcome::Spawned);
        }

        // Collect env overrides into a temporary Vec so we don't borrow
        // `self` across the mutable `proc` borrow below.
        let env_overrides: Vec<(LispString, Option<LispString>)> = self
            .env_overrides
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        // PTY path (Unix only).
        #[cfg(unix)]
        if use_pty {
            return self.spawn_child_pty(id, child_environment.as_ref(), &env_overrides);
        }

        // Pipe path (all platforms, or when use_pty is false).
        self.spawn_child_pipe(id, child_environment.as_ref(), &env_overrides)
    }

    /// Pipe-based child spawn (traditional stdin/stdout/stderr pipes).
    fn spawn_child_pipe(
        &mut self,
        id: ProcessId,
        child_environment: Option<&super::super::environment::ChildEnvironment>,
        env_overrides: &[(LispString, Option<LispString>)],
    ) -> Result<ChildSpawnOutcome, ProcessHostError> {
        let proc = self
            .get(id)
            .ok_or(ProcessHostError::Internal("Process not found"))?;

        let Some(argv) = process_spawn_lisp_argv(proc) else {
            return Ok(ChildSpawnOutcome::Spawned);
        };
        if argv.is_empty() {
            return Ok(ChildSpawnOutcome::Spawned);
        }

        // GNU's `create_process` sends stdout and stderr to one pipe unless
        // `:stderr` names a separate pipe-process.  Preserve that OS-level
        // topology: a shared pipe keeps stdout/stderr write ordering and, more
        // importantly, keeps a live reader so a child writing stderr cannot
        // die from SIGPIPE.
        let requested_stderr_pipe_id = process_value_to_id(&proc.stderrproc);
        let default_directory = proc.default_directory.clone();
        let readmax = proc.readmax;
        let _ = proc;
        let mut stderr_transfer = self.take_stderr_pipe_writer(id, requested_stderr_pipe_id);

        let argv_os = argv
            .iter()
            .map(lisp_string_to_os_string)
            .collect::<Vec<OsString>>();

        let mut cmd = crate::emacs_core::callproc::new_child_command(&argv_os[0]);
        cmd.args(&argv_os[1..]);
        cmd.stdin(ChildStdio::Piped);
        let shared_output_reader = if let Some(writer) = stderr_transfer.writer() {
            let child_writer = writer.try_clone().map_err(|error| {
                ProcessHostError::file("Failed to duplicate stderr pipe", &error)
            })?;
            cmd.stdout(ChildStdio::Piped);
            cmd.stderr(child_writer);
            None
        } else {
            let (reader, writer) = os_pipe::pipe().map_err(|error| {
                ProcessHostError::file("Failed to create child output pipe", &error)
            })?;
            // GNU enlarges the child's stdout pipe before forking it.
            enlarge_child_output_pipe(&reader, readmax);
            let stderr_writer = writer.try_clone().map_err(|error| {
                ProcessHostError::file("Failed to duplicate child output pipe", &error)
            })?;
            cmd.stdout(writer);
            cmd.stderr(stderr_writer);
            Some(reader)
        };
        if let Some(dir) = &default_directory {
            cmd.current_dir(dir);
        }

        if let Some(environment) = child_environment {
            environment.apply_to_child_command(&mut cmd);
        }

        for (key, val) in env_overrides {
            let key_str = lisp_string_to_os_string(key);
            match val {
                Some(v) => {
                    let v_str = lisp_string_to_os_string(v);
                    cmd.env(&key_str, &v_str);
                }
                None => {
                    cmd.env_remove(&key_str);
                }
            }
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                if let Some(proc) = stderr_transfer.processes.get_mut(id) {
                    proc.status = process_status_exit_value(1);
                }
                return Err(ProcessHostError::child_setup(&error));
            }
        };
        stderr_transfer.commit();

        // GNU records the child's real OS pid (create_process sets
        // p->pid = pid). `std::process::Child::id` exposes it as a `u32`.
        let os_pid = Some(child.id());
        let child_status_source = os_pid.and_then(ChildStatusSource::open);

        let stdout = match shared_output_reader {
            Some(reader) => Some(ChildOutputReader::Shared(reader)),
            // A separate `:stderr` leaves stdout on the pipe `Command::spawn`
            // created; enlarge it here, where its read end first exists.
            None => child.stdout.take().map(|stdout| {
                enlarge_child_output_pipe(&stdout, readmax);
                ChildOutputReader::Stdout(stdout)
            }),
        };

        if let Some(proc) = stderr_transfer.processes.get_mut(id) {
            proc.live_io_mut().set_child_stdout(stdout);
            proc.os_pid = os_pid;
            proc.live_io_mut()
                .set_child_status_source(child_status_source);
            proc.live_io_mut()
                .set_child(ChildOwnership::of_pipe_child(child));
            proc.status = process_status_run_value();
            // Pipe-mode processes don't have a real TTY.
            proc.tty_name = Value::NIL;
            proc.tty_stdin = false;
            proc.tty_stdout = false;
            proc.tty_stderr = false;
        }

        // Register stdout and pidfd with the poller via `PollRegistration` now
        // that `proc.live_io` owns them.
        if let Some(poller) = stderr_transfer.wait_backend.poller_arc()
            && let Some(proc) = stderr_transfer.processes.get(id)
        {
            let withhold = stderr_transfer.processes.scheduler_withhold_table();
            if process_filter_accepts_output(proc)
                && let Some(stdout) = proc.live_io().child_stdout()
            {
                Self::register_child_stdout_with_poller(&poller, withhold, stdout, id);
            }
            if let Some(status_source) = proc.live_io().child_status_source() {
                // Child-status pidfds report process exit/stop notifications
                // (GNU `status_notify`, src/process.c:7873), which are NOT
                // subject to per-process thread locks. Keep them outside
                // `SchedulerWithholdTable` with a distinct event key so
                // withholding a locked process's stdout never masks exit status.
                let _ = status_source.register(
                    &poller,
                    polling::Event::readable(
                        neovm_eval::emacs_core::eval::data::process_state::child_status_event_key(
                            id,
                        ),
                    ),
                    polling::PollMode::Level,
                );
            }
        }

        Ok(ChildSpawnOutcome::Spawned)
    }

    /// PTY-based child spawn: allocates the master/slave pair via `portable-pty`
    /// and spawns the child via `ChildCommand::into_forking_command` +
    /// `sys::establish_pty_controlling_terminal`.
    ///
    /// The child is attached to a pseudo-terminal. The master side provides
    /// a single combined I/O stream (PTY merges stdout and stderr) — UNLESS a
    /// separate stderr pipe-process is requested (`make-process :stderr`), in
    /// which case stdout stays on the PTY but stderr is routed to a dedicated
    /// pipe, exactly as GNU's `create_process` wires `forkin`/`forkout` to the
    /// pty and `forkerr` to the stderr pipe-process independently.
    #[cfg(unix)]
    fn spawn_child_pty(
        &mut self,
        id: ProcessId,
        child_environment: Option<&super::super::environment::ChildEnvironment>,
        env_overrides: &[(LispString, Option<LispString>)],
    ) -> Result<ChildSpawnOutcome, ProcessHostError> {
        let proc = self
            .get_mut(id)
            .ok_or(ProcessHostError::Internal("Process not found"))?;

        let rows = proc.window_rows.unwrap_or(24) as u16;
        let cols = proc.window_cols.unwrap_or(80) as u16;
        let requested_stderr_pipe_id = process_value_to_id(&proc.stderrproc);
        let default_directory = proc.default_directory.clone();
        let argv = process_spawn_lisp_argv(proc);
        // Release the `proc` borrow: the rest of this function reads other
        // process records (the stderr pipe-process) and re-borrows `id`.
        let _ = proc;

        // A separate stderr pipe-process (make-process :stderr) is wired here as
        // GNU does: stdout uses the PTY, stderr uses an independent pipe.  When
        // none is requested the PTY merges stdout and stderr as before.
        let mut stderr_transfer = self.take_stderr_pipe_writer(id, requested_stderr_pipe_id);

        let pty_system = portable_pty::native_pty_system();
        let pty_size = portable_pty::PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pty_pair = match pty_system.openpty(pty_size) {
            Ok(pair) => pair,
            Err(_) => return Err(ProcessHostError::Internal("Failed to create PTY")),
        };

        let Some(argv) = argv else {
            return Ok(ChildSpawnOutcome::Spawned);
        };
        if argv.is_empty() {
            return Ok(ChildSpawnOutcome::Spawned);
        }

        let argv_os = argv
            .iter()
            .map(lisp_string_to_os_string)
            .collect::<Vec<OsString>>();

        // Obtain the TTY name from the master (which knows the slave path).
        let tty_name_path = pty_pair.master.tty_name();
        let tty_name = tty_name_path
            .as_ref()
            .map(|p| Value::heap_string(os_str_to_lisp_string(p.as_os_str())))
            .unwrap_or(Value::NIL);

        // Close the parent's slave fd BEFORE spawning the child.
        //
        // GNU Emacs closes `pty_tty` in the parent immediately after `vfork`
        // (`src/process.c:2313`) BEFORE waiting on `READ_FROM_EXEC_MONITOR`
        // (`:2332`). Rust's `std::process::Command::spawn()` waits on its
        // internal exec-error pipe until `execve` completes in the child.
        // Keeping `pty_pair.slave` open across `cmd.spawn()` lets a fast child
        // (e.g. `echo hello-token`) write output and exit before the parent
        // drops `pty_pair.slave`; closing that last slave fd while unread bytes
        // sit in the PTY output queue enters Darwin XNU `ptsclose()` ->
        // `ttywait()`, self-deadlocking the parent for ~600 ms until Darwin's
        // drain timeout discards the bytes.
        //
        // Because the child opens `tty_path` by name inside `pre_exec`
        // (`sys::establish_pty_controlling_terminal`, which also applies GNU's
        // `child_setup_tty` termios and `TIOCSWINSZ` before `execve` completes,
        // matching `src/callproc.c:1649-1650`), dropping `pty_pair.slave` here
        // closes it while 0 bytes are queued (~0.01 ms) and guarantees the
        // parent holds no slave fd across `cmd.spawn()`.
        drop(pty_pair.slave);

        // GNU's `emacs_perror` names the program that could not be exec'd;
        // retain it for the `ExecFailed` diagnostic path below.
        let program_os = argv_os[0].clone();
        let mut outcome = ChildSpawnOutcome::Spawned;

        // Spawn every Unix PTY child (both plain PTY and separate `:stderr`
        // pipe) via `ChildCommand::into_forking_command` +
        // `sys::establish_pty_controlling_terminal`, rather than
        // `portable_pty`'s `spawn_command`: `portable_pty` resets
        // SIGHUP/SIGTERM/SIGALRM to SIG_DFL, leaves SIGPROF ignored, and
        // allocates in `close_random_fds` inside `pre_exec`.  Routing both
        // through `into_forking_command` gives every PTY child GNU's exact
        // `emacs_spawn` signal dispositions and empty mask
        // (`src/callproc.c:1624-1647`, `src/keyboard.c:13277`), and merges
        // stderr onto the PTY slave when no separate `:stderr` pipe exists.
        let separate_stderr = stderr_transfer.pipe_id().is_some();
        let Some(tty_path) = tty_name_path.clone() else {
            return Err(ProcessHostError::Internal(
                "PTY has no tty name for PTY spawn",
            ));
        };
        let mut cmd = crate::emacs_core::callproc::new_child_command(&argv_os[0]);
        cmd.args(&argv_os[1..]);
        if separate_stderr {
            let child_writer = stderr_transfer
                .writer()
                .expect("a transferred stderr pipe id always has its writer")
                .try_clone()
                .map_err(|error| {
                    ProcessHostError::file("Failed to duplicate stderr pipe", &error)
                })?;
            cmd.stderr(child_writer);
        }
        if let Some(dir) = &default_directory {
            cmd.current_dir(dir);
        }
        if let Some(environment) = child_environment {
            environment.apply_to_child_command(&mut cmd);
        }
        for (key, val) in env_overrides {
            let key_str = lisp_string_to_os_string(key);
            match val {
                Some(v) => {
                    cmd.env(&key_str, lisp_string_to_os_string(v));
                }
                None => {
                    cmd.env_remove(&key_str);
                }
            }
        }
        // A pty child needs post-fork setup `posix_spawn` cannot express, so
        // take the forking `Command` (GNU likewise falls back to `vfork` for
        // pty children).  It already carries `isolate_child_command`'s
        // `pre_exec` (`setsid`, GNU child-default signal dispositions, empty
        // signal mask).  Chain a second `pre_exec` that opens the PTY slave by
        // path, makes it the controlling terminal, and dup2s it onto fds 0/1
        // (plus fd 2 when `merge_stderr` is true; otherwise leaving fd 2 on
        // the separate stderr pipe).
        let mut cmd = cmd
            .into_forking_command()
            .map_err(|_| ProcessHostError::Internal("Failed to prepare the PTY child command"))?;
        let tty_cstr = match std::ffi::CString::new(tty_path.as_os_str().as_bytes()) {
            Ok(path) => path,
            Err(_) => {
                return Err(ProcessHostError::Internal(
                    "PTY tty name contains an interior NUL",
                ));
            }
        };
        let merge_stderr = !separate_stderr;
        // SAFETY: `pre_exec` runs in the forked child before exec; the closure
        // calls only `sys::establish_pty_controlling_terminal`, which is itself
        // restricted to async-signal-safe syscalls for exactly this context.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(move || {
                sys::establish_pty_controlling_terminal(&tty_cstr, merge_stderr, rows, cols)
            });
        }

        match cmd.spawn() {
            Ok(child) => {
                let child = SpawnedChild::from_std(child);
                if separate_stderr {
                    stderr_transfer.commit();
                }
                // GNU records the child's real OS pid (create_process sets p->pid).
                let os_pid = Some(child.id());
                let child_status_source = os_pid.and_then(ChildStatusSource::open);
                if let Some(proc) = stderr_transfer.processes.get_mut(id) {
                    proc.os_pid = os_pid;
                    proc.live_io_mut()
                        .set_child_status_source(child_status_source);
                    proc.live_io_mut()
                        .set_child(ChildOwnership::of_pipe_child(child));
                }
                if let Some(poller) = stderr_transfer.wait_backend.poller_arc()
                    && let Some(status_source) = stderr_transfer
                        .processes
                        .get(id)
                        .and_then(|proc| proc.live_io().child_status_source())
                {
                    let _ = status_source.register(
                        &poller,
                        polling::Event::readable(
                            neovm_eval::emacs_core::eval::data::process_state::child_status_event_key(
                                id,
                            ),
                        ),
                        polling::PollMode::Level,
                    );
                }
            }
            Err(error) => {
                if separate_stderr {
                    return Err(ProcessHostError::child_setup(&error));
                }
                // The exec failed.  GNU's forked child is still alive at this
                // point and writes `emacs_perror`'s line to its own STDERR --
                // which here IS the pty -- before `_exit`ing
                // (src/callproc.c:1206-1216).  There is no child to do it, so
                // the parent writes the same bytes to the same tty, and the
                // PTY master below is installed exactly as for a successful
                // spawn: the reader finds the diagnostic and then EOF, and the
                // caller supplies GNU's exit status.
                let errno = error.raw_os_error().unwrap_or(libc::ENOENT);
                write_exec_failure_diagnostic_to_tty(&tty_path, &program_os, errno);
                outcome = ChildSpawnOutcome::ExecFailed(errno);
            }
        }

        let pty_read = pty_pair
            .master
            .try_clone_reader()
            .map_err(|_| ProcessHostError::Internal("Failed to clone PTY reader"))?;
        let pty_write = pty_pair
            .master
            .take_writer()
            .map_err(|_| ProcessHostError::Internal("Failed to take PTY writer"))?;

        if let Some(master_fd) = pty_pair.master.as_raw_fd() {
            // Set non-blocking on the master fd.
            let _ = sys::set_fd_nonblocking(master_fd);
        }

        let stderr_is_pty = stderr_transfer.pipe_id().is_none();
        if let Some(proc) = stderr_transfer.processes.get_mut(id) {
            proc.live_io_mut().set_pty_master(Some(pty_pair.master));
            proc.set_pty_reader(Some(PtyOutputReader::new(pty_read)));
            proc.set_pty_writer(Some(Box::new(pty_write)));
            proc.status = process_status_run_value();
            proc.tty_name = tty_name;
            proc.tty_stdin = true;
            proc.tty_stdout = true;
            // stderr is tty-backed only when it shares the PTY; with a separate
            // stderr pipe-process it is not (GNU's `Fprocess_tty_name` returns
            // nil for the stderr stream when `p->stderrproc` is set).
            proc.tty_stderr = stderr_is_pty;
        }
        // Register the PTY master fd with the poller via `PollRegistration` now
        // that `proc.live_io` owns it.
        if let Some(poller) = stderr_transfer.wait_backend.poller_arc()
            && let Some(proc) = stderr_transfer.processes.get(id)
            && process_filter_accepts_output(proc)
            && let Some(master) = proc.live_io().pty_master()
        {
            let _ = master.register_with_withhold(
                &poller,
                stderr_transfer.processes.scheduler_withhold_table(),
                id,
                polling::Event::readable(id as usize),
                polling::PollMode::Level,
            );
        }

        Ok(outcome)
    }

    fn reap_observed_child(&mut self, id: ProcessId) {
        // GNU's handler runs at SIGCHLD delivery; a port without a walk-capable
        // handler can only latch the delivery, so reap only after one. An
        // observation before the delivery sees the stale status, exactly as
        // GNU's observation does, which is what keeps a caller's await loop
        // entering its wait (ledger 180's sentinel-in-the-let shape).
        if !crate::emacs_core::os_signal::child_signal_seen() {
            return;
        }
        if self
            .get(id)
            .is_some_and(|proc| SweepableChild::of(id, proc).is_some())
        {
            self.check_child_status_change(id);
        }
    }

    fn process_with_os_pid(&self, pid: i64) -> Option<ProcessId> {
        let pid = u32::try_from(pid).ok()?;
        self.process_map().iter().find_map(|(id, proc)| {
            (proc.live_io().child().pid_if_unreaped() == Some(pid)).then_some(*id)
        })
    }

    /// Poll one child-status transition and stage it for sentinel delivery.
    /// Returns true when the kernel reported stop, continue, exit, or signal.
    fn check_child_status_change(&mut self, id: ProcessId) -> bool {
        let Some(status) = self.poll_child_status_change(id) else {
            return false;
        };
        if process_status_is_terminal_for_notify(&status) {
            self.deactivate_child_status_source(id);
        }
        self.set_child_status_pending(id, status);
        true
    }

    fn deactivate_child_status_source(&mut self, id: ProcessId) {
        if let Some(proc) = self.get_mut(id) {
            // `PollRegistration<ChildStatusSource>` unregisters on drop.
            proc.live_io_mut().set_child_status_source(None);
        }
    }

    fn poll_child_status_change(&mut self, id: ProcessId) -> Option<Value> {
        let proc = self.get_mut(id)?;

        // GNU keeps waiting on a stopped child so WCONTINUED (or a terminal
        // signal delivered while stopped) remains observable.  Only one
        // delivered transition may await sentinel publication at a time.
        let can_change_again = matches!(
            ProcessStatusSymbol::from_status_value(proc.status),
            Some(ProcessStatusSymbol::Run | ProcessStatusSymbol::Stop)
        );
        if proc.status_notify_pending || !can_change_again {
            return None;
        }

        // GNU's `child_status_changed (p->pid, &status, WUNTRACED |
        // WCONTINUED)` (src/process.c:7742).  `SpawnedChild.stdin` is wrapped
        // in `PollRegistration<File>`, so reaping unregisters `stdin` on drop.
        match proc.live_io_mut().child_mut().poll_status() {
            ChildStatusChange::NoChange | ChildStatusChange::Gone => None,
            ChildStatusChange::StillOurs(status) | ChildStatusChange::Reaped(status) => {
                Some(status)
            }
        }
    }

    /// Read available output from a child process's stdout.
    /// Returns the data read (may be empty if nothing available).
    fn read_child_stdout_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead {
        let Some((proc, scratch)) = self.process_and_read_scratch_mut(id) else {
            return ProcessBytesRead::NoSource;
        };
        let read_len = process_read_buffer_len(proc);

        // Use non-blocking read via set_nonblocking on Unix (once per fd).
        #[cfg(unix)]
        if !proc.live_io().is_child_stdout_nonblocking() {
            use std::os::unix::io::AsRawFd;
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

        #[cfg(unix)]
        {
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
            return process_output_read_from_io_result(
                proc,
                coding_systems,
                destination,
                ProcessReadOutcome::from_stream_read(&result),
                &buf,
                read_len,
                mode,
                global_null_inhibition,
            );
        }

        #[cfg(windows)]
        {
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

        #[cfg(not(any(unix, windows)))]
        {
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
    }

    /// Read available output from a serial process's device.
    ///
    /// GNU has no separate path for this: `read_process_output` reads
    /// `p->infd`, which for a serial process is the descriptor `serial_open`
    /// returned (src/process.c:3212-3217).  The device was opened
    /// `O_NONBLOCK`, so an idle port is `WouldBlock` rather than a stall.
    fn read_serial_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead {
        let Some((proc, scratch)) = self.process_and_read_scratch_mut(id) else {
            return ProcessBytesRead::NoSource;
        };
        let read_len = process_read_buffer_len(proc);
        let Some(port) = proc.live_io_mut().serial_port_mut() else {
            return ProcessBytesRead::NoSource;
        };

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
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

        #[cfg(not(unix))]
        {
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
    }

    /// Read available output from a PTY master reader.
    /// Returns the data read (may be empty if nothing available).
    /// PTY combines stdout and stderr into a single stream.
    fn read_pty_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead {
        let Some((proc, scratch)) = self.process_and_read_scratch_mut(id) else {
            return ProcessBytesRead::NoSource;
        };
        let read_len = process_read_buffer_len(proc);
        let init_len = read_len.min(READ_SCRATCH_RETAIN_CAP);
        let Some(reader) = proc.pty_reader_mut() else {
            return ProcessBytesRead::NoSource;
        };

        let mut buf = ReadScratchGuard::acquire(scratch, init_len);
        let result = reader.read(&mut buf);
        process_output_read_from_io_result(
            proc,
            coding_systems,
            destination,
            ProcessReadOutcome::from_pty_read(&result),
            &buf,
            read_len,
            mode,
            global_null_inhibition,
        )
    }

    fn read_network_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead {
        let Some((proc, scratch)) = self.process_and_read_scratch_mut(id) else {
            return ProcessBytesRead::NoSource;
        };

        if proc.gnutls_initstage == GnutlsInitStage::HandshakeTried {
            return ProcessBytesRead::WouldBlock;
        }
        let read_len = process_read_buffer_len(proc);
        if let Some(tls) = proc.live_io_mut().tls_stream_mut() {
            let init_len = read_len.min(READ_SCRATCH_RETAIN_CAP);
            let mut buf = ReadScratchGuard::acquire(scratch, init_len);
            let result = tls.read_process_output(&mut buf);
            let read = process_output_read_from_io_result(
                proc,
                coding_systems,
                destination,
                ProcessReadOutcome::from_stream_read(&result),
                &buf,
                read_len,
                mode,
                global_null_inhibition,
            );
            return read;
        }

        if proc.live_io().network_socket().is_some() {
            // GNU src/process.c:6006-6011: a listening server socket accepts
            // connections and is never read via read_process_output. Return
            // before touching the read scratch (#897).
            if proc
                .live_io()
                .network_socket()
                .expect("checked above")
                .is_listener()
            {
                return ProcessBytesRead::WouldBlock;
            }

            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                let stream_fd = match &**proc.live_io().network_socket().expect("checked above") {
                    NetworkSocket::TcpStream(stream) => Some(stream.as_raw_fd()),
                    NetworkSocket::SeqpacketStream(socket) => Some(socket.as_raw_fd()),
                    NetworkSocket::UnixStream(stream) => Some(stream.as_raw_fd()),
                    _ => None,
                };
                if let Some(fd) = stream_fd {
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

                let datagram_fd = match &**proc.live_io().network_socket().expect("checked above") {
                    NetworkSocket::UdpSocket(socket) => Some(socket.as_raw_fd()),
                    NetworkSocket::UnixDatagram(socket) => Some(socket.as_raw_fd()),
                    _ => None,
                };
                if let Some(fd) = datagram_fd
                    && !fd_poll_ready_for_read(fd)
                {
                    return ProcessBytesRead::WouldBlock;
                }
            }

            enum RawNetworkRead {
                Stream(std::io::Result<usize>),
                Udp(std::io::Result<(usize, SocketAddr)>),
                #[cfg(unix)]
                UnixDatagram(std::io::Result<(usize, UnixSocketAddr)>),
                Unsupported,
            }

            let init_len = {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd;
                    match &**proc.live_io().network_socket().expect("checked above") {
                        NetworkSocket::UnixDatagram(socket) => {
                            unix_datagram_read_target_len(socket.as_raw_fd(), read_len)
                        }
                        _ => read_len.min(READ_SCRATCH_RETAIN_CAP),
                    }
                }
                #[cfg(not(unix))]
                {
                    read_len.min(READ_SCRATCH_RETAIN_CAP)
                }
            };
            let mut buf = ReadScratchGuard::acquire(scratch, init_len);
            let full_read_len = read_len;
            let raw_read = {
                let socket = proc.live_io().network_socket().expect("checked above");
                match socket.read_stream_output(&mut buf) {
                    Some(result) => RawNetworkRead::Stream(result),
                    None => match &**socket {
                        NetworkSocket::UdpSocket(socket) => {
                            RawNetworkRead::Udp(socket.recv_from(&mut buf))
                        }
                        #[cfg(unix)]
                        NetworkSocket::UnixDatagram(socket) => {
                            RawNetworkRead::UnixDatagram(socket.recv_from(&mut buf))
                        }
                        _ => RawNetworkRead::Unsupported,
                    },
                }
            };
            let read = match raw_read {
                RawNetworkRead::Stream(result) => process_output_read_from_io_result(
                    proc,
                    coding_systems,
                    destination,
                    ProcessReadOutcome::from_stream_read(&result),
                    &buf,
                    full_read_len,
                    mode,
                    global_null_inhibition,
                ),
                RawNetworkRead::Udp(result) => match result {
                    Ok((n, addr)) => {
                        update_process_adaptive_read_buffering(proc, n, n == full_read_len);
                        proc.datagram_socket_addr = Some(addr);
                        proc.datagram_address = socket_addr_to_lisp_value(addr);
                        process_run_from_bytes(
                            proc,
                            coding_systems,
                            destination,
                            &buf[..n],
                            mode,
                            global_null_inhibition,
                        )
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        ProcessBytesRead::WouldBlock
                    }
                    Err(_) => ProcessBytesRead::Eof,
                },
                #[cfg(unix)]
                RawNetworkRead::UnixDatagram(result) => match result {
                    Ok((n, addr)) => {
                        update_process_adaptive_read_buffering(proc, n, n == full_read_len);
                        if let Some(path) = addr.as_pathname() {
                            let path = path.to_path_buf();
                            proc.datagram_unix_path = Some(path.clone());
                            proc.datagram_address = Value::heap_string(
                                crate::emacs_core::fileio::path_to_lisp_file_name(&path),
                            );
                        }
                        process_run_from_bytes(
                            proc,
                            coding_systems,
                            destination,
                            &buf[..n],
                            mode,
                            global_null_inhibition,
                        )
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        ProcessBytesRead::WouldBlock
                    }
                    Err(_) => ProcessBytesRead::Eof,
                },
                RawNetworkRead::Unsupported => ProcessBytesRead::WouldBlock,
            };
            return read;
        }

        ProcessBytesRead::NoSource
    }

    #[cfg(any(test, feature = "test-support"))]
    fn wait_for_process_events(&self, timeout: std::time::Duration) -> ProcessWaitEvents {
        if let Some(events) =
            self.wait_for_backend_events(timeout, ProcessWaitBackendInterest::ProcessesOnly)
        {
            return events;
        }

        // No poller available — sleep fallback
        std::thread::sleep(timeout.min(std::time::Duration::from_millis(10)));
        ProcessWaitEvents::ready_processes(self.live_process_ids())
    }

    fn has_wait_notification_backend(&self) -> bool {
        self.wait_backend.has_notifications()
    }

    /// True iff a live process lacks event-driven wakeup on the wait poller
    /// for all child transitions (degraded no-poller backend, or an unreaped
    /// child without an active `SIGCHLD` self-pipe wake — e.g. Windows, or
    /// unit tests that never installed `os_signal`).
    ///
    /// On every Unix with `os_signal::install()` active, `SIGCHLD` writes to
    /// the wait poller's self-pipe (GNU `child_signal_notify`,
    /// `src/process.c:5629-5636, 7640-7652`), waking waits immediately on child
    /// stop, continue, and exit without a synthetic 100ms clamp.
    fn needs_periodic_process_poll(&self) -> bool {
        let live_ids = self.live_process_ids();
        if live_ids.is_empty() {
            return false;
        }
        if !self.has_wait_notification_backend() {
            return true;
        }
        let has_unreaped_child = live_ids.into_iter().any(|id| {
            self.get(id).is_some_and(|proc| {
                matches!(
                    proc.live_io().child(),
                    neovm_eval::emacs_core::eval::data::process_state::ChildOwnership::Unreaped(_)
                )
            })
        });
        if !has_unreaped_child {
            return false;
        }
        !(self.wait_backend.has_signal_wake_pipe()
            && crate::emacs_core::os_signal::child_signal_wake_active())
    }

    /// Cross-platform handle for producers to wake a blocked wait after
    /// publishing work. `None` if no poller could be created.
    fn wait_notifier(&self) -> Option<WaitNotifier> {
        self.wait_backend.notify_handle()
    }

    fn host_control_latch(&self) -> Arc<NotificationLatch> {
        Arc::clone(&self.wait_backend.notification_pending)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn before_next_backend_wait_for_test(
        &mut self,
        hook: impl FnOnce(BackendWaitEntry) + Send + 'static,
    ) {
        let slot = self
            .wait_backend
            .before_next_wait
            .get_mut()
            .expect("wait gate lock");
        assert!(slot.is_none(), "wait gate already installed");
        *slot = Some(Box::new(hook));
    }

    /// Block on the unified wait poller (cross-thread notification and/or process
    /// fds, per `interest`) until something is ready or `timeout` elapses. This is
    /// the single GNU-`pselect`-style primitive the wait loop blocks on; see
    /// `Context::block_for_wait_request`.
    fn wait_for_backend_events(
        &self,
        timeout: std::time::Duration,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        let events = self
            .wait_backend
            .wait_for_events(self.process_map(), timeout, interest);
        #[cfg(any(test, feature = "test-support"))]
        if let Some(events) = &events {
            self.observe_native_connect_writable_for_test(events);
        }
        events
    }

    /// Remove only the filesystem node captured at bind, not a replacement
    /// left by hooks. Ordinary delete-process semantics remain unchanged.
    #[cfg(unix)]
    fn unlink_owned_unix_listener_for_exit(&mut self, id: ProcessId) {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let Some(proc) = self.get_mut(id) else {
            return;
        };
        if !matches!(
            proc.live_io().network_socket().map(|s| &**s),
            Some(NetworkSocket::UnixListener(_))
        ) {
            return;
        }
        if let Some((path, device, inode)) = proc.take_unix_listener_path()
            && let Ok(metadata) = std::fs::symlink_metadata(&path)
            && metadata.file_type().is_socket()
            && metadata.dev() == device
            && metadata.ino() == inode
        {
            let _ = std::fs::remove_file(path);
        }
    }

    fn deactivate_network_process_io(&mut self, id: ProcessId) {
        if let Some(proc) = self.get_mut(id) {
            proc.live_io_mut().set_tls_stream(None);
            proc.live_io_mut().set_network_socket(None);
            if i64::from(proc.gnutls_initstage) >= i64::from(GnutlsInitStage::Init) {
                proc.gnutls_initstage = GnutlsInitStage::Callbacks;
            }
        }
        self.deactivate_process_fd_wait(id);
    }

    /// Tear down a stderr pipe-process's readable I/O once its source EOFs.
    /// Removes the stderr fd from the poller and drops it so the descriptor is
    /// closed and the process stops being polled.
    fn deactivate_stderr_pipe_process_io(&mut self, id: ProcessId) {
        if let Some(proc) = self.get_mut(id) {
            proc.live_io_mut().set_child_stdout(None);
        }
        self.deactivate_process_fd_wait(id);
    }

    /// Retire a pipe process whose read end reached EOF: GNU's fd-loop half of
    /// the split at src/process.c:6072-6080.
    ///
    ///     else if (nread == 0 && PIPECONN_P (proc))
    ///       {
    ///         XPROCESS (proc)->tick = ++process_tick;
    ///         deactivate_process (proc);
    ///         if (EQ (XPROCESS (proc)->status, Qrun))
    ///           pset_status (XPROCESS (proc), list2 (Qexit, make_fixnum (0)));
    ///       }
    ///
    /// The status changes HERE, so `process-status` reports `closed` (a pipe
    /// maps `exit` to `closed`, src/process.c:1193) from this moment on; the
    /// SENTINEL is not run here. GNU runs it from `status_notify`, which the fd
    /// loop calls only once it has finished scanning, and which walks the alist
    /// newest-first so the owner of an implicit `:stderr` pipe -- created after
    /// it -- is always notified first. Marking the notification pending is what
    /// hands the sentinel to that later pass, and what keeps the process in the
    /// alist until then.
    ///
    /// Doing the two halves together here was the bug behind ledger entry 54:
    /// a sentinel that kills the stderr buffer saw the pipe either still `open`
    /// (EOF discarded) or already gone (sentinel run and reaped inline), never
    /// GNU's `closed`.
    fn retire_pipe_process_at_read_eof(&mut self, id: ProcessId) {
        self.deactivate_stderr_pipe_process_io(id);
        let mut changed = false;
        if let Some(proc) = self.get_mut(id)
            && !process_status_is_terminal_for_notify(&proc.status)
        {
            let terminal = process_status_exit_value(0);
            proc.status = terminal;
            proc.pending_status = terminal;
            proc.status_notify_pending = true;
            changed = true;
        }
        if changed {
            // GNU's `XPROCESS (proc)->tick = ++process_tick;` on the line
            // above its `deactivate_process` (src/process.c:6075).
            self.record_status_change(StatusChangeSite::PipeConnectionReadEof, id);
        }
    }

    /// GNU's non-EOF read failure path at `wait_reading_process_output`
    /// (src/process.c:6081-6090): close the failed read side and report exit
    /// status 256 when no already-observed child status supersedes it.
    fn retire_process_at_read_failure(&mut self, id: ProcessId) {
        let source = self.get(id).and_then(process_output_source);
        match source {
            Some(ProcessOutputSource::ChildStdout) => {
                if let Some(proc) = self.get_mut(id) {
                    proc.live_io_mut().set_child_stdout(None);
                }
            }
            Some(ProcessOutputSource::Pty) => self.deactivate_pty_process_read_io(id),
            Some(ProcessOutputSource::Serial) => {
                if let Some(proc) = self.get_mut(id) {
                    proc.live_io_mut().set_serial_port(None);
                }
            }
            Some(ProcessOutputSource::Network) | None => {}
        }

        let Some(proc) = self.get_mut(id) else {
            return;
        };
        if !proc.pending_status.is_nil() {
            proc.status = proc.pending_status;
        }
        if process_status_is_run(&proc.status)
            || ProcessStatusSymbol::from_status_value(proc.status)
                == Some(ProcessStatusSymbol::Open)
        {
            let failed = process_status_exit_value(256);
            proc.status = failed;
            proc.pending_status = failed;
        } else {
            proc.pending_status = proc.status;
        }
        proc.status_notify_pending = true;
        // GNU's `XPROCESS (proc)->tick = ++process_tick;` at src/process.c:6084,
        // on the line above the same `deactivate_process`.
        self.record_status_change(StatusChangeSite::SubprocessReadFailure, id);
    }

    /// GNU `delete_read_fd` on PTY EOF/EIO (process.c:6038-6061) stops
    /// monitoring but retains infd for status_notify's final drain (:7896-7911).
    fn stop_pty_process_read_monitoring(&mut self, id: ProcessId) {
        if let Some(proc) = self.get_mut(id) {
            if !proc
                .live_io()
                .pty_reader()
                .is_some_and(PtyOutputReader::is_monitored)
            {
                return;
            }
            #[cfg(unix)]
            if let Some(master) = proc.live_io().pty_master() {
                master.unregister();
            }
            if let Some(reader) = proc.pty_reader_mut() {
                reader.stop_monitoring();
            }
        }
    }

    /// A permanent read failure closes the reader; unlike EOF/EIO it does not
    /// leave a readable descriptor for the later status notification.
    fn deactivate_pty_process_read_io(&mut self, id: ProcessId) {
        self.stop_pty_process_read_monitoring(id);
        if let Some(proc) = self.get_mut(id) {
            proc.set_pty_reader(None);
        }
        self.deactivate_process_fd_wait(id);
    }

    /// Kill (remove) a process by id.  Returns true if found.
    fn kill_process(&mut self, id: ProcessId) -> bool {
        if let Some(proc) = self.get_mut(id) {
            Self::unregister_process_poll_sources(proc);
            kill_real_process_child(proc, signal_kill_number());
            proc.live_io_mut().take_tls_stream();
            proc.gnutls_initstage = GnutlsInitStage::Empty;
            proc.gnutls_boot_parameters = Value::NIL;
            proc.live_io_mut().take_network_socket();
            proc.status = process_status_signal_value(signal_kill_number());
            proc.live_io_mut().set_child_status_source(None);
            true
        } else {
            false
        }
    }

    /// GNU `Fdelete_process`'s stamping half (src/process.c:1123-1150): kill the
    /// child if it is still alive, settle the terminal status, and close the
    /// channels -- everything EXCEPT taking the process out of the process
    /// list.  GNU leaves that to `status_notify`'s `delete-exited-processes`
    /// decision (:7926-7929) and to its own trailing `remove_process` (:1153),
    /// which is why a `delete-process` sentinel still sees its process listed
    /// when the flag is nil.
    ///
    /// Returns whether the id named a live process.
    fn stamp_process_for_delete(&mut self, id: ProcessId) -> bool {
        let Some(proc) = self.get_mut(id) else {
            return false;
        };
        // GNU's FIRST statement here is `p->raw_status_new = 0;`
        // (src/process.c:1123): the record is thrown away BEFORE anything
        // reads it, unconditionally, so a status the SIGCHLD handler recorded
        // before `delete-process` was called is NOT what `delete-process`
        // reports.  `if (p->raw_status_new) update_status (p);` at :1141 can
        // therefore only be true for a record that arrived AFTER :1123 -- one
        // that `record_kill_process`'s own SIGKILL produced.
        //
        // This port used to ADOPT the pending status here, which read as
        // GNU's :1141 and was not: the arm was unreachable with a pre-existing
        // record until ledger 193's trigger made one, and it then answered
        // `exit`/7 where GNU answers `signal`/9.  `UpdateStatusSite::
        // DeleteProcess`'s docstring predicted exactly that.
        proc.status_notify_pending = false;
        proc.pending_status = Value::NIL;
        let site = if matches!(
            proc.kind,
            ProcessKind::Network | ProcessKind::Pipe | ProcessKind::Serial
        ) {
            if !process_status_is_terminal_for_notify(&proc.status) {
                proc.status = process_status_exit_value(0);
            }
            StatusChangeSite::DeleteProcessConnection
        } else if !process_status_is_exit_or_signal(&proc.status) {
            // GNU: `if (p->alive) record_kill_process (p, Qnil);` (:1134-1135),
            // then `if (! (EQ (symbol, Qsignal) || EQ (symbol, Qexit)))
            // pset_status (p, list2 (Qsignal, make_fixnum (SIGKILL)));`
            // (:1146-1147).  The kill is a no-op on a reaped child since
            // ledger 187, because `pid_if_unreaped` has no pid to give.
            kill_real_process_child(proc, signal_kill_number());
            proc.status = process_status_signal_value(signal_kill_number());
            StatusChangeSite::DeleteProcessChild
        } else {
            StatusChangeSite::DeleteProcessChild
        };
        // Eagerly unregister poll sources before deferring/deactivating (and
        // every `PollRegistration` also unregisters automatically on drop).
        Self::unregister_process_poll_sources(proc);
        defer_real_process_child_reaping(proc);
        proc.status_notify_pending = false;
        proc.pending_status = Value::NIL;
        Self::deactivate_process_io(proc);
        self.deactivate_process_fd_wait(id);
        // GNU's two `p->tick = ++process_tick;` here (:1128 for the connection
        // arm, :1148 for the subprocess arm) are each followed IMMEDIATELY by
        // `status_notify (p, NULL)` (:1129, :1149), so the tick they move is
        // consumed in the same call and no later walk ever sees it.  This port
        // runs that notification from `delete_process_running_its_sentinel`,
        // whose `settle_status_and_retire` marks the tick notified -- see
        // `StatusChangeNotifier::SynchronouslyAtTheSite`.
        self.record_status_change(site, id);
        true
    }

    /// Delete a process entirely: GNU `Fdelete_process` for a caller that runs
    /// no sentinel of its own -- the stamping half above plus the
    /// unconditional `remove_process` at src/process.c:1153.
    fn delete_process(&mut self, id: ProcessId) -> bool {
        if self.stamp_process_for_delete(id) {
            self.reap_exited_process(id);
            true
        } else {
            self.deleted_process_map().contains_key(&id)
        }
    }

    fn hangup_real_process_for_buffer_kill(&mut self, id: ProcessId) -> bool {
        let Some(proc) = self.get_mut(id) else {
            return false;
        };
        if proc.kind != ProcessKind::Real
            || process_status_is_exit_or_signal(&proc.status)
            || !matches!(
                process_output_source(proc),
                Some(ProcessOutputSource::Pty | ProcessOutputSource::ChildStdout)
            )
        {
            return false;
        }
        // GNU `kill_buffer_processes` only SENDS the hangup
        // (`process_send_signal (proc, SIGHUP, …)`); the status becomes
        // `(signal . SIGHUP)` when the child's death is actually observed
        // (SIGCHLD/waitpid), and the sentinel runs inside the next wait's
        // `status_notify`. Synthesizing a pending terminal status here made
        // `process-status` report `signal` before the child had even died —
        // action must never write status (unlike `delete-process`, whose
        // synchronous `(signal . SIGKILL)` stamp IS GNU behavior,
        // process.c:1145).
        // HUP is best effort: GNU never falls back to SIGKILL, waits, or
        // synthesizes a status when the group signal fails. Ownership is
        // checked by deliver_process_signal, never by a stale numeric PID.
        let _ = deliver_process_signal(
            proc,
            signal_hup_number(),
            ProcessSignalRecipient::ProcessGroup,
        );
        true
    }

    /// GNU `remove_process` for an already-terminated process (called from
    /// `status_notify` when `delete-exited-processes' is non-nil): drop the
    /// process from the live process table (so `get-process'/`process-list' no
    /// longer return it) while keeping the object reachable for bindings that
    /// still hold its value.  Unlike `delete_process`, this does NOT kill or
    /// re-stamp the child — it has already exited and its recorded terminal
    /// status (exit/signal) must be preserved for `process-status' on the value.
    fn reap_exited_process(&mut self, id: ProcessId) {
        if let Some(mut proc) = self.remove_live_process_record(id) {
            Self::deactivate_process_io(&mut proc);
            self.insert_deleted_process_record(id, proc);
            // #776: this record still owes its deciding major.
            self.note_retired_process(id);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn after_next_native_connect_writable_for_test(
        &mut self,
        id: ProcessId,
        callback: impl FnOnce(NativeConnectWritable) + Send + 'static,
    ) {
        let slot = self
            .wait_backend
            .native_connect_observer
            .0
            .get_mut()
            .expect("connect observer lock");
        assert!(slot.is_none(), "native connect observer already installed");
        *slot = Some(NativeConnectObserver {
            process: id,
            owner: std::thread::current().id(),
            callback: Box::new(callback),
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    fn observe_native_connect_writable_for_test(&self, events: &ProcessWaitEvents) {
        let observer = {
            let mut slot = self
                .wait_backend
                .native_connect_observer
                .0
                .lock()
                .expect("connect observer lock");
            match slot.as_ref() {
                Some(observer)
                    if observer.owner == std::thread::current().id()
                        && events.writable_processes_ref().contains(&observer.process)
                        && self.get(observer.process).is_some_and(|process| {
                            process.live_io().pending_network_connect().is_some()
                                && ProcessStatusSymbol::from_status_value(process.status)
                                    == Some(ProcessStatusSymbol::Connect)
                        }) =>
                {
                    slot.take()
                }
                Some(_) | None => None,
            }
        };
        if let Some(observer) = observer {
            (observer.callback)(NativeConnectWritable {
                process: observer.process,
                owner: std::thread::current().id(),
            });
        }
    }

    /// Observe buffered real child stdout without reading, filtering or reaping it.
    /// Unix waits on the actual pipe. Windows waits on this retained child's
    /// process object, then uses the existing non-consuming PeekNamedPipe owner.
    #[cfg(any(test, feature = "test-support"))]
    fn wait_for_child_stdout_readable_for_test(
        &self,
        id: ProcessId,
        timeout: Duration,
    ) -> std::io::Result<()> {
        let process = self.get(id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "readiness child no longer exists",
            )
        })?;
        let stdout = process.live_io().child_stdout().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "readiness child has no owned stdout",
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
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
        #[cfg(windows)]
        {
            use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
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
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (stdout, timeout);
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no native child-output readiness witness on this platform",
            ))
        }
    }

    fn open_channel_for_module(&self, process: Value) -> Result<std::ffi::c_int, Flow> {
        let id = resolve_process_object_or_wrong_type_any_in_manager(self, &process)?;
        let proc = self
            .get_any(id)
            .ok_or_else(|| signal_wrong_type_processp(process))?;
        if proc.kind != ProcessKind::Pipe {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("pipe-process-p"), process],
            ));
        }
        let writer = proc.live_io().module_pipe_writer().ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Pipe process has no writable channel")],
            )
        })?;
        duplicate_module_pipe_writer(writer).ok_or_else(|| {
            signal(
                LispCondition::FileError,
                vec![Value::string("Cannot duplicate file descriptor")],
            )
        })
    }

    /// Queue input for a process and try to flush it once.
    fn send_input(&mut self, id: ProcessId, input: &LispString) -> Result<bool, Flow> {
        if !self.queue_input(id, input)? {
            return Ok(false);
        }
        let _ = self.flush_process_write_queue(id)?;
        Ok(true)
    }

    fn flush_process_write_queue(&mut self, id: ProcessId) -> Result<ProcessWriteFlush, Flow> {
        let Some(proc) = self.get(id) else {
            return Ok(ProcessWriteFlush::NoSource);
        };
        if proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
            && proc.tls_handshake_owner() != TlsHandshakeOwner::None
        {
            return Ok(ProcessWriteFlush::Blocked);
        }
        if self.write_queue_is_empty(id) {
            self.update_process_write_interest(id, ProcessWriteInterest::Readable);
            return Ok(ProcessWriteFlush::Drained);
        }

        loop {
            let Some(entry) = self.pop_process_write_queue(id) else {
                self.update_process_write_interest(id, ProcessWriteInterest::Readable);
                return Ok(ProcessWriteFlush::Drained);
            };
            if entry.len == 0 {
                continue;
            }
            let Some(bytes) = entry.bytes() else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }

            match self.write_process_input_once(id, &bytes)? {
                ProcessWriteAttempt::Written(0) | ProcessWriteAttempt::WouldBlock => {
                    self.push_process_write_queue_entry(id, entry, true);
                    self.update_process_write_interest(
                        id,
                        ProcessWriteInterest::ReadableAndWritable,
                    );
                    return Ok(ProcessWriteFlush::Blocked);
                }
                ProcessWriteAttempt::Written(n) if n < bytes.len() => {
                    self.push_process_write_queue_entry(id, entry.advance(n), true);
                    continue;
                }
                ProcessWriteAttempt::Written(_) => continue,
                ProcessWriteAttempt::NoSource => {
                    // `Disconnected` is GNU's permanent `outfd == -1`, not a
                    // transient would-block condition. Retaining this entry
                    // (and every later send) can only grow an unreachable
                    // queue before the Lisp layer reports the closed output
                    // descriptor. Keep the legacy no-endpoint harness behavior
                    // for `Connected`, whose source may be attached later.
                    if self.get(id).is_some_and(|proc| {
                        proc.input_disposition == ProcessInputDisposition::Disconnected
                    }) {
                        if let Some(proc) = self.get_mut(id) {
                            proc.write_queue = Value::NIL;
                        }
                    } else {
                        self.push_process_write_queue_entry(id, entry, true);
                    }
                    return Ok(ProcessWriteFlush::NoSource);
                }
            }
        }
    }

    fn write_process_input_once(
        &mut self,
        id: ProcessId,
        bytes: &[u8],
    ) -> Result<ProcessWriteAttempt, Flow> {
        let Some(proc) = self.get_mut(id) else {
            return Ok(ProcessWriteAttempt::NoSource);
        };

        match proc.input_disposition {
            ProcessInputDisposition::Discard => {
                return Ok(ProcessWriteAttempt::Written(bytes.len()));
            }
            ProcessInputDisposition::Disconnected => return Ok(ProcessWriteAttempt::NoSource),
            ProcessInputDisposition::Connected => {}
        };
        let Some(endpoint) = ProcessInputEndpoint::select(proc) else {
            return Ok(ProcessWriteAttempt::NoSource);
        };
        let Some(result) = endpoint.write_once(proc, bytes) else {
            return Ok(ProcessWriteAttempt::NoSource);
        };

        match result {
            Ok(n) => {
                if n > 0 {
                    reset_adaptive_read_delay_after_process_write(proc);
                }
                Ok(ProcessWriteAttempt::Written(n))
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                Ok(ProcessWriteAttempt::WouldBlock)
            }
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                // GNU `send_process` has two EPIPE arms in this lineage.
                //
                // GNU master (e381cf1fc97, since 2025-08-15;
                // src/process.c:6941-6947) closes the write fd, sets
                // `p->outfd = -1`, and signals -- NOTHING else.  A child's
                // status is untouched, so it remains sweepable and the next
                // wait's `status_notify` hands the sentinel the child's REAL
                // exit status.  This port follows that arm for a real child:
                // writing `(exit . 256)` here made the status terminal before
                // the reap, which no later sweep may overwrite
                // (`SweepableChild::of` admits only `run`/`stop`) and which
                // set no `status_notify_pending` -- so the sentinel never ran.
                // Measured with lsp-mode against a crashing nixd:
                // `lsp--handle-process-exit` never fired, the dead workspace
                // stayed in the session, and every later send reported "not
                // running: exited abnormally with code 256".
                //
                // The emacs-31.1 release (the parity reference) has the older
                // arm (src/process.c:6923-6931, tick at :6927): it also
                // settles `(exit . 256)`, bumps `p->tick`, and calls
                // `deactivate_process` BEFORE signalling.  A network
                // connection has no child to reap, and Lisp clients test
                // `process-live-p` in the send-error handler: dsh-emacs
                // reports a still-live sender as an unexpected WebSocket frame
                // error on every peer close, and a process left listed after
                // the failure leaks one socket per reconnect.  Keep the
                // release arm for sockets: publish the terminal status and its
                // notification, retire the I/O, then signal.  The tick is what
                // lets the next wait run the "connection broken by remote
                // peer" sentinel even while the consumer has suspended reads
                // with a filter of `t`.
                let network_epipe = matches!(
                    endpoint,
                    ProcessInputEndpoint::Network | ProcessInputEndpoint::Tls
                ) && process_status_allows_send(&proc.status);
                if network_epipe {
                    let terminal = process_status_exit_value(256);
                    proc.status = terminal;
                    proc.pending_status = terminal;
                    proc.status_notify_pending = true;
                }
                let name = process_name_runtime(proc.name);
                endpoint.disconnect(proc);
                let error = signal(
                    "error",
                    vec![Value::string(format!(
                        "Process {name} no longer connected to pipe; closed it"
                    ))],
                );
                if network_epipe {
                    self.record_status_change(StatusChangeSite::SendProcessEpipe, id);
                    self.deactivate_network_process_io(id);
                } else {
                    self.update_process_write_interest(id, ProcessWriteInterest::Readable);
                }
                Err(error)
            }
            Err(err) => Err(signal_process_io("Writing to process", None, err)),
        }
    }

    fn has_pending_tls_handshake(&self, id: ProcessId) -> bool {
        self.get(id).is_some_and(|process| {
            process.gnutls_initstage == GnutlsInitStage::HandshakeTried
                && process.tls_handshake_owner() == TlsHandshakeOwner::BlockingOnStack
                && process.live_io().tls_stream().is_some()
        })
    }

    fn tls_handshake_process_ids(&self) -> Vec<ProcessId> {
        self.process_map()
            .iter()
            .filter_map(|(&id, proc)| {
                (proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
                    && proc.tls_handshake_owner() == TlsHandshakeOwner::BlockingOnStack
                    && proc.live_io().tls_stream().is_some())
                .then_some(id)
            })
            .collect()
    }
    // Application filters and write queues cannot override a handshake's
    // readiness requirements or a parent wait's suspension ownership.
    fn refresh_pending_tls_interest(&self, id: ProcessId) -> bool {
        let Some(process) = self.get(id) else {
            return false;
        };
        if process.gnutls_initstage != GnutlsInitStage::HandshakeTried
            || process.tls_handshake_owner() == TlsHandshakeOwner::None
        {
            return false;
        }
        let Some(tls) = process.live_io().tls_stream() else {
            return false;
        };
        let interest = if process.live_io().pending_network_connect().is_some() {
            TlsHandshakeInterest::Writable
        } else {
            tls.handshake_interest()
        };
        self.set_tls_handshake_interest(id, Some(interest));
        true
    }

    fn suspend_tls_handshake_polling(&mut self, id: ProcessId) -> bool {
        let Some(process) = self.get_mut(id) else {
            return false;
        };
        if process.live_io().tls_polling() == TlsPolling::Suspended {
            return false;
        }
        process.set_tls_polling(TlsPolling::Suspended);
        self.set_tls_handshake_interest(id, None);
        true
    }

    fn resume_tls_handshake_polling(&mut self, id: ProcessId) {
        let Some(process) = self.get_mut(id) else {
            return;
        };
        process.set_tls_polling(TlsPolling::Enabled);
        if process.gnutls_initstage == GnutlsInitStage::HandshakeTried
            && process.tls_handshake_owner() != TlsHandshakeOwner::None
            && let Some(tls) = process.live_io().tls_stream()
        {
            let interest = if process.live_io().pending_network_connect().is_some() {
                TlsHandshakeInterest::Writable
            } else {
                tls.handshake_interest()
            };
            self.set_tls_handshake_interest(id, Some(interest));
        }
    }
    fn set_tls_handshake_interest(&self, id: ProcessId, interest: Option<TlsHandshakeInterest>) {
        let Some(poller) = self.wait_backend.poller_arc() else {
            return;
        };
        let Some(tls) = self.get(id).and_then(|proc| proc.live_io().tls_stream()) else {
            return;
        };
        let Some(interest) = interest else {
            tls.unregister();
            return;
        };
        if self
            .get(id)
            .is_some_and(|process| process.live_io().tls_polling() == TlsPolling::Suspended)
        {
            return;
        }
        let (readable, writable) = match interest {
            TlsHandshakeInterest::Readable => (true, false),
            TlsHandshakeInterest::Writable => (false, true),
            TlsHandshakeInterest::ReadableAndWritable => (true, true),
        };
        let event = polling::Event::new(id as usize, readable, writable);
        if tls
            .modify(&poller, event, polling::PollMode::Level)
            .is_err()
        {
            let _ = tls.register_with_withhold(
                &poller,
                self.scheduler_withhold_table(),
                id,
                event,
                polling::PollMode::Level,
            );
        }
    }

    /// Register a network socket with the I/O poller so that
    /// `wait_for_output` wakes up when data arrives.
    fn register_socket_fd(&self, id: ProcessId) -> Result<(), String> {
        let proc = self.get(id).ok_or("Process not found")?;
        if self.refresh_pending_tls_interest(id) {
            return Ok(());
        }

        // GNU `connect_network_socket` (src/process.c:3751-3753): a `:stop t`
        // connection is opened but not read until `continue-process'.
        if process_stopped_for_io(proc) || !process_filter_accepts_output(proc) {
            return Ok(());
        }
        if let Some(poller) = self.wait_backend.poller_arc() {
            let withhold = self.scheduler_withhold_table();
            if let Some(tls) = proc.live_io().tls_stream() {
                tls.register_with_withhold(
                    &poller,
                    withhold,
                    id,
                    polling::Event::readable(id as usize),
                    polling::PollMode::Level,
                )
                .map_err(|e| format!("Failed to register socket: {e}"))?;
                return Ok(());
            }

            let socket = proc.live_io().network_socket().ok_or("No socket")?;
            socket
                .register_with_withhold(
                    &poller,
                    withhold,
                    id,
                    polling::Event::readable(id as usize),
                    polling::PollMode::Level,
                )
                .map_err(|e| format!("Failed to register socket: {e}"))?;
        }
        Ok(())
    }

    /// GNU `Fmake_serial_process`'s `add_process_read_fd (fd)`,
    /// src/process.c:3241-3243, which is guarded exactly as this is:
    /// `if (!EQ (p->command, Qt) && !EQ (p->filter, Qt))` -- a `:stop t` port
    /// and a port whose filter is `t` are opened and configured but not polled.
    fn register_serial_read_fd(&self, id: ProcessId) {
        let Some(poller) = self.wait_backend.poller_arc() else {
            return;
        };
        let Some(proc) = self.get(id) else {
            return;
        };
        if process_stopped_for_io(proc) || !process_filter_accepts_output(proc) {
            return;
        }
        if let Some(port) = proc.live_io().serial_port() {
            let _ = port.register_with_withhold(
                &poller,
                self.scheduler_withhold_table(),
                id,
                polling::Event::readable(id as usize),
                polling::PollMode::Level,
            );
        }
    }

    fn register_socket_writable_fd(&self, id: ProcessId) -> Result<(), String> {
        let proc = self.get(id).ok_or("Process not found")?;
        if let Some(poller) = self.wait_backend.poller_arc() {
            let socket = proc.live_io().network_socket().ok_or("No socket")?;
            if socket.is_listener() {
                return Err("Listener sockets are not writable process sources".into());
            }
            socket
                .register_with_withhold(
                    &poller,
                    self.scheduler_withhold_table(),
                    id,
                    polling::Event::writable(id as usize),
                    polling::PollMode::Level,
                )
                .map_err(|e| format!("Failed to register socket: {e}"))?;
        }
        Ok(())
    }

    fn update_tcp_client_contact(
        proc: &mut Process,
        remote_addr: SocketAddr,
        local_addr: Option<SocketAddr>,
    ) -> Result<(), Flow> {
        proc.childp = process_contact_plist_put(
            proc.childp,
            ProcessKeyword::Remote.value(),
            socket_addr_to_lisp_value(remote_addr),
        )?;
        if let Some(local_addr) = local_addr {
            proc.childp = process_contact_plist_put(
                proc.childp,
                ProcessKeyword::Local.value(),
                socket_addr_to_lisp_value(local_addr),
            )?;
        }
        Ok(())
    }

    fn start_next_pending_network_connect(
        &mut self,
        id: ProcessId,
        addrs: Vec<SocketAddr>,
        options: &[NetworkSocketOptionSpec],
    ) -> Result<Option<i32>, Flow> {
        let start = start_pending_tcp_stream_connect(addrs, options)?;
        let started = match start {
            PendingNetworkConnectStart::Started(started) => started,
            PendingNetworkConnectStart::Failed(code) => return Ok(Some(code)),
        };
        let local_addr = started.stream.local_addr().ok();
        if let Some(proc) = self.get_mut(id) {
            proc.live_io_mut()
                .set_network_socket(Some(NetworkSocket::TcpStream(started.stream)));
            proc.set_pending_network_connect(Some(PendingNetworkConnect::Tcp {
                remaining_addrs: started.remaining_addrs,
                socket_options: options.to_vec(),
            }));
            proc.status = process_status_connect_value();
            Self::update_tcp_client_contact(proc, started.remote_addr, local_addr)?;
        }
        self.register_socket_writable_fd(id).ok();
        Ok(None)
    }

    /// Read available output from a process — child stdout or network socket.
    /// Returns `Some(data)` with available data (possibly empty on WouldBlock),
    /// or `None` on EOF / connection closed.
    fn read_process_output_result(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        mode: SymbolMode,
        global_null_inhibition: bool,
    ) -> ProcessBytesRead {
        if self
            .get(id)
            .is_some_and(|process| !process_filter_accepts_output(process))
        {
            return ProcessBytesRead::WouldBlock;
        }
        let source = self.get(id).and_then(process_output_source);

        match source {
            Some(ProcessOutputSource::Pty) => self.read_pty_output_result(
                id,
                destination,
                coding_systems,
                mode,
                global_null_inhibition,
            ),
            Some(ProcessOutputSource::ChildStdout) => self.read_child_stdout_result(
                id,
                destination,
                coding_systems,
                mode,
                global_null_inhibition,
            ),
            Some(ProcessOutputSource::Network) => self.read_network_output_result(
                id,
                destination,
                coding_systems,
                mode,
                global_null_inhibition,
            ),
            Some(ProcessOutputSource::Serial) => self.read_serial_output_result(
                id,
                destination,
                coding_systems,
                mode,
                global_null_inhibition,
            ),
            None => ProcessBytesRead::NoSource,
        }
    }

    /// Read available output from a process WITHOUT decoding it.
    ///
    /// The name says what it skips, and the return type enforces it.  Decoding
    /// is `decode_coding_object`'s (src/coding.h:750-755), which evaluates the
    /// coding system's `:post-read-conversion` (src/coding.c:8180-8194) and
    /// therefore needs the `Context` that owns this `ProcessManager`; and GNU
    /// then runs `read_process_output_set_last_coding_system`
    /// (src/process.c:6417-6425) after every decoded run, which needs the same
    /// `Context` to write `last-coding-system-used` into.  This entry point has
    /// neither, so it hands back the undecoded [`PendingProcessRun`] and lets
    /// the caller say out loud that it is not decoding.  Every path that serves
    /// real Lisp goes through [`Context::read_process_output_recording_coding`]
    /// instead; this one exists for unit fixtures that drive a `ProcessManager`
    /// on its own.
    ///
    /// The `CodingSystemManager` is still a REQUIRED argument, because
    /// `detect_coding` reads it and a fixture that skipped it would resolve the
    /// coding system by a different rule than the editor does.  A fixture with
    /// no `Context` in reach can pass `&CodingSystemManager::new()`, which is
    /// the honest statement that no coding system is defined and therefore
    /// nothing detects -- not a silent inheritance of one.
    #[cfg(any(test, feature = "test-support"))]
    fn read_process_output_without_decoding(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
        coding_systems: &neovm_text::emacs_core::coding::CodingSystemManager,
    ) -> Option<PendingProcessRun> {
        match self.read_process_output_result(
            id,
            destination,
            coding_systems,
            SymbolMode::Bare,
            false,
        ) {
            ProcessBytesRead::Data { run, .. } | ProcessBytesRead::EofAfterLastBlock { run } => {
                Some(run)
            }
            // A discarded read has no run by construction, and this entry
            // point's only caller passes `to_filter()`, which never discards.
            ProcessBytesRead::Discarded { .. }
            | ProcessBytesRead::WouldBlock
            | ProcessBytesRead::Failed
            | ProcessBytesRead::Eof
            | ProcessBytesRead::NoSource => None,
        }
    }

    /// The half of GNU's `read_process_output_set_last_coding_system`
    /// (src/process.c:6417-6459) that belongs to the process record rather than
    /// to the evaluator: the carryover the decoder could not consume, and the
    /// decoder state it ended in.
    ///
    /// Both happen AFTER the decode, which is GNU's order and not an
    /// arrangement of convenience -- see [`PendingProcessRun::carryover`].
    fn finish_process_run(
        &mut self,
        id: ProcessId,
        carryover: Vec<u8>,
        decoder: neovm_text::encoding::CodingDecoderState,
    ) {
        let Some(proc) = self.get_mut(id) else {
            return;
        };
        proc.coding_state.store_carryover(carryover);
        proc.coding_state.store_decoder(decoder);
    }

    // Child-status methods (A3b-3); green-select capture is inherent in eval.
    /// GNU `handle_child_signal`'s `FOR_EACH_PROCESS` arm (src/process.c:
    /// 7734-7763), run at a safe point instead of in the handler.
    ///
    /// The walk order is GNU's: `FOR_EACH_PROCESS` is
    /// `FOR_EACH_ALIST_VALUE (Vprocess_alist, ...)` (:343) and `make_process`
    /// conses onto the front (:953), so the alist is newest-first and a
    /// descending `ProcessId` reproduces it -- the same identity
    /// `list_processes` and `live_process_ids` already use (ledger 175 §3).
    /// Order does not change what is recorded, since each child is harvested
    /// independently; it is matched so that a future reader does not have to
    /// wonder.
    ///
    /// `check_child_status_change` is GNU's per-process body: the
    /// `child_status_changed` probe (:7742), the `delete_read_fd` on a
    /// terminal status (:7760, spelled here as unregistering the child's
    /// status source from the poller), and the `raw_status`/`raw_status_new`
    /// stamp (:7746-7747, spelled `pending_status`/`status_notify_pending`).
    /// The `site` argument is the whole point, and it is not used at run time.
    /// See [`WaitStatusNotifySite`](crate::emacs_core::wait::WaitStatusNotifySite):
    /// it has no public constructor, so this walk is reachable only from
    /// `wait.rs` -- `Context::maybe_quit` cannot spell the call.
    ///
    /// Returns only a COUNT, for the engagement counters.  **Which processes
    /// `status_notify` then visits is not this walk's answer to give**: it is
    /// GNU's per-process tick pair, read by
    /// [`ProcessManager::processes_with_unnotified_status_change`], because
    /// seven of GNU's eight `p->tick = ++process_tick;` sites are not this walk
    /// (see [`StatusChangeSite`]).  Returning the stamped ids is what made the
    /// visit set the SIGCHLD record's, which is the defect this shape closes.
    fn record_child_status_changes(
        &mut self,
        site: crate::emacs_core::wait::WaitStatusNotifySite,
    ) -> usize {
        let _ = site;
        // On Unix, when `note_child_signal` is installed on `SIGCHLD` (without
        // `SA_NOCLDSTOP`), every child exit, stop, or continue sets
        // `CHILD_SIGNAL_SEEN` before the kernel exposes the status to
        // `waitpid`. Skip the unconditional `HashMap` walk and `waitpid`
        // syscalls when neither a `SIGCHLD` nor a deferred fallback child is
        // pending. Unit tests that never call `os_signal::install()` keep the
        // unconditional poll.
        #[cfg(unix)]
        if crate::emacs_core::os_signal::child_signal_handler_installed()
            && !crate::emacs_core::os_signal::child_signal_seen()
            && !super::reap::has_safe_point_fallback()
        {
            return 0;
        }
        // The full walk covers every live child, so it is the point that
        // consumes the SIGCHLD latch. Clear before polling: a delivery during
        // the walk sets it again and stays visible to the next observation.
        crate::emacs_core::os_signal::clear_child_signal_seen();
        super::reap::collect_deferred_child_status_changes();
        STATUS_NOTIFY_WALKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut population: Vec<SweepableChild> = self
            .process_map()
            .iter()
            .filter_map(|(id, proc)| SweepableChild::of(*id, proc))
            .collect();
        if population.is_empty() {
            return 0;
        }
        population.sort_unstable_by_key(|child| std::cmp::Reverse(child.id()));
        let mut stamped = 0;
        let mut rearm_signal_latch = false;
        for child in population {
            // `poll_child_status_change` skips children that already have a
            // transition awaiting sentinel publication (`status_notify_pending`).
            // If a second SIGCHLD (e.g. SIGCONT or SIGKILL after SIGSTOP)
            // coalesced into `CHILD_SIGNAL_SEEN == true` before we cleared the
            // latch above, re-arm the latch so the next iteration of
            // `record_and_notify_status_changes` reaps it once `status_notify`
            // publishes the first transition.
            let already_pending = self
                .get(child.id())
                .is_some_and(|proc| proc.status_notify_pending);
            if already_pending {
                rearm_signal_latch = true;
                continue;
            }
            if self.check_child_status_change(child.id()) {
                stamped += 1;
                // A non-terminal transition (stop/continue) leaves the child
                // alive and may sit in front of a second coalesced transition
                // already queued in the kernel; re-arm once so the follow-up
                // pass drains it after `status_notify` publishes this one.
                if self.get(child.id()).is_some_and(|proc| {
                    !process_status_is_terminal_for_notify(&proc.pending_status)
                }) {
                    rearm_signal_latch = true;
                }
            }
        }
        if rearm_signal_latch {
            crate::emacs_core::os_signal::mark_child_signal_seen();
        }
        STATUS_NOTIFY_STAMPED.fetch_add(stamped as u64, std::sync::atomic::Ordering::Relaxed);
        stamped
    }

    /// GNU `p->tick = ++process_tick;` at `site`.
    ///
    /// The `site` argument is not used at run time; it exists so the call
    /// cannot be written without naming which of GNU's eight lines it is.

    /// GNU `p->update_tick = p->tick;` (src/process.c:7894 and :7935).
    fn mark_status_change_notified(&mut self, id: ProcessId) {
        if let Some(proc) = self.get_mut(id) {
            proc.status_ticks.mark_notified();
        }
    }

    /// GNU `status_notify`'s visit set: `FOR_EACH_PROCESS` filtered by
    /// `p->tick != p->update_tick` (src/process.c:7887-7892).
    ///
    /// The order is GNU's alist order -- `FOR_EACH_PROCESS` is
    /// `FOR_EACH_ALIST_VALUE (Vprocess_alist, ...)` (:343) and `make_process`
    /// conses onto the front (:953), so the list is newest-first and a
    /// descending [`ProcessId`] reproduces it.  That order is Lisp-visible for
    /// a split `:stderr` pipe, which is created BEFORE the process that owns
    /// it and therefore notified AFTER it (ledger 54).
    fn processes_with_unnotified_status_change(&self) -> Vec<ProcessId> {
        let mut ids: Vec<ProcessId> = self
            .process_map()
            .iter()
            .filter_map(|(id, proc)| proc.status_ticks.is_unnotified().then_some(*id))
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids
    }
}

impl SystemProcessInternalExt
    for neovm_eval::emacs_core::eval::data::process_state::ProcessManager
{
    /// GNU `deactivate_process` (src/process.c:4812), dispatched on what this
    /// port's `Process::live_io` actually holds.  See [`ProcessIoTeardown`].
    fn apply_process_io_teardown(&mut self, id: ProcessId, teardown: ProcessIoTeardown) {
        match teardown {
            ProcessIoTeardown::Terminal => self.deactivate_terminal_process_io(id),
            ProcessIoTeardown::Network => self.deactivate_network_process_io(id),
        }
    }

    fn take_stderr_pipe_writer(
        &mut self,
        main_id: ProcessId,
        stderr_pipe_id: Option<ProcessId>,
    ) -> StderrPipeWriterTransfer<'_> {
        let transferable_id = stderr_pipe_id.filter(|stderr_id| {
            *stderr_id != main_id
                && self
                    .get(*stderr_id)
                    .is_some_and(|proc| proc.kind == ProcessKind::Pipe)
        });
        let writer = transferable_id
            .and_then(|stderr_id| self.get_mut(stderr_id))
            .and_then(|stderr_proc| {
                #[cfg(windows)]
                {}
                stderr_proc.take_module_pipe_writer()
            });
        let transferred_id = writer.as_ref().and(transferable_id);
        StderrPipeWriterTransfer {
            processes: self,
            owner_id: main_id,
            stderr_pipe_id: transferred_id,
            writer,
            committed: false,
        }
    }

    fn update_process_write_interest(&self, id: ProcessId, interest: ProcessWriteInterest) {
        let Some(poller) = self.wait_backend.poller_arc() else {
            return;
        };
        let Some(proc) = self.get(id) else {
            return;
        };

        if let Some(stdin) = proc.live_io().child().stdin() {
            match interest {
                ProcessWriteInterest::Readable => {
                    Self::unregister_child_stdin_writable_from_poller(stdin);
                }
                ProcessWriteInterest::ReadableAndWritable => {
                    Self::register_child_stdin_writable_with_poller(
                        &poller,
                        self.scheduler_withhold_table(),
                        stdin,
                        id,
                    );
                }
            }
            return;
        }

        let accepts_output = process_filter_accepts_output(proc);
        let _ = proc;
        self.set_process_output_read_interest(id, accepts_output);
    }

    fn complete_pending_network_connect(
        &mut self,
        id: ProcessId,
        mode: SymbolMode,
    ) -> Result<PendingNetworkConnectCompletion, Flow> {
        let Some(proc) = self.get(id) else {
            return Ok(PendingNetworkConnectCompletion::None);
        };
        if proc.live_io().pending_network_connect().is_none() {
            return Ok(PendingNetworkConnectCompletion::None);
        }
        if proc
            .live_io()
            .pending_network_connect()
            .is_some_and(|pending| matches!(pending, PendingNetworkConnect::Dns(_)))
        {
            return self.complete_pending_dns_network_connect(id);
        }
        let connect_error = if let Some(socket) = proc.live_io().network_socket() {
            socket.take_pending_connect_error()
        } else if let Some(tls) = proc.live_io().tls_stream() {
            Some(socket2::SockRef::from(tls.tcp_stream()).take_error())
        } else {
            None
        }
        .transpose()
        .map_err(|err| signal_process_io("Checking network connection", None, err))?
        .flatten();

        if let Some(err) = connect_error {
            let pending = self
                .get_mut(id)
                .and_then(|proc| proc.take_pending_network_connect());
            let Some(pending) = pending else {
                return Ok(PendingNetworkConnectCompletion::None);
            };
            if let Some(proc) = self.get(id) {
                if let Some(socket) = proc.live_io().network_socket() {
                    socket.unregister();
                }
                if let Some(tls) = proc.live_io().tls_stream() {
                    tls.unregister();
                }
            }
            let code = io_error_status_code(&err);
            match pending {
                PendingNetworkConnect::Tcp {
                    remaining_addrs,
                    socket_options,
                } if !remaining_addrs.is_empty() => {
                    return match self.start_next_pending_network_connect(
                        id,
                        remaining_addrs,
                        &socket_options,
                    )? {
                        None => Ok(PendingNetworkConnectCompletion::Retrying),
                        Some(code) => {
                            let sentinel =
                                self.get(id).map(|proc| proc.sentinel).unwrap_or(Value::NIL);
                            if let Some(proc) = self.get_mut(id) {
                                proc.status = process_status_failed_value(code);
                                proc.live_io_mut().set_tls_stream(None);
                                proc.live_io_mut().set_network_socket(None);
                                if i64::from(proc.gnutls_initstage)
                                    >= i64::from(GnutlsInitStage::Init)
                                {
                                    proc.gnutls_initstage = GnutlsInitStage::Callbacks;
                                }
                                proc.set_pending_network_connect(None);
                            }
                            // GNU src/process.c:6141.
                            self.record_status_change(
                                StatusChangeSite::NonBlockingConnectFailed,
                                id,
                            );
                            Ok(PendingNetworkConnectCompletion::Failed { sentinel, code })
                        }
                    };
                }
                _ => {}
            }

            let sentinel = self.get(id).map(|proc| proc.sentinel).unwrap_or(Value::NIL);
            if let Some(proc) = self.get_mut(id) {
                proc.status = process_status_failed_value(code);
                proc.live_io_mut().set_tls_stream(None);
                proc.live_io_mut().set_network_socket(None);
                if i64::from(proc.gnutls_initstage) >= i64::from(GnutlsInitStage::Init) {
                    proc.gnutls_initstage = GnutlsInitStage::Callbacks;
                }
                proc.set_pending_network_connect(None);
            }
            // GNU src/process.c:6141, the arm with no addrinfos left.
            self.record_status_change(StatusChangeSite::NonBlockingConnectFailed, id);
            return Ok(PendingNetworkConnectCompletion::Failed { sentinel, code });
        }

        let sentinel = self.get(id).map(|proc| proc.sentinel).unwrap_or(Value::NIL);
        if let Some(proc) = self.get(id)
            && let Some(socket) = proc.live_io().network_socket()
        {
            socket.unregister();
        }
        if let Some(proc) = self.get_mut(id) {
            proc.set_pending_network_connect(None);
            proc.status = process_status_run_value();
        }
        let has_preinstalled_tls = self
            .get(id)
            .is_some_and(|proc| proc.live_io().tls_stream().is_some());
        if !has_preinstalled_tls {
            let tls_parameters = self
                .get(id)
                .map(|proc| proc.gnutls_boot_parameters)
                .filter(|parameters| !parameters.is_nil())
                .map(|parameters| parse_make_network_tls_parameters(parameters, mode))
                .transpose()
                .map_err(|flow| {
                    self.delete_process(id);
                    flow
                })?
                .flatten();
            if let Some(parameters) = tls_parameters {
                if let Some(proc) = self.get_mut(id) {
                    proc.gnutls_boot_parameters = Value::NIL;
                }
                begin_process_tls::<RustlsBackend>(
                    self,
                    id,
                    &parameters.client,
                    TlsHandshakeOwner::BlockingOnStack,
                    "make-network-process",
                    signal_gnutls_boot_error,
                )?;
            }
        }
        self.register_socket_fd(id).ok();
        Ok(PendingNetworkConnectCompletion::Connected { sentinel })
    }

    fn complete_pending_dns_network_connect(
        &mut self,
        id: ProcessId,
    ) -> Result<PendingNetworkConnectCompletion, Flow> {
        let Some(proc) = self.get(id) else {
            return Ok(PendingNetworkConnectCompletion::None);
        };
        let Some(PendingNetworkConnect::Dns(request)) = proc.live_io().pending_network_connect()
        else {
            return Ok(PendingNetworkConnectCompletion::None);
        };
        if !request.is_ready() {
            return Ok(PendingNetworkConnectCompletion::None);
        }

        let pending = self
            .get_mut(id)
            .and_then(|proc| proc.take_pending_network_connect());
        let Some(PendingNetworkConnect::Dns(request)) = pending else {
            return Ok(PendingNetworkConnectCompletion::None);
        };

        let resolved = match request.receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                if let Some(proc) = self.get_mut(id) {
                    proc.set_pending_network_connect(Some(PendingNetworkConnect::Dns(request)));
                }
                return Ok(PendingNetworkConnectCompletion::None);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("resolver thread disconnected".to_string())
            }
        };

        match resolved {
            Ok(addrs) if !addrs.is_empty() => {
                match self.start_next_pending_network_connect(id, addrs, &request.socket_options)? {
                    None => Ok(PendingNetworkConnectCompletion::Retrying),
                    Some(code) => {
                        let sentinel = self.get(id).map(|proc| proc.sentinel).unwrap_or(Value::NIL);
                        if let Some(proc) = self.get_mut(id) {
                            proc.status = process_status_failed_value(code);
                            proc.live_io_mut().set_network_socket(None);
                            proc.set_pending_network_connect(None);
                        }
                        // GNU src/process.c:6141.
                        self.record_status_change(StatusChangeSite::NonBlockingConnectFailed, id);
                        Ok(PendingNetworkConnectCompletion::Failed { sentinel, code })
                    }
                }
            }
            Ok(_) | Err(_) => {
                let host = request.host.split('\0').next().unwrap_or(&request.host);
                if let Some(proc) = self.get_mut(id) {
                    proc.status = process_status_failed_message_value(format!(
                        "Name lookup of {host} failed"
                    ));
                    proc.live_io_mut().set_network_socket(None);
                    proc.set_pending_network_connect(None);
                }
                Ok(PendingNetworkConnectCompletion::DnsFailed)
            }
        }
    }

    fn create_accepted_network_client(
        &mut self,
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        spec: AcceptedNetworkClientSpec,
    ) -> ProcessId {
        let AcceptedNetworkClientSpec {
            name,
            buffer,
            contact,
            socket,
            inheritance,
        } = spec;
        let buffer = buffer.materialize(buffers);
        let inherit_coding_system_flag = !buffer.is_nil() && inheritance.inherit_coding_system_flag;
        let client_id = self.create_process_with_kind_lisp(
            LispString::from_utf8(&name),
            buffer,
            LispString::from_utf8("network"),
            Vec::new(),
            ProcessKindWithoutDevice::Network,
            inheritance.coding,
        );
        if let Some(client) = self.get_mut(client_id) {
            client.live_io_mut().set_network_socket(Some(socket));
            client.status = process_status_run_value();
            client.childp = contact;
            client.filter = inheritance.filter;
            client.sentinel = inheritance.sentinel;
            client.plist = inheritance.plist;
            client.inherit_coding_system_flag = inherit_coding_system_flag;
            client.thread = inheritance.thread;
            // `create_process_with_kind_lisp` supplies GNU `make_process`'s
            // `ExitQueryPolicy::Query`.  There is intentionally no policy in
            // `AcceptedNetworkClientInheritance`, so a `:noquery t` listener
            // cannot overwrite that accepted-client default.
            client.adaptive_read_buffering = 0;
            client.read_output_delay = Duration::ZERO;
            client.read_output_skip = false;
        }
        self.register_socket_fd(client_id).ok();
        client_id
    }

    fn accept_network_server_connections(
        &mut self,
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        id: ProcessId,
    ) -> Result<Vec<AcceptedNetworkConnection>, Flow> {
        // Accepted transports stay by value through this short-lived local
        // dispatch, avoiding an allocation for every accepted connection.
        #[allow(clippy::large_enum_variant)]
        enum AcceptedSocket {
            Tcp {
                stream: TcpStream,
                remote_addr: SocketAddr,
                local_addr: Option<SocketAddr>,
            },
            #[cfg(unix)]
            Seqpacket {
                socket: Socket,
                remote_addr: SockAddr,
                local_addr: Option<SockAddr>,
            },
            #[cfg(unix)]
            Unix {
                stream: UnixStream,
                /// `conv_sockaddr_to_lisp` of the peer (GNU uses accept's
                /// address; getpeername reads the same kernel value).
                remote: Option<Value>,
                /// The same for the local end, present only when
                /// `getsockname` succeeded (src/process.c:5112-5116).
                local: Option<Value>,
            },
        }

        let mut accepted = Vec::new();

        #[cfg(unix)]
        {
            let listener_fd = self.get(id).and_then(|server| {
                match server.live_io().network_socket().map(|s| &**s) {
                    Some(NetworkSocket::TcpListener(listener)) => Some(listener.as_raw_fd()),
                    Some(NetworkSocket::SeqpacketListener(listener)) => Some(listener.as_raw_fd()),
                    Some(NetworkSocket::UnixListener(listener)) => Some(listener.as_raw_fd()),
                    _ => None,
                }
            });
            match listener_fd {
                Some(fd) if !fd_poll_ready_for_read(fd) => return Ok(accepted),
                None => return Ok(accepted),
                Some(_) => {}
            }
        }

        loop {
            let accepted_socket = {
                let Some(server) = self.get(id) else {
                    return Ok(accepted);
                };
                match server.live_io().network_socket().map(|s| &**s) {
                    Some(NetworkSocket::TcpListener(listener)) => match listener.accept() {
                        Ok((stream, remote_addr)) => Ok(Some(AcceptedSocket::Tcp {
                            local_addr: stream.local_addr().ok(),
                            stream,
                            remote_addr,
                        })),
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                        Err(_) => Ok(None),
                    },
                    #[cfg(unix)]
                    Some(NetworkSocket::SeqpacketListener(listener)) => match listener.accept() {
                        Ok((socket, remote_addr)) => Ok(Some(AcceptedSocket::Seqpacket {
                            local_addr: socket.local_addr().ok(),
                            socket,
                            remote_addr,
                        })),
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                        Err(_) => Ok(None),
                    },
                    #[cfg(unix)]
                    Some(NetworkSocket::UnixListener(listener)) => match listener.accept() {
                        Ok((stream, _)) => {
                            let fd = stream.as_raw_fd();
                            Ok(Some(AcceptedSocket::Unix {
                                remote: super::bootstrap_vars::unix_socket_endpoint_value(
                                    fd,
                                    super::sys::net::SocketEnd::Peer,
                                ),
                                local: super::bootstrap_vars::unix_socket_endpoint_value(
                                    fd,
                                    super::sys::net::SocketEnd::Local,
                                ),
                                stream,
                            }))
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                        Err(_) => Ok(None),
                    },
                    _ => Err(()),
                }
            };
            let accepted_socket = match accepted_socket {
                Ok(Some(socket)) => socket,
                Ok(None) => break,
                Err(()) => return Ok(accepted),
            };

            let (
                server_name,
                server_contact,
                server_buffer,
                server_filter,
                server_sentinel,
                server_log,
                server_plist,
                coding_decode,
                coding_encode,
                inherit_coding_system_flag,
                server_thread,
            ) = {
                let Some(server) = self.get(id) else {
                    return Ok(accepted);
                };
                (
                    process_name_runtime(server.name),
                    server.childp,
                    server.buffer,
                    server.filter,
                    server.sentinel,
                    server.log,
                    server.plist,
                    server.coding_decode,
                    server.coding_encode,
                    server.inherit_coding_system_flag,
                    server.thread,
                )
            };
            let inheritance = AcceptedNetworkClientInheritance {
                filter: server_filter,
                sentinel: server_sentinel,
                plist: copy_process_plist(server_plist)?,
                coding: ProcessCodingSystems::inherited_from_server(coding_decode, coding_encode),
                inherit_coding_system_flag,
                thread: server_thread,
            };

            let mut contact =
                neovm_eval::emacs_core::builtins::builtin_copy_sequence(vec![server_contact])
                    .unwrap_or(server_contact);
            contact =
                process_contact_plist_put(contact, ProcessKeyword::Server.value(), Value::NIL)
                    .unwrap_or(contact);

            let (client_name, socket, host_for_message) = match accepted_socket {
                AcceptedSocket::Tcp {
                    stream,
                    remote_addr,
                    local_addr,
                } => {
                    let _ = stream.set_nonblocking(true);
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Host.value(),
                        Value::string(remote_addr.ip().to_string()),
                    )
                    .unwrap_or(contact);
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Service.value(),
                        Value::fixnum(remote_addr.port() as i64),
                    )
                    .unwrap_or(contact);
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Remote.value(),
                        socket_addr_to_lisp_value(remote_addr),
                    )
                    .unwrap_or(contact);
                    if let Some(local_addr) = local_addr {
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Local.value(),
                            socket_addr_to_lisp_value(local_addr),
                        )
                        .unwrap_or(contact);
                    }
                    (
                        accepted_network_process_name(&server_name, remote_addr),
                        NetworkSocket::TcpStream(stream),
                        remote_addr.ip().to_string(),
                    )
                }
                #[cfg(unix)]
                AcceptedSocket::Seqpacket {
                    socket,
                    remote_addr,
                    local_addr,
                } => {
                    let _ = socket.set_nonblocking(true);
                    if let Some(remote_addr) = remote_addr.as_socket() {
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Host.value(),
                            Value::string(remote_addr.ip().to_string()),
                        )
                        .unwrap_or(contact);
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Service.value(),
                            Value::fixnum(remote_addr.port() as i64),
                        )
                        .unwrap_or(contact);
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Remote.value(),
                            socket_addr_to_lisp_value(remote_addr),
                        )
                        .unwrap_or(contact);
                        if let Some(local_addr) = local_addr.and_then(|addr| addr.as_socket()) {
                            contact = process_contact_plist_put(
                                contact,
                                ProcessKeyword::Local.value(),
                                socket_addr_to_lisp_value(local_addr),
                            )
                            .unwrap_or(contact);
                        }
                        (
                            accepted_network_process_name(&server_name, remote_addr),
                            NetworkSocket::SeqpacketStream(socket),
                            remote_addr.ip().to_string(),
                        )
                    } else {
                        let remote_name =
                            socket2_unix_sockaddr_to_runtime_string(Some(&remote_addr));
                        let local_name =
                            socket2_unix_sockaddr_to_runtime_string(local_addr.as_ref());
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Host.value(),
                            Value::NIL,
                        )
                        .unwrap_or(contact);
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Remote.value(),
                            Value::string(&remote_name),
                        )
                        .unwrap_or(contact);
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Local.value(),
                            Value::string(&local_name),
                        )
                        .unwrap_or(contact);

                        let prefix = format!("{} <", server_name);
                        let sequence = self
                            .process_map()
                            .values()
                            .filter(|process| {
                                process_name_runtime(process.name).starts_with(&prefix)
                            })
                            .count()
                            + 1;
                        let host_for_message = if remote_name.is_empty() {
                            "-".to_string()
                        } else {
                            remote_name
                        };
                        (
                            format!("{} <{}>", server_name, sequence),
                            NetworkSocket::SeqpacketStream(socket),
                            host_for_message,
                        )
                    }
                }
                #[cfg(unix)]
                AcceptedSocket::Unix {
                    stream,
                    remote,
                    local,
                } => {
                    let _ = stream.set_nonblocking(true);
                    contact = process_contact_plist_put(
                        contact,
                        ProcessKeyword::Host.value(),
                        Value::NIL,
                    )
                    .unwrap_or(contact);
                    if let Some(remote) = remote {
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Remote.value(),
                            remote,
                        )
                        .unwrap_or(contact);
                    }
                    if let Some(local) = local {
                        contact = process_contact_plist_put(
                            contact,
                            ProcessKeyword::Local.value(),
                            local,
                        )
                        .unwrap_or(contact);
                    }

                    let prefix = format!("{} <", server_name);
                    let sequence = self
                        .process_map()
                        .values()
                        .filter(|process| process_name_runtime(process.name).starts_with(&prefix))
                        .count()
                        + 1;
                    // GNU's `host` for an AF_LOCAL accept is the contact's
                    // QChost, which is nil, so the message is always
                    // "accept from -" (src/process.c:5170-5176).
                    (
                        format!("{} <{}>", server_name, sequence),
                        NetworkSocket::UnixStream(stream),
                        "-".to_string(),
                    )
                }
            };

            let buffer = AcceptedClientBuffer::from_server(
                buffers,
                server_buffer,
                server_filter,
                &server_name,
                &client_name,
            );
            let client_id = self.create_accepted_network_client(
                buffers,
                AcceptedNetworkClientSpec {
                    name: client_name,
                    buffer,
                    contact,
                    socket,
                    inheritance,
                },
            );

            accepted.push(AcceptedNetworkConnection {
                server_id: id,
                client_id,
                log: server_log,
                sentinel: server_sentinel,
                log_message: format!("accept from {}\n", host_for_message),
                sentinel_message: format!("open from {}\n", host_for_message),
            });
        }

        Ok(accepted)
    }

    /// GNU's `update_status` at `site`, then the read.
    ///
    /// Returns `None` for an id that names no process at all, live or
    /// retired -- the analogue of `get_process` having answered `nil` before
    /// any of these sites was reached.
    fn observe(&mut self, site: UpdateStatusSite, id: ProcessId) -> Option<ObservedProcess<'_>> {
        match site.recording() {
            // The synchronous sites have just made the record themselves.
            Recording::AlreadyRecorded { .. } => {}
            // GNU reaches these sites with the record already made because
            // `handle_child_signal` ran asynchronously. This port has no
            // handler, so the observation performs GNU's per-child probe and
            // record here (one child, WNOHANG, exactly the handler's body).
            // It records only: the sentinel still runs from `status_notify`
            // inside a wait, so an observation cannot steal the notification.
            Recording::AsynchronouslyRecorded { .. } => self.reap_observed_child(id),
        }
        self.get_any(id).map(ObservedProcess::new)
    }
}

pub(super) fn dedupe_process_ids(
    process_ids: impl IntoIterator<Item = ProcessId>,
) -> Vec<ProcessId> {
    let mut iter = process_ids.into_iter();
    let Some(first) = iter.next() else {
        return Vec::new();
    };
    let Some(second) = iter.next() else {
        return vec![first];
    };
    let mut unique = Vec::with_capacity(2 + iter.size_hint().0);
    unique.push(first);
    if second != first {
        unique.push(second);
    }
    for id in iter {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    unique
}

/// Put the processes whose STATUS is about to be reported into GNU's
/// notification order, leaving every other position in the pass untouched.
///
/// GNU services one wake with two walks in two different orders, and this port
/// has a single loop for both:
///
/// * the output/filter walk in `wait_reading_process_output` visits ready file
///   descriptors, in whatever order the fd scan produced them;
/// * the status walk in `status_notify` visits `FOR_EACH_PROCESS`
///   (src/process.c:7885), which is `FOR_EACH_ALIST_VALUE (Vprocess_alist,
///   ...)` (:343) -- and `make_process` conses each new process onto the FRONT
///   of that alist (:953).  So a status pass is NEWEST-FIRST, and two
///   processes whose status changed together run their sentinels in reverse
///   creation order.
///
/// `ProcessId` is a monotonic counter, so descending id IS newest-first; that
/// is the same identity `list_processes` uses to reproduce `process-list`.
/// Only the notification-pending entries are permuted, and only among
/// themselves, so the read order of every other process in the pass is
/// exactly what the poller reported.
pub(super) fn order_pending_status_notifications_newest_first(
    processes: &ProcessManager,
    proc_ids: &mut [ProcessId],
) {
    let pending = |id: &ProcessId| {
        processes
            .get(*id)
            .is_some_and(|process| process.status_notify_pending)
    };
    let mut newest_first: Vec<ProcessId> =
        proc_ids.iter().filter(|id| pending(id)).copied().collect();
    if newest_first.len() < 2 {
        return;
    }
    newest_first.sort_unstable_by(|a, b| b.cmp(a));
    let mut next = newest_first.into_iter();
    for slot in proc_ids.iter_mut() {
        if pending(slot) {
            // One pending id is produced per pending slot, so the iterator
            // cannot run dry.
            *slot = next.next().expect("one notification per pending slot");
        }
    }
}

/// Which asynchronous callback an escaped error came from.
///
/// GNU treats the classes DIFFERENTLY, so the kind decides the reporting, not
/// a log string: a filter or sentinel error goes through `cmd_error_internal`
/// (process.c:6208, :7791) and is therefore FATAL in batch, while a timer error
/// is caught by timer.el's own `condition-case-unless-debug` and merely
/// messaged (timer.el:332-338), so batch survives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum AsyncCallbackKind {
    /// GNU `read_process_output_error_handler` (process.c:6208).
    ProcessFilter,
    /// GNU `exec_sentinel_error_handler` (process.c:7791).
    ProcessSentinel,
    /// GNU runs these through timer.el `timer-event-handler`, never through
    /// the command-error reporter.
    Timer,
    /// A network server's log function. GNU installs NO handler around it
    /// (a bare `calln`, process.c:5176), so an error there propagates to the
    /// command loop instead of being reported here. Keeping the catch is a
    /// known, deliberate divergence rather than part of this fix.
    ServerLog,
}

impl AsyncCallbackKind {
    /// Diagnostic name for the trace log.
    pub(crate) fn label(self) -> &'static str {
        match self {
            AsyncCallbackKind::ProcessFilter => "process filter",
            AsyncCallbackKind::ProcessSentinel => "process sentinel",
            AsyncCallbackKind::Timer => "GNU Lisp timer",
            AsyncCallbackKind::ServerLog => "server log",
        }
    }

    /// GNU's `cmd_error_internal` context string for this class, or `None`
    /// when GNU does not route the class through the command-error reporter.
    pub(crate) fn command_error_context(self) -> Option<&'static str> {
        match self {
            AsyncCallbackKind::ProcessFilter => Some("error in process filter: "),
            AsyncCallbackKind::ProcessSentinel => Some("error in process sentinel: "),
            AsyncCallbackKind::Timer | AsyncCallbackKind::ServerLog => None,
        }
    }
}

/// Process service methods on the evaluator's Context (stage-4 W2/E6c A3).
///
/// These bodies bind the system process service (output polling, status
/// notification, sentinels, TLS handshake completion), so they cannot live
/// as inherent `impl Context` in the upper crate after the split.  Declared
/// and implemented here; orphan-legal because the trait is core-local.
#[doc(hidden)]
pub trait ProcessContextExt {
    fn wait_while_network_process_connecting(&mut self, id: ProcessId) -> Result<(), Flow>;
    fn wait_for_nonblocking_tls_negotiation(&mut self, id: ProcessId) -> Result<(), Flow>;
    fn send_process_input_reentrant(
        &mut self,
        id: ProcessId,
        input: &LispString,
    ) -> Result<(), Flow>;
    fn setup_process_output_descriptor(&mut self, id: ProcessId) -> Result<(), Flow>;
    fn visible_process_read_config(&self) -> ProcessReadConfig;
    fn sync_process_read_config_from_visible_variables(&mut self);
    fn kill_buffer_processes(&mut self, buffer_id: BufferId) -> Result<(), Flow>;
    fn shutdown_processes_for_exit(&mut self) -> Result<(), Flow>;
    fn run_async_process_callback_preserving_state(
        &mut self,
        callback: Value,
        args: Vec<Value>,
        kind: AsyncCallbackKind,
    ) -> Result<(), Flow>;
    fn finish_callback_flow(
        &mut self,
        result: EvalResult,
        kind: AsyncCallbackKind,
    ) -> Result<(), Flow>;
    fn run_process_filter_callback(
        &mut self,
        pid: ProcessId,
        filter: Value,
        data: LispString,
    ) -> Result<(), Flow>;
    fn notify_stderr_pipe_owner_first(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
        outcome: &mut ProcessOutputServiceOutcome,
    ) -> Result<bool, Flow>;
    fn process_output_sink(&self, id: ProcessId) -> ProcessOutputDestination;
    fn fast_read_process_output_enabled(&self) -> bool;
    fn poll_process_stdout_output_without_status_detailed(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
    ) -> Result<(ProcessOutputServiceOutcome, ProcessOutputDrainDisposition), Flow>;
    fn poll_process_stdout_output_without_status(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
    ) -> Result<(ProcessOutputServiceOutcome, bool), Flow>;
    fn run_process_sentinel_callback(
        &mut self,
        pid: ProcessId,
        sentinel: Value,
        message: &str,
    ) -> Result<(), Flow>;
    fn notify_process_status_sentinel(&mut self, pid: ProcessId) -> Result<(), Flow>;
    fn delete_process_running_its_sentinel(
        &mut self,
        id: ProcessId,
        run_sentinel: bool,
    ) -> Result<(), Flow>;
    fn run_process_log_callback(
        &mut self,
        log: Value,
        server_id: ProcessId,
        client_id: ProcessId,
        message: &str,
    ) -> Result<(), Flow>;
    fn poll_process_output_for_service_request(
        &mut self,
        request: &ProcessOutputServiceRequest,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    fn poll_process_output_with_writable_for_service_request(
        &mut self,
        request: &ProcessOutputServiceRequest,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    fn notify_processes_with_unnotified_status_change(
        &mut self,
        target_process: Option<ProcessId>,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    fn finish_process_tls_handshake(
        &mut self,
        id: ProcessId,
        map_error: fn(TlsBackendError) -> Flow,
    ) -> Result<(), Flow>;
    fn finish_connected_tls_before_sentinel(
        &mut self,
        id: ProcessId,
        sentinel: Value,
    ) -> Result<(), Flow>;
    fn poll_ready_process_output_for_service_request(
        &mut self,
        events: ProcessWaitEvents,
        request: &ProcessOutputServiceRequest,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    fn poll_process_output_for_status_notification(
        &mut self,
        proc_ids: Vec<ProcessId>,
        target_process: Option<ProcessId>,
        publish_status_before_readable_output: bool,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    #[cfg(any(test, feature = "test-support"))]
    fn poll_process_output_for_readiness(
        &mut self,
        proc_ids: Vec<ProcessId>,
        target_process: Option<ProcessId>,
        publish_status_before_readable_output: bool,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    fn run_process_status_notification(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
}

trait ProcessContextInternalExt {
    fn exited_process_disposition(&self) -> ExitedProcessDisposition;
    fn read_process_output_recording_coding(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
    ) -> Result<ProcessOutputRead, Flow>;
    fn decode_pending_process_run(
        &mut self,
        run: PendingProcessRun,
    ) -> Result<DecodedPendingProcessRun, Flow>;
    fn record_process_run_coding(&mut self, id: ProcessId, coding: ProcessRunCoding);
    fn drain_associated_stderr_output_without_notifying(
        &mut self,
        stderr_id: ProcessId,
        target_process: Option<ProcessId>,
        policy: ProcessOutputReadPolicy,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
    fn run_status_notification_sentinel(
        &mut self,
        notification: ProcessStatusNotification,
    ) -> Result<(), Flow>;
    fn service_process_output_for_ids(
        &mut self,
        proc_ids: Vec<ProcessId>,
        target_process: Option<ProcessId>,
        just_this_one_target: Option<ProcessId>,
        publish_status_before_readable_output: bool,
        pass: ProcessOutputServicePass<'_>,
    ) -> Result<ProcessOutputServiceOutcome, Flow>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NonBlockingTlsAdvance {
    Inactive,
    StillPending,
    BecameReady,
    Failed,
}

fn fail_nonblocking_tls_handshake(eval: &mut neovm_eval::emacs_core::eval::Context, id: ProcessId) {
    // GNU `wait_reading_process_output` (`src/process.c:5455-5457`):
    // deactivate TLS + fds (lowering initstage to `Callbacks` = 3),
    // keep the process in the process table, set status to
    // `(failed "TLS negotiation failed")`, and run NO sentinel.
    eval.processes_mut().deactivate_network_process_io(id);
    if let Some(proc) = eval.processes_mut().get_mut(id) {
        proc.write_queue = Value::NIL;
        proc.status = process_status_failed_message_value("TLS negotiation failed".to_string());
        proc.pending_status = Value::NIL;
        proc.status_notify_pending = false;
    }
}

fn advance_nonblocking_tls_handshake(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    id: ProcessId,
) -> Result<NonBlockingTlsAdvance, Flow> {
    let eligible = eval.processes().get(id).is_some_and(|proc| {
        proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
            && proc.tls_handshake_owner() == TlsHandshakeOwner::NonBlockingAsync
            && proc.live_io().pending_network_connect().is_none()
            && proc.live_io().tls_stream().is_some()
    });
    if !eligible {
        return Ok(NonBlockingTlsAdvance::Inactive);
    }

    let progress = {
        let Some(proc) = eval.processes_mut().get_mut(id) else {
            return Ok(NonBlockingTlsAdvance::Inactive);
        };
        let Some(stream) = proc.live_io_mut().tls_stream_mut() else {
            return Ok(NonBlockingTlsAdvance::Inactive);
        };
        stream.advance_handshake()
    };

    match progress {
        Ok(TlsHandshakeProgress::Ready) => {
            let Some(accepts_output) = eval.processes_mut().get_mut(id).map(|proc| {
                proc.gnutls_initstage = GnutlsInitStage::Ready;
                proc.set_tls_handshake_owner(TlsHandshakeOwner::None);
                // GNU `finish_after_tls_connection` (`src/process.c:3409`):
                // mark status `run` (public `open` for network processes) and
                // preserve `gnutls_boot_parameters`.
                proc.status = process_status_run_value();
                process_filter_accepts_output(proc)
            }) else {
                return Ok(NonBlockingTlsAdvance::Inactive);
            };
            eval.processes()
                .set_process_output_read_interest(id, accepts_output);
            eval.processes_mut().flush_process_write_queue(id)?;
            let sentinel = eval
                .processes()
                .get(id)
                .map(|proc| proc.sentinel)
                .unwrap_or(Value::NIL);
            let roots = eval.save_specpdl_roots();
            eval.push_specpdl_root(sentinel);
            let sentinel_result = eval.run_process_sentinel_callback(id, sentinel, "open\n");
            eval.restore_specpdl_roots(roots);
            sentinel_result?;
            Ok(NonBlockingTlsAdvance::BecameReady)
        }
        Ok(TlsHandshakeProgress::Pending(interest)) => {
            eval.processes()
                .set_tls_handshake_interest(id, Some(interest));
            Ok(NonBlockingTlsAdvance::StillPending)
        }
        Err(_) => {
            fail_nonblocking_tls_handshake(eval, id);
            Ok(NonBlockingTlsAdvance::Failed)
        }
    }
}

/// Keep the processes admitted by BOTH `read_lock` AND `FdWaitTable`
/// `waiting_thread` claims (GNU `compute_input_wait_mask`, `src/process.c:588-608`,
/// bypassing `waiting_thread` for `just_this_one_target`, `src/process.c:5605-5610`).
fn retain_read_admitted(
    ctx: &neovm_eval::emacs_core::eval::Context,
    proc_ids: &mut Vec<ProcessId>,
    just_this_one_target: Option<ProcessId>,
) {
    proc_ids.retain(|id| {
        ctx.process_read_admission(*id, just_this_one_target)
            .is_ok()
    });
}

/// GNU builds each thread's select masks without descriptors locked to OR
/// currently claimed (`waiting_thread`) by another thread
/// (`compute_input_wait_mask` and its siblings, src/process.c:585-676), so a
/// locked or claimed process neither wakes nor is read by a thread it excludes;
/// its output stays in the pipe for the owning/claiming thread.  Here one
/// level-triggered poller serves every waiting owner, so readiness of an
/// excluded process can reach this wait.  Drop it, withhold its interest from
/// the poller until an admitted wait runs (else it would wake this wait again
/// at once), and wake the owning/claiming thread if it is in a select so its
/// own wait reads the output and runs the filter on GNU's thread.
fn sieve_admitted_readiness(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    mut events: ProcessWaitEvents,
    just_this_one_target: Option<ProcessId>,
) -> ProcessWaitEvents {
    let reader = ctx.threads().current_thread_id();
    let mut excluded: Vec<(ProcessId, u64, bool)> = Vec::new();
    {
        let mut sieve = |ids: &mut Vec<ProcessId>| {
            ids.retain(
                |id| match ctx.process_read_admission(*id, just_this_one_target) {
                    Ok(()) => true,
                    Err(owner) => {
                        let is_lock_excluded = ctx
                            .processes()
                            .read_lock(*id)
                            .excluding_owner(reader)
                            .is_some();
                        excluded.push((*id, owner, is_lock_excluded));
                        false
                    }
                },
            );
        };
        sieve(&mut events.ready_processes);
        sieve(&mut events.writable_processes);
    }
    if excluded.is_empty() {
        return events;
    }
    for (id, _owner, is_lock_excluded) in excluded {
        if is_lock_excluded {
            if ctx.processes_mut().withhold_read_for_lock(id) {
                let accepts_output = ctx
                    .processes()
                    .get(id)
                    .is_some_and(process_filter_accepts_output);
                ctx.processes()
                    .set_process_output_read_interest(id, accepts_output);
            }
            // Also withhold writable/read-write descriptors (e.g. a `:nowait`
            // connecting socket or queued stdin locked to another thread) via
            // `SchedulerWithholdTable` so Main's `MainNative` wait cannot spin
            // on `EPOLLOUT` either (GNU `compute_write_mask`, src/process.c:659-676).
            ctx.green_fd_wait_withhold_claimed_process(id);
        } else {
            // Excluded by another waiter's `FdWaitTable` `waiting_thread` claim:
            // withhold on the shared OS poller until the claimer wakes and
            // re-arms in `green_fd_wait_rearm_for_reader`.
            ctx.green_fd_wait_withhold_claimed_process(id);
        }
        // R1 (`#22418`): wake ONLY the existing parked `waiting_thread` holder
        // whose registered interest accepts `id` (never wake an owner that did
        // not claim `id` in its select mask, nor a holder whose nested JTO wait
        // excludes `id`).
        ctx.green_fd_wait_wake_parked_claim_holder(id);
    }
    events
}

/// Process descriptor mask for post-`SelectTurn::Switched` event decoding
/// (GNU `Available` / `Writeok`, `src/process.c:5605-5625, 5964-6005`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumedSelectProcessMask {
    /// Wait does not service process output (e.g. `ProcessWaitPolicy::None`).
    None,
    /// GNU `just_this_one`: only this process fd was in the select mask.
    TargetOnly(ProcessId),
    /// GNU `compute_non_keyboard_wait_mask`: only process fds claimed by this
    /// thread (`waiting_thread == Some(reader)`).
    Claimed,
}

/// A wait of the current thread begins: put back the reads withheld for a
/// lock or `FdWaitTable` claim that now admits it (see [`sieve_admitted_readiness`]).
pub(crate) fn rearm_lock_admitted_reads(ctx: &mut neovm_eval::emacs_core::eval::Context) {
    let reader = ctx.threads().current_thread_id();
    for id in ctx.processes_mut().take_withheld_reads_admitting(reader) {
        let accepts_output = ctx
            .processes()
            .get(id)
            .is_some_and(process_filter_accepts_output);
        ctx.processes()
            .set_process_output_read_interest(id, accepts_output);
    }
    ctx.green_fd_wait_rearm_for_reader();
}

/// Resumed from a Green `SelectTurn::Switched` park: re-arm reads ONLY for
/// processes in THIS wait's select mask and return that mask so zero-time
/// post-select decoding ignores descriptors whose lock changed while this
/// thread was parked (attested GNU Emacs 31.1 R1B1 / R1C,
/// `src/process.c:5605-5625, 5964-6005`).
pub(crate) fn rearm_claimed_reads_for_resumed_select(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    mask: ResumedSelectProcessMask,
) -> Vec<ProcessId> {
    let jto_target = match mask {
        ResumedSelectProcessMask::None => return Vec::new(),
        ResumedSelectProcessMask::TargetOnly(id) => Some(id),
        ResumedSelectProcessMask::Claimed => None,
    };
    let mask_pids = ctx.green_fd_wait_rearm_for_select_mask(jto_target);
    for &id in &mask_pids {
        if ctx.processes_mut().release_withheld_read(id) {
            let accepts_output = ctx
                .processes()
                .get(id)
                .is_some_and(process_filter_accepts_output);
            ctx.processes()
                .set_process_output_read_interest(id, accepts_output);
        }
    }
    mask_pids
}

impl ProcessContextExt for neovm_eval::emacs_core::eval::Context {
    fn wait_while_network_process_connecting(&mut self, id: ProcessId) -> Result<(), Flow> {
        while self.processes().get(id).is_some_and(|proc| {
            proc.kind == ProcessKind::Network && process_status_is_connect(&proc.status)
        }) {
            let _ = self.wait_for_process_output(ProcessOutputWaitRequest::new(
                ProcessOutputWaitTiming::For(Duration::from_millis(20)),
                Some(id),
                false,
                true,
            ))?;
        }
        Ok(())
    }

    fn wait_for_nonblocking_tls_negotiation(&mut self, id: ProcessId) -> Result<(), Flow> {
        loop {
            let Some((stage, owner)) = self
                .processes()
                .get(id)
                .map(|proc| (proc.gnutls_initstage, proc.tls_handshake_owner()))
            else {
                return Ok(());
            };
            if stage != GnutlsInitStage::HandshakeTried {
                return Ok(());
            }
            match owner {
                TlsHandshakeOwner::BlockingOnStack => return Ok(()),
                TlsHandshakeOwner::None => {
                    // Initial non-blocking `gnutls-boot` already failed and
                    // left stage 8 with no active handshake loop.  Mirror GNU
                    // `send_process` -> `wait_for_tls_negotiation` by failing
                    // and deactivating the session so `send_process` errors
                    // promptly instead of spinning forever.
                    fail_nonblocking_tls_handshake(self, id);
                    return Ok(());
                }
                TlsHandshakeOwner::NonBlockingAsync => {
                    let _ = self.wait_for_process_output(ProcessOutputWaitRequest::new(
                        ProcessOutputWaitTiming::For(Duration::from_millis(20)),
                        Some(id),
                        false,
                        true,
                    ))?;
                }
            }
        }
    }

    fn send_process_input_reentrant(
        &mut self,
        id: ProcessId,
        input: &LispString,
    ) -> Result<(), Flow> {
        // Wait for any pending async TLS negotiation before queuing bytes so a
        // failing handshake signals cleanly instead of queuing and dropping data.
        self.wait_for_nonblocking_tls_negotiation(id)?;
        if self
            .processes_mut()
            .observe(UpdateStatusSite::SendProcess, id)
            .is_some_and(|observed| !observed.allows_send())
        {
            return Err(signal_process_not_running_in_manager(&self.processes(), id));
        }

        if !self.processes_mut().queue_input(id, input)? {
            return Err(signal("error", vec![Value::string("Process not found")]));
        }

        // A reentrant timer/filter cannot drive a suspended on-stack blocking
        // TLS handshake.  Retain application data until verification succeeds,
        // then flush it.
        if self.processes().get(id).is_some_and(|process| {
            process.gnutls_initstage == GnutlsInitStage::HandshakeTried
                && process.tls_handshake_owner() == TlsHandshakeOwner::BlockingOnStack
        }) {
            return Ok(());
        }

        loop {
            match self.processes_mut().flush_process_write_queue(id)? {
                ProcessWriteFlush::Drained => return Ok(()),
                ProcessWriteFlush::NoSource => {
                    if self
                        .processes_mut()
                        .observe(UpdateStatusSite::SendProcess, id)
                        .is_some_and(|observed| !observed.allows_send())
                    {
                        return Err(signal_process_not_running_in_manager(&self.processes(), id));
                    }
                    if self
                        .processes()
                        .get_any(id)
                        .is_some_and(process_is_harness_record_without_write_source)
                    {
                        return Ok(());
                    }
                    let name = self
                        .processes()
                        .get_any(id)
                        .map(|proc| process_name_runtime(proc.name))
                        .unwrap_or_else(|| id.to_string());
                    return Err(signal(
                        "error",
                        vec![Value::string(format!(
                            "Output file descriptor of {name} is closed"
                        ))],
                    ));
                }
                ProcessWriteFlush::Blocked => {
                    let _ = self.wait_for_process_output(ProcessOutputWaitRequest::new(
                        ProcessOutputWaitTiming::For(Duration::from_millis(20)),
                        None,
                        false,
                        true,
                    ))?;
                    if self
                        .processes_mut()
                        .observe(UpdateStatusSite::SendProcess, id)
                        .is_some_and(|observed| !observed.allows_send())
                    {
                        return Err(signal_process_not_running_in_manager(&self.processes(), id));
                    }
                }
            }
        }
    }
    fn setup_process_output_descriptor(&mut self, id: ProcessId) -> Result<(), Flow> {
        let coding = self
            .processes()
            .get_any(id)
            .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?
            .coding_encode
            .as_bare_symbol_id()
            .filter(|&symbol| symbol != sym_nil())
            .unwrap_or_else(sym_undecided);
        let state = ProcessEncodingState::initialized(
            neovm_text::encoding::RuntimeCodingSystem::from_symbol(coding),
            &self.coding_systems(),
            self.eol_conversion(),
        )?;
        self.processes_mut()
            .get_any_mut(id)
            .expect("setup does not invoke Lisp")
            .encoding_state = state;
        Ok(())
    }

    fn visible_process_read_config(&self) -> ProcessReadConfig {
        let readmax = self
            .visible_variable_value_or_nil("read-process-output-max")
            .as_fixnum()
            .unwrap_or(DEFAULT_READ_PROCESS_OUTPUT_MAX as i64)
            .clamp(1, READ_PROCESS_OUTPUT_MAX_CEILING as i64) as usize;
        let adaptive_value = self.visible_variable_value_or_nil("process-adaptive-read-buffering");
        let adaptive_read_buffering = if adaptive_value.is_nil() {
            0
        } else if adaptive_value == Value::T {
            1
        } else {
            2
        };

        ProcessReadConfig {
            readmax,
            adaptive_read_buffering,
        }
    }

    fn sync_process_read_config_from_visible_variables(&mut self) {
        let config = self.visible_process_read_config();
        self.processes_mut().set_default_read_config(config);
    }

    /// GNU kill_buffer_processes(nil), called after sentinel inhibition.
    #[cold]
    fn shutdown_processes_for_exit(&mut self) -> Result<(), Flow> {
        for id in self.processes().list_processes() {
            let Some(kind) = self.processes().get(id).map(|process| process.kind) else {
                continue;
            };
            match kind {
                ProcessKind::Real => {
                    self.processes_mut().hangup_real_process_for_buffer_kill(id);
                }
                ProcessKind::Network | ProcessKind::Serial | ProcessKind::Pipe => {
                    // Use the canonical delete transition. Sentinel inhibition
                    // lives in Eval and remains authoritative for callbacks.
                    self.delete_process_running_its_sentinel(id, true)?;
                }
            }
        }
        Ok(())
    }

    fn kill_buffer_processes(&mut self, buffer_id: BufferId) -> Result<(), Flow> {
        for id in self.processes().process_ids_for_buffer(buffer_id) {
            let Some(kind) = self.processes().get(id).map(|proc| proc.kind) else {
                continue;
            };
            if kind == ProcessKind::Real {
                self.processes_mut().hangup_real_process_for_buffer_kill(id);
                continue;
            }

            let was_terminal = self
                .processes()
                .get(id)
                .is_some_and(|proc| process_status_is_terminal_for_notify(&proc.status));
            let was_pending_notification = self
                .processes()
                .get(id)
                .is_some_and(|proc| proc.status_notify_pending);
            // GNU `kill_buffer_processes` calls `Fdelete_process` for a
            // network/serial/pipe process (src/process.c:8463-8464), so it
            // inherits the stamp/`status_notify`/remove ordering above.
            self.delete_process_running_its_sentinel(
                id,
                !was_terminal || was_pending_notification,
            )?;
        }
        Ok(())
    }

    fn run_async_process_callback_preserving_state(
        &mut self,
        callback: Value,
        args: Vec<Value>,
        kind: AsyncCallbackKind,
    ) -> Result<(), Flow> {
        let saved_match_data = self.match_data.clone();
        let saved_current_buffer = self.edit.buffers.current_buffer_id();
        let saved_waiting_for_input = self.waiting_for_user_input();
        let saved_deactivate_mark = self.eval_symbol("deactivate-mark").unwrap_or(Value::NIL);
        let specpdl_count = self.specpdl().len();

        let gc_roots = self.save_specpdl_roots();
        self.push_specpdl_root(callback);
        for arg in &args {
            self.push_specpdl_root(*arg);
        }
        // The saved state below lives only in Rust locals across the
        // callback (arbitrary Lisp): the saved match-data's searched string
        // and the saved deactivate-mark value are heap objects whose prior
        // roots the callback can replace (a new string-match, a plain setq).
        // Root them for the callback span; unbind_to pops these with the
        // specbinds. GNU parks the same state on its specpdl
        // (record_unwind_protect restore_match_data, keyboard.c/process.c).
        if let Some(neovm_text::emacs_core::regex::SearchedString::Heap(searched)) =
            saved_match_data
                .as_ref()
                .and_then(neovm_text::emacs_core::regex::MatchData::searched_string)
        {
            self.push_specpdl_root(*searched);
        }
        self.push_specpdl_root(saved_deactivate_mark);

        let result = self.run_main_lisp_in_read_char(|ctx| {
            ctx.try_specbind_or_unwind_to(specpdl_count, sym_inhibit_quit(), Value::T)?;
            ctx.try_specbind_or_unwind_to(specpdl_count, sym_last_nonmenu_event(), Value::T)?;
            ctx.apply(callback, args)
        });
        self.match_data = saved_match_data;
        if let Some(buffer_id) = saved_current_buffer {
            self.restore_current_buffer_if_live(buffer_id);
        }
        self.set_waiting_for_user_input(saved_waiting_for_input);
        // Restore deactivate-mark BEFORE unbinding: its saved value loses
        // its root when unbind_to pops the GcRoot above, and GNU's specpdl
        // ordering restores it under the still-bound inhibit-quit anyway.
        self.assign("deactivate-mark", saved_deactivate_mark);
        let result = self.unbind_to_with_result(specpdl_count, result);
        self.restore_specpdl_roots(gc_roots);

        self.finish_callback_flow(result, kind)
    }

    /// Resolve the control flow that escaped a timer/process callback after the
    /// callback's own state (buffer/deactivate-mark/specpdl/gc-roots) has been
    /// restored.
    ///
    /// GNU runs timer callbacks through `lisp/emacs-lisp/timer.el`
    /// `timer-event-handler`, which wraps the call in
    /// `condition-case-unless-debug err … (error …)`; process filters/sentinels
    /// in `src/process.c` (`read_process_output`/`exec_sentinel`) run with no
    /// surrounding handler at all.  In both cases an `error`-class *signal* is
    /// caught (and logged), but a non-local `throw` is NOT an error, so it
    /// propagates past the callback boundary to the matching outer `catch`.
    ///
    /// Mirroring that, a `Flow::Signal` is caught and logged here, while
    /// non-local control flow is propagated to the caller so it can reach the
    /// matching wait/catch boundary.  A throw to a tag with no live catch still
    /// becomes a `no-catch` error at the eval/thread boundary, as in GNU.
    ///
    /// `Flow::Shutdown` propagates for the same reason: GNU's `Fkill_emacs`
    /// never returns, so a callback that kills cannot be resumed and its exit
    /// code must not be swallowed here.
    fn finish_callback_flow(
        &mut self,
        result: EvalResult,
        kind: AsyncCallbackKind,
    ) -> Result<(), Flow> {
        match result {
            Ok(_) => Ok(()),
            Err(err) if err.is_signal() => {
                let rendered = neovm_eval::emacs_core::print::format_flow_with_eval(self, &err);
                tracing::warn!("{} callback error: {}", kind.label(), rendered);
                let Some(sig) = err.as_signal() else {
                    unreachable!("matched Flow::Signal above")
                };
                match kind.command_error_context() {
                    // GNU reports these through cmd_error_internal, whose
                    // default reporter writes to stderr and kills a batch
                    // session -- so the shutdown propagates and the work the
                    // error escaped from is not resumed.
                    Some(context) => {
                        let data = self.signal_error_data_value(sig);
                        self.report_command_error(data, context)
                    }
                    // Reported by the callback's own Lisp handler in GNU; the
                    // trace above is all this boundary owes.
                    None => Ok(()),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn run_process_filter_callback(
        &mut self,
        pid: ProcessId,
        filter: Value,
        data: LispString,
    ) -> Result<(), Flow> {
        let proc_val = Value::make_process(pid);
        let output_val = Value::heap_string(data);
        match ProcessFilterDispatch::from_lisp(filter) {
            ProcessFilterDispatch::Default => {
                let callback = Value::symbol(DEFAULT_PROCESS_FILTER_SYMBOL);
                self.run_async_process_callback_preserving_state(
                    callback,
                    vec![proc_val, output_val],
                    AsyncCallbackKind::ProcessFilter,
                )
            }
            ProcessFilterDispatch::Suspended => Ok(()),
            ProcessFilterDispatch::Callback(callback) => self
                .run_async_process_callback_preserving_state(
                    callback,
                    vec![proc_val, output_val],
                    AsyncCallbackKind::ProcessFilter,
                ),
        }
    }

    /// If `pid` is an implicit `:stderr` pipe whose owner also has a terminal
    /// status to publish, publish the OWNER's first.
    ///
    /// This is the ordering GNU gets for free from `status_notify`'s
    /// newest-first walk of the process alist (src/process.c:7886): the owner
    /// is created after its stderr pipe, so it is always the newer entry. Here
    /// the owner's exit may simply not have been polled yet when the pipe's EOF
    /// arrives, so the check has to be explicit -- including polling the
    /// owner's child status, which is what `status_notify` would already have
    /// seen via SIGCHLD by the time it runs.
    ///
    /// The return value says whether the pipe may notify in this pass.  A
    /// running owner with no pending status work does not block its pipe's
    /// sentinel.
    fn notify_stderr_pipe_owner_first(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
        outcome: &mut ProcessOutputServiceOutcome,
    ) -> Result<bool, Flow> {
        let Some(owner_id) = self.processes().stderr_pipe_owner(pid) else {
            return Ok(true);
        };
        let owner_already_notified = self.processes().get(owner_id).is_some_and(|owner| {
            process_status_is_terminal_for_notify(&owner.status) && !owner.status_notify_pending
        });
        if owner_already_notified {
            return Ok(true);
        }
        let mut owner_pending = self
            .processes()
            .get(owner_id)
            .is_some_and(|owner| owner.status_notify_pending);
        #[cfg(not(windows))]
        {
            owner_pending = owner_pending
                || (self.processes_mut().check_child_status_change(owner_id)
                    && self
                        .processes()
                        .get(owner_id)
                        .is_some_and(|owner| owner.status_notify_pending));
        }
        // The owner has status work pending: run it FIRST, then let the pipe
        // notify in this same pass.
        //
        // GNU's guarantee is ORDER, not delay.  `status_notify`
        // (`src/process.c:7873`) makes ONE pass over `Vprocess_alist` and the
        // owner sits ahead of its pipe, so the owner's sentinel runs while the
        // pipe is still attached and the pipe's runs immediately after -- both
        // before control returns to Lisp.
        //
        // Returning `false` here instead deferred the pipe to a LATER service
        // pass, and for a child that has already exited there may be no later
        // pass: its fd is at EOF, so nothing makes it ready again.  The pipe
        // then stayed in the process list with its sentinel unrun, and its
        // buffer never received the `"\n\nProcess NAME stderr finished"` line
        // GNU writes.  Measured against GNU 31.0.50: for
        // `echo 'to stderr' >&2` with a separate `:stderr` buffer, GNU ends
        // with `(process-list)` nil and the sentinel text in the buffer, while
        // this port listed `"NAME stderr"` still alive and the buffer holding
        // only `"to stderr"`.
        if owner_pending {
            outcome.absorb(self.run_process_status_notification(owner_id, target_process)?);
            return Ok(true);
        }
        #[cfg(windows)]
        {
            owner_pending = self.processes_mut().check_child_status_change(owner_id)
                && self
                    .processes()
                    .get(owner_id)
                    .is_some_and(|owner| owner.status_notify_pending);
            if owner_pending {
                outcome.absorb(self.run_process_status_notification(owner_id, target_process)?);
                return Ok(true);
            }
        }

        // The owner has not exited yet.  Let the pipe notify anyway -- GNU does.
        //
        // This used to hold the pipe back for a bounded grace period, waiting
        // for the owner to catch up.  That was compensating for the deferral
        // above, which sent the pipe to a later pass; with the owner notified
        // FIRST and the pipe let through in the same pass, the ordering
        // guarantee no longer needs a timer, and the timer was costing
        // correctness.  Measured against GNU 31.0.50 with a child that writes
        // stderr and exits, reading the buffer after `(sit-for 0.05)`:
        //
        //     GNU      "to stderr\n\nProcess NAME stderr finished", pipe gone
        //     with 100ms grace  "to stderr", pipe still in `process-list`
        //
        // -- the observation window was shorter than the grace, so Lisp saw a
        // pipe that GNU had already reaped and sentinel text that GNU had
        // already written.  At 0.3s and 1.0s the two agreed, which is the
        // signature of a delay rather than a disagreement.
        //
        // Waiting is not what GNU guarantees here in any case: when the owner
        // genuinely outlives its stderr, GNU removes the pipe too.  Verified
        // with `sh -c "printf boom 1>&2; exec 2>&-; sleep 0.3; printf x"`,
        // where GNU and this port both answer `GONE`.  What GNU guarantees is
        // the TIE-BREAK when both events are pending together, and that is the
        // owner-first branch above, not a timer.
        //
        // Re-measured after removing it: the guard test that motivated the
        // grace (`the_stderr_pipe_is_closed_and_attached_when_the_owner_sentinel_runs`,
        // 12 iterations, and formerly ~1 run in 10) passed 10 runs of 10 of the
        // whole process slice.
        Ok(true)
    }

    /// Drain an implicit `:stderr` pipe's available bytes through its filter,
    /// and close it if the drain reaches EOF, WITHOUT running its sentinel.
    ///
    /// That is GNU's division of labour, not a compromise: the fd-scan loop
    /// gives a pipe connection its terminal status as soon as a read returns 0
    /// (src/process.c:6072-6080), and `status_notify` runs the sentinel later.
    /// Deferring the sentinel is what the split-stderr wait wants -- a targeted
    /// wait for the owner must not run the pipe's sentinel early -- but
    /// deferring the STATUS with it left the pipe reading as `open` to the
    /// owner's sentinel, which is ledger entry 54.
    /// GNU's `setup_process_coding_systems` (src/process.c:8380-8409) re-reads
    /// the process's buffer and filter every time either changes, so this is
    /// evaluated per read rather than cached on the process.
    fn process_output_sink(&self, id: ProcessId) -> ProcessOutputDestination {
        let fast_read = self.fast_read_process_output_enabled();
        let Some(proc) = self.processes().get(id) else {
            return ProcessOutputDestination::to_filter();
        };
        ProcessOutputDestination::of(proc, &self.edit.buffers, fast_read)
    }

    /// GNU's `fast_read_process_output` (src/process.c:8980), the Lisp variable
    /// `fast-read-process-output'.
    fn fast_read_process_output_enabled(&self) -> bool {
        !self
            .visible_variable_value_or_nil("fast-read-process-output")
            .is_nil()
    }

    fn poll_process_stdout_output_without_status_detailed(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
    ) -> Result<(ProcessOutputServiceOutcome, ProcessOutputDrainDisposition), Flow> {
        let mut outcome = ProcessOutputServiceOutcome::default();
        let is_target = target_process == Some(pid);
        let sink = self.process_output_sink(pid);
        // This probe also runs for a live owner when its stderr reaches EOF.
        // Yield after one read just like the normal readiness service path.
        let disposition = match self.read_process_output_recording_coding(pid, sink)? {
            ProcessOutputRead::Data { data, bytes_read } => {
                if bytes_read > 0 {
                    outcome.record_activity(is_target);
                }
                if !data.is_empty() {
                    let filter = self
                        .processes()
                        .get(pid)
                        .map(|p| p.filter)
                        .unwrap_or(Value::NIL);
                    self.run_process_filter_callback(pid, filter, data)?;
                }
                if bytes_read > 0 {
                    ProcessOutputDrainDisposition::Output
                } else {
                    ProcessOutputDrainDisposition::Blocked
                }
            }
            ProcessOutputRead::WouldBlock => ProcessOutputDrainDisposition::Blocked,
            ProcessOutputRead::Eof | ProcessOutputRead::NoSource => {
                ProcessOutputDrainDisposition::Terminal
            }
            ProcessOutputRead::Failed => {
                self.processes_mut().retire_process_at_read_failure(pid);
                ProcessOutputDrainDisposition::Terminal
            }
        };
        Ok((outcome, disposition))
    }

    fn poll_process_stdout_output_without_status(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
    ) -> Result<(ProcessOutputServiceOutcome, bool), Flow> {
        let (outcome, disposition) =
            self.poll_process_stdout_output_without_status_detailed(pid, target_process)?;
        Ok((
            outcome,
            disposition == ProcessOutputDrainDisposition::Output,
        ))
    }

    fn run_process_sentinel_callback(
        &mut self,
        pid: ProcessId,
        sentinel: Value,
        message: &str,
    ) -> Result<(), Flow> {
        // GNU inhibits sentinel invocation in shut_down_emacs before killing
        // processes or auto-saving (emacs.c:3155; process.c:7800-7809). This
        // also covers processes created by an auto-save file handler. Hook
        // execution is still InProgress, so its sentinels remain eligible.
        if sentinel.is_nil()
            || self.shutdown_phase == neovm_eval::emacs_core::eval::ShutdownPhase::Dying
        {
            return Ok(());
        }
        // GNU has no per-process sentinel recursion guard: `exec_sentinel`
        // (src/process.c:7800) only checks the global `inhibit_sentinels`,
        // which is set during shutdown (emacs.c:3155).  Nested invocations are
        // real: a sentinel that kills its own buffer runs `Fdelete_process` ->
        // `status_notify (p, NULL)` (:1129), which stamps a fresh tick (:1128)
        // and calls this sentinel again while the outer call is still on the
        // stack -- url-http's retry depends on it.  The tick discipline
        // (`update_tick = tick` before `exec_sentinel`, :7894, :7935) is what
        // prevents a *notification* from running twice; a recursion guard here
        // would instead drop a legitimately new status change.
        self.run_async_process_callback_preserving_state(
            sentinel,
            vec![Value::make_process(pid), Value::string(message)],
            AsyncCallbackKind::ProcessSentinel,
        )
    }

    /// The sentinel for a process this port has already taken out of the live
    /// table.  Only `continue-process` reaches it now, and its `"continued"`
    /// notification retires nothing.
    fn notify_process_status_sentinel(&mut self, pid: ProcessId) -> Result<(), Flow> {
        let Some(notification) =
            ProcessStatusNotification::for_retired_process(self.processes(), pid)
        else {
            return Ok(());
        };
        // GNU `status_notify`'s `p->update_tick = p->tick;` (:7894, :7935).
        // This is the notification `process_send_signal` runs at :7181 for the
        // SIGCONT tick it moved at :7178; without the mark, that tick would
        // still be standing and the wait's own walk would run the sentinel a
        // second time.
        self.processes_mut().mark_status_change_notified(pid);
        self.run_status_notification_sentinel(notification)
    }

    /// GNU `Fdelete_process` (src/process.c:1083-1156), which is not "remove,
    /// then notify" but "stamp, `status_notify`, remove":
    ///
    /// * :1123-1148 stamps the terminal status and kills the child;
    /// * :1129 / :1149 call `status_notify`, which takes the
    ///   `delete-exited-processes` decision (:7926-7929) and only then runs the
    ///   sentinel (:7937) -- so with the flag nil the sentinel still sees its
    ///   own process in `process-list`;
    /// * :1153 removes it unconditionally, after the sentinel has returned.
    ///
    /// Measured, `emacs -Q --batch`, GNU Emacs 31.0.90, with
    /// `delete-exited-processes` nil:
    ///
    /// ```text
    /// PW169-DELETE-KEEP-SENTINEL: (:event "killed" :get-buffer-process t
    ///                              :get-process t :in-process-list t)
    /// PW169-DELETE-KEEP-AFTER:    (:get-process nil :in-process-list nil)
    /// ```
    ///
    /// This port used to remove unconditionally before the sentinel, which was
    /// right for the default flag and wrong for the other setting -- the same
    /// class as the exit-path inversion this entry fixes, in the opposite
    /// direction.
    fn delete_process_running_its_sentinel(
        &mut self,
        id: ProcessId,
        run_sentinel: bool,
    ) -> Result<(), Flow> {
        if !self.processes_mut().stamp_process_for_delete(id) {
            // Already gone: `delete-process` is idempotent and runs no sentinel.
            self.processes_mut().delete_process(id);
            return Ok(());
        }
        let result = if run_sentinel {
            let disposition = self.exited_process_disposition();
            match ProcessStatusNotification::settle_status_and_retire(
                self.processes_mut(),
                id,
                ProcessIoTeardown::Terminal,
                disposition,
            ) {
                Some(notification) => self.run_status_notification_sentinel(notification),
                None => Ok(()),
            }
        } else {
            Ok(())
        };
        // GNU's trailing `remove_process` (:1153) is unconditional, and it runs
        // even when the sentinel signalled -- `exec_sentinel` swallows the
        // error in its own `internal_condition_case_1` (:7845-7848), so the
        // removal is never skipped.  Reap before propagating, for the same
        // reason.
        self.processes_mut().reap_exited_process(id);
        result
    }

    fn run_process_log_callback(
        &mut self,
        log: Value,
        server_id: ProcessId,
        client_id: ProcessId,
        message: &str,
    ) -> Result<(), Flow> {
        if log.is_nil() {
            return Ok(());
        }

        self.run_async_process_callback_preserving_state(
            log,
            vec![
                Value::make_process(server_id),
                Value::make_process(client_id),
                Value::string(message),
            ],
            AsyncCallbackKind::ServerLog,
        )
    }

    fn poll_process_output_for_service_request(
        &mut self,
        request: &ProcessOutputServiceRequest,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let target_process = request.target_process();
        let just_this_one_target = request.just_this_one_target();
        let mut proc_ids = request.live_processes(self.processes().live_process_ids());
        retain_read_admitted(self, &mut proc_ids, just_this_one_target);
        self.green_fd_wait_clear_ready_pending_batch(&proc_ids);
        let mut outcome = ProcessOutputServiceOutcome::default();
        for &pid in &proc_ids {
            match advance_nonblocking_tls_handshake(self, pid)? {
                NonBlockingTlsAdvance::Inactive | NonBlockingTlsAdvance::StillPending => {}
                NonBlockingTlsAdvance::BecameReady | NonBlockingTlsAdvance::Failed => {
                    outcome.record_serviced();
                }
            }
        }
        outcome.absorb(self.service_process_output_for_ids(
            proc_ids,
            target_process,
            just_this_one_target,
            true,
            ProcessOutputServicePass::Readiness(request.minimum_drain()),
        )?);
        Ok(outcome)
    }

    fn poll_process_output_with_writable_for_service_request(
        &mut self,
        request: &ProcessOutputServiceRequest,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let target_process = request.target_process();
        let just_this_one_target = request.just_this_one_target();
        let mut proc_ids = request.live_processes(self.processes().live_process_ids());
        retain_read_admitted(self, &mut proc_ids, just_this_one_target);
        self.green_fd_wait_clear_ready_pending_batch(&proc_ids);
        let mut outcome = ProcessOutputServiceOutcome::default();
        for &pid in &proc_ids {
            // Post-select fallback when `wait_for_backend_events` could not
            // borrow the shared OS poller (`NativePollLease` held by another
            // owner): advance writable-side work (`:nowait` TCP connect
            // completion, nonblocking TLS handshake, and queued writes) before
            // the readable-side readiness pass, without altering pre-select
            // `WaitProcessService::Poll` semantics.
            if self
                .processes()
                .get(pid)
                .is_some_and(process_pending_connect_ready_for_poll)
            {
                match {
                    let mode = self.symbol_mode();
                    self.processes_mut()
                        .complete_pending_network_connect(pid, mode)?
                } {
                    PendingNetworkConnectCompletion::None => {}
                    PendingNetworkConnectCompletion::Retrying => {
                        outcome.record_serviced();
                    }
                    PendingNetworkConnectCompletion::Connected { sentinel } => {
                        let deferred_async_tls = self.processes().get(pid).is_some_and(|proc| {
                            proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
                                && proc.tls_handshake_owner() == TlsHandshakeOwner::NonBlockingAsync
                        });
                        if deferred_async_tls {
                            self.setup_process_output_descriptor(pid)?;
                            outcome.record_serviced();
                        } else {
                            self.finish_connected_tls_before_sentinel(pid, sentinel)?;
                            self.setup_process_output_descriptor(pid)?;
                            outcome.record_serviced();
                            self.run_process_sentinel_callback(pid, sentinel, "open\n")?;
                        }
                    }
                    PendingNetworkConnectCompletion::Failed { sentinel, code } => {
                        outcome.record_serviced();
                        self.processes_mut().mark_status_change_notified(pid);
                        self.run_process_sentinel_callback(
                            pid,
                            sentinel,
                            &format!("failed with code {code}\n"),
                        )?;
                    }
                    PendingNetworkConnectCompletion::DnsFailed => {
                        outcome.record_serviced();
                    }
                }
            }
            match advance_nonblocking_tls_handshake(self, pid)? {
                NonBlockingTlsAdvance::Inactive => {
                    if self
                        .processes()
                        .get(pid)
                        .is_some_and(|proc| !proc.write_queue.is_nil())
                    {
                        match self.processes_mut().flush_process_write_queue(pid)? {
                            ProcessWriteFlush::Drained | ProcessWriteFlush::Blocked => {
                                outcome.record_serviced();
                            }
                            ProcessWriteFlush::NoSource => {}
                        }
                    }
                }
                NonBlockingTlsAdvance::StillPending => {}
                NonBlockingTlsAdvance::BecameReady | NonBlockingTlsAdvance::Failed => {
                    outcome.record_serviced();
                }
            }
        }
        outcome.absorb(self.service_process_output_for_ids(
            proc_ids,
            target_process,
            just_this_one_target,
            true,
            ProcessOutputServicePass::Readiness(request.minimum_drain()),
        )?);
        Ok(outcome)
    }

    /// GNU `status_notify (NULL, WAIT_PROC)` (src/process.c:5554, :5854), with
    /// GNU's own visit set.
    ///
    /// `status_notify` is a `FOR_EACH_PROCESS` over the whole alist whose body
    /// is guarded per process by `p->tick != p->update_tick` (:7892), so the
    /// set is *"every process whose status changed since it was last
    /// notified"* -- and NOT *"every process the child-status sweep just
    /// stamped"*, which is what this function used to take.  The difference is
    /// the seven of GNU's eight `p->tick = ++process_tick;` sites that are not
    /// `handle_child_signal`'s (see [`StatusChangeSite`]): a status this port
    /// publishes from the pipe-EOF branch or a read failure left nothing
    /// behind that a later walk could pick up.  (A write `EPIPE` is NOT such
    /// a site: GNU's arm closes the write fd and touches no status, so the
    /// child's death reaches the walk as the SIGCHLD record.)
    ///
    /// `p->update_tick = p->tick` is set for the whole visit set FIRST, which
    /// is GNU's :7885-7894 and its stated reason -- *"Set this now, so that if
    /// new processes are created by sentinels that we run, we get called again
    /// to handle their status changes"*.  It is also what bounds the walk: a
    /// process this port declines to notify on this pass (a deferral GNU does
    /// not have) keeps its `status_notify_pending` and is serviced by the ready
    /// set, rather than being revisited by every later walk forever.
    fn notify_processes_with_unnotified_status_change(
        &mut self,
        target_process: Option<ProcessId>,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        if !self.processes().has_unnotified_status_change() {
            return Ok(ProcessOutputServiceOutcome::default());
        }
        let visit = self.processes().processes_with_unnotified_status_change();
        // GNU src/process.c:7885, `update_tick = process_tick;`, before running
        // sentinels so any status change produced by a sentinel advances
        // `process_tick` past `update_tick` and triggers another walk.
        self.processes_mut().mark_status_notify_walked();
        if visit.is_empty() {
            return Ok(ProcessOutputServiceOutcome::default());
        }
        child_status::record_status_notify_visits(visit.len());
        // GNU src/process.c:7894, `p->update_tick = p->tick;`, inside the
        // membership test and before anything else the visit does.
        for id in &visit {
            self.processes_mut().mark_status_change_notified(*id);
        }
        // `publish_status_before_readable_output` is GNU's order in
        // `status_notify` itself: it drains the process's remaining output
        // (:7896-7909) and then runs the sentinel, so the status is what the
        // visit is FOR.
        self.poll_process_output_for_status_notification(visit, target_process, true)
    }

    fn finish_process_tls_handshake(
        &mut self,
        id: ProcessId,
        map_error: fn(TlsBackendError) -> Flow,
    ) -> Result<(), Flow> {
        let result = (|| {
            loop {
                let proc = self.processes_mut().get_mut(id).ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("Process closed during TLS negotiation")],
                    )
                })?;
                let stream = proc.live_io_mut().tls_stream_mut().ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("TLS connection closed during negotiation")],
                    )
                })?;
                match stream.advance_handshake().map_err(map_error)? {
                    TlsHandshakeProgress::Ready => {
                        proc.gnutls_initstage = GnutlsInitStage::Ready;
                        proc.set_tls_handshake_owner(TlsHandshakeOwner::None);
                        let accepts_output = process_filter_accepts_output(proc);
                        self.processes()
                            .set_process_output_read_interest(id, accepts_output);
                        self.processes_mut().flush_process_write_queue(id)?;
                        return Ok(());
                    }
                    TlsHandshakeProgress::Pending(interest) => {
                        self.processes()
                            .set_tls_handshake_interest(id, Some(interest));
                        self.wait_for_tls_handshake(id)?;
                    }
                }
            }
        })();
        if result.is_err() {
            self.processes_mut().delete_process(id);
        }
        result
    }

    fn finish_connected_tls_before_sentinel(
        &mut self,
        id: ProcessId,
        sentinel: Value,
    ) -> Result<(), Flow> {
        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(sentinel);
        let result = if self.processes().get(id).is_some_and(|proc| {
            proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
                && proc.tls_handshake_owner() == TlsHandshakeOwner::BlockingOnStack
        }) {
            self.finish_process_tls_handshake(id, signal_gnutls_boot_error)
        } else {
            Ok(())
        };
        self.restore_specpdl_roots(roots);
        result
    }

    fn poll_ready_process_output_for_service_request(
        &mut self,
        mut events: ProcessWaitEvents,
        request: &ProcessOutputServiceRequest,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let just_this_one_target = request.just_this_one_target();
        // Child-status notifications (GNU `status_notify`, src/process.c:7873)
        // are NOT masked by per-process thread locks: extract them before
        // `sieve_admitted_readiness` filters I/O descriptors.
        let child_status_processes = std::mem::take(&mut events.child_status_processes);
        let events = sieve_admitted_readiness(self, events, just_this_one_target);
        self.green_fd_wait_clear_ready_pending_batch(&events.ready_processes);
        let target_process = request.target_process();
        let mut outcome = ProcessOutputServiceOutcome::default();
        let mut newly_ready_tls_ids = Vec::new();

        let writable_processes = request.ready_processes(events.writable_processes_ref().to_vec());
        for pid in writable_processes {
            match {
                let mode = self.symbol_mode();
                self.processes_mut()
                    .complete_pending_network_connect(pid, mode)?
            } {
                PendingNetworkConnectCompletion::None => {}
                PendingNetworkConnectCompletion::Retrying => {
                    outcome.record_serviced();
                }
                PendingNetworkConnectCompletion::Connected { sentinel } => {
                    let deferred_async_tls = self.processes().get(pid).is_some_and(|proc| {
                        proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
                            && proc.tls_handshake_owner() == TlsHandshakeOwner::NonBlockingAsync
                    });
                    if deferred_async_tls {
                        self.setup_process_output_descriptor(pid)?;
                        outcome.record_serviced();
                    } else {
                        self.finish_connected_tls_before_sentinel(pid, sentinel)?;
                        self.setup_process_output_descriptor(pid)?;
                        // GNU services :nowait completion inside the wait and
                        // keeps waiting (only read bytes complete the wait).
                        outcome.record_serviced();
                        self.run_process_sentinel_callback(pid, sentinel, "open\n")?;
                    }
                }
                PendingNetworkConnectCompletion::Failed { sentinel, code } => {
                    outcome.record_serviced();
                    // GNU's :6141 bump is consumed by the `status_notify` of
                    // the wait it happened inside; this port runs the sentinel
                    // in the same pass, so the tick is spent here.
                    self.processes_mut().mark_status_change_notified(pid);
                    self.run_process_sentinel_callback(
                        pid,
                        sentinel,
                        &format!("failed with code {code}\n"),
                    )?;
                }
                PendingNetworkConnectCompletion::DnsFailed => {
                    outcome.record_serviced();
                }
            }
            match advance_nonblocking_tls_handshake(self, pid)? {
                NonBlockingTlsAdvance::Inactive => {
                    match self.processes_mut().flush_process_write_queue(pid)? {
                        ProcessWriteFlush::Drained | ProcessWriteFlush::Blocked => {
                            outcome.record_serviced();
                        }
                        ProcessWriteFlush::NoSource => {}
                    }
                }
                NonBlockingTlsAdvance::StillPending => {}
                NonBlockingTlsAdvance::BecameReady => {
                    outcome.record_serviced();
                    newly_ready_tls_ids.push(pid);
                }
                NonBlockingTlsAdvance::Failed => {
                    outcome.record_serviced();
                }
            }
        }

        let mut proc_ids = request.ready_processes(events.ready_processes_ref().to_vec());
        for &pid in &proc_ids {
            match advance_nonblocking_tls_handshake(self, pid)? {
                NonBlockingTlsAdvance::Inactive | NonBlockingTlsAdvance::StillPending => {}
                NonBlockingTlsAdvance::BecameReady => {
                    outcome.record_serviced();
                    newly_ready_tls_ids.push(pid);
                }
                NonBlockingTlsAdvance::Failed => {
                    outcome.record_serviced();
                }
            }
        }
        proc_ids.extend(newly_ready_tls_ids);
        outcome.absorb(self.service_process_output_for_ids(
            proc_ids,
            target_process,
            just_this_one_target,
            false,
            ProcessOutputServicePass::Readiness(request.minimum_drain()),
        )?);

        // A successful normal read of wait_proc restarts GNU's loop in
        // MINIMUM (:6021-6024). Leave the child-status wake for that turn so
        // timers armed by the filter run before status_notify.
        if request.minimum_drain().is_some() && outcome.has_target_process_activity() {
            return Ok(outcome);
        }

        if !child_status_processes.is_empty() {
            let mut saw_child_status = false;
            for pid in dedupe_process_ids(child_status_processes) {
                let defer_pty = self
                    .processes()
                    .get(pid)
                    .is_some_and(process_defers_status_poll_while_readable_pty);
                if !defer_pty && self.processes_mut().check_child_status_change(pid) {
                    saw_child_status = true;
                }
            }
            if saw_child_status {
                outcome
                    .absorb(self.notify_processes_with_unnotified_status_change(target_process)?);
            }
        }

        Ok(outcome)
    }

    /// Service every visited source, including the full final output drain
    /// before a terminal sentinel. Unlike a readiness pass, this walk never
    /// yields between sources or advances the round-robin cursor.
    fn poll_process_output_for_status_notification(
        &mut self,
        proc_ids: Vec<ProcessId>,
        target_process: Option<ProcessId>,
        publish_status_before_readable_output: bool,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        self.service_process_output_for_ids(
            proc_ids,
            target_process,
            None,
            publish_status_before_readable_output,
            ProcessOutputServicePass::StatusNotification,
        )
    }

    /// Test-only entry point for the readiness pass. Production enters it via
    /// `poll_process_output_for_service_request` / the wait events.
    #[cfg(any(test, feature = "test-support"))]
    fn poll_process_output_for_readiness(
        &mut self,
        proc_ids: Vec<ProcessId>,
        target_process: Option<ProcessId>,
        publish_status_before_readable_output: bool,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        self.service_process_output_for_ids(
            proc_ids,
            target_process,
            None,
            publish_status_before_readable_output,
            ProcessOutputServicePass::Readiness(None),
        )
    }

    /// GNU `status_notify` drains the terminated process's complete output
    /// topology before publishing its status and running its sentinel.  Return
    /// the resulting wait activity so output completes only a wait whose
    /// target admits that stream; running the sentinel merely services it.
    fn run_process_status_notification(
        &mut self,
        pid: ProcessId,
        target_process: Option<ProcessId>,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let mut outcome = ProcessOutputServiceOutcome::default();
        let owner_is_target = target_process.is_none_or(|target| target == pid);

        // GNU's `status_notify` calls `bset_update_mode_line` on the process's
        // buffer when its status changed (process.c:7940), because
        // `mode-line-process` renders that status. This is the one trigger
        // whose staleness is invisible to the editing user until the process
        // exits, so it must not depend on some later edit to repaint.
        self.mark_chrome_dirty_all();

        // Drain the owner's primary stream before exposing its terminal
        // status.  In GNU this happens while `status_notify` walks every
        // process whose tick changed.
        let mut saw_owner_output = false;
        while let ProcessOutputRead::Data { data, bytes_read } = {
            let sink = self.process_output_sink(pid);
            self.read_process_output_recording_coding(pid, sink)?
        } {
            if bytes_read > 0 {
                saw_owner_output = true;
                outcome.record_activity(owner_is_target);
            }
            if !data.is_empty() {
                let filter = self
                    .processes()
                    .get(pid)
                    .map(|p| p.filter)
                    .unwrap_or(Value::NIL);
                self.run_process_filter_callback(pid, filter, data)?;
            }
        }
        if let Some(proc) = self.processes_mut().get_mut(pid)
            && process_should_defer_explicit_coding_status_after_output(proc, saw_owner_output)
        {
            proc.explicit_coding_status_deferred_once = true;
            return Ok(outcome);
        }

        // A `:stderr` destination is represented by an implicit pipe process,
        // but it is still part of this child's output topology.  The child has
        // exited, so every byte it wrote is now readable before EOF.  Drain
        // those bytes through the stderr process's own filter before the main
        // sentinel runs; asynchronous clients commonly inspect that buffer in
        // the sentinel.  Keep wait accounting attached to the stderr process,
        // as GNU does when WAIT_PROC names only the owner.
        let stderr_id = self
            .processes()
            .get(pid)
            .and_then(|proc| process_value_to_id(&proc.stderrproc));
        if let Some(stderr_id) = stderr_id.filter(|id| self.processes().get(*id).is_some()) {
            outcome.absorb(self.drain_associated_stderr_output_without_notifying(
                stderr_id,
                target_process,
                ProcessOutputReadPolicy::FinalDrain,
            )?);
        }

        // GNU `status_notify` settles the status, builds the message and takes
        // the `delete-exited-processes' removal decision (src/process.c:
        // 7914-7929) BEFORE `exec_sentinel' (:7937), so an exit sentinel sees
        // its own process already gone from `process-list'/`get-process'/
        // `get-buffer-process'.  This port had the two halves the other way
        // round (ledger 165, found and not fixed; ledger 169, fixed).  The
        // ordering is now the type's, not this function's: the notification
        // cannot be built without the retirement having happened, and it
        // carries the sentinel arguments that a post-retirement `get` could no
        // longer supply.
        let disposition = self.exited_process_disposition();
        let notification = ProcessStatusNotification::settle_status_and_retire(
            self.processes_mut(),
            pid,
            ProcessIoTeardown::Terminal,
            disposition,
        );
        if let Some(notification) = notification {
            self.run_status_notification_sentinel(notification)?;
        }
        outcome.record_serviced();
        Ok(outcome)
    }
}

impl ProcessContextInternalExt for neovm_eval::emacs_core::eval::Context {
    /// GNU `status_notify`'s branch on `delete_exited_processes`
    /// (src/process.c:7926-7929); the variable is `DEFVAR_BOOL`'d at :8916 with
    /// default 1.  Read once per notification, as GNU reads the C variable, so
    /// a sentinel that rebinds it cannot change the decision already taken for
    /// its own process.
    fn exited_process_disposition(&self) -> ExitedProcessDisposition {
        ExitedProcessDisposition::from_delete_exited_processes(
            self.visible_variable_value_or_nil("delete-exited-processes")
                .is_truthy(),
        )
    }

    /// Read one run of a process's output and record the coding system it was
    /// decoded with -- GNU's `read_process_output_set_last_coding_system`
    /// (src/process.c:6417-6446), which runs after EVERY decoded run, buffer
    /// destination and Lisp filter alike (:6506 and :6565).
    ///
    /// It does three things with one answer, and all three are observable:
    ///
    /// * `Vlast_coding_system_used` becomes `CODING_ID_NAME (coding->id)` --
    ///   the id BOTH of GNU's rewrites have had their turn at, so it carries
    ///   the character code `detect_coding` chose (src/coding.c:6751) as well
    ///   as the end-of-line type `adjust_coding_eol_type` chose (:6805).
    /// * When that differs from the process's own decode coding system, the
    ///   process's slot is REPLACED by it (`pset_decode_coding_system`, :6425).
    ///   That is how both detections become sticky: GNU decodes a subprocess
    ///   through ONE `struct coding_system`, so the second chunk of output is
    ///   decoded by whatever the first chunk resolved to.  Measured under GNU
    ///   31.0.90, a child writing `a CRLF b CRLF` and then, after a pause,
    ///   `x CR y CR` reads as `(97 10 98 10 120 13 121 13)` -- the second
    ///   chunk's bare CRs survive because the process is dos by then, where
    ///   re-detecting per chunk would call them `mac` and eat them.  The two
    ///   axes go sticky INDEPENDENTLY, because `undecided-dos` is still type
    ///   `Qundecided`: a first chunk of `a CRLF b CRLF` under `undecided`
    ///   reports `undecided-dos`, and a later chunk of `caf <c3> <a9> CR LF`
    ///   moves it on to `utf-8-dos`.
    /// * When the process's ENCODE coding system is still nil, it is completed
    ///   from the decode answer with `coding_inherit_eol_type` (:6442-6444).
    ///
    /// This is the only way to turn a [`ProcessBytesRead`] into a
    /// [`ProcessOutputRead`], so no driver on this side can consume process
    /// output without the write-back having happened.
    fn read_process_output_recording_coding(
        &mut self,
        id: ProcessId,
        destination: ProcessOutputDestination,
    ) -> Result<ProcessOutputRead, Flow> {
        let symbol_mode = self.symbol_mode();
        // GNU detect_coding reads the live DEFVAR_BOOL when output arrives,
        // independently of the binding at process creation or any lexenv.
        let global_null_inhibition = self
            .forwarded_variable_value(sym_inhibit_null_byte_detection())
            .unwrap_or(Value::NIL)
            .is_truthy();
        // Stage one: the read.  It borrows the `ProcessManager` mutably out of
        // `self` and gives it back with a [`PendingProcessRun`] -- bytes and a
        // settled coding system, no text.  It no longer needs
        // `inhibit-eol-conversion': the trailing-CR lookahead that made it
        // matter is `eol_dos`, and `eol_dos` is the DECODER's, as it is in GNU
        // (src/coding.c:1250-1251).
        let reader_id = self.threads().current_thread_id();
        let (processes, coding_systems) = self.processes_and_coding_systems_mut();
        let (run, bytes_read, last_block) = match processes.read_process_output_result(
            id,
            destination,
            coding_systems,
            symbol_mode,
            global_null_inhibition,
        ) {
            ProcessBytesRead::Data { run, bytes_read } => {
                if bytes_read > 0 {
                    processes.record_process_bytes_read(id, bytes_read as u64, reader_id);
                }
                (run, bytes_read, false)
            }
            ProcessBytesRead::EofAfterLastBlock { run } => (run, 0, true),
            // `read_and_insert_process_output` returned at :6464 without
            // decoding, so stages two and three below have nothing to do:
            // no text for a filter, no `last-coding-system-used', no
            // sticky rewrite of the process's coding system.  The count
            // still travels, because GNU's caller counts the read as
            // activity whether or not anything was made of it.
            ProcessBytesRead::Discarded { bytes_read } => {
                if bytes_read > 0 {
                    processes.record_process_bytes_read(id, bytes_read as u64, reader_id);
                }
                return Ok(ProcessOutputRead::Data {
                    data: LispString::from_utf8(""),
                    bytes_read,
                });
            }
            ProcessBytesRead::WouldBlock => return Ok(ProcessOutputRead::WouldBlock),
            ProcessBytesRead::Failed => return Ok(ProcessOutputRead::Failed),
            ProcessBytesRead::Eof => return Ok(ProcessOutputRead::Eof),
            ProcessBytesRead::NoSource => return Ok(ProcessOutputRead::NoSource),
        };
        // Stage two: the decode, with the whole `Context` in hand because GNU's
        // decoder needs the whole editor -- ISO-2022's designations, CCL
        // programs and charset lists live in the evaluator, and
        // `:post-read-conversion` IS the evaluator.
        let decoded = self.decode_pending_process_run(run)?;
        // Stage three: GNU's `read_process_output_set_last_coding_system`
        // (src/process.c:6417-6459), which runs after EVERY decoded run.
        self.record_process_run_coding(id, decoded.run.coding);
        self.processes_mut()
            .finish_process_run(id, decoded.run.carryover, decoded.decoder);
        if last_block {
            // GNU's zero-byte last block is delivered from INSIDE the read --
            // `read_and_dispose_of_process_output` calls the filter itself
            // (src/process.c:6567-6572) -- and `read_process_output` then
            // returns 0, which is the end of file its caller acts on (:6345).
            // Doing both here is what keeps the two from being separable: the
            // only variant that can carry a last block is consumed here, so no
            // drain loop can see an EOF whose last block was never decoded.
            // The text is empty unless a `:post-read-conversion` inserted some
            // of its own, which GNU counts into `coding->produced_char`
            // (src/coding.c:8194) and hands to the filter like any other run.
            if !decoded.run.text.is_empty() {
                let filter = self
                    .processes()
                    .get(id)
                    .map(|p| p.filter)
                    .unwrap_or(Value::NIL);
                self.run_process_filter_callback(id, filter, decoded.run.text)?;
            }
            return Ok(ProcessOutputRead::Eof);
        }
        Ok(ProcessOutputRead::Data {
            data: decoded.run.text,
            bytes_read,
        })
    }

    /// Run one [`PendingProcessRun`] through the shared decoder.
    ///
    /// GNU protects the decode, not only the filter: `specbind (Qinhibit_quit,
    /// Qt)` and `specbind (Qlast_nonmenu_event, Qt)` are at
    /// src/process.c:6537-6538, BEFORE either branch's
    /// `decode_coding_c_string` (:6502 through `read_and_insert_process_output`,
    /// :6562 for the filter), and the nonrecursive match-data save is at
    /// :6541-6556.  Once the decode evaluates Lisp those bindings stop being a
    /// filter-only concern, so they are taken here rather than only in
    /// [`Self::run_process_filter_callback`].
    ///
    /// What is NOT taken here is `inhibit-modification-hooks`.  GNU binds it in
    /// `read_and_insert_process_output` alone (:6501), around a decode that
    /// writes straight into the process buffer, "because that might modify the
    /// buffer, while we rely on process_coding.produced".  This port's decode
    /// produces a string in a work buffer -- which is GNU's own shape for the
    /// filter branch, `dst_object` `Qt` (src/coding.c:8133-8137) -- and the
    /// process buffer is written afterwards by the insertion path, with the
    /// change hooks GNU's `signal_after_change` (:6510) runs.
    fn decode_pending_process_run(
        &mut self,
        run: PendingProcessRun,
    ) -> Result<DecodedPendingProcessRun, Flow> {
        let PendingProcessRun {
            coding,
            bytes,
            mut decoder,
            block,
        } = run;
        let saved_match_data = self.match_data.clone();
        let specpdl_count = self.specpdl().len();
        let decoded = (|| {
            self.try_specbind_or_unwind_to(specpdl_count, sym_inhibit_quit(), Value::T)?;
            self.try_specbind_or_unwind_to(specpdl_count, sym_last_nonmenu_event(), Value::T)?;
            coding.decode_in_context(self, &bytes, &mut decoder, block)
        })();
        // The `?` is deliberately AFTER the unwind, not on the call: a
        // `:post-read-conversion` that signals must still leave the bindings
        // popped and the match data restored, which is what GNU's specpdl does
        // for it.  The bytes of a run whose decode signalled are lost in both
        // editors -- GNU's error escapes `read_process_output` before
        // `read_process_output_set_last_coding_system` can store the carryover.
        let decoded = match decoded {
            Ok(decoded) => self
                .unbind_to_with_result(specpdl_count, Ok(Value::NIL))
                .map(|_| decoded),
            Err(flow) => match self.unbind_to_with_result(specpdl_count, Err(flow)) {
                Err(flow) => Err(flow),
                Ok(_) => unreachable!("unwinding an error cannot produce a value"),
            },
        };
        self.match_data = saved_match_data;
        Ok(DecodedPendingProcessRun {
            run: decoded?,
            decoder,
        })
    }

    /// The write-back itself.
    fn record_process_run_coding(&mut self, id: ProcessId, coding: ProcessRunCoding) {
        let used = coding.used;
        let used_symbol = Value::from_sym_id(used.symbol());
        self.set_variable("last-coding-system-used", used_symbol);

        // `if (!EQ (p->decode_coding_system, Vlast_coding_system_used))`, :6423.
        let Some(proc) = self.processes_mut().get_mut(id) else {
            return;
        };
        if neovm_value::value::eq_value(&proc.coding_decode, &used_symbol) {
            return;
        }
        proc.coding_decode = used_symbol;
        if !proc.coding_encode.is_nil() {
            return;
        }
        // "If a coding system for encoding is not yet decided, we set it as the
        // same as coding-system for decoding" (:6431-6433).
        let coding = used.inherit_unix_eol_type(&self.coding_systems());
        // Inheritance was derived from a registered decoder coding above.
        let state = ProcessEncodingState::initialized(
            coding,
            &self.coding_systems(),
            self.eol_conversion(),
        )
        .expect("inherited coding is registered");
        if let Some(proc) = self.processes_mut().get_mut(id) {
            proc.coding_encode = Value::from_sym_id(coding.symbol());
            proc.encoding_state = state;
        }
    }

    fn drain_associated_stderr_output_without_notifying(
        &mut self,
        stderr_id: ProcessId,
        target_process: Option<ProcessId>,
        policy: ProcessOutputReadPolicy,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let mut outcome = ProcessOutputServiceOutcome::default();
        let is_target = target_process.is_none_or(|target| target == stderr_id);

        loop {
            let sink = self.process_output_sink(stderr_id);
            match self.read_process_output_recording_coding(stderr_id, sink)? {
                ProcessOutputRead::Data { data, bytes_read } => {
                    if bytes_read > 0 {
                        outcome.record_activity(is_target);
                    }
                    if !data.is_empty() {
                        let filter = self
                            .processes()
                            .get(stderr_id)
                            .map(|p| p.filter)
                            .unwrap_or(Value::NIL);
                        self.run_process_filter_callback(stderr_id, filter, data)?;
                    }
                    if policy == ProcessOutputReadPolicy::Live {
                        return Ok(outcome);
                    }
                }
                ProcessOutputRead::Eof | ProcessOutputRead::NoSource => {
                    self.processes_mut()
                        .retire_pipe_process_at_read_eof(stderr_id);
                    return Ok(outcome);
                }
                ProcessOutputRead::Failed => {
                    self.processes_mut()
                        .retire_process_at_read_failure(stderr_id);
                    return Ok(outcome);
                }
                ProcessOutputRead::WouldBlock => return Ok(outcome),
            }
        }
    }

    /// GNU `exec_sentinel` (src/process.c:7800), driven from a
    /// [`ProcessStatusNotification`] -- i.e. from arguments captured before the
    /// process was retired, never from a lookup that the retirement has
    /// invalidated.
    fn run_status_notification_sentinel(
        &mut self,
        notification: ProcessStatusNotification,
    ) -> Result<(), Flow> {
        self.run_process_sentinel_callback(
            notification.id(),
            notification.sentinel(),
            notification.message(),
        )
    }

    fn service_process_output_for_ids(
        &mut self,
        proc_ids: Vec<ProcessId>,
        target_process: Option<ProcessId>,
        just_this_one_target: Option<ProcessId>,
        publish_status_before_readable_output: bool,
        pass: ProcessOutputServicePass<'_>,
    ) -> Result<ProcessOutputServiceOutcome, Flow> {
        let mut proc_ids = dedupe_process_ids(proc_ids);

        if proc_ids.is_empty() {
            return Ok(ProcessOutputServiceOutcome::default());
        }
        match pass {
            ProcessOutputServicePass::Readiness(_) => {
                // GNU's select masks leave out descriptors locked to or
                // claimed by another thread (src/process.c:585-676), so this
                // wait never reads them. `status_notify` is not masked: the
                // StatusNotification pass drains and notifies every process
                // (:7873-7940).
                retain_read_admitted(self, &mut proc_ids, just_this_one_target);
                if proc_ids.is_empty() {
                    return Ok(ProcessOutputServiceOutcome::default());
                }
                // GNU starts each select pass after `last_read_channel`
                // (src/process.c:5975-5985). Sorting makes the cursor a stable
                // rotation. A wait target controls completion, not read priority:
                // hoisting a continuously ready target would starve its peers.
                // JUST-THIS-ONE already restricts the request's process set.
                proc_ids.sort_unstable();
                let start =
                    proc_ids.partition_point(|id| *id <= self.processes().ids.last_read_process);
                proc_ids.rotate_left(start);
            }
            ProcessOutputServicePass::StatusNotification => {}
        }
        order_pending_status_notifications_newest_first(self.processes(), &mut proc_ids);
        match pass {
            ProcessOutputServicePass::StatusNotification => {
                if let Some(target) = target_process
                    && let Some(index) = proc_ids.iter().position(|pid| *pid == target)
                {
                    proc_ids.remove(index);
                    proc_ids.insert(0, target);
                }
            }
            ProcessOutputServicePass::Readiness(_) => {}
        }

        let mut outcome = ProcessOutputServiceOutcome::default();
        let mut split_stderr_owners_with_output = Vec::new();

        for pid in proc_ids {
            match pass {
                ProcessOutputServicePass::Readiness(_) => {
                    // GNU clears Available after a successful read: a filter can
                    // run arbitrary Lisp, including a recursive process wait.
                    // Return to the wait loop to check timers/input and obtain
                    // fresh readiness before dispatching another source. Keep
                    // status_notify's full final-output/sentinel walk separate.
                    if outcome.has_any_process_activity() {
                        break;
                    }
                    // Advance before callbacks so recursive waits rotate too.
                    // GNU advances `last_read_channel` only after a successful
                    // read; advancing for every scanned id is an approximation,
                    // but the cursor wraps once it passes the largest live id, so
                    // no source can be skipped forever.
                    self.processes_mut().ids.last_read_process = pid;
                }
                ProcessOutputServicePass::StatusNotification => {}
            }
            let is_target = target_process.is_none_or(|target| target == pid);
            if self
                .processes()
                .get(pid)
                .is_some_and(process_has_ready_async_dns)
            {
                match {
                    let mode = self.symbol_mode();
                    self.processes_mut()
                        .complete_pending_network_connect(pid, mode)?
                } {
                    PendingNetworkConnectCompletion::None => {}
                    PendingNetworkConnectCompletion::Retrying => {
                        outcome.record_serviced();
                    }
                    PendingNetworkConnectCompletion::Connected { sentinel } => {
                        let deferred_async_tls = self.processes().get(pid).is_some_and(|proc| {
                            proc.gnutls_initstage == GnutlsInitStage::HandshakeTried
                                && proc.tls_handshake_owner() == TlsHandshakeOwner::NonBlockingAsync
                        });
                        if deferred_async_tls {
                            self.setup_process_output_descriptor(pid)?;
                            outcome.record_serviced();
                        } else {
                            self.finish_connected_tls_before_sentinel(pid, sentinel)?;
                            self.setup_process_output_descriptor(pid)?;
                            outcome.record_serviced();
                            self.run_process_sentinel_callback(pid, sentinel, "open\n")?;
                        }
                    }
                    PendingNetworkConnectCompletion::Failed { sentinel, code } => {
                        outcome.record_serviced();
                        // Same as above: the sentinel runs in this pass, so
                        // GNU's :6141 tick is consumed here.
                        self.processes_mut().mark_status_change_notified(pid);
                        self.run_process_sentinel_callback(
                            pid,
                            sentinel,
                            &format!("failed with code {code}\n"),
                        )?;
                    }
                    PendingNetworkConnectCompletion::DnsFailed => {
                        outcome.record_serviced();
                    }
                }
                continue;
            }
            if self
                .processes()
                .get(pid)
                .is_some_and(|process| process.status_notify_pending)
            {
                // GNU's `status_notify` walks the process alist newest-first,
                // and an implicit `:stderr` pipe is created BEFORE the process
                // that owns it, so within one notification pass the owner's
                // sentinel always runs before the pipe's. This loop instead
                // services whichever process is ready, which flipped that order
                // whenever the pipe's EOF was observed before the child's exit
                // was polled -- and the flip is Lisp-visible, because the pipe
                // is removed from the alist by its own notification, so the
                // owner's sentinel then found `get-buffer-process' nil where
                // GNU still has the pipe attached and `closed` (ledger 54).
                let is_implicit_stderr = self.processes().get(pid).is_some_and(|process| {
                    process.kind == ProcessKind::Pipe
                        && !process.live_io().child().has_child()
                        && self.processes().stderr_pipe_owner(pid).is_some()
                });
                let allow_pipe_notification =
                    self.notify_stderr_pipe_owner_first(pid, target_process, &mut outcome)?;
                if is_implicit_stderr && !allow_pipe_notification {
                    continue;
                }

                if self
                    .processes()
                    .get(pid)
                    .is_some_and(process_defers_pty_status_after_explicit_coding)
                {
                    let (pending_outcome, disposition) = self
                        .poll_process_stdout_output_without_status_detailed(pid, target_process)?;
                    match disposition {
                        ProcessOutputDrainDisposition::Output => {
                            outcome.absorb(pending_outcome);
                            continue;
                        }
                        ProcessOutputDrainDisposition::Blocked => continue,
                        ProcessOutputDrainDisposition::Terminal => {}
                    }
                }
                {
                    outcome.absorb(self.run_process_status_notification(pid, target_process)?);
                }
                continue;
            }
            // A child status transition (exit, signal, stop, continued) is
            // independent of pipe readability.  Initial poll passes check it
            // before reading output, matching GNU's already-delivered
            // `raw_status_new`; readiness-wake passes let output win first.
            let has_readable_process_io = self
                .processes()
                .get(pid)
                .is_some_and(process_has_readable_process_io);
            let defer_status_poll_for_readable_pty = self
                .processes()
                .get(pid)
                .is_some_and(process_defers_status_poll_while_readable_pty);
            if !defer_status_poll_for_readable_pty
                && (publish_status_before_readable_output || !has_readable_process_io)
                && (child_status_poll_needed() || !has_readable_process_io)
                && self.processes_mut().check_child_status_change(pid)
            {
                if self
                    .processes()
                    .get(pid)
                    .is_some_and(process_defers_pty_status_after_explicit_coding)
                {
                    let (pending_outcome, disposition) = self
                        .poll_process_stdout_output_without_status_detailed(pid, target_process)?;
                    match disposition {
                        ProcessOutputDrainDisposition::Output => {
                            outcome.absorb(pending_outcome);
                            continue;
                        }
                        ProcessOutputDrainDisposition::Blocked => continue,
                        ProcessOutputDrainDisposition::Terminal => {}
                    }
                }
                match pass {
                    ProcessOutputServicePass::StatusNotification => {
                        // status_notify's own pass over its visit list: the
                        // caller (`notify_processes_with_unnotified_status_change`)
                        // has already formed the tick-pair visit and marked it,
                        // so run the per-process body.  Key on the PASS, not on
                        // `publish_status_before_readable_output`: the initial-poll
                        // READINESS pass also publishes before reading output
                        // (GNU's already-delivered `raw_status_new`, :5540-5556),
                        // and a change IT discovers has not been visited yet.
                        outcome.absorb(self.run_process_status_notification(pid, target_process)?);
                    }
                    ProcessOutputServicePass::Readiness(_) => {
                        // A READINESS pass discovered the change: the initial poll,
                        // or a readiness wake where the pidfd fired before the pipe
                        // became readable.  GNU has one publication path for that
                        // too: the tick pair decides membership in `status_notify`'s
                        // alist visit (:7892).  Settling it per process here was the
                        // remaining site of the STATUS-NOTIFY-FLAKE race: a child
                        // whose exit was noticed before its output stayed out of the
                        // visit set (walks=80 stamped=0 visited=0; the residual
                        // 6/200 at b556dcc5c7 that the first cut left).
                        outcome.absorb(
                            self.notify_processes_with_unnotified_status_change(target_process)?,
                        );
                    }
                }
                continue;
            }
            if self
                .processes()
                .get(pid)
                .is_some_and(|process| !process_has_readable_process_io(process))
            {
                continue;
            }
            if self.processes().get(pid).is_some_and(|process| {
                ProcessStatusSymbol::from_status_value(process.status)
                    == Some(ProcessStatusSymbol::Connect)
            }) {
                continue;
            }
            if target_process.is_none()
                && self
                    .processes()
                    .get(pid)
                    .is_some_and(process_defers_adaptive_read)
            {
                // GNU `wait_reading_process_output` (src/process.c:5690-5709)
                // FD_CLRs a skipping channel and does not read it on this
                // pass. The wait excludes that fd and bounds one timeout by
                // the minimum delay. Sleeping here would stall timers,
                // keyboard input, and every other process once per skipper.
                continue;
            }

            // GNU `wait_reading_process_output` (src/process.c:6006-6011):
            // a listening server socket (`Qlisten`) accepts incoming
            // connections and `continue`s without calling `read_process_output`.
            let is_listener = self.processes().get(pid).is_some_and(|p| {
                p.live_io()
                    .network_socket()
                    .is_some_and(|socket| socket.is_listener())
            });
            if is_listener {
                self.sync_process_read_config_from_visible_variables();
                let (processes, mut buffers) = self.processes_and_buffer_view_mut();
                let accepted = processes.accept_network_server_connections(&mut buffers, pid)?;
                // GNU `server_accept_connection` (src/process.c:5093-5097,
                // :5137-5151): `make_process` gives the client the accepting
                // thread, undone when the server is unlocked; the client's
                // descriptor is locked to the server's thread, or unlocked.
                let server_thread = self.processes().get(pid).map_or(Value::NIL, |p| p.thread);
                let (client_thread, client_lock) = if server_thread.is_nil() {
                    (Value::NIL, ProcessReadLock::Unlocked)
                } else {
                    (
                        current_thread_handle(self.threads()),
                        self.threads()
                            .thread_id_from_handle(&server_thread)
                            .map_or(ProcessReadLock::Unlocked, ProcessReadLock::Thread),
                    )
                };
                for event in &accepted {
                    if let Some(client) = self.processes_mut().get_mut(event.client_id) {
                        client.thread = client_thread;
                        client.read_lock = client_lock;
                    }
                    self.processes()
                        .sync_fd_wait_process(event.client_id, client_lock);
                    self.setup_process_output_descriptor(event.client_id)?;
                }
                // The events' log/sentinel closures live only in this Rust Vec
                // while earlier callbacks run arbitrary Lisp; a log function
                // that set-process-sentinel's or delete-process's a connection
                // unlinks a later event's closure from the process table (its
                // only root), and a GC frees it before its dispatch. Thread the
                // Values onto one rooted heap list for the loop's span.
                let mut accepted_holder = Value::NIL;
                for event in accepted.iter().rev() {
                    accepted_holder =
                        Value::cons(event.log, Value::cons(event.sentinel, accepted_holder));
                }
                let accepted_root_scope = self.save_specpdl_roots();
                self.push_specpdl_root(accepted_holder);
                let accepted_result = (|| -> Result<(), Flow> {
                    for event in accepted {
                        // GNU `server_accept_connection` runs inside the wait; the
                        // accept (and its "open from" sentinel) never terminates it.
                        outcome.record_serviced();
                        self.run_process_log_callback(
                            event.log,
                            event.server_id,
                            event.client_id,
                            &event.log_message,
                        )?;
                        let sentinel = self
                            .processes()
                            .get(event.client_id)
                            .map(|process| process.sentinel)
                            .unwrap_or(event.sentinel);
                        self.run_process_sentinel_callback(
                            event.client_id,
                            sentinel,
                            &event.sentinel_message,
                        )?;
                    }
                    Ok(())
                })();
                self.restore_specpdl_roots(accepted_root_scope);
                accepted_result?;
                continue;
            }

            self.sync_process_read_config_from_visible_variables();
            let is_network = self
                .processes()
                .get(pid)
                .map(|p| p.kind == ProcessKind::Network)
                .unwrap_or(false);
            // A standalone pipe process (including a `:stderr` pipe) has no
            // child of its own and reads through `child_stdout`.  On EOF it
            // must reach a terminal state and run its sentinel, or
            // `accept-process-output` would block forever waiting on it.  This
            // must NOT match the main (Real) process, which owns the child.
            let is_stderr_pipe = self
                .processes()
                .get(pid)
                .is_some_and(is_standalone_pipe_process);

            // Service one read per ready source, then return to the wait loop.
            // Draining until WouldBlock lets a continuously writing bash process
            // or WebSocket monopolize the evaluator: timers, keyboard input and
            // redisplay cannot run until the producer stops. The wait layer owns
            // the zero-time MINIMUM follow-up pass; terminal status notification
            // below still drains final output before invoking the sentinel.
            let read_result = {
                let sink = self.process_output_sink(pid);
                self.read_process_output_recording_coding(pid, sink)?
            };
            let mut saw_output = false;
            let mut saw_pty_eof = false;
            let mut handled_terminal_eof = false;
            match read_result {
                ProcessOutputRead::Data { data, bytes_read } => {
                    if bytes_read > 0 {
                        saw_output = true;
                        outcome.record_activity(is_target);
                    }
                    if !data.is_empty() {
                        let filter = self
                            .processes()
                            .get(pid)
                            .map(|p| p.filter)
                            .unwrap_or(Value::NIL);
                        self.run_process_filter_callback(pid, filter, data)?;
                    }
                }
                ProcessOutputRead::Eof if is_stderr_pipe => {
                    if let Some(owner_id) = self.processes().stderr_pipe_owner(pid)
                        && target_process == Some(owner_id)
                    {
                        if !split_stderr_owners_with_output.contains(&owner_id) {
                            // The poller can report the split-stderr fd
                            // before the owner's stdout fd.  GNU's
                            // targeted wait still reports stdout/stderr
                            // bytes first and leaves the stderr EOF
                            // sentinel for a later notification pass.
                            let (owner_outcome, owner_saw_output) = self
                                .poll_process_stdout_output_without_status(
                                    owner_id,
                                    target_process,
                                )?;
                            outcome.absorb(owner_outcome);
                            if owner_saw_output {
                                split_stderr_owners_with_output.push(owner_id);
                            }
                        }
                        if split_stderr_owners_with_output.contains(&owner_id) {
                            continue;
                        }
                    }
                    outcome.record_serviced();

                    // The pipe finishes HERE (exit 0, so `process-status`
                    // reports `closed`) and is notified LATER, which is
                    // where GNU draws the line: the fd loop retires it
                    // (src/process.c:6072-6080) and `status_notify`
                    // (src/process.c:7873) runs the sentinel that inserts
                    // "Process NAME stderr finished" and removes it from
                    // the alist. Running both halves here published the
                    // pipe's death to Lisp -- sentinel first, then gone
                    // from `get-buffer-process' -- ahead of the OWNER's
                    // sentinel, where GNU's newest-first alist walk always
                    // puts the owner first (ledger entry 54).
                    self.processes_mut().retire_pipe_process_at_read_eof(pid);
                    handled_terminal_eof = true;
                }
                ProcessOutputRead::Eof | ProcessOutputRead::Failed if is_network => {
                    // GNU: EOF is not output; the wait continues (or the
                    // terminated-target break ends it at the loop top).
                    outcome.record_serviced();

                    // GNU: EOF on a running network connection sets
                    // `(exit . 256)` (process.c:6090, "Preserve status of
                    // processes already terminated" branch) -- exit code 0
                    // means "deleted\n", non-zero "connection broken by
                    // remote peer\n" (`status_message`). Derive the
                    // sentinel text from the status so the two can never
                    // disagree.
                    if let Some(proc) = self.processes_mut().get_mut(pid)
                        && (process_status_is_run(&proc.status)
                            || ProcessStatusSymbol::from_status_value(proc.status)
                                == Some(ProcessStatusSymbol::Open))
                    {
                        proc.status = process_status_exit_value(256);
                    }
                    // Same `status_notify` ordering as the child exit path
                    // below: the removal decision (src/process.c:7926-7929)
                    // precedes `exec_sentinel' (:7937), and the type is what
                    // makes that the only expressible order.
                    let disposition = self.exited_process_disposition();
                    let notification = ProcessStatusNotification::settle_status_and_retire(
                        self.processes_mut(),
                        pid,
                        ProcessIoTeardown::Network,
                        disposition,
                    );
                    if let Some(notification) = notification {
                        self.run_status_notification_sentinel(notification)?;
                    }
                    handled_terminal_eof = true;
                }
                ProcessOutputRead::Failed => {
                    outcome.record_serviced();
                    self.processes_mut().retire_process_at_read_failure(pid);
                    handled_terminal_eof = true;
                }
                ProcessOutputRead::Eof => {
                    saw_pty_eof = true;
                }
                ProcessOutputRead::WouldBlock | ProcessOutputRead::NoSource => {}
            }

            if handled_terminal_eof {
                continue;
            }

            if saw_pty_eof
                && self.processes().get(pid).is_some_and(|process| {
                    process_output_source(process) == Some(ProcessOutputSource::Pty)
                })
            {
                self.processes_mut().stop_pty_process_read_monitoring(pid);
            }

            if saw_output {
                let associated_stderr_id = self
                    .processes()
                    .get(pid)
                    .and_then(|proc| process_value_to_id(&proc.stderrproc));
                if let Some(stderr_id) =
                    associated_stderr_id.filter(|id| self.processes().get(*id).is_some())
                {
                    if !split_stderr_owners_with_output.contains(&pid) {
                        split_stderr_owners_with_output.push(pid);
                    }
                    // GNU's first targeted wait for a split-stderr subprocess
                    // can read both stdout and stderr bytes without also
                    // running the main or implicit stderr process sentinels.
                    // Drain currently available stderr bytes here; an EOF
                    // closes the pipe as GNU's fd loop does and leaves only the
                    // NOTIFICATION to a later status pass.
                    let stderr_outcome = self.drain_associated_stderr_output_without_notifying(
                        stderr_id,
                        target_process,
                        ProcessOutputReadPolicy::Live,
                    )?;
                    outcome.absorb(stderr_outcome);
                }

                if matches!(pass, ProcessOutputServicePass::Readiness(Some(_)))
                    && target_process == Some(pid)
                {
                    continue;
                }

                // The pass got here because output was available; GNU then
                // does a no-wait follow-up (`wait = MINIMUM`) that can observe
                // and publish a just-exited child before
                // `accept-process-output` returns.  Model that as one
                // zero-duration backend wait and one nonblocking status poll;
                // this is a readiness drain, not a retry delay.
                //
                // This runs for an INITIAL-POLL pass as well, not only a
                // readiness wake, and ledger 180 is why.  The pre-read status
                // check at the top of the loop happens BEFORE the child has
                // written its output, so on an initial poll it always misses a
                // child that exits right after writing; without a follow-up the
                // pass returns having read the output and left the exit
                // unnoticed.  GNU cannot end up there: its record is made by
                // SIGCHLD at any instant and `status_notify` runs from the same
                // wait (src/process.c:5554), so `wait_reading_process_output`
                // does not return having seen a child's EOF and not its status.
                // Measured on the `(while (process-live-p p)
                // (accept-process-output p 1))` idiom, 60 runs: the sentinel is
                // lost 0/60 in GNU and was lost 4/60 here until this follow-up
                // covered the initial poll too.
                let publish_same_pass_after_output = (child_status_poll_needed() || saw_pty_eof)
                    && self
                        .processes()
                        .get(pid)
                        .is_some_and(process_publishes_status_after_ready_output);
                let mut status_changed = publish_same_pass_after_output
                    && self.processes_mut().check_child_status_change(pid);
                if !status_changed && publish_same_pass_after_output {
                    let _ = self.processes().wait_for_backend_events(
                        Duration::ZERO,
                        ProcessWaitBackendInterest::ProcessesOnly,
                    );
                    status_changed = self.processes_mut().check_child_status_change(pid);
                }
                if status_changed {
                    let defer_status_after_output = self
                        .processes()
                        .get(pid)
                        .is_some_and(process_defers_pty_status_after_explicit_coding);
                    if defer_status_after_output {
                        continue;
                    }
                    // GNU has ONE publication path for a status discovered
                    // asynchronously: `status_notify (NULL, wait_proc)`
                    // (src/process.c:5554, :5854), whose membership test is
                    // the per-process tick pair (:7892).  Publishing this
                    // change per process here settled the status and marked
                    // its tick notified without ever forming that visit set,
                    // so which of the two paths ran first decided whether
                    // `status_notify` engaged at all -- the readiness path
                    // won whenever the child exited after the wait's
                    // pre-service harvest but before this read (the
                    // STATUS-NOTIFY-FLAKE race; one binary, FAIL/PASS/PASS).
                    // Route the change through the alist visit instead: the
                    // tick recorded by `check_child_status_change` (GNU's
                    // handler site, :7746) now decides membership, the
                    // engagement counters see the visit, and the sentinel
                    // still runs in this pass because the notification
                    // drains and notifies synchronously.
                    outcome.absorb(
                        self.notify_processes_with_unnotified_status_change(target_process)?,
                    );
                }

                continue;
            }

            // No process bytes were read in this pass.  If the status was not
            // already published before a poll-phase read attempt, check it now.
            // GNU's SIGCHLD/status wake is independent of process output: the
            // shell-through-PTY deferral above preserves output-before-status
            // ordering only when bytes are actually pending, not for no-output
            // exits such as `sh -c "exit 7"`.
            if (!publish_status_before_readable_output || has_readable_process_io)
                && (child_status_poll_needed()
                    || saw_pty_eof
                    || !publish_status_before_readable_output)
                && self.processes_mut().check_child_status_change(pid)
            {
                if self
                    .processes()
                    .get(pid)
                    .is_some_and(process_defers_pty_status_after_explicit_coding)
                {
                    let (pending_outcome, disposition) = self
                        .poll_process_stdout_output_without_status_detailed(pid, target_process)?;
                    match disposition {
                        ProcessOutputDrainDisposition::Output => {
                            outcome.absorb(pending_outcome);
                            continue;
                        }
                        ProcessOutputDrainDisposition::Blocked => continue,
                        ProcessOutputDrainDisposition::Terminal => {}
                    }
                }
                // Same single GNU publication path as the output branch
                // above: the tick movement made by `check_child_status_change`
                // is published by `status_notify`'s visit set, never by a
                // per-process settlement that the visit set cannot see.
                outcome
                    .absorb(self.notify_processes_with_unnotified_status_change(target_process)?);
            }
        }

        Ok(outcome)
    }
}

#[cfg(all(test, unix))]
mod borrowed_fd_tests {
    use super::{ProcessManager, SystemProcessExt};
    use std::os::fd::AsFd;

    #[test]
    fn register_readable_raw_fd_borrows_a_live_pipe() {
        let (reader, writer) = std::io::pipe().expect("pipe");
        let poller = polling::Poller::new().expect("poller");
        // SAFETY: `reader` and `writer` are deleted from `poller` before drop.
        unsafe {
            ProcessManager::register_readable_raw_fd(&poller, reader.as_fd(), 1)
                .expect("a live pipe end registers");
            ProcessManager::register_writable_source(&poller, &writer, 2)
                .expect("a live pipe writer registers");
        }
        poller.delete(reader.as_fd()).expect("delete reader");
        poller.delete(&writer).expect("delete writer");
    }

    /// Soundness B5 guard: raw `SystemProcessExt` wrappers around
    /// `polling::Poller::add_with_mode` must stay `unsafe fn` and require
    /// `polling::AsSource` (not `AsRawSource`), while production process
    /// descriptors route through RAII `PollRegistration<T>`.
    #[test]
    fn b5_poller_registration_methods_require_unsafe_and_as_source() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let types_full =
            std::fs::read_to_string(root.join("src/emacs_core/system/process/types.rs"))
                .expect("read process/types.rs");
        let types_src = types_full
            .split("mod borrowed_fd_tests")
            .next()
            .expect("production section before borrowed_fd_tests");

        let mut violations = Vec::new();
        for name in [
            "register_readable_source",
            "register_writable_source",
            "register_readable_raw_fd",
            "register_writable_raw_fd",
        ] {
            let safe_sig = format!("    fn {name}(");
            let unsafe_sig = format!("    unsafe fn {name}(");
            if types_src.contains(&safe_sig) {
                violations.push(format!("process/types.rs: `{name}` is still a safe `fn`"));
            }
            if types_src.matches(&unsafe_sig).count() < 2 {
                violations.push(format!(
                    "process/types.rs: expected trait + impl `unsafe fn {name}(`"
                ));
            }
        }
        if types_src.contains("AsRawSource") {
            violations.push(
                "process/types.rs: registration wrappers must take `AsSource`, not `AsRawSource`"
                    .into(),
            );
        }

        let crates_dir = root.parent().expect("workspace crates directory");
        let eval_state_src = std::fs::read_to_string(
            crates_dir.join("neovm-eval/src/emacs_core/runtime/eval/data/process_state.rs"),
        )
        .expect("read neovm-eval process_state.rs");
        if eval_state_src.contains("DerefMut for PollRegistration")
            || eval_state_src.contains("DerefMut> for PollRegistration")
        {
            violations
                .push("process_state.rs: `PollRegistration` must not implement `DerefMut`".into());
        }
        if !eval_state_src.contains("pub unsafe trait PollableResource") {
            violations
                .push("process_state.rs: `PollableResource` must remain `pub unsafe trait`".into());
        }
        let poll_reg_body = eval_state_src
            .split("pub struct PollRegistration<T: PollableResource> {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("struct PollRegistration definition in process_state.rs");
        assert!(
            poll_reg_body.contains("poller:")
                && poll_reg_body.contains("inner:")
                && poll_reg_body.contains("T::RegistrationToken"),
            "process_state.rs: unexpected PollRegistration struct body slice: {poll_reg_body}"
        );
        if poll_reg_body.contains("pub ") || poll_reg_body.contains("pub(") {
            violations.push(
                "process_state.rs: `PollRegistration` struct fields must all stay private".into(),
            );
        }
        if eval_state_src.contains("fn inner_mut") {
            violations
                .push("process_state.rs: `PollRegistration` must not expose `fn inner_mut`".into());
        }
        if !eval_state_src.contains("fn capture_registration_token(") {
            violations.push(
                "process_state.rs: `PollableResource` must keep `capture_registration_token`"
                    .into(),
            );
        }
        if !eval_state_src.contains("pub struct MasterPtyRegistrationToken(") {
            violations.push(
                "process_state.rs: `MasterPty` must use unforgeable `MasterPtyRegistrationToken`"
                    .into(),
            );
        }
        if eval_state_src.contains("Default)]\npub struct MasterPtyRegistrationToken(") {
            violations.push(
                "process_state.rs: `MasterPtyRegistrationToken` must not derive `Default`".into(),
            );
        }
        if !eval_state_src.contains("unsafe fn modify_on_poller(")
            || !eval_state_src.contains("unsafe fn unregister_from_poller(")
        {
            violations.push(
                "process_state.rs: `modify_on_poller` and `unregister_from_poller` must remain `unsafe fn`"
                    .into(),
            );
        }

        assert!(
            violations.is_empty(),
            "B5 poller-registration soundness violations:\n{}",
            violations.join("\n")
        );
    }
}

#[cfg(all(test, unix))]
mod raw_fd_uninit_read_tests {
    use super::{
        ProcessReadScratch, READ_SCRATCH_RETAIN_CAP, UninitReadScratchGuard, read_raw_fd_uninit,
        unix_datagram_read_target_len,
    };
    use std::io::Write;
    use std::os::unix::io::AsRawFd;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static SIGUSR1_DELIVERIES: AtomicUsize = AtomicUsize::new(0);
    static READER_READY: AtomicBool = AtomicBool::new(false);
    static READER_DONE: AtomicBool = AtomicBool::new(false);

    extern "C" fn record_sigusr1(_sig: libc::c_int) {
        SIGUSR1_DELIVERIES.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn read_raw_fd_uninit_retries_after_real_eintr_signal() {
        let (reader, mut writer) = os_pipe::pipe().expect("create pipe");
        SIGUSR1_DELIVERIES.store(0, Ordering::SeqCst);
        READER_READY.store(false, Ordering::SeqCst);
        READER_DONE.store(false, Ordering::SeqCst);

        // Install a SIGUSR1 handler WITHOUT SA_RESTART so pthread_kill
        // genuinely interrupts the blocked libc::read with EINTR.
        let mut prev_action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut new_action: libc::sigaction = unsafe { std::mem::zeroed() };
        new_action.sa_sigaction = record_sigusr1 as *const () as usize;
        new_action.sa_flags = 0;
        // SAFETY: installing a minimal async-signal-safe handler (single atomic
        // increment) for SIGUSR1 in this isolated test process and restoring
        // `prev_action` only after the sender thread has joined.
        assert_eq!(
            unsafe { libc::sigemptyset(&mut new_action.sa_mask) },
            0,
            "sigemptyset failed"
        );
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGUSR1, &new_action, &mut prev_action) },
            0,
            "sigaction install failed"
        );

        let reader_tid = unsafe { libc::pthread_self() } as usize;
        let sender = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            // Bounded ready-handshake: wait until the reader thread is about to
            // enter read(2) instead of sleeping a fixed duration.
            while !READER_READY.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::yield_now();
            }
            // Re-send SIGUSR1 in a bounded loop until at least two deliveries
            // have been observed (guaranteeing at least one lands while the
            // reader is blocked inside read(2), since the pipe remains empty
            // until write_all below) or the reader exits early.
            let mut sent = 0usize;
            while !READER_DONE.load(Ordering::Acquire)
                && SIGUSR1_DELIVERIES.load(Ordering::Acquire) < 2
                && sent < 64
                && Instant::now() < deadline
            {
                // SAFETY: `reader_tid` is the live parent thread until after
                // `sender.join()` below.
                let rc =
                    unsafe { libc::pthread_kill(reader_tid as libc::pthread_t, libc::SIGUSR1) };
                assert_eq!(rc, 0, "pthread_kill(SIGUSR1) failed");
                sent += 1;
                let spin_until = Instant::now() + Duration::from_millis(2);
                while !READER_DONE.load(Ordering::Acquire)
                    && SIGUSR1_DELIVERIES.load(Ordering::Acquire) < sent
                    && Instant::now() < spin_until
                {
                    std::thread::yield_now();
                }
            }
            let _ = writer.write_all(b"after-eintr");
        });

        let mut scratch = ProcessReadScratch::new();
        let mut guard = UninitReadScratchGuard::acquire(&mut scratch, 64);
        READER_READY.store(true, Ordering::Release);
        let result = read_raw_fd_uninit(reader.as_raw_fd(), guard.uninit_slice_mut());
        READER_DONE.store(true, Ordering::Release);

        // Join the sender BEFORE restoring the previous SIGUSR1 disposition so
        // no late pthread_kill can ever hit SIG_DFL.
        sender.join().expect("sender thread panicked");
        // SAFETY: `prev_action` was populated by the sigaction call above, and
        // `sender` has joined so no more SIGUSR1 signals will be sent.
        unsafe {
            libc::sigaction(libc::SIGUSR1, &prev_action, std::ptr::null_mut());
        }

        assert!(
            SIGUSR1_DELIVERIES.load(Ordering::SeqCst) >= 1,
            "expected SIGUSR1 to fire during read_raw_fd_uninit"
        );
        let n = result.expect("read_raw_fd_uninit must retry EINTR and succeed");
        // SAFETY: `read_raw_fd_uninit` returned `Ok(n)`.
        let bytes = unsafe { guard.assume_init_prefix(n) };
        assert_eq!(bytes, b"after-eintr");
    }

    #[test]
    fn unix_datagram_target_len_caps_on_fionread_error() {
        // An invalid fd (-1) causes ioctl(FIONREAD) to fail with EBADF; the
        // helper must fall back to READ_SCRATCH_RETAIN_CAP rather than 2 GiB.
        assert_eq!(
            unix_datagram_read_target_len(-1, i32::MAX as usize),
            READ_SCRATCH_RETAIN_CAP
        );
        assert_eq!(unix_datagram_read_target_len(-1, 4096), 4096);
    }
}
