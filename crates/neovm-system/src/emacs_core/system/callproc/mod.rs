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
use std::process::Command;

use super::process::ProcessOutputDecoding;
use neovm_edit::buffer::BufferManager;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{intern, resolve_sym};
use neovm_value::value::{Value, ValueKind, VecLikeType};

mod spawn;
pub(crate) use neovm_eval::emacs_core::eval::data::process_spawn::{ChildStdio, SpawnedChild};
pub(crate) use spawn::{ChildCommand, SpawnedChildIo};

use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_text::emacs_core::text_host::TextHost;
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

/// Build a child `Command` already isolated into its own OS session.
///
/// Every pipe-stdio subprocess neomacs launches MUST go through this (instead
/// of bare `Command::new`) so that an interactive child (e.g. `bash -i` via
/// `shell-command-switch "-ic"`) cannot disrupt the editor. Such a child does
/// terminal job-control setup; without isolation that breaks neomacs two ways,
/// both reported under issue #132:
///   * suspend — the child's SIGTSTP/SIGTTOU reach neomacs's process group and
///     stop the whole editor;
///   * hang — left as a *background* process group on neomacs's controlling
///     terminal, the child is SIGTTOU/SIGTTIN-stopped during its own job-control
///     init and never exits, wedging a synchronous `call-process` wait forever.
///
/// On Unix we therefore `setsid` the child (new session: own process group AND
/// no controlling terminal), which fixes both. On Windows we give it its own
/// process group (`CREATE_NEW_PROCESS_GROUP`). Unix PTY children (M-x
/// shell/term) also go through this path via `ChildCommand::into_forking_command`
/// and chain `sys::establish_pty_controlling_terminal` to acquire the PTY slave
/// as their controlling terminal.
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
/// Shared by both `posix::Attributes::gnu` (`spawn.rs`) and
/// [`isolate_child_command`] so the `posix_spawn` and `fork` paths cannot drift.
#[cfg(unix)]
pub(super) const CHILD_DEFAULT_SIGNALS: &[libc::c_int] = &[
    #[cfg(target_os = "macos")]
    libc::SIGCHLD,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGPIPE,
    libc::SIGPROF,
];

/// Apply the platform's "own process group" isolation and GNU child signal
/// hygiene to an already-built `std::process::Command`. Used by
/// `ChildCommand::forking_command` for both non-Linux-glibc pipe spawns and
/// Unix PTY spawns (`into_forking_command`).
pub(crate) fn isolate_child_command(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // setsid() in the child before exec puts it in a brand-new session:
        // its own process group AND no controlling terminal. Two #132 reasons:
        //   * isolation — the child's SIGTSTP/SIGTTOU stay in its own group and
        //     can never stop neomacs (the original suspend);
        //   * no controlling tty — an interactive child (`bash -i` via
        //     `shell-command-switch "-ic"`) is otherwise a *background* process
        //     group on neomacs's controlling terminal, gets SIGTTOU/SIGTTIN-
        //     stopped during its job-control init, and wedges a synchronous
        //     `call-process` wait forever (the hang). With no controlling
        //     terminal bash degrades to "no job control" and runs to completion.
        // `setsid` subsumes `setpgid(0, 0)`. PTY children run a chained
        // `pre_exec` after this (`sys::establish_pty_controlling_terminal`)
        // to acquire the PTY slave as their controlling terminal.
        //
        // Also reset `CHILD_DEFAULT_SIGNALS` to `SIG_DFL` and clear the child
        // signal mask: GNU's `emacs_spawn` resets the same signals
        // (`src/callproc.c:1624-1643`) and restores `oldset`
        // (`unblock_child_signal` at `src/callproc.c:1647` /
        // `posix_spawnattr_setsigmask` at `src/callproc.c:1413`), where
        // `oldset` is empty because `init_keyboard` (`src/keyboard.c:13277`)
        // cleared Emacs's own mask with `pthread_sigmask(SIG_SETMASK, &empty_mask, 0)`
        // at startup.
        //
        // Startup-mask decision (recorded here rather than changed in `main.rs`):
        // Neomacs does not currently clear its own inherited process signal mask
        // at startup (unlike GNU `init_keyboard`), so clearing the child mask
        // explicitly here is what keeps child `SigBlk == 0` matching GNU and
        // Neomacs's Linux-glibc `posix::Attributes::gnu` (`spawn.rs:851-885`).
        // If startup is later changed to match GNU `init_keyboard` (clearing the
        // main thread's signal mask in `crates/neomacs/src/main.rs` while
        // single-threaded), keep this explicit empty-mask clear in both `isolate_child_command` and `Attributes::gnu`
        // as defense-in-depth for `tty_frontend` temporary `SIG_BLOCK` scopes
        // and library/unit-test callers that do not run `main()`, and update this
        // note accordingly.
        //
        // SAFETY: the closure runs in the forked child before exec and calls
        // only async-signal-safe POSIX functions (`setsid`, `sigemptyset`,
        // `sigaction`, `sigprocmask`). A freshly forked process is never a
        // process-group leader, so `setsid` cannot fail with EPERM; returning
        // `io::Error::last_os_error()` stores only the raw errno without
        // allocating on the heap.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                if libc::sigemptyset(&mut action.sa_mask) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for &sig in CHILD_DEFAULT_SIGNALS {
                    if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
                if libc::sigemptyset(empty.as_mut_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::sigprocmask(libc::SIG_SETMASK, empty.as_ptr(), std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NEW_PROCESS_GROUP: the child does not receive console
        // Ctrl-C/Ctrl-Break aimed at neomacs.
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = command;
    }
}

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
enum OutputTarget {
    Discard,
    Buffer(BufferOutputTarget),
    File(LispString),
}

#[derive(Clone, Debug)]
enum BufferOutputTarget {
    Current,
    Named(LispString),
    Existing(neovm_edit::buffer::BufferId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StderrTarget {
    Discard,
    ToStdoutTarget,
    File,
}

#[derive(Clone, Debug)]
struct DestinationSpec {
    stdout: OutputTarget,
    stderr: StderrTarget,
    stderr_file: Option<LispString>,
    no_wait: bool,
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

fn lisp_string_to_output_path(string: &LispString) -> std::path::PathBuf {
    super::fileio::lisp_file_name_to_path_buf(string)
}

fn resolve_call_process_program(
    eval: &neovm_eval::emacs_core::eval::Context,
    program: &LispString,
) -> Result<OsString, Flow> {
    let search = super::process::ExecutableSearch::capture(eval);
    let resolved = search.resolve(program, super::process::ExecutableLookupMode::CallProcess)?;
    Ok(lisp_string_to_os_string(&resolved))
}

fn fallback_subprocess_directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .or_else(|| std::env::current_dir().ok())
}

pub(super) fn subprocess_default_directory(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> Option<PathBuf> {
    let default_dir =
        super::fileio::default_directory_lisp_in_state(eval.variables(), &[], &eval.edit.buffers)?;
    // GNU's encode_current_directory (callproc.c) runs default-directory through
    // Fexpand_file_name before the subprocess chdir. A buffer visiting a file under
    // $HOME has an abbreviated default-directory like "~/foo/" (GNU abbreviates it
    // identically); the OS chdir cannot resolve a literal "~", so without expanding
    // it here every subprocess (git/grep/lsp/compile) silently runs in the wrong
    // directory -- is_dir() fails on the literal "~/foo", falling back to $HOME, and
    // e.g. `git ls-files` then fails with "not a git repository".
    let expanded = super::fileio::expand_file_name_lisp(&default_dir, None);
    let path = super::fileio::lisp_file_name_to_path_buf(&expanded);
    if path.is_dir() {
        Some(path)
    } else {
        fallback_subprocess_directory()
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn configure_subprocess_current_dir(
    eval: &neovm_eval::emacs_core::eval::Context,
    command: &mut ChildCommand,
) {
    if let Some(dir) = subprocess_default_directory(eval) {
        command.current_dir(dir);
    }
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

    // `dir = Funhandled_file_name_directory (curdir)`; nil => remote/handled.
    let unhandled = super::fileio::builtin_unhandled_file_name_directory_eval(
        eval,
        vec![Value::heap_string(curdir.clone())],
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
    let path = super::fileio::lisp_file_name_to_path_buf(&expanded);
    match accessible_directory_errno(&path) {
        None => Ok(Some(path)),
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

/// Expand a relative INFILE against `default-directory` like GNU
/// `Fcall_process`'s `Fexpand_file_name (args[1], get_current_directory (false))`
/// (callproc.c:327).  Without this a bare relative INFILE ("foo.txt") is resolved
/// against the editor's process cwd instead of the buffer's `default-directory`.
fn expand_subprocess_infile(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    infile: Option<LispString>,
) -> Result<Option<LispString>, Flow> {
    let Some(infile) = infile else {
        return Ok(None);
    };
    let base = subprocess_curdir_lisp(eval)
        .map(Value::heap_string)
        .unwrap_or(Value::NIL);
    let expanded =
        super::fileio::builtin_expand_file_name(eval, vec![Value::heap_string(infile), base])?;
    Ok(Some(
        neovm_eval::emacs_core::builtins::expect_lisp_string(&expanded)?.clone(),
    ))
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

fn parse_file_target(value: &Value) -> Result<OutputTarget, Flow> {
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
) -> Result<(OutputTarget, bool), Flow> {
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

fn parse_stderr_destination(value: &Value) -> Result<(StderrTarget, Option<LispString>), Flow> {
    match value.kind() {
        ValueKind::Nil => Ok((StderrTarget::Discard, None)),
        ValueKind::T => Ok((StderrTarget::ToStdoutTarget, None)),
        ValueKind::String => Ok((
            StderrTarget::File,
            Some(
                value
                    .as_lisp_string()
                    .expect("ValueKind::String must carry LispString payload")
                    .clone(),
            ),
        )),
        _other => Err(signal_wrong_type_string(*value)),
    }
}

fn parse_call_process_destination(
    buffers: &BufferManager,
    destination: &Value,
) -> Result<DestinationSpec, Flow> {
    if destination.is_cons() {
        let first = destination.cons_car();
        if is_file_keyword(&first) {
            let stdout = parse_file_target(destination)?;
            return Ok(DestinationSpec {
                stdout,
                stderr: StderrTarget::ToStdoutTarget,
                stderr_file: None,
                no_wait: false,
            });
        }
        let (stdout, no_wait) = parse_real_buffer_destination_in_state(buffers, &first)?;
        // GNU `call_process` accepts any cons here.  Its cdr contributes an
        // explicit stderr target only when that cdr is itself a cons; dotted
        // tails are ignored and stderr retains the default of sharing stdout.
        let tail = destination.cons_cdr();
        let (stderr, stderr_file) = if tail.is_cons() {
            parse_stderr_destination(&tail.cons_car())?
        } else {
            (StderrTarget::ToStdoutTarget, None)
        };
        return Ok(DestinationSpec {
            stdout,
            stderr,
            stderr_file,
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
        stderr_file: None,
        no_wait,
    })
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
    target: &OutputTarget,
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
                    Value::heap_string(path.clone()),
                    e,
                )
            };
            let path_buf = lisp_string_to_output_path(path);
            if append {
                let mut file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path_buf)
                    .map_err(file_error)?;
                file.write_all(output).map_err(file_error)
            } else {
                std::fs::write(&path_buf, output).map_err(file_error)
            }
        }
    }
}

fn route_captured_output_in_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    destination: &DestinationSpec,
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
    match destination.stderr {
        StderrTarget::Discard => Ok(()),
        StderrTarget::ToStdoutTarget => write_output_target_in_state(
            eval,
            &destination.stdout,
            &mut decoding,
            &mut decoder,
            stderr,
            true,
        ),
        StderrTarget::File => {
            let path = destination
                .stderr_file
                .as_ref()
                .ok_or_else(|| signal("error", vec![Value::string("Missing stderr file target")]))?
                .clone();
            write_output_target_in_state(
                eval,
                &OutputTarget::File(path),
                &mut decoding,
                &mut decoder,
                stderr,
                false,
            )
        }
    }
}

#[cfg(unix)]
fn signal_description(signal: i32) -> String {
    crate::emacs_core::process::sys::raw_signal_description(signal)
        .unwrap_or_else(|| "unknown".to_string())
}

fn call_process_status_value(status: std::process::ExitStatus) -> Value {
    #[cfg(unix)]
    if let Some(signal) = status.signal() {
        return Value::string(signal_description(signal));
    }

    Value::fixnum(status.code().unwrap_or(-1) as i64)
}

fn configure_call_process_stdin(
    command: &mut ChildCommand,
    infile: Option<&LispString>,
) -> Result<(), Flow> {
    match infile {
        None => {
            command.stdin(ChildStdio::Null);
            Ok(())
        }
        Some(path) => {
            let file = std::fs::File::open(lisp_string_to_output_path(path)).map_err(|e| {
                // GNU `report_file_error ("Opening process input file", infile)`
                // (callproc.c:340): the DATA list ends with the (expanded)
                // filename, and the strerror text carries no Rust "(os error N)".
                super::process::signal_process_file_error(
                    "Opening process input file",
                    Value::heap_string(path.clone()),
                    e,
                )
            })?;
            command.stdin(ChildStdio::from(file));
            Ok(())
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
    let destination_spec = parse_call_process_destination(&eval.edit.buffers, destination)?;
    // GNU `Fcall_process`: validate the cwd via `get_current_directory` (signals
    // "Setting current directory" for an inaccessible local dir) and expand a
    // relative INFILE against `default-directory`, both *before* spawning. The cwd
    // check happens first because GNU expands INFILE against
    // `get_current_directory (false)`, which itself validates the directory.
    let subprocess_dir = validate_subprocess_current_directory(eval)?;
    let infile = expand_subprocess_infile(eval, infile)?;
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
        configure_call_process_stdin(&mut command, infile.as_ref())?;
        match destination_spec.stderr {
            StderrTarget::Discard | StderrTarget::ToStdoutTarget => {
                command.stderr(ChildStdio::Null);
            }
            StderrTarget::File => {
                let path = destination_spec.stderr_file.as_ref().ok_or_else(|| {
                    signal("error", vec![Value::string("Missing stderr file target")])
                })?;
                let path_buf = lisp_string_to_output_path(path);
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(&path_buf)
                    .map_err(|e| {
                        super::process::signal_process_io("Writing process output", None, e)
                    })?;
                command.stderr(ChildStdio::from(file));
            }
        };

        let mut child = command
            .spawn()
            .map_err(|e| super::process::signal_process_io("Searching for program", None, e))?;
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
    configure_call_process_stdin(&mut command, infile.as_ref())?;
    let child = command
        .spawn()
        .map_err(|e| super::process::signal_process_io("Searching for program", None, e))?;
    let output = wait_for_process_output(eval, child, "Reading process output")?;

    let decoding = resolve_call_process_output_decoding(eval, operation_args, &destination_spec)?;
    route_captured_output_in_state(
        eval,
        &destination_spec,
        decoding,
        &output.stdout,
        &output.stderr,
    )?;
    Ok(call_process_status_value(output.status))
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
                eval.with_reclaim_suspended_for_os_wait("wait_for_process_output", |_| block());
                Ok(())
            }
        });
        if let Some(flow) = interrupted {
            return Err(flow);
        }
        result
    };
    #[cfg(not(unix))]
    let result = eval.with_reclaim_suspended_for_os_wait("wait_for_process_output", |_| {
        child.wait_with_output()
    });
    result.map_err(|e| super::process::signal_process_io(error_context, None, e))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn run_process_capture_output(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    program: &LispString,
    cmd_args: &[LispString],
) -> Result<(i32, Vec<u8>), Flow> {
    let mut command = new_child_command(resolve_call_process_program(eval, program)?);
    command
        .args(cmd_args.iter().map(lisp_string_to_os_string))
        .stdin(ChildStdio::Null)
        .stdout(ChildStdio::Piped)
        .stderr(ChildStdio::Null);
    let subprocess_dir = subprocess_default_directory(eval);
    if let Some(dir) = &subprocess_dir {
        command.current_dir(dir);
    }
    configure_subprocess_environment(eval, &mut command, subprocess_dir.as_deref());
    let child = command
        .spawn()
        .map_err(|e| super::process::signal_process_io("Searching for program", None, e))?;
    let output = wait_for_process_output(eval, child, "Searching for program")?;
    Ok((output.status.code().unwrap_or(-1), output.stdout))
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

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn obarray_lisp_string_variable(
    vars: neovm_eval::emacs_core::eval::VariableView<'_>,
    name: &str,
    fallback: &str,
) -> Result<LispString, Flow> {
    let value = vars.value_by_name(name).unwrap_or(Value::NIL);
    if value.is_nil() {
        Ok(LispString::from_utf8(fallback))
    } else {
        Ok(neovm_eval::emacs_core::builtins::expect_lisp_string(&value)?.clone())
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn signal_process_lines_status_error(program: &LispString, status: i32) -> Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "{} exited with status {status}",
            neovm_value::emacs_char::to_utf8_lossy(program.as_bytes())
        ))],
    )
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
    destination: &DestinationSpec,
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
        vec![resolved],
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
fn destination_buffer_is_multibyte(
    eval: &neovm_eval::emacs_core::eval::Context,
    target: &OutputTarget,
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
    let result = neovm_eval::emacs_core::builtins::builtin_find_operation_coding_system(eval, args);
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
    args: Vec<Value>,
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
    let operation_args = args.clone();
    run_process_command_in_state(
        eval,
        &program,
        infile,
        &destination,
        &cmd_args,
        &operation_args,
    )
}

fn builtin_call_process_region_impl(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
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
                        .delete_buffer_emacs_byte_range(current_id, maybe_delete_range);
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
                        .delete_buffer_emacs_byte_range(current_id, region);
                }

                text
            }
        };

    // From here on we are inside GNU's `call_process`: PROGRAM is type-checked
    // and looked up, the working directory is validated, the child environment
    // and argument vector are built, and the destination is resolved.  A signal
    // from any of these leaves the DELETE above already applied, exactly as in
    // GNU.
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[2])?.clone();
    let program_os = resolve_call_process_program(eval, &program)?;
    // GNU `Fcall_process_region` delegates the chdir to `Fcall_process`, so the
    // same `get_current_directory` validation applies: signal "Setting current
    // directory" for an inaccessible local `default-directory`.
    let subprocess_dir = validate_subprocess_current_directory(eval)?;
    // Materialize the frame-aware child environment before taking the mutable
    // buffer borrow below.
    let subprocess_env =
        super::environment::ChildEnvironment::materialize(eval, subprocess_dir.as_deref());

    // Encode the trailing string ARGUMENTS through the write coding system,
    // exactly like the synchronous `call-process` path (GNU
    // `Fcall_process_region` delegates argv encoding to `Fcall_process`).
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
    let destination_spec = parse_call_process_destination(&eval.edit.buffers, destination)?;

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
        match destination_spec.stderr {
            StderrTarget::Discard | StderrTarget::ToStdoutTarget => {
                command.stderr(ChildStdio::Null);
            }
            StderrTarget::File => {
                let path = destination_spec.stderr_file.as_ref().ok_or_else(|| {
                    signal("error", vec![Value::string("Missing stderr file target")])
                })?;
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(lisp_string_to_output_path(path))
                    .map_err(|e| {
                        super::process::signal_process_io("Writing process output", None, e)
                    })?;
                command.stderr(ChildStdio::from(file));
            }
        };

        let mut child = command
            .spawn()
            .map_err(|e| super::process::signal_process_io("Searching for program", None, e))?;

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
        .map_err(|e| super::process::signal_process_io("Searching for program", None, e))?;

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
    Ok(call_process_status_value(output.status))
}

#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_call_process(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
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
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("call-process-shell-command", &args, 1)?;
    let infile = parse_optional_infile(&args, 1)?;
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let display = args.get(3).is_some_and(|v| v.is_truthy());
    let shell_command = shell_command_with_legacy_args(&args[0], args.get(4..).unwrap_or(&[]))?;
    let shell_program = obarray_lisp_string_variable(eval.variables(), "shell-file-name", "sh")?;
    let shell_switch =
        obarray_lisp_string_variable(eval.variables(), "shell-command-switch", "-c")?;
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
    args: Vec<Value>,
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
    let operation_args = args.clone();
    let result = run_process_command_in_state(
        eval,
        &program,
        infile,
        &destination,
        &cmd_args,
        &operation_args,
    )?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_process_file_shell_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("process-file-shell-command", &args, 1)?;
    let infile = parse_optional_infile(&args, 1)?;
    let destination = args.get(2).copied().unwrap_or(Value::NIL);
    let display = args.get(3).is_some_and(|v| v.is_truthy());
    let shell_command = shell_command_with_legacy_args(&args[0], args.get(4..).unwrap_or(&[]))?;
    let shell_program = obarray_lisp_string_variable(eval.variables(), "shell-file-name", "sh")?;
    let shell_switch =
        obarray_lisp_string_variable(eval.variables(), "shell-command-switch", "-c")?;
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

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_process_lines(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("process-lines", &args, 1)?;
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[0])?.clone();
    let cmd_args = super::process::parse_lisp_string_args_strict(&args[1..])?;
    let (status, stdout) = run_process_capture_output(eval, &program, &cmd_args)?;
    if status != 0 {
        return Err(signal_process_lines_status_error(&program, status));
    }
    Ok(parse_output_lines(&stdout))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_process_lines_ignore_status(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("process-lines-ignore-status", &args, 1)?;
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[0])?.clone();
    let cmd_args = super::process::parse_lisp_string_args_strict(&args[1..])?;
    let (_, stdout) = run_process_capture_output(eval, &program, &cmd_args)?;
    Ok(parse_output_lines(&stdout))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_process_lines_handling_status(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("process-lines-handling-status", &args, 2)?;
    let program = neovm_eval::emacs_core::builtins::expect_lisp_string(&args[0])?.clone();
    let status_handler = args[1];
    let cmd_args = super::process::parse_lisp_string_args_strict(&args[2..])?;
    let (status, stdout) = run_process_capture_output(eval, &program, &cmd_args)?;
    let lines = parse_output_lines(&stdout);

    if !status_handler.is_nil() {
        let _ = eval.apply(status_handler, vec![Value::fixnum(status as i64)])?;
    } else if status != 0 {
        return Err(signal_process_lines_status_error(&program, status));
    }

    Ok(lines)
}

#[doc(hidden)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_call_process_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_min_args("call-process-region", &args, 3)?;
    let destination = args.get(4).copied().unwrap_or(Value::NIL);
    let display = args.get(5).is_some_and(|v| v.is_truthy());
    let result = builtin_call_process_region_impl(eval, args)?;
    maybe_redisplay_sync_output(eval, &destination, display)?;
    Ok(result)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn parse_output_lines(stdout: &[u8]) -> Value {
    let mut text = String::from_utf8_lossy(stdout).into_owned();
    if text.ends_with('\n') {
        text.pop();
    }
    if text.is_empty() {
        Value::NIL
    } else {
        Value::list(text.split('\n').map(Value::string).collect())
    }
}
