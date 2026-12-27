//! Display-free daemon process lifecycle. Lisp startup.el remains responsible
//! for loading init files, starting the ordinary server and announcing readiness.

use neovm_core::emacs_core::eval::DaemonNotifier;
use std::ffi::OsString;
#[cfg(unix)]
use std::os::{fd::AsRawFd, unix::net::UnixStream};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Options {
    pub(super) background: bool,
    pub(super) name: Option<String>,
}

pub(super) fn parse_option(arg: &str) -> Option<Options> {
    let (flag, name) = arg
        .split_once('=')
        .map_or((arg, None), |(flag, name)| (flag, Some(name)));
    for (short, long, minimum, background) in [
        ("-daemon", "--daemon", 5, true),
        ("-bg-daemon", "--bg-daemon", 10, true),
        ("-fg-daemon", "--fg-daemon", 10, false),
    ] {
        if flag == short && name.is_none()
            || flag.starts_with("--") && flag.len() >= minimum && long.starts_with(flag)
        {
            return Some(Options {
                background,
                name: name.filter(|name| !name.is_empty()).map(str::to_owned),
            });
        }
    }
    None
}

/// The command that started this process, captured before option parsing.
/// `--chdir` changes the directory while parsing, so running the same
/// arguments again needs the original directory.
#[derive(Debug)]
pub(super) struct Invocation<'a> {
    pub(super) args: &'a [OsString],
    pub(super) directory: Option<PathBuf>,
}

/// Names the readiness socket in a background daemon started by
/// [`detach_background`].
#[cfg(target_os = "macos")]
const BACKGROUND_READY_FD: &str = "NEOMACS_DAEMON_BACKGROUND_READY_FD";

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
    use std::io::{Read, Write};

    let Some(options) = options else {
        return Ok(None);
    };
    // Retain the forked daemon until this sole startup owner reaps it.
    neovm_core::emacs_core::callproc::retain_child_exit_status()
        .map_err(|error| error.to_string())?;
    if !options.background {
        // Explicit inherited foreground handshakes remain supported. Ordinary
        // automatic clients use the background launcher instead; server
        // requests and the one-shot notification error contract are unchanged.
        // SAFETY: main calls prepare before starting any runtime threads.
        let Some(mut notify) = (unsafe { inherited_ready_socket("NEOMACS_DAEMON_NOTIFY_FD") })?
        else {
            return Ok(None);
        };
        return Ok(Some(Box::new(move || {
            notify
                .write_all(b"\n")
                .map_err(|error| format!("I/O error during daemon initialization: {error}"))
        })));
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: caller guarantees this process is single-threaded.
        if let Some(ready) = unsafe { inherited_ready_socket(BACKGROUND_READY_FD) }? {
            return Ok(Some(background_notifier(ready)));
        }
    }
    // Automatic startup transfers the endpoint lock to this launcher before
    // the requester can abandon its wait. Only the launcher retains it: the
    // evaluator and all Lisp subprocesses must not own this capability.
    // SAFETY: caller guarantees this process is single-threaded.
    let startup_lock = unsafe { inherited_startup_lock() }?;
    let (mut parent, child) = UnixStream::pair().map_err(|error| error.to_string())?;
    // SAFETY: caller guarantees this process is single-threaded.
    let Some(pid) = (unsafe { detach_background(&child, invocation) })? else {
        drop(startup_lock);
        drop(parent);
        return Ok(Some(background_notifier(child)));
    };
    drop(child);
    let mut ready = [0];
    // read_exact retries EINTR. Ordinary GNU startup has no deadline.
    let result = parent.read_exact(&mut ready);
    if result.is_ok() && ready == [b'\n'] {
        drop(startup_lock);
        std::process::exit(0);
    }
    let status = settle_failed_child(pid);
    Err(format!(
        "daemon failed to initialize: {result:?}, notification {ready:?}; {status}"
    ))
}

/// Start the detached child that becomes the daemon. Returns its PID in the
/// launching process, and `None` in the child.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process.
#[cfg(all(unix, not(target_os = "macos")))]
unsafe fn detach_background(
    _ready: &UnixStream,
    _invocation: &Invocation<'_>,
) -> Result<Option<libc::pid_t>, String> {
    // SAFETY: this is the early, single-threaded startup boundary, before
    // logging, evaluator workers, native displays or signal-reader threads.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    if pid > 0 {
        return Ok(Some(pid));
    }
    // SAFETY: a newly forked child is not a process group leader.
    if unsafe { libc::setsid() } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(None)
}

/// Start the detached child that becomes the daemon. Always returns its PID:
/// the child runs a fresh image, which finds its readiness socket through
/// [`BACKGROUND_READY_FD`].
///
/// CoreFoundation and the frameworks above it abort in a process that forked
/// without exec. GNU's NS build does the same under `DAEMON_MUST_EXEC`
/// (`src/emacs.c:197-217, 1878-1918`).
///
/// # Safety
/// The caller must ensure no other threads exist in the current process.
#[cfg(target_os = "macos")]
unsafe fn detach_background(
    ready: &UnixStream,
    invocation: &Invocation<'_>,
) -> Result<Option<libc::pid_t>, String> {
    use std::os::unix::process::CommandExt;

    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let ready_fd = ready.as_raw_fd();
    let mut command = std::process::Command::new(executable);
    if let Some((arg0, args)) = invocation.args.split_first() {
        command.arg0(arg0).args(args);
    }
    if let Some(directory) = &invocation.directory {
        command.current_dir(directory);
    }
    command.env(BACKGROUND_READY_FD, ready_fd.to_string());
    // SAFETY: setsid and fcntl are async-signal-safe and allocate nothing in
    // the forked child. ready stays open through spawn.
    unsafe {
        command.pre_exec(move || {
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
    libc::pid_t::try_from(child.id())
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Detach the standard streams, then report readiness to the launcher.
#[cfg(unix)]
fn background_notifier(mut ready: UnixStream) -> DaemonNotifier {
    use std::io::Write;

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
        for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: null is an open descriptor, and fd is a standard fd.
            if unsafe { libc::dup2(null.as_raw_fd(), fd) } < 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        ready
            .write_all(b"\n")
            .map_err(|error| format!("I/O error during daemon initialization: {error}"))
    })
}

/// Take ownership of the readiness socket named by the environment variable
/// `variable`, and remove the variable so Lisp subprocesses do not see it.
///
/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::remove_var`).
#[cfg(unix)]
unsafe fn inherited_ready_socket(variable: &str) -> Result<Option<UnixStream>, String> {
    use std::os::fd::FromRawFd;

    let Some(raw) = std::env::var_os(variable) else {
        return Ok(None);
    };
    // SAFETY: the caller guarantees this process is single-threaded.
    unsafe { std::env::remove_var(variable) };
    let fd = raw
        .to_str()
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO)
        .ok_or("invalid daemon readiness descriptor")?;
    // Duplicate rather than assuming ownership of a user-provided number;
    // the new descriptor is immediately close-on-exec for Lisp subprocesses.
    // SAFETY: fcntl duplicates an inherited descriptor without taking
    // ownership of it; an invalid descriptor reports EBADF.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(format!(
            "cannot duplicate daemon readiness descriptor {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: fcntl returned a fresh descriptor owned by this function.
    let socket = unsafe { UnixStream::from_raw_fd(duplicate) };
    socket
        .peer_addr()
        .map_err(|error| format!("invalid daemon readiness socket descriptor {fd}: {error}"))?;
    // SAFETY: fd is the dedicated inherited socket, validated above.
    unsafe { libc::close(fd) };
    Ok(Some(socket))
}

/// # Safety
/// The caller must ensure no other threads exist in the current process
/// (required by `std::env::remove_var`).
#[cfg(unix)]
unsafe fn inherited_startup_lock() -> Result<Option<std::fs::File>, String> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::MetadataExt;
    let Some(raw) = std::env::var_os("NEOMACS_DAEMON_LOCK_FD") else {
        return Ok(None);
    };
    // SAFETY: prepare runs before runtime threads or Lisp subprocesses.
    unsafe { std::env::remove_var("NEOMACS_DAEMON_LOCK_FD") };
    let fd = raw
        .to_str()
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|fd| *fd > libc::STDERR_FILENO)
        .ok_or("invalid daemon startup lock descriptor")?;
    // SAFETY: duplicate the inherited capability without taking ownership of
    // an unvalidated descriptor number. Only the duplicate is RAII-owned.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(format!(
            "cannot duplicate daemon startup lock descriptor {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    let lock = unsafe { std::fs::File::from_raw_fd(duplicate) };
    let metadata = lock.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
    {
        return Err("unsafe inherited daemon startup lock".into());
    }
    // SAFETY: the validated dedicated inherited capability is now duplicated.
    unsafe { libc::close(fd) };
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
