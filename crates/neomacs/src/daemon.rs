//! Display-free daemon process lifecycle. Lisp startup.el remains responsible
//! for loading init files, starting the ordinary server and announcing readiness.

use neovm_core::emacs_core::eval::DaemonNotifier;
use std::ffi::OsString;
#[cfg(unix)]
use std::os::{
    fd::{AsRawFd, OwnedFd},
    unix::net::UnixStream,
};
#[cfg(target_os = "macos")]
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DaemonMode {
    Background,
    Foreground,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Options {
    pub(super) mode: DaemonMode,
    pub(super) name: Option<String>,
}

pub(super) fn parse_option(arg: &str) -> Option<Options> {
    let (flag, name) = arg
        .split_once('=')
        .map_or((arg, None), |(flag, name)| (flag, Some(name)));
    for (short, long, minimum, mode) in [
        ("-daemon", "--daemon", 5, DaemonMode::Background),
        ("-bg-daemon", "--bg-daemon", 10, DaemonMode::Background),
        ("-fg-daemon", "--fg-daemon", 10, DaemonMode::Foreground),
    ] {
        if flag == short && name.is_none()
            || flag.starts_with("--") && flag.len() >= minimum && long.starts_with(flag)
        {
            return Some(Options {
                mode,
                name: name.filter(|name| !name.is_empty()).map(str::to_owned),
            });
        }
    }
    None
}

/// Original working directory captured before `--chdir` option parsing so a
/// macOS background re-exec starts in the caller's original directory.
#[cfg(target_os = "macos")]
#[derive(Debug)]
enum OriginalDirectory {
    Path(PathBuf),
    /// Fallback `O_DIRECTORY | O_CLOEXEC` descriptor when `getcwd` fails
    /// (for example, an execute-only ancestor directory).
    Fd(OwnedFd),
    Unavailable,
}

/// The command that started this process, captured before option parsing.
/// `--chdir` changes the directory while parsing, so running the same
/// arguments again on macOS needs the original directory.
#[derive(Debug)]
pub(super) struct Invocation<'a> {
    #[cfg(target_os = "macos")]
    args: &'a [OsString],
    #[cfg(target_os = "macos")]
    directory: OriginalDirectory,
    #[cfg(not(target_os = "macos"))]
    _marker: std::marker::PhantomData<&'a [OsString]>,
}

impl<'a> Invocation<'a> {
    pub(super) fn capture(args: &'a [OsString]) -> Self {
        #[cfg(target_os = "macos")]
        {
            let directory = match std::env::current_dir() {
                Ok(path) => OriginalDirectory::Path(path),
                Err(_) => Self::capture_directory_fd(),
            };
            Self { args, directory }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = args;
            Self {
                _marker: std::marker::PhantomData,
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn capture_directory_fd() -> OriginalDirectory {
        use std::os::fd::FromRawFd;

        // SAFETY: `c"."` is a valid NUL-terminated path; `O_CLOEXEC` ensures
        // the directory descriptor never leaks into exec'd children.
        let fd = unsafe {
            libc::open(
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            OriginalDirectory::Unavailable
        } else {
            // SAFETY: `open` returned a fresh descriptor owned exclusively here.
            OriginalDirectory::Fd(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    #[cfg(test)]
    fn empty(args: &'a [OsString]) -> Self {
        #[cfg(target_os = "macos")]
        {
            Self {
                args,
                directory: OriginalDirectory::Unavailable,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = args;
            Self {
                _marker: std::marker::PhantomData,
            }
        }
    }
}

/// A Unix file descriptor number strictly greater than `STDERR_FILENO` (`>= 3`).
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NonStandardFd(libc::c_int);

#[cfg(unix)]
impl NonStandardFd {
    const fn new(fd: libc::c_int) -> Option<Self> {
        if fd > libc::STDERR_FILENO {
            Some(Self(fd))
        } else {
            None
        }
    }

    fn parse(raw: &std::ffi::OsStr, label: &str) -> Result<Self, String> {
        raw.to_str()
            .and_then(|value| value.parse::<libc::c_int>().ok())
            .and_then(Self::new)
            .ok_or_else(|| format!("invalid {label}"))
    }

    const fn raw(self) -> libc::c_int {
        self.0
    }
}

/// Duplicates an open descriptor into a fresh `FD_CLOEXEC` descriptor strictly
/// above `STDERR_FILENO` (`>= 3`).
#[cfg(unix)]
fn duplicate_fd_above_stderr(fd: libc::c_int, label: &str) -> Result<OwnedFd, String> {
    use std::os::fd::FromRawFd;

    // SAFETY: `F_DUPFD_CLOEXEC` duplicates an open descriptor to the lowest
    // available fd >= `STDERR_FILENO + 1` with `FD_CLOEXEC` set; an invalid
    // `fd` fails cleanly with `EBADF` without taking ownership.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, libc::STDERR_FILENO + 1) };
    if duplicate < 0 {
        return Err(format!(
            "cannot duplicate {label} {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `fcntl` returned a fresh descriptor owned exclusively here.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

/// Ensures an owned descriptor occupies an fd strictly above `STDERR_FILENO`,
/// relocating it via `F_DUPFD_CLOEXEC` (and closing the low slot) if needed.
#[cfg(unix)]
fn relocate_above_stderr(fd: OwnedFd, label: &str) -> Result<OwnedFd, String> {
    if fd.as_raw_fd() > libc::STDERR_FILENO {
        return Ok(fd);
    }
    let moved = duplicate_fd_above_stderr(fd.as_raw_fd(), label)?;
    drop(fd);
    Ok(moved)
}

/// A `UnixStream` whose descriptor is guaranteed by construction to lie
/// strictly above `STDERR_FILENO` (`>= 3`) with `FD_CLOEXEC` set.
///
/// This enforces two invariants at the type level:
/// 1. Redirecting `stdin`/`stdout`/`stderr` to `/dev/null` in
///    [`background_notifier`] can never clobber the readiness socket.
/// 2. Re-executing on macOS always hands the child a descriptor accepted by
///    [`NonStandardFd`].
#[cfg(unix)]
struct AboveStderrSocket(UnixStream);

#[cfg(unix)]
impl AboveStderrSocket {
    fn from_stream(stream: UnixStream) -> Result<Self, String> {
        let relocated = relocate_above_stderr(OwnedFd::from(stream), "daemon readiness socket")?;
        Ok(Self(UnixStream::from(relocated)))
    }

    #[cfg(any(target_os = "macos", test))]
    fn as_non_standard_fd(&self) -> NonStandardFd {
        // Invariant: `AboveStderrSocket` is constructed only from descriptors
        // guaranteed strictly above `STDERR_FILENO`.
        NonStandardFd(self.0.as_raw_fd())
    }

    fn into_stream(self) -> UnixStream {
        self.0
    }
}

/// Environment-carried readiness socket channels for daemon handshakes.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadinessChannel {
    /// Explicit inherited notification socket for `--fg-daemon`.
    ForegroundNotify,
    /// Inherited readiness socket from the macOS background launcher re-exec.
    #[cfg(target_os = "macos")]
    BackgroundReexec,
}

#[cfg(unix)]
impl ReadinessChannel {
    const fn env_var(self) -> &'static str {
        match self {
            Self::ForegroundNotify => "NEOMACS_DAEMON_NOTIFY_FD",
            #[cfg(target_os = "macos")]
            Self::BackgroundReexec => "NEOMACS_DAEMON_BACKGROUND_READY_FD",
        }
    }

    fn into_notifier(self, ready: AboveStderrSocket) -> DaemonNotifier {
        match self {
            Self::ForegroundNotify => foreground_notifier(ready),
            #[cfg(target_os = "macos")]
            Self::BackgroundReexec => background_notifier(ready),
        }
    }
}

/// Role of the current process immediately after [`detach_background`].
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetachOutcome {
    /// Launcher process that waits for readiness from `child_pid`.
    ParentMonitoring { child_pid: libc::pid_t },
    /// Detached child process (non-macOS fork path) that continues startup.
    #[cfg(not(target_os = "macos"))]
    DetachedChild,
}

/// Called before starting any runtime threads. Background startup uses a
/// close-on-exec socketpair, so child programs cannot hold the readiness peer.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::remove_var` and `libc::fork`).
#[cfg(unix)]
pub(super) unsafe fn prepare(
    options: Option<&Options>,
    invocation: &Invocation<'_>,
) -> Result<Option<DaemonNotifier>, String> {
    use std::io::Read;

    let Some(options) = options else {
        return Ok(None);
    };
    // Retain the forked daemon until this sole startup owner reaps it.
    neovm_core::emacs_core::callproc::retain_child_exit_status()
        .map_err(|error| error.to_string())?;
    match options.mode {
        DaemonMode::Foreground => {
            #[cfg(target_os = "macos")]
            {
                // Strip any stale background re-exec variable so it does not
                // leak into a foreground daemon or its Lisp subprocesses.
                // SAFETY: caller guarantees this process is single-threaded.
                unsafe { std::env::remove_var(ReadinessChannel::BackgroundReexec.env_var()) };
            }
            // Explicit inherited foreground handshakes remain supported.
            // Ordinary automatic clients use the background launcher instead;
            // server requests and the one-shot notification error contract are
            // unchanged.
            // SAFETY: main calls prepare before starting any runtime threads.
            let Some(ready) =
                (unsafe { inherited_ready_socket(ReadinessChannel::ForegroundNotify) })?
            else {
                return Ok(None);
            };
            return Ok(Some(
                ReadinessChannel::ForegroundNotify.into_notifier(ready),
            ));
        }
        DaemonMode::Background => {}
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: caller guarantees this process is single-threaded.
        if let Some(ready) = unsafe { inherited_ready_socket(ReadinessChannel::BackgroundReexec) }?
        {
            return Ok(Some(
                ReadinessChannel::BackgroundReexec.into_notifier(ready),
            ));
        }
    }
    // Automatic startup transfers the endpoint lock to this launcher before
    // the requester can abandon its wait. Only the launcher retains it: the
    // evaluator and all Lisp subprocesses must not own this capability.
    // SAFETY: caller guarantees this process is single-threaded.
    let startup_lock = unsafe { inherited_startup_lock() }?;
    let (mut parent, child_stream) = UnixStream::pair().map_err(|error| error.to_string())?;
    let child = AboveStderrSocket::from_stream(child_stream)?;
    // SAFETY: caller guarantees this process is single-threaded.
    let child_pid = match unsafe { detach_background(&child, invocation) }? {
        DetachOutcome::ParentMonitoring { child_pid } => child_pid,
        #[cfg(not(target_os = "macos"))]
        DetachOutcome::DetachedChild => {
            drop(startup_lock);
            drop(parent);
            return Ok(Some(background_notifier(child)));
        }
    };
    drop(child);
    let mut ready = [0];
    // read_exact retries EINTR. Ordinary GNU startup has no deadline.
    let result = parent.read_exact(&mut ready);
    if result.is_ok() && &ready == b"\n" {
        drop(startup_lock);
        std::process::exit(0);
    }
    let status = settle_failed_child(child_pid);
    Err(format!(
        "daemon failed to initialize: {result:?}, notification {ready:?}; {status}"
    ))
}

/// Start the detached child that becomes the daemon. Returns
/// [`DetachOutcome::ParentMonitoring`] in the launching process and
/// [`DetachOutcome::DetachedChild`] in the forked child.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process.
#[cfg(all(unix, not(target_os = "macos")))]
unsafe fn detach_background(
    _ready: &AboveStderrSocket,
    _invocation: &Invocation<'_>,
) -> Result<DetachOutcome, String> {
    // SAFETY: this is the early, single-threaded startup boundary, before
    // logging, evaluator workers, native displays or signal-reader threads.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    if pid > 0 {
        return Ok(DetachOutcome::ParentMonitoring { child_pid: pid });
    }
    // SAFETY: a newly forked child is not a process group leader.
    if unsafe { libc::setsid() } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(DetachOutcome::DetachedChild)
}

/// Start the detached child that becomes the daemon. Always returns
/// [`DetachOutcome::ParentMonitoring`]: the child runs a fresh image, which
/// discovers its readiness socket through [`ReadinessChannel::BackgroundReexec`].
///
/// CoreFoundation and the frameworks above it abort in a process that forked
/// without exec. GNU's NS build does the same under `DAEMON_MUST_EXEC`
/// (`src/emacs.c:197-217, 1878-1918`).
///
/// # Safety
/// The caller must ensure no other threads exist in the current process.
#[cfg(target_os = "macos")]
unsafe fn detach_background(
    ready: &AboveStderrSocket,
    invocation: &Invocation<'_>,
) -> Result<DetachOutcome, String> {
    use std::os::unix::process::CommandExt;

    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let ready_fd = ready.as_non_standard_fd().raw();
    let mut command = std::process::Command::new(executable);
    if let Some((arg0, args)) = invocation.args.split_first() {
        command.arg0(arg0).args(args);
    }
    let fallback_dir_fd = match &invocation.directory {
        OriginalDirectory::Path(directory) => {
            command.current_dir(directory);
            None
        }
        OriginalDirectory::Fd(dir_fd) => Some(dir_fd.as_raw_fd()),
        OriginalDirectory::Unavailable => None,
    };
    command.env(
        ReadinessChannel::BackgroundReexec.env_var(),
        ready_fd.to_string(),
    );
    // SAFETY: `setsid`, `fchdir`, and `fcntl` are POSIX async-signal-safe and
    // allocate nothing in the forked child. `ready` and `invocation` stay open
    // through `spawn()`.
    unsafe {
        command.pre_exec(move || {
            if let Some(dir_fd) = fallback_dir_fd
                && libc::fchdir(dir_fd) < 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setsid() < 0 || libc::fcntl(ready_fd, libc::F_SETFD, 0) < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let child = command
        .spawn()
        .map_err(|error| format!("cannot start daemon: {error}"))?;
    let child_pid = libc::pid_t::try_from(child.id()).map_err(|error| error.to_string())?;
    Ok(DetachOutcome::ParentMonitoring { child_pid })
}

/// Report readiness to a foreground supervisor without altering standard streams.
#[cfg(unix)]
fn foreground_notifier(ready: AboveStderrSocket) -> DaemonNotifier {
    use std::io::Write;

    let mut ready = ready.into_stream();
    Box::new(move || {
        ready
            .write_all(b"\n")
            .map_err(|error| format!("I/O error during daemon initialization: {error}"))
    })
}

/// Detach the standard streams, then report readiness to the launcher.
#[cfg(unix)]
fn background_notifier(ready: AboveStderrSocket) -> DaemonNotifier {
    use std::io::Write;

    let mut ready = ready.into_stream();
    Box::new(move || {
        #[expect(
            clippy::disallowed_methods,
            reason = "Daemon/TTY lock, log, or device open; not published content."
        )]
        let null = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .map_err(|error| error.to_string())?;
        // Relocate `/dev/null` strictly above `STDERR_FILENO` so every
        // `dup2(null_fd, 0..=2)` has `oldfd != newfd` (clearing `FD_CLOEXEC`
        // on the standard descriptors) and dropping `null` never closes 0..=2.
        let null = relocate_above_stderr(OwnedFd::from(null), "/dev/null descriptor")?;
        let null_fd = null.as_raw_fd();
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: `null_fd` is an open `/dev/null` descriptor strictly
            // above `STDERR_FILENO`, and `fd` is a standard descriptor.
            if unsafe { libc::dup2(null_fd, fd) } < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        ready
            .write_all(b"\n")
            .map_err(|error| format!("I/O error during daemon initialization: {error}"))
    })
}

/// Take ownership of the readiness socket named by `channel`, and remove its
/// environment variable so Lisp subprocesses do not see it.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::remove_var`).
#[cfg(unix)]
unsafe fn inherited_ready_socket(
    channel: ReadinessChannel,
) -> Result<Option<AboveStderrSocket>, String> {
    let variable = channel.env_var();
    let Some(raw) = std::env::var_os(variable) else {
        return Ok(None);
    };
    // SAFETY: the caller guarantees this process is single-threaded.
    unsafe { std::env::remove_var(variable) };
    let fd = NonStandardFd::parse(&raw, "daemon readiness descriptor")?;
    // Duplicate rather than assuming ownership of a user-provided number;
    // the new descriptor is immediately close-on-exec for Lisp subprocesses.
    let duplicate = duplicate_fd_above_stderr(fd.raw(), "daemon readiness descriptor")?;
    let socket = UnixStream::from(duplicate);
    socket.peer_addr().map_err(|error| {
        format!(
            "invalid daemon readiness socket descriptor {}: {error}",
            fd.raw()
        )
    })?;
    // SAFETY: `fd` is the dedicated inherited socket, validated above.
    unsafe { libc::close(fd.raw()) };
    Ok(Some(AboveStderrSocket(socket)))
}

/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::remove_var`).
#[cfg(unix)]
unsafe fn inherited_startup_lock() -> Result<Option<std::fs::File>, String> {
    use std::os::unix::fs::MetadataExt;
    let Some(raw) = std::env::var_os("NEOMACS_DAEMON_LOCK_FD") else {
        return Ok(None);
    };
    // SAFETY: prepare runs before runtime threads or Lisp subprocesses.
    unsafe { std::env::remove_var("NEOMACS_DAEMON_LOCK_FD") };
    let fd = NonStandardFd::parse(&raw, "daemon startup lock descriptor")?;
    // Duplicate the inherited capability without taking ownership of an
    // unvalidated descriptor number. Only the duplicate is RAII-owned.
    let duplicate = duplicate_fd_above_stderr(fd.raw(), "daemon startup lock descriptor")?;
    let lock = std::fs::File::from(duplicate);
    let metadata = lock.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
    {
        return Err("unsafe inherited daemon startup lock".into());
    }
    // SAFETY: the validated dedicated inherited capability is now duplicated.
    unsafe { libc::close(fd.raw()) };
    Ok(Some(lock))
}

#[cfg(unix)]
fn settle_failed_child(pid: libc::pid_t) -> String {
    let mut status = 0;
    // Retained child status prevents PID reuse between this ownership probe,
    // signalling and reaping. ECHILD denies signalling rather than guessing.
    loop {
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result == pid {
            return format!("child wait status {status}");
        }
        if result == 0 {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return format!("cannot retain failed child: {error}");
        }
    }
    loop {
        if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
            return format!("child wait status {status}");
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return format!("cannot reap failed child: {error}");
        }
    }
}

/// # Safety
/// Matches the Unix single-threaded startup contract.
#[cfg(not(unix))]
pub(super) unsafe fn prepare(
    options: Option<&Options>,
    _invocation: &Invocation<'_>,
) -> Result<Option<DaemonNotifier>, String> {
    if options.is_some() {
        Err("daemon mode is not supported on this platform".into())
    } else {
        Ok(None)
    }
}

/// Re-exec a daemon in place, retaining its foreground/background identity.
/// A background daemon is already detached: do not fork a second time.
pub(super) fn restart(args: &[OsString]) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let executable = std::env::current_exe().unwrap_or_else(|error| {
            eprintln!("neomacs: cannot restart: {error}");
            std::process::exit(1);
        });
        let mut command = std::process::Command::new(executable);
        #[cfg(target_os = "macos")]
        command.env_remove(ReadinessChannel::BackgroundReexec.env_var());
        if let Some(arg0) = args.first() {
            command.arg0(arg0);
        }
        let mut index = 1;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--" {
                command.args(&args[index..]);
                break;
            }
            if let Some(options) = arg.to_str().and_then(parse_option) {
                command.arg(options.name.map_or_else(
                    || "--fg-daemon".into(),
                    |name| format!("--fg-daemon={name}"),
                ));
                index += 1;
            } else {
                let operands = arg
                    .to_str()
                    .and_then(super::args::classify_standard_arg)
                    .map_or(0, |matched| matched.operands);
                let end = (index + 1 + operands).min(args.len());
                command.args(&args[index..end]);
                index = end;
            }
        }
        let error = command.exec();
        eprintln!("neomacs: cannot restart: {error}");
    }
    std::process::exit(1);
}

#[cfg(test)]
#[path = "daemon/tests/daemon_test.rs"]
mod tests;
