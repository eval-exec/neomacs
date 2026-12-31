//! GNU-style synchronous subprocess owner, corresponding to `callproc.c`.

use neovm_value::error::LispCondition;
use neovm_value::error::expect_min_args;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

use super::process::ProcessOutputDecoding;
use neovm_edit::buffer::BufferManager;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{intern, resolve_sym};
use neovm_value::value::{Value, ValueKind, VecLikeType};

mod spawn;
pub(crate) use neovm_eval::emacs_core::eval::data::process_spawn::{ChildStdio, SpawnedChild};
#[cfg(unix)]
pub(crate) use spawn::PtySpawnIo;
pub(crate) use spawn::{ChildCommand, SpawnedChildIo};

use neovm_edit::emacs_core::edit_host::EditHost;
pub use neovm_value::system_vocab::platform::command_line_max_length;

/// Retain child exit status until its owning waiter reaps it.
///
/// Call before creating children, including the early daemon fork. Explicit
/// SIG_IGN and SA_NOCLDWAIT discard children and invalidate numeric PID ownership;
/// SIG_DFL ignores delivery but retains zombies. Preserve compatible library
/// handlers. This process-wide policy stays in force for every child's lifetime:
/// libraries must not enable auto-reap or reap children owned by the editor.
#[cfg(unix)]
pub fn retain_child_exit_status() -> std::io::Result<()> {
    let mut action = child_status_disposition()?;
    if action.sa_sigaction == libc::SIG_IGN || action.sa_flags & libc::SA_NOCLDWAIT != 0 {
        if action.sa_sigaction == libc::SIG_IGN {
            action.sa_sigaction = libc::SIG_DFL;
        }
        action.sa_flags &= !libc::SA_NOCLDWAIT;
        // SAFETY: initialized action; the editor owns child retention policy.
        if unsafe { libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn child_status_disposition() -> std::io::Result<libc::sigaction> {
    // SAFETY: sigaction initializes the supplied writable local.
    let mut action = unsafe { std::mem::zeroed() };
    if unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut action) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(action)
}

#[cfg(unix)]
fn child_exit_status_retained() -> std::io::Result<bool> {
    let action = child_status_disposition()?;
    Ok(action.sa_sigaction != libc::SIG_IGN && action.sa_flags & libc::SA_NOCLDWAIT == 0)
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static NEW_CHILD_COMMAND_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_new_child_command_calls_for_test() {
    NEW_CHILD_COMMAND_CALLS.with(|calls| calls.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn new_child_command_calls_for_test() -> usize {
    NEW_CHILD_COMMAND_CALLS.with(std::cell::Cell::get)
}

/// Build a child command that is isolated into its own OS session/process
/// group by the typed spawn planner.
///
/// Every subprocess neomacs launches MUST go through this (instead of bare
/// `std::process::Command::new`) so that an interactive child (e.g. `bash -i`
/// via `shell-command-switch "-ic"`) cannot disrupt the editor. Such a child
/// does terminal job-control setup; without isolation that breaks neomacs two
/// ways, both reported under issue #132:
///   * suspend — the child's SIGTSTP/SIGTTOU reach neomacs's process group and
///     stop the whole editor;
///   * hang — left as a *background* process group on neomacs's controlling
///     terminal, the child is SIGTTOU/SIGTTIN-stopped during its own job-control
///     init and never exits, wedging a synchronous `call-process` wait forever.
///
/// On Unix pipe children use `posix_spawn` where supported (Linux glibc and
/// macOS 10.15+, issue #1030) so spawn cost never scales with the editor's
/// heap, and fall back to the explicit fork driver on other Unixes.
/// Pseudoterminal children use the explicit fork driver via
/// [`ChildCommand::spawn_pty`] and acquire the PTY slave as their controlling
/// terminal. On Windows the explicit non-Unix driver gives the child its own
/// process group (`CREATE_NEW_PROCESS_GROUP`).
pub(crate) fn new_child_command<S: AsRef<std::ffi::OsStr>>(program: S) -> ChildCommand {
    // The re-homed editfns test asserts this counter, so it must move in the
    // test-support build too.
    #[cfg(any(test, feature = "test-support"))]
    NEW_CHILD_COMMAND_CALLS.with(|calls| calls.set(calls.get() + 1));
    ChildCommand::new(program)
}

/// Signals reset to `SIG_DFL` in every spawned child process, matching GNU
/// `emacs_posix_spawn_init_attributes` (`src/callproc.c:1387-1406`) and the
/// `vfork`/`fork` child path before `child_setup` (`src/callproc.c:1624-1643`).
///
/// Shared by the `posix_spawn` and `fork` drivers in `spawn.rs` so their
/// child signal hygiene cannot drift.
#[cfg(unix)]
pub(super) const CHILD_DEFAULT_SIGNALS: &[libc::c_int] = &[
    #[cfg(target_os = "macos")]
    libc::SIGCHLD,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGPIPE,
    libc::SIGPROF,
];

fn maybe_redisplay_sync_output(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    destination: &Value,
    display: bool,
) -> Result<(), Flow> {
    if display && destination_writes_to_buffer_in_state(&eval.edit.buffers, destination)? {
        eval.redisplay()?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
enum OutputTarget<P> {
    Discard,
    Buffer(BufferOutputTarget),
    File(P),
}

#[derive(Clone, Debug)]
enum BufferOutputTarget {
    Current,
    Named(LispString),
    Existing(neovm_edit::buffer::BufferId),
}

#[derive(Clone, Debug)]
enum StderrTarget<P> {
    Discard,
    ToStdoutTarget,
    File(P),
}

#[derive(Clone, Debug)]
struct DestinationSpec<P> {
    stdout: OutputTarget<P>,
    stderr: StderrTarget<P>,
    no_wait: bool,
}

/// Base directory argument passed to `expand-file-name` when resolving a
/// subprocess path, distinguishing the two GNU `call_process` contracts:
/// - `Nil`: `Fexpand_file_name (stderr_file, Qnil)` (`src/callproc.c:463`), so
///   file-name handlers observe a `nil` base directory.
/// - `CurrentBufferDirectory`: `Fexpand_file_name (file, curdir)`
///   (`src/callproc.c:327, 476-478`), passing the current buffer's directory
///   explicitly to any matching file-name handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubprocessExpansionBase {
    Nil,
    CurrentBufferDirectory,
}

/// A subprocess path that has passed through `expand-file-name` and GNU's
/// `remove_slash_colon` (`src/process.c:8339`).
///
/// Keeping the wrapped `LispString` private guarantees at compile time that an
/// unexpanded relative Lisp filename cannot reach OS file open/write calls
/// (which would silently resolve against the editor's OS cwd rather than
/// `default-directory`).
#[derive(Clone, Debug)]
struct ExpandedSubprocessPath(LispString);

/// Subprocess destination path stages that retain a `LispString` (whose
/// interval table may carry GC-managed `Value`s requiring specpdl roots
/// across file-name expansion, coding conversion, and child waits).
trait SubprocessPathName {
    fn lisp_name(&self) -> &LispString;
}

impl SubprocessPathName for LispString {
    fn lisp_name(&self) -> &LispString {
        self
    }
}

impl SubprocessPathName for ExpandedSubprocessPath {
    fn lisp_name(&self) -> &LispString {
        &self.0
    }
}

impl SubprocessPathName for EncodedSubprocessPath {
    fn lisp_name(&self) -> &LispString {
        &self.name
    }
}

impl<P: SubprocessPathName> DestinationSpec<P> {
    fn root_string_properties(&self, roots: &mut super::fileio::NativeFileRoots<'_>) {
        match &self.stdout {
            OutputTarget::File(path) => roots.root_string_properties(path.lisp_name()),
            OutputTarget::Buffer(BufferOutputTarget::Named(name)) => {
                roots.root_string_properties(name);
            }
            OutputTarget::Discard | OutputTarget::Buffer(_) => {}
        }
        if let StderrTarget::File(path) = &self.stderr {
            roots.root_string_properties(path.lisp_name());
        }
    }
}

impl ExpandedSubprocessPath {
    fn expand(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        raw: LispString,
        base_policy: SubprocessExpansionBase,
    ) -> Result<Self, Flow> {
        let base_lisp = match base_policy {
            SubprocessExpansionBase::Nil => None,
            SubprocessExpansionBase::CurrentBufferDirectory => subprocess_curdir_lisp(eval),
        };
        let file_val = Value::heap_string(raw);
        let base_val = base_lisp.map(Value::heap_string).unwrap_or(Value::NIL);
        let expanded = {
            let mut roots = super::fileio::NativeFileRoots::enter(eval);
            roots.root_value(file_val);
            roots.root_value(base_val);
            super::fileio::builtin_expand_file_name(roots.context(), &[file_val, base_val])?
        };
        let expanded = neovm_eval::emacs_core::builtins::expect_lisp_string(&expanded)?;
        let unquoted = super::fileio::lisp_string_strip_ascii_prefix(expanded, b"/:")
            .unwrap_or_else(|| expanded.clone());
        Ok(Self(unquoted))
    }

    /// GNU `ENCODE_FILE`. Can run Lisp, and refuses a name with a NUL.
    fn encode(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<EncodedSubprocessPath, Flow> {
        let path = {
            let mut roots = super::fileio::NativeFileRoots::enter(eval);
            roots.root_string_properties(&self.0);
            super::fileio::encode_file_path(roots.context(), &self.0)?
        };
        Ok(EncodedSubprocessPath { name: self.0, path })
    }
}

/// An expanded subprocess path encoded with `file-name-coding-system`, ready
/// for the system. The Lisp name is kept for error data.
#[derive(Clone, Debug)]
struct EncodedSubprocessPath {
    name: LispString,
    path: super::fileio::EncodedOsPath,
}

fn signal_wrong_type_string(value: Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("stringp"), value],
    )
}

fn lisp_string_to_os_string(string: &LispString) -> OsString {
    #[cfg(unix)]
    {
        // Byte-faithful: a multibyte arg drops to unibyte bytes (eight-bit chars
        // become their raw byte), like Emacs `string-as-unibyte`; the unibyte
        // branch already passes raw bytes through.
        if string.is_multibyte() {
            OsString::from_vec(neovm_value::emacs_char::str_as_unibyte(string.as_bytes()))
        } else {
            OsString::from_vec(string.as_bytes().to_vec())
        }
    }

    #[cfg(not(unix))]
    {
        OsString::from(neovm_value::emacs_char::to_utf8_lossy(string.as_bytes()))
    }
}

fn resolve_call_process_program(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    program: &LispString,
) -> Result<OsString, Flow> {
    super::process::ExecutableSearch::resolve_in_context(
        eval,
        program,
        super::process::ExecutableLookupMode::CallProcess,
    )
    .map(super::process::ResolvedExecutable::into_os_string)
}

fn fallback_subprocess_directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .or_else(|| std::env::current_dir().ok())
}

pub(super) fn subprocess_default_directory(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<Option<PathBuf>, Flow> {
    let Some(default_dir) =
        super::fileio::default_directory_lisp_in_state(eval.variables(), &[], &eval.edit.buffers)
    else {
        return Ok(None);
    };
    // GNU's encode_current_directory (callproc.c) runs default-directory through
    // Fexpand_file_name before the subprocess chdir. A buffer visiting a file under
    // $HOME has an abbreviated default-directory like "~/foo/" (GNU abbreviates it
    // identically); the OS chdir cannot resolve a literal "~", so without expanding
    // it here every subprocess (git/grep/lsp/compile) silently runs in the wrong
    // directory -- is_dir() fails on the literal "~/foo", falling back to $HOME, and
    // e.g. `git ls-files` then fails with "not a git repository".
    let expanded = super::fileio::expand_file_name_lisp(&default_dir, None);
    let path = super::fileio::encode_file_path(eval, &expanded)?;
    Ok(if path.is_dir() {
        Some(path.into_path_buf())
    } else {
        fallback_subprocess_directory()
    })
}

/// The `default-directory` value GNU's `get_current_directory` reads from
/// `BVAR (current_buffer, directory)`.  A `(let ((default-directory ...)) ...)`
/// dynamically rebinds the buffer-local slot, so prefer the dynamically-visible
/// value (let-aware) and fall back to the buffer-local/global value.
fn subprocess_curdir_lisp(eval: &neovm_eval::emacs_core::eval::Context) -> Option<LispString> {
    let visible = eval.visible_variable_value_or_nil("default-directory");
    if let Some(string) = visible.as_lisp_string() {
        return Some(string.clone());
    }
    super::fileio::default_directory_lisp_in_state(eval.variables(), &[], &eval.edit.buffers)
}

/// GNU `get_current_directory (true)` (callproc.c): make sure the child will be
/// able to `chdir` into `default-directory` *before* spawning, and signal
/// `(file-missing "Setting current directory" "No such file or directory" DIR)`
/// (via `report_file_error ("Setting current directory", curdir)`) when it is an
/// inaccessible local directory.  Returns the validated, expanded path to use as
/// the child's working directory (or None to inherit the editor's cwd).
///
/// Mirroring GNU exactly: the directory is first run through
/// `unhandled-file-name-directory`; if that is nil the directory is a remote /
/// handled location that cannot be made the OS cwd, so GNU substitutes `~` and
/// performs no accessibility check (we keep neomacs's `$HOME` fallback).  Only a
/// *local* directory is expanded and validated, and only that case can signal.
fn validate_subprocess_current_directory(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<Option<PathBuf>, Flow> {
    let Some(curdir) = subprocess_curdir_lisp(eval) else {
        return Ok(None);
    };

    let mut roots = super::fileio::NativeFileRoots::enter(eval);
    roots.root_string_properties(&curdir);

    // `dir = Funhandled_file_name_directory (curdir)`; nil => remote/handled.
    let unhandled = super::fileio::builtin_unhandled_file_name_directory_eval(
        roots.context(),
        &[Value::heap_string(curdir.clone())],
    )?;
    if unhandled.is_nil() {
        // Remote/handled directory: GNU uses "~" and does not validate.
        return Ok(fallback_subprocess_directory());
    }
    let unhandled_lisp = unhandled
        .as_lisp_string()
        .cloned()
        .unwrap_or_else(|| curdir.clone());

    // `dir = expand_and_dir_to_file (dir)` then
    // `if (! file_accessible_directory_p (encoded_dir)) report_file_error (...)`.
    let expanded = super::fileio::expand_file_name_lisp(&unhandled_lisp, None);
    let path = super::fileio::encode_file_path(roots.context(), &expanded)?;
    match accessible_directory_errno(&path) {
        None => Ok(Some(path.into_path_buf())),
        Some(errno) => {
            // report_file_error ("Setting current directory", curdir): the
            // un-encoded `default-directory` value the user supplied, with the
            // errno-derived condition + strerror (ENOENT -> file-missing /
            // "No such file or directory", EACCES -> permission-denied, ...).
            Err(super::process::signal_file_errno(
                "Setting current directory",
                Value::heap_string(curdir),
                errno,
            ))
        }
    }
}

/// GNU `file_accessible_directory_p` (fileio.c): a directory DIR is accessible
/// iff `access ("DIR/.", F_OK)` succeeds, which requires every component of DIR
/// to be a searchable directory.  Return `None` on success, otherwise the errno
/// GNU's `report_file_error` would turn into the signalled condition (ENOENT,
/// EACCES, ENOTDIR, ...).
#[cfg(unix)]
fn accessible_directory_errno(path: &std::path::Path) -> Option<libc::c_int> {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    // Append "/." (GNU appends "/./" to dodge a macOS bug; "/." is enough on
    // Linux and keeps the errno identical).
    if bytes.last() != Some(&b'/') {
        bytes.push(b'/');
    }
    bytes.push(b'.');
    let Ok(c_path) = std::ffi::CString::new(bytes) else {
        return Some(libc::ENOENT);
    };
    if unsafe { libc::access(c_path.as_ptr(), libc::F_OK) } == 0 {
        None
    } else {
        Some(
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::ENOENT),
        )
    }
}

#[cfg(not(unix))]
fn accessible_directory_errno(path: &std::path::Path) -> Option<libc::c_int> {
    if super::fileio::file_accessible_directory_path(path) {
        None
    } else if path.exists() {
        Some(libc::EACCES)
    } else {
        Some(libc::ENOENT)
    }
}

/// Validate `default-directory`, expand a non-nil INFILE against it, strip a
/// leading "/:", and open the file, matching GNU `Fcall_process`
/// (`src/callproc.c:327-343`) *before* parsing or expanding DESTINATION.
fn open_subprocess_infile(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    infile: Option<LispString>,
) -> Result<Option<std::fs::File>, Flow> {
    let Some(infile) = infile else {
        return Ok(None);
    };
    let mut roots = super::fileio::NativeFileRoots::enter(eval);
    roots.root_string_properties(&infile);
    let _ = validate_subprocess_current_directory(roots.context())?;
    let infile = ExpandedSubprocessPath::expand(
        roots.context(),
        infile,
        SubprocessExpansionBase::CurrentBufferDirectory,
    )?
    .encode(roots.context())?;
    let file = std::fs::File::open(&infile.path).map_err(|e| {
        // GNU `report_file_error ("Opening process input file", infile)`
        // (callproc.c:340): the DATA list ends with the (expanded)
        // filename, and the strerror text carries no Rust "(os error N)".
        super::process::signal_process_file_error(
            "Opening process input file",
            Value::heap_string(infile.name.clone()),
            e,
        )
    })?;
    Ok(Some(file))
}

fn configure_subprocess_environment(
    eval: &neovm_eval::emacs_core::eval::Context,
    command: &mut ChildCommand,
    current_dir: Option<&Path>,
) {
    super::environment::ChildEnvironment::materialize(eval, current_dir)
        .apply_to_child_command(command);
}

fn is_file_keyword(value: &Value) -> bool {
    value.as_bare_keyword_id().is_some_and(|k| {
        let n = resolve_sym(k);
        n == ":file" || n == "file"
    })
}

fn parse_file_target(value: &Value) -> Result<OutputTarget<LispString>, Flow> {
    let tail = value.cons_cdr();
    let file_value = if tail.is_cons() {
        tail.cons_car()
    } else {
        tail
    };
    let file = neovm_eval::emacs_core::builtins::expect_lisp_string(&file_value)?.clone();
    Ok(OutputTarget::File(file))
}

fn parse_real_buffer_destination_in_state(
    buffers: &BufferManager,
    value: &Value,
) -> Result<(OutputTarget<LispString>, bool), Flow> {
    match value.kind() {
        ValueKind::Fixnum(_) => Ok((OutputTarget::Discard, true)),
        ValueKind::Nil => Ok((OutputTarget::Discard, false)),
        ValueKind::T => Ok((OutputTarget::Buffer(BufferOutputTarget::Current), false)),
        ValueKind::String => Ok((
            OutputTarget::Buffer(BufferOutputTarget::Named(
                value
                    .as_lisp_string()
                    .expect("ValueKind::String must carry LispString payload")
                    .clone(),
            )),
            false,
        )),
        ValueKind::Veclike(VecLikeType::Buffer) => {
            let buffer_id = value.as_buffer_id().unwrap();
            if buffers.get(buffer_id).is_none() {
                Err(signal(
                    "error",
                    vec![Value::string("Selecting deleted buffer")],
                ))
            } else {
                Ok((
                    OutputTarget::Buffer(BufferOutputTarget::Existing(buffer_id)),
                    false,
                ))
            }
        }
        ValueKind::Cons => {
            let first = value.cons_car();
            if is_file_keyword(&first) {
                Ok((parse_file_target(value)?, false))
            } else {
                Err(signal_wrong_type_string(first))
            }
        }
        _other => Err(signal_wrong_type_string(*value)),
    }
}

fn parse_stderr_destination(value: &Value) -> Result<StderrTarget<LispString>, Flow> {
    match value.kind() {
        ValueKind::Nil => Ok(StderrTarget::Discard),
        ValueKind::T => Ok(StderrTarget::ToStdoutTarget),
        ValueKind::String => Ok(StderrTarget::File(
            value
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload")
                .clone(),
        )),
        _other => Err(signal_wrong_type_string(*value)),
    }
}

fn parse_call_process_destination(
    buffers: &BufferManager,
    destination: &Value,
) -> Result<DestinationSpec<LispString>, Flow> {
    if destination.is_cons() {
        let first = destination.cons_car();
        if is_file_keyword(&first) {
            let stdout = parse_file_target(destination)?;
            return Ok(DestinationSpec {
                stdout,
                stderr: StderrTarget::ToStdoutTarget,
                no_wait: false,
            });
        }
        let (stdout, no_wait) = parse_real_buffer_destination_in_state(buffers, &first)?;
        // GNU `call_process` accepts any cons here.  Its cdr contributes an
        // explicit stderr target only when that cdr is itself a cons; dotted
        // tails are ignored and stderr retains the default of sharing stdout.
        let tail = destination.cons_cdr();
        let stderr = if tail.is_cons() {
            parse_stderr_destination(&tail.cons_car())?
        } else {
            StderrTarget::ToStdoutTarget
        };
        return Ok(DestinationSpec {
            stdout,
            stderr,
            no_wait,
        });
    }

    let (stdout, no_wait) = parse_real_buffer_destination_in_state(buffers, destination)?;
    let stderr = match destination.kind() {
        ValueKind::Nil | ValueKind::Fixnum(_) => StderrTarget::Discard,
        _ => StderrTarget::ToStdoutTarget,
    };
    Ok(DestinationSpec {
        stdout,
        stderr,
        no_wait,
    })
}

impl DestinationSpec<LispString> {
    /// Resolve any destination file targets through `expand-file-name` and
    /// `remove_slash_colon`, matching GNU `call_process` (`src/callproc.c:463,
    /// 476-478`): stderr first with `nil` base, then stdout `(:file NAME)`
    /// with the current buffer's directory.
    fn resolve(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<DestinationSpec<ExpandedSubprocessPath>, Flow> {
        let mut roots = super::fileio::NativeFileRoots::enter(eval);
        self.root_string_properties(&mut roots);
        let stderr = match self.stderr {
            StderrTarget::Discard => StderrTarget::Discard,
            StderrTarget::ToStdoutTarget => StderrTarget::ToStdoutTarget,
            StderrTarget::File(raw) => {
                let expanded = ExpandedSubprocessPath::expand(
                    roots.context(),
                    raw,
                    SubprocessExpansionBase::Nil,
                )?;
                roots.root_string_properties(expanded.lisp_name());
                StderrTarget::File(expanded)
            }
        };
        let stdout = match self.stdout {
            OutputTarget::Discard => OutputTarget::Discard,
            OutputTarget::Buffer(buf) => OutputTarget::Buffer(buf),
            OutputTarget::File(raw) => OutputTarget::File(ExpandedSubprocessPath::expand(
                roots.context(),
                raw,
                SubprocessExpansionBase::CurrentBufferDirectory,
            )?),
        };
        Ok(DestinationSpec {
            stdout,
            stderr,
            no_wait: self.no_wait,
        })
    }
}

impl DestinationSpec<ExpandedSubprocessPath> {
    /// Encode the output files once, before the process starts, so that a name
    /// the encoder refuses stops the call before it has effects
    /// (`src/callproc.c:499-508`).
    fn encode(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<DestinationSpec<EncodedSubprocessPath>, Flow> {
        let mut roots = super::fileio::NativeFileRoots::enter(eval);
        self.root_string_properties(&mut roots);
        let stderr = match self.stderr {
            StderrTarget::Discard => StderrTarget::Discard,
            StderrTarget::ToStdoutTarget => StderrTarget::ToStdoutTarget,
            StderrTarget::File(file) => {
                let encoded = file.encode(roots.context())?;
                roots.root_string_properties(encoded.lisp_name());
                StderrTarget::File(encoded)
            }
        };
        let stdout = match self.stdout {
            OutputTarget::Discard => OutputTarget::Discard,
            OutputTarget::Buffer(buf) => OutputTarget::Buffer(buf),
            OutputTarget::File(file) => OutputTarget::File(file.encode(roots.context())?),
        };
        Ok(DestinationSpec {
            stdout,
            stderr,
            no_wait: self.no_wait,
        })
    }
}

/// Parse and resolve a `call-process` / `call-process-region` DESTINATION into
/// expanded subprocess paths, which are still to be encoded.
fn resolve_call_process_destination(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    destination: &Value,
) -> Result<DestinationSpec<ExpandedSubprocessPath>, Flow> {
    parse_call_process_destination(&eval.edit.buffers, destination)?.resolve(eval)
}

fn destination_writes_to_buffer_in_state(
    buffers: &BufferManager,
    destination: &Value,
) -> Result<bool, Flow> {
    let spec = parse_call_process_destination(buffers, destination)?;
    Ok(matches!(spec.stdout, OutputTarget::Buffer(_)))
}

fn insert_process_output_in_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    destination: &BufferOutputTarget,
    output: &neovm_value::heap_types::LispString,
) -> Result<(), Flow> {
    let buffer_id = match destination {
        BufferOutputTarget::Current => eval
            .edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        BufferOutputTarget::Named(name) => {
            let name_str = neovm_value::emacs_char::to_utf8_lossy(name.as_bytes());
            eval.edit
                .buffers
                .find_buffer_by_name(&name_str)
                .unwrap_or_else(|| eval.edit.buffers.create_buffer(&name_str))
        }
        BufferOutputTarget::Existing(buffer_id) => *buffer_id,
    };

    neovm_edit::emacs_core::editfns::insert_lisp_string_with_change_hooks_in_buffer(
        eval, buffer_id, output,
    )
}

fn write_output_target_in_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    target: &OutputTarget<EncodedSubprocessPath>,
    decoding: &mut ProcessOutputDecoding,
    decoder: &mut neovm_text::encoding::CodingDecoderState,
    output: &[u8],
    append: bool,
) -> Result<(), Flow> {
    match target {
        OutputTarget::Discard => Ok(()),
        OutputTarget::Buffer(destination) => {
            // Only the BUFFER destination decodes.  GNU hands a `(:file NAME)`
            // destination straight to the child as its stdout fd
            // (src/callproc.c:570), so those bytes are never converted.
            // `decode_coding_c_string` detects before it decodes
            // (src/coding.c:8129-8130), so `Fcall_process` sees the same
            // re-basing an asynchronous process does: measured under GNU
            // 31.0.90, `(let ((coding-system-for-read 'undecided))
            // (call-process "sh" nil t nil "-c" "printf 'caf\\303\\251\\r\\n'"))`
            // leaves `last-coding-system-used' at `utf-8-dos'.
            // And then decodes through `decode_coding_c_string`
            // (src/callproc.c:856) -- the same macro, and so the same
            // `decode_coding_object`, that `make-process` and
            // `decode-coding-string` reach.  `Fcall_process` binds
            // `inhibit-modification-hooks` around it (:850) because its decode
            // writes straight into the destination buffer; this one produces a
            // string and the insertion below runs the change hooks GNU's
            // `signal_after_change` (:884) runs.
            //
            // An EMPTY run is not decoded at all: `if (!nread) ;`
            // (src/callproc.c:835) is the first arm of the three-way branch, so
            // no decoder and no `:post-read-conversion` runs for it.  That
            // matters here in a way it does not in GNU, because GNU reads the
            // child's stdout and stderr through ONE descriptor when DESTINATION
            // is `t` (`fd_error = fd_output`) while this route captures them
            // separately and would otherwise offer the second, usually empty,
            // one to the decoder as well -- measured, a `call-process` under a
            // coding system with a `:post-read-conversion` runs the hook once
            // in GNU and would have run it twice here.
            // `Vlast_coding_system_used = CODING_ID_NAME (process_coding.id)`
            // (src/callproc.c:913).  It sits inside the branch that READ the
            // child's output into a buffer, so a `(:file ...)` or discarded
            // destination -- where GNU never opens fd0 -- leaves the variable
            // alone; measured under GNU 31.0.90, `(call-process "sh" nil nil
            // nil "-c" "printf 'a\\r\\n'")` does not move it.  The name is the
            // one `detect_coding` and `decode_eol` left in `coding->id`, so an
            // undecided coding system reports the character code detection
            // chose and the subsidiary the end-of-line scan chose.
            // It is assigned once, AFTER the read loop, from whatever the
            // last decode left in `coding->id` -- so an EMPTY run, which never
            // reached a decoder, reports the name the previous one resolved to
            // rather than reverting to the unresolved one.
            let decoded = if output.is_empty() {
                None
            } else {
                // No read was decoded for an empty capture, so it must not
                // perform detection either. In particular, an empty stderr
                // capture must retain stdout's identity-only BOM selection.
                let inhibit_null = eval
                    .forwarded_variable_value(intern("inhibit-null-byte-detection"))
                    .unwrap_or(Value::NIL)
                    .is_truthy();
                let resolved = decoding.detected(
                    &eval.coding_systems(),
                    output,
                    // The whole of this route's output is in hand, which is
                    // GNU's state when it sets `CODING_MODE_LAST_BLOCK` at the
                    // end of `Fcall_process`'s read loop (src/callproc.c:796).
                    neovm_text::emacs_core::coding::SourceBlock::Last,
                    eval.symbol_mode(),
                    inhibit_null,
                );
                // These are Neomacs's completed captured blocks, so no more
                // bytes can complete a character in this block. GNU decodes
                // incrementally in its read loop and keeps one coding struct
                // throughout; retain its decoder continuation between our
                // stdout/stderr deliveries too.
                Some(resolved.decode_in_context(
                    eval,
                    output,
                    decoder,
                    neovm_text::emacs_core::coding::SourceBlock::Last,
                )?)
            };
            let used = decoded.as_ref().map_or_else(
                || match *decoding {
                    ProcessOutputDecoding::Bytes(name)
                    | ProcessOutputDecoding::Coding(name)
                    | ProcessOutputDecoding::Detect(name) => name,
                },
                |run| run.coding_used(),
            );
            eval.set_variable("last-coding-system-used", Value::from_sym_id(used.symbol()));
            // Both rewrites are IN PLACE on `coding->id`, and `Fcall_process`
            // reads the child's stdout and stderr through that one
            // `struct coding_system` -- when DESTINATION is `t` they are
            // literally the same file descriptor (`fd_error = fd_output`,
            // src/callproc.c).  So a character code and an end-of-line type
            // resolved by the first run decode the rest of the child's output
            // too, and the reported name does not fall back to the unresolved
            // one for a second, possibly EMPTY, run.
            //
            // Re-classifying rather than assuming `Coding` is what keeps the
            // faithful case: a first run of pure ASCII leaves `undecided`,
            // which STILL requires detection, so the second run detects on its
            // own bytes exactly as GNU's does.
            *decoding = ProcessOutputDecoding::for_runtime(&eval.coding_systems(), used);
            match decoded {
                Some(run) => insert_process_output_in_state(eval, destination, &run.text),
                None => Ok(()),
            }
        }
        OutputTarget::File(path) => {
            // GNU opens the `(:file DEST)` output file at spawn time with
            // O_CREAT|O_TRUNC and reports a failure as
            // `report_file_errno ("Opening process output file", output_file, ...)`
            // (callproc.c:570/591) — the DATA list carries the filename and a bare
            // strerror.  neomacs writes the captured output here instead, but mirrors
            // GNU's operation string + filename so the signalled error data matches.
            let file_error = |e: std::io::Error| {
                super::process::signal_process_file_error(
                    "Opening process output file",
                    Value::heap_string(path.name.clone()),
                    e,
                )
            };
            let path_buf = &path.path;
            if append {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "Elisp process output file. GNU writes the bytes the process produced to the path the user named."
                )]
                let mut file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path_buf)
                    .map_err(file_error)?;
                file.write_all(output).map_err(file_error)
            } else {
                neomacs_atomic_publish::gnu_user_file_write(path_buf, output).map_err(file_error)
            }
        }
    }
}

fn route_captured_output_in_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    destination: &DestinationSpec<EncodedSubprocessPath>,
    decoding: ProcessOutputDecoding,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<(), Flow> {
    // ONE decoding for the whole call, carried by value from here down, because
    // GNU has one `struct coding_system` for the whole call.
    let mut decoding = decoding;
    let mut decoder = neovm_text::encoding::CodingDecoderState::default();
    write_output_target_in_state(
        eval,
        &destination.stdout,
        &mut decoding,
        &mut decoder,
        stdout,
        false,
    )?;
    match &destination.stderr {
        StderrTarget::Discard => Ok(()),
        StderrTarget::ToStdoutTarget => write_output_target_in_state(
            eval,
            &destination.stdout,
            &mut decoding,
            &mut decoder,
            stderr,
            true,
        ),
        StderrTarget::File(path) => write_output_target_in_state(
            eval,
            &OutputTarget::File(path.clone()),
            &mut decoding,
            &mut decoder,
            stderr,
            false,
        ),
    }
}

/// What `call-process` returns for a child that is done (`src/callproc.c`,
/// `call_process`): its exit code, or the name of the signal that killed it.
fn call_process_status_value(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    status: std::process::ExitStatus,
) -> EvalResult {
    #[cfg(unix)]
    if let Some(signal) = status.signal() {
        return match crate::emacs_core::process::sys::signal_description(signal) {
            Some(name) => {
                neovm_text::encoding::decode_system_message_in_context(eval, name.as_bytes())
            }
            None => Ok(Value::string("unknown")),
        };
    }

    Ok(Value::fixnum(status.code().unwrap_or(-1) as i64))
}

fn configure_call_process_stdin(command: &mut ChildCommand, infile: Option<std::fs::File>) {
    match infile {
        None => {
            command.stdin(ChildStdio::Null);
        }
        Some(file) => {
            command.stdin(ChildStdio::from(file));
        }
    }
}

fn encode_call_process_region_string_input(
    input: &LispString,
    coding: &str,
    eol_conversion: neovm_text::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    neovm_text::encoding::encode_lisp_string(input, coding, eol_conversion)
}

fn encode_call_process_region_buffer_text(
    text: &LispString,
    coding: &str,
    eol_conversion: neovm_text::emacs_core::coding::EolConversion,
) -> Vec<u8> {
    neovm_text::encoding::encode_lisp_string(text, coding, eol_conversion)
}

/// Resolve the coding system that encodes the region text sent to a
/// `call-process-region` subprocess.  GNU writes the region to a temp file with
/// `coding-system-for-write` (or, when that is nil, falls back to a byte-faithful
/// `raw-text` for unibyte/ASCII text), so honor `coding-system-for-write` here —
/// this is what makes the EOL conversion of `dos`/`mac`/`unix`/`utf-8-dos`
/// take effect on the region bytes.  When no write coding is requested the data
/// is left untouched (`raw-text`, a byte pass-through), matching the previous
/// behavior.
fn resolve_call_process_region_write_coding(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> String {
    let for_write = eval.visible_variable_value_or_nil("coding-system-for-write");
    for_write
        .is_truthy()
        .then(|| resolve_sym_value_name(&for_write))
        .flatten()
        .unwrap_or_else(|| "raw-text".to_string())
}

fn run_process_command_in_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    program: &LispString,
    infile: Option<LispString>,
    destination: &Value,
    cmd_args: &[LispString],
    operation_args: &[Value],
) -> EvalResult {
    let mut roots = super::fileio::NativeFileRoots::enter(eval);
    roots.root_value(*destination);
    roots.root_string_properties(program);
    for value in operation_args {
        roots.root_value(*value);
    }
    // 1. GNU `Fcall_process` (src/callproc.c:327-343): validate cwd, expand
    //    INFILE against `default-directory`, and open it *before* parsing or
    //    expanding DESTINATION.
    let stdin_file = open_subprocess_infile(roots.context(), infile)?;
    // 2. GNU `Fcall_process` (src/callproc.c:445-481): parse and expand
    //    DESTINATION before capturing the child's working directory/environment
    //    so a destination `expand-file-name` handler that updates
    //    `default-directory` takes effect on the child.
    let destination_spec = resolve_call_process_destination(roots.context(), destination)?;
    destination_spec.root_string_properties(&mut roots);
    // 3. GNU `Fcall_process` (src/callproc.c:498): validate/capture the child
    //    working directory via `get_current_directory (true)` and resolve PROGRAM.
    let subprocess_dir = validate_subprocess_current_directory(roots.context())?;
    let destination_spec = destination_spec.encode(roots.context())?;
    destination_spec.root_string_properties(&mut roots);
    let eval = roots.context();
    let program_os = resolve_call_process_program(eval, program)?;
    let cmd_args_os = cmd_args
        .iter()
        .map(lisp_string_to_os_string)
        .collect::<Vec<OsString>>();

    if destination_spec.no_wait {
        let mut command = new_child_command(&program_os);
        command.args(&cmd_args_os).stdout(ChildStdio::Null);
        if let Some(dir) = &subprocess_dir {
            command.current_dir(dir);
        }
        configure_subprocess_environment(eval, &mut command, subprocess_dir.as_deref());
        configure_call_process_stdin(&mut command, stdin_file);
        match &destination_spec.stderr {
            StderrTarget::Discard | StderrTarget::ToStdoutTarget => {
                command.stderr(ChildStdio::Null);
            }
            StderrTarget::File(path) => {
                let path_buf = &path.path;
                #[expect(
                    clippy::disallowed_methods,
                    reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
                )]
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(path_buf)
                    .map_err(|e| {
                        super::process::signal_process_io("Writing process output", None, e)
                    })?;
                command.stderr(ChildStdio::from(file));
            }
        };

        let mut child = command.spawn().map_err(|e| {
            super::process::signal_process_io("Searching for program", None, e.into())
        })?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(Value::NIL);
    }

    let mut command = new_child_command(&program_os);
    command
        .args(&cmd_args_os)
        .stdout(ChildStdio::Piped)
        .stderr(ChildStdio::Piped);
    if let Some(dir) = &subprocess_dir {
        command.current_dir(dir);
    }
    configure_subprocess_environment(eval, &mut command, subprocess_dir.as_deref());
    configure_call_process_stdin(&mut command, stdin_file);
    let child = command
        .spawn()
        .map_err(|e| super::process::signal_process_io("Searching for program", None, e.into()))?;
    let output = wait_for_process_output(eval, child, "Reading process output")?;

    let decoding = resolve_call_process_output_decoding(eval, operation_args, &destination_spec)?;
    route_captured_output_in_state(
        eval,
        &destination_spec,
        decoding,
        &output.stdout,
        &output.stderr,
    )?;
    call_process_status_value(eval, output.status)
}

/// Keep all synchronous evaluator-owned subprocess entries on one attention
/// boundary, preserving the original Flow after the child has been cleaned up.
fn wait_for_process_output(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    child: SpawnedChild,
    error_context: &str,
) -> Result<std::process::Output, Flow> {
    // Central F6 blocking-wait boundary for `call-process` /
    // `call-process-region`: keep Main/Context PINNED during `maybe_quit()`
    // (which reads Lisp heap variables / runs signal hooks) and suspend to
    // `EPOCH_INACTIVE (0)` strictly around each OS `poll`/`waitpid` call
    // (Item 3 / N1).
    #[cfg(unix)]
    let result = {
        let mut interrupted = None;
        let result = child.wait_with_output_interruptible(|step| match step {
            spawn::InterruptibleWaitStep::Attention => eval.maybe_quit().map_err(|flow| {
                interrupted = Some(flow);
                std::io::Error::from(std::io::ErrorKind::Interrupted)
            }),
            spawn::InterruptibleWaitStep::OsBlock(block) => {
                eval.with_reclaim_suspended_for_os_wait("wait_for_process_output", |token| {
                    block(token)
                });
                Ok(())
            }
        });
        if let Some(flow) = interrupted {
            return Err(flow);
        }
        result
    };
    #[cfg(not(unix))]
    let result = eval.with_reclaim_suspended_for_os_wait("wait_for_process_output", |token| {
        child.wait_with_output(token)
    });
    result.map_err(|e| super::process::signal_process_io(error_context, None, e))
}

fn parse_optional_infile(args: &[Value], index: usize) -> Result<Option<LispString>, Flow> {
    if args.len() > index && !args[index].is_nil() {
        Ok(Some(
            neovm_eval::emacs_core::builtins::expect_lisp_string(&args[index])?.clone(),
        ))
    } else {
        Ok(None)
    }
}

fn buffer_or_global_lisp_string_variable(
    vars: neovm_eval::emacs_core::eval::VariableView<'_>,
    buf: Option<&neovm_edit::buffer::Buffer>,
    name: &str,
    fallback: &str,
) -> Result<LispString, Flow> {
    let value = vars
        .value_in_buffer(buf, neovm_value::intern::intern(name))
        .unwrap_or(Value::NIL);
    if value.is_nil() {
        Ok(LispString::from_utf8(fallback))
    } else {
        Ok(neovm_eval::emacs_core::builtins::expect_lisp_string(&value)?.clone())
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn shell_command_fragment(value: &Value) -> Result<LispString, Flow> {
    super::process::char_sequence_to_lisp_string(value)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn mapconcat_identity_lisp_strings(strings: &[LispString], separator: &[u8]) -> LispString {
    if strings.is_empty() {
        return LispString::from_unibyte(Vec::new());
    }

    let multibyte = strings.iter().any(LispString::is_multibyte);
    let separator_bytes = separator
        .len()
        .saturating_mul(strings.len().saturating_sub(1));
    let total_len = strings.iter().map(LispString::sbytes).sum::<usize>() + separator_bytes;
    let mut bytes = Vec::with_capacity(total_len);

    for (index, string) in strings.iter().enumerate() {
        if index != 0 {
            bytes.extend_from_slice(separator);
        }
        bytes.extend_from_slice(string.as_bytes());
    }

    if multibyte {
        LispString::from_emacs_bytes(bytes)
    } else {
        LispString::from_unibyte(bytes)
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn shell_command_with_legacy_args(command: &Value, args: &[Value]) -> Result<LispString, Flow> {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(shell_command_fragment(command)?);
    for arg in args {
        parts.push(shell_command_fragment(arg)?);
    }
    Ok(mapconcat_identity_lisp_strings(&parts, b" "))
}

/// Resolve the coding system used to encode the string arguments of a
/// synchronous subprocess, mirroring GNU `callproc.c` `Fcall_process`
/// (~lines 405-440):
///   * if `coding-system-for-write` is bound and non-nil, use it;
///   * else if no argument is multibyte, use `raw-text` (byte-faithful);
///   * else fall back to the cdr of `default-process-coding-system`
///     (GNU's `complement_process_encoding_system`, since
///     `find-operation-coding-system` returns nil for `call-process`);
///   * finally, if the resolved coding is NOT ASCII-compatible, downgrade to
///     `raw-text` so we never feed a multibyte-shifting codec into argv.
fn resolve_call_process_arg_coding(
    eval: &neovm_eval::emacs_core::eval::Context,
    cmd_args: &[LispString],
) -> String {
    let raw_text = || "raw-text".to_string();

    let for_write = eval.visible_variable_value_or_nil("coding-system-for-write");
    let resolved = if let Some(sym) = for_write
        .is_truthy()
        .then(|| resolve_sym_value_name(&for_write))
        .flatten()
    {
        sym
    } else if !cmd_args.iter().any(|arg| arg.is_multibyte()) {
        // No multibyte argument: GNU uses `raw-text`, leaving bytes untouched.
        return raw_text();
    } else {
        // `complement_process_encoding_system (nil)` falls back to the cdr of
        // `default-process-coding-system` (default `utf-8-unix`).
        let default_cs = eval.visible_variable_value_or_nil("default-process-coding-system");
        default_cs
            .is_cons()
            .then(|| resolve_sym_value_name(&default_cs.cons_cdr()))
            .flatten()
            .unwrap_or_else(|| "utf-8-unix".to_string())
    };

    if eval
        .coding_systems()
        .is_ascii_compatible(&resolved, eval.symbol_mode())
    {
        resolved
    } else {
        raw_text()
    }
}

/// Resolve the coding system that DECODES a synchronous subprocess's output
/// into the destination buffer, mirroring GNU `Fcall_process`
/// (src/callproc.c:729-763) exactly:
///
///   * `coding-system-for-read`, when non-nil, wins outright;
///   * else the car of `(find-operation-coding-system 'call-process ARGS...)`,
///     i.e. the `process-coding-system-alist` entry matching PROGRAM;
///   * else the car of `default-process-coding-system`;
///   * else nil, which GNU turns into a byte-faithful raw copy.
///
/// GNU then runs `Fcheck_coding_system (val)` on the winner, so an unknown
/// coding system signals `coding-system-error` here rather than being silently
/// replaced by a default.
///
/// This runs AFTER the child has been reaped, which is where GNU decides it
/// too — `coding_systems` is only computed lazily at src/callproc.c:736, once
/// the pipe is ready to be read.  Anything that reads the coding variables
/// while the child runs therefore observes the same values GNU would.
///
/// `operation_args` is the GNU-shaped `call-process` argument vector
/// (PROGRAM INFILE BUFFER DISPLAY &rest ARGS); `find-operation-coding-system`
/// matches its regexps against PROGRAM and hands the whole vector to a
/// function-valued alist entry.
fn resolve_call_process_output_decoding(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    operation_args: &[Value],
    destination: &DestinationSpec<EncodedSubprocessPath>,
) -> Result<ProcessOutputDecoding, Flow> {
    let for_read = eval.visible_variable_value_or_nil("coding-system-for-read");
    let resolved = if for_read.is_truthy() {
        for_read
    } else {
        let operation = find_call_process_operation_coding_system(eval, operation_args)?;
        if operation.is_cons() {
            operation.cons_car()
        } else {
            let default_cs = eval.visible_variable_value_or_nil("default-process-coding-system");
            if default_cs.is_cons() {
                default_cs.cons_car()
            } else {
                Value::NIL
            }
        }
    };

    // GNU `Fcheck_coding_system (val)` (src/callproc.c:753).  nil is a valid
    // coding system there (`Fcoding_system_p` accepts it), so this only
    // rejects a name that no coding system defines.
    neovm_text::emacs_core::coding::builtin_check_coding_system(
        &eval.coding_systems(),
        &[resolved],
        eval.symbol_mode(),
    )?;

    let decoding = ProcessOutputDecoding::for_coding(&eval.coding_systems(), resolved);
    if destination_buffer_is_multibyte(eval, &destination.stdout) {
        return Ok(decoding);
    }
    // GNU src/callproc.c:754-759, verbatim: "In unibyte mode, character code
    // conversion should not take place but EOL conversion should.  So, setup
    // raw-text or one of the subsidiary according to the information just
    // setup."  `Fset_buffer (buffer)` at :722-723 means the buffer this asks
    // about is the DESTINATION buffer, not the caller's.
    Ok(decoding.without_character_conversion(&eval.coding_systems()))
}

/// Whether the buffer a synchronous subprocess's stdout lands in is multibyte.
///
/// A destination that is not a buffer at all answers `true`, because the
/// unibyte rule above then has nothing to weaken: the bytes are written to a
/// file or discarded without ever being decoded.  A named buffer that does not
/// exist yet also answers `true` — it will be created multibyte.
fn destination_buffer_is_multibyte<P>(
    eval: &neovm_eval::emacs_core::eval::Context,
    target: &OutputTarget<P>,
) -> bool {
    let OutputTarget::Buffer(destination) = target else {
        return true;
    };
    let buffer_id = match destination {
        BufferOutputTarget::Current => eval.edit.buffers.current_buffer_id(),
        BufferOutputTarget::Named(name) => {
            let name = neovm_value::emacs_char::to_utf8_lossy(name.as_bytes());
            eval.edit.buffers.find_buffer_by_name(&name)
        }
        BufferOutputTarget::Existing(buffer_id) => Some(*buffer_id),
    };
    buffer_id
        .and_then(|id| eval.edit.buffers.get(id))
        .is_none_or(|buffer| buffer.get_multibyte())
}

/// `(find-operation-coding-system 'call-process PROGRAM ...)`, guarded on a
/// non-nil `process-coding-system-alist` the way the network path guards on
/// `network-coding-system-alist`: with an empty chain GNU's lookup can only
/// return nil, and skipping it keeps a user callback from being invited to run
/// arbitrary Lisp on every subprocess.
fn find_call_process_operation_coding_system(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    operation_args: &[Value],
) -> EvalResult {
    if operation_args.is_empty()
        || eval
            .visible_variable_value_or_nil("process-coding-system-alist")
            .is_nil()
    {
        return Ok(Value::NIL);
    }

    let mut args = Vec::with_capacity(operation_args.len() + 1);
    args.push(Value::symbol("call-process"));
    args.extend_from_slice(operation_args);

    // Root every heap value: a function-valued alist entry runs arbitrary Lisp
    // and can trigger GC.
    let roots = eval.save_specpdl_roots();
    for value in &args {
        eval.push_specpdl_root(*value);
    }
    let result =
        neovm_eval::emacs_core::builtins::builtin_find_operation_coding_system(eval, &args);
    eval.restore_specpdl_roots(roots);
    result
}

/// Extract the symbol name from a coding-system Lisp value (a symbol), or None
/// if it is not a symbol we can name.
fn resolve_sym_value_name(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_owned()),
        _ => None,
    }
}

/// Encode each subprocess argument through the resolved write coding system,
/// matching GNU `Fcall_process`'s per-argument `encode_coding_string` loop.
/// The result is a unibyte `LispString` whose bytes are passed verbatim to
/// `execvp`, so EOL conversion (e.g. `utf-8-dos` turning `\n` into `\r\n`) and
/// charset encoding are honored.
fn encode_call_process_args(
    eval: &neovm_eval::emacs_core::eval::Context,
    cmd_args: &[LispString],
) -> Vec<LispString> {
    if cmd_args.is_empty() {
        return Vec::new();
    }
    let coding = resolve_call_process_arg_coding(eval, cmd_args);
    let eol_conversion = eval.eol_conversion();
    cmd_args
        .iter()
        .map(|arg| {
            let bytes = neovm_text::encoding::encode_lisp_string(arg, &coding, eol_conversion);
            LispString::from_unibyte(bytes)
        })
        .collect()
}

fn builtin_call_process_impl(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("call-process", &args, 1)?;
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[0])?.clone();
    let infile = parse_optional_infile(&args, 1)?;
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let cmd_args = if args.len() > 4 {
        let parsed = super::process::parse_lisp_string_args_strict(&args[4..])?;
        encode_call_process_args(eval, &parsed)
    } else {
        Vec::new()
    };
    // GNU passes `Fcall_process`'s own argument vector to
    // `find-operation-coding-system` (src/callproc.c:740-744).
    run_process_command_in_state(eval, &program, infile, &destination, &cmd_args, args)
}

fn builtin_call_process_region_impl(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("call-process-region", &args, 3)?;
    // GNU `Fcall_process_region` (src/callproc.c:1099-1147) runs in this order:
    // validate the region, write it to the temp file, perform the DELETE, and
    // only then call `call_process` — which is where PROGRAM is type-checked
    // (src/callproc.c:390) and searched for on `exec-path` (src/callproc.c:447-476).
    // Everything that can signal about the program, the working directory, the
    // destination, or the argument vector therefore happens AFTER the region is
    // gone, and this function keeps that order.
    //
    // Bug 10 (GNU `Fcall_process_region`): when DELETE is set GNU removes the
    // region with `Fdelete_region`/`del_range`, whose `prepare_to_modify_buffer`
    // runs `barf_if_buffer_read_only` first — so a read-only buffer signals
    // `(buffer-read-only BUFFER)` *before* the region is touched. Mirror that by
    // checking now (only the integer/marker + whole-buffer delete cases reach
    // `Fdelete_region`; a string START with DELETE errors with `wrong-type` like
    // GNU below and never deletes).
    let delete = args.len() > 3 && args[3].is_truthy();
    if delete && !args[0].is_string() {
        neovm_edit::emacs_core::editfns::ensure_current_buffer_writable_in_state(
            eval.variables(),
            &[],
            &eval.edit.buffers,
        )?;
    }

    // Resolve the region's write coding (`coding-system-for-write`) before taking
    // the mutable buffers borrow below.  GNU encodes the region while writing the
    // temp file, which also precedes the DELETE.
    let write_coding = resolve_call_process_region_write_coding(eval);

    let eol_conversion = eval.eol_conversion();
    let region_text =
        match args[0].kind() {
            ValueKind::Nil => {
                let (text, maybe_delete_range) = {
                    let buf =
                        eval.edit.buffers.current_buffer().ok_or_else(|| {
                            signal("error", vec![Value::string("No current buffer")])
                        })?;
                    let range = buf.full_emacs_byte_range();
                    (
                        encode_call_process_region_buffer_text(
                            &buf.buffer_substring_lisp_string_range(range),
                            &write_coding,
                            eol_conversion,
                        ),
                        range,
                    )
                };
                if delete {
                    let current_id =
                        eval.edit.buffers.current_buffer_id().ok_or_else(|| {
                            signal("error", vec![Value::string("No current buffer")])
                        })?;
                    let _ = eval
                        .edit
                        .buffers
                        .delete_call_process_region(current_id, maybe_delete_range);
                }
                text
            }
            ValueKind::String => {
                if delete {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("integer-or-marker-p"), args[0]],
                    ));
                }
                encode_call_process_region_string_input(
                    args[0]
                        .as_lisp_string()
                        .expect("ValueKind::String must carry LispString payload"),
                    &write_coding,
                    eol_conversion,
                )
            }
            _ => {
                let region_args = neovm_edit::emacs_core::position::LispRegionArgs::from_values(
                    &eval.edit.buffers,
                    args[0],
                    args[1],
                )?;
                let (text, region) = {
                    let buf =
                        eval.edit.buffers.current_buffer().ok_or_else(|| {
                            signal("error", vec![Value::string("No current buffer")])
                        })?;
                    let region = super::process::checked_region_bytes(buf, region_args)?;
                    (
                        encode_call_process_region_buffer_text(
                            &buf.buffer_substring_lisp_string_range(region),
                            &write_coding,
                            eol_conversion,
                        ),
                        region,
                    )
                };

                if delete {
                    let current_id =
                        eval.edit.buffers.current_buffer_id().ok_or_else(|| {
                            signal("error", vec![Value::string("No current buffer")])
                        })?;
                    let _ = eval
                        .edit
                        .buffers
                        .delete_call_process_region(current_id, region);
                }

                text
            }
        };

    // From here on we are inside GNU's `call_process`: PROGRAM is type-checked,
    // trailing ARGUMENTS are encoded through the write coding system
    // (`src/callproc.c:405-440`), DESTINATION is resolved *before* capturing
    // `subprocess_dir`/`subprocess_env` (so a destination `expand-file-name`
    // handler that updates `default-directory` affects the child, matching
    // `src/callproc.c:463-498`), then the working directory is validated, the
    // program is looked up, and the child environment is materialized.  A
    // signal from any of these leaves the DELETE above already applied, exactly
    // as in GNU.
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[2])?.clone();
    // Encode the trailing string ARGUMENTS through the write coding system
    // before destination handlers run, matching `builtin_call_process_impl` and
    // GNU `Fcall_process` (`src/callproc.c:405-440`).
    let cmd_args = if args.len() > 6 {
        let parsed = super::process::parse_lisp_string_args_strict(&args[6..])?;
        encode_call_process_args(eval, &parsed)
    } else {
        Vec::new()
    };

    let destination = if args.len() > 4 {
        &args[4]
    } else {
        &Value::NIL
    };
    let mut roots = super::fileio::NativeFileRoots::enter(eval);
    roots.root_value(*destination);
    roots.root_string_properties(&program);
    for arg in args.get(5..).unwrap_or(&[]) {
        roots.root_value(*arg);
    }
    let destination_spec = resolve_call_process_destination(roots.context(), destination)?;
    destination_spec.root_string_properties(&mut roots);
    // GNU `Fcall_process_region` delegates the chdir to `Fcall_process`, so the
    // same `get_current_directory` validation applies: signal "Setting current
    // directory" for an inaccessible local `default-directory`.
    let subprocess_dir = validate_subprocess_current_directory(roots.context())?;
    let destination_spec = destination_spec.encode(roots.context())?;
    destination_spec.root_string_properties(&mut roots);
    let eval = roots.context();
    let program_os = resolve_call_process_program(eval, &program)?;
    // Materialize the frame-aware child environment before taking the mutable
    // buffer borrow below.
    let subprocess_env =
        super::environment::ChildEnvironment::materialize(eval, subprocess_dir.as_deref());

    // GNU does NOT pipe the region into the child. `Fcall_process_region'
    // writes it to a temp file with `create_temp_file' and hands that to
    // `call_process' as INFILE (src/callproc.c:1063-1094), so the child's
    // stdin is a seekable FILE.
    //
    // This also applies to integer/no-wait destinations. Pipe delivery can
    // block the evaluator before it ever transfers the child to its waiter if
    // the child does not read stdin, or fills stdout while input is written.
    //
    // A temp file also preserves the behaviour a pipe cannot: a program that
    // seeks on stdin gets what it gets under GNU.
    let mut region_file = tempfile::NamedTempFile::new()
        .map_err(|e| super::process::signal_process_io("Creating process input file", None, e))?;
    region_file
        .write_all(&region_text)
        .map_err(|e| super::process::signal_process_io("Writing process input file", None, e))?;
    let region_stdin = region_file
        .reopen()
        .map_err(|e| super::process::signal_process_io("Opening process input file", None, e))?;

    if destination_spec.no_wait {
        let mut command = new_child_command(&program_os);
        if let Some(dir) = &subprocess_dir {
            command.current_dir(dir);
        }
        subprocess_env.apply_to_child_command(&mut command);
        command
            .args(cmd_args.iter().map(lisp_string_to_os_string))
            .stdin(ChildStdio::from(region_stdin))
            .stdout(ChildStdio::Null);
        match &destination_spec.stderr {
            StderrTarget::Discard | StderrTarget::ToStdoutTarget => {
                command.stderr(ChildStdio::Null);
            }
            StderrTarget::File(path) => {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "GNU file or process primitive: writes, copies, or moves the user-named destination with GNU semantics; not the artifact seam."
                )]
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(&path.path)
                    .map_err(|e| {
                        super::process::signal_process_io("Writing process output", None, e)
                    })?;
                command.stderr(ChildStdio::from(file));
            }
        };

        let mut child = command.spawn().map_err(|e| {
            super::process::signal_process_io("Searching for program", None, e.into())
        })?;

        std::thread::spawn(move || {
            let _ = child.wait();
        });

        return Ok(Value::NIL);
    }

    let mut command = new_child_command(&program_os);
    if let Some(dir) = &subprocess_dir {
        command.current_dir(dir);
    }
    subprocess_env.apply_to_child_command(&mut command);

    let child = command
        .args(cmd_args.iter().map(lisp_string_to_os_string))
        .stdin(ChildStdio::from(region_stdin))
        .stdout(ChildStdio::Piped)
        .stderr(ChildStdio::Piped)
        .spawn()
        .map_err(|e| super::process::signal_process_io("Searching for program", None, e.into()))?;

    let output = wait_for_process_output(eval, child, "Process error")?;

    // GNU `Fcall_process_region` reshapes its arguments into `call_process`'s
    // own vector — PROGRAM, the temp INFILE, BUFFER, DISPLAY, then ARGS
    // (src/callproc.c:1149-1163) — and it is that vector which reaches
    // `find-operation-coding-system`.  The temp file's name is an
    // implementation detail neither GNU nor a coding callback can rely on, so
    // this passes nil in its place.
    let mut operation_args = vec![
        Value::heap_string(program.clone()),
        Value::NIL,
        *destination,
        args.get(5).copied().unwrap_or(Value::NIL),
    ];
    operation_args.extend_from_slice(args.get(6..).unwrap_or(&[]));
    let decoding = resolve_call_process_output_decoding(eval, &operation_args, &destination_spec)?;
    route_captured_output_in_state(
        eval,
        &destination_spec,
        decoding,
        &output.stdout,
        &output.stderr,
    )?;
    call_process_status_value(eval, output.status)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_call_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let display = args.get(3).is_some_and(|v| v.is_truthy());
    let result = builtin_call_process_impl(eval, args)?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_call_process_shell_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("call-process-shell-command", &args, 1)?;
    let infile = parse_optional_infile(&args, 1)?;
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let display = args.get(3).is_some_and(|v| v.is_truthy());
    let shell_command = shell_command_with_legacy_args(&args[0], args.get(4..).unwrap_or(&[]))?;
    let shell_program = buffer_or_global_lisp_string_variable(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        "shell-file-name",
        "sh",
    )?;
    let shell_switch = buffer_or_global_lisp_string_variable(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        "shell-command-switch",
        "-c",
    )?;
    let shell_args = vec![shell_switch, shell_command];
    let operation_args =
        shell_call_process_operation_args(&shell_program, &shell_args, destination);
    let result = run_process_command_in_state(
        eval,
        &shell_program,
        infile,
        &destination,
        &shell_args,
        &operation_args,
    )?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}

/// The GNU-shaped `call-process` argument vector a `*-shell-command' wrapper
/// hands down: these wrappers reach `call-process` with the SHELL as PROGRAM
/// and the assembled command line as its arguments (see `call-process-shell-command'
/// in lisp/subr.el), so that is the vector `find-operation-coding-system' sees.
fn shell_call_process_operation_args(
    shell_program: &LispString,
    shell_args: &[LispString],
    destination: Value,
) -> Vec<Value> {
    let mut operation_args = vec![
        Value::heap_string(shell_program.clone()),
        Value::NIL,
        destination,
        Value::NIL,
    ];
    operation_args.extend(shell_args.iter().map(|arg| Value::heap_string(arg.clone())));
    operation_args
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_process_file(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("process-file", &args, 1)?;
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[0])?.clone();
    let infile = parse_optional_infile(&args, 1)?;
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let display = args.get(3).is_some_and(|v| v.is_truthy());
    let cmd_args = if args.len() > 4 {
        super::process::parse_lisp_string_args_strict(&args[4..])?
    } else {
        Vec::new()
    };
    let result =
        run_process_command_in_state(eval, &program, infile, &destination, &cmd_args, args)?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_file_shell_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("process-file-shell-command", &args, 1)?;
    let infile = parse_optional_infile(&args, 1)?;
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let display = args.get(3).is_some_and(|v| v.is_truthy());
    let shell_command = shell_command_with_legacy_args(&args[0], args.get(4..).unwrap_or(&[]))?;
    let shell_program = buffer_or_global_lisp_string_variable(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        "shell-file-name",
        "sh",
    )?;
    let shell_switch = buffer_or_global_lisp_string_variable(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        "shell-command-switch",
        "-c",
    )?;
    let shell_args = vec![shell_switch, shell_command];
    let operation_args =
        shell_call_process_operation_args(&shell_program, &shell_args, destination);
    let result = run_process_command_in_state(
        eval,
        &shell_program,
        infile,
        &destination,
        &shell_args,
        &operation_args,
    )?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[doc(hidden)]
pub(crate) fn builtin_call_process_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("call-process-region", &args, 3)?;
    let destination = args.get(4).copied().unwrap_or(Value::NIL);
    let display = args.get(5).is_some_and(|v| v.is_truthy());
    let result = builtin_call_process_region_impl(eval, args)?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}
