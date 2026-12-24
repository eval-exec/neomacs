//! Explicit `fork` + `execve` driver for pseudoterminal children and Unix
//! targets without a usable `posix_spawn`.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use neovm_eval::emacs_core::eval::data::process_spawn::SpawnedChild;

use super::{
    PreparedIo, RawAction, SessionPolicy, SignalMaskPolicy, SpawnError, UnixLaunch, finish_spawn,
};

pub(super) struct ForkExecPlan(UnixLaunch);

impl ForkExecPlan {
    pub(super) fn new(launch: UnixLaunch) -> Result<Self, SpawnError> {
        Ok(Self(launch))
    }

    pub(super) fn spawn(self) -> Result<SpawnedChild, SpawnError> {
        spawn(self.0)
    }
}

/// Child-side launch recipe for the explicit `fork` driver.  Every pointer
/// refers to data owned by the parent's `UnixLaunch` or the stack-local setup
/// value, both alive until the child has exec'd (or exited through the error
/// channel).
struct RawChildSetup {
    program: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    cwd: *const libc::c_char,
    stdio: RawStdio,
    reset_signals: *const libc::c_int,
    reset_signal_count: usize,
    clear_signal_mask: bool,
    error_fd: libc::c_int,
}

#[derive(Clone, Copy)]
enum RawStdio {
    Pipes {
        actions: [RawAction; 3],
    },
    Pty {
        tty: *const libc::c_char,
        rows: u16,
        cols: u16,
        merge_stderr: bool,
        stderr_fd: libc::c_int,
    },
}

impl RawChildSetup {
    fn new(launch: &UnixLaunch, error_fd: libc::c_int) -> Self {
        let stdio = match &launch.io {
            PreparedIo::Pipes(slots) => RawStdio::Pipes {
                actions: slots.raw_actions(),
            },
            PreparedIo::Pty(pty) => RawStdio::Pty {
                tty: pty.tty.as_ptr(),
                rows: pty.rows,
                cols: pty.cols,
                merge_stderr: pty.stderr.is_none(),
                stderr_fd: pty.stderr.as_ref().map(AsRawFd::as_raw_fd).unwrap_or(-1),
            },
        };
        let SessionPolicy::NewSession = launch.policy.session;
        let signals = launch.policy.signals;
        Self {
            program: launch.exec.program.as_ptr(),
            argv: launch.exec.argv.as_ptr() as *const *const libc::c_char,
            envp: launch.exec.envp.as_ptr() as *const *const libc::c_char,
            cwd: launch
                .exec
                .cwd
                .as_ref()
                .map_or(std::ptr::null(), |cwd| cwd.as_ptr()),
            stdio,
            reset_signals: signals.reset_to_default.as_ptr(),
            reset_signal_count: signals.reset_to_default.len(),
            clear_signal_mask: matches!(signals.mask, SignalMaskPolicy::Clear),
            error_fd,
        }
    }
}

fn current_errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// Write the child's setup/exec errno to the parent's CLOEXEC pipe.  Runs in
/// the child context, so it uses only `write` and never allocates.
fn report_child_error(fd: libc::c_int, errno: i32) {
    let bytes = errno.to_ne_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        // SAFETY: `fd` is the inherited error-pipe write end and `bytes` is a
        // valid buffer for the requested length.
        let wrote =
            unsafe { libc::write(fd, bytes[offset..].as_ptr().cast(), bytes.len() - offset) };
        if wrote > 0 {
            offset += wrote as usize;
        } else if wrote == -1 && current_errno() == libc::EINTR {
            continue;
        } else {
            break;
        }
    }
}

/// Parent-side read of the exec-error pipe: EOF means the child's `execve`
/// succeeded (the CLOEXEC write end closed); four bytes carry the errno.
fn read_exec_error(fd: OwnedFd) -> io::Result<()> {
    let mut bytes = [0u8; 4];
    let mut read = 0;
    while read < bytes.len() {
        // SAFETY: `fd` is a valid open descriptor and `bytes[read..]` is a
        // valid writable buffer for the requested length.
        let n = unsafe {
            libc::read(
                fd.as_raw_fd(),
                bytes[read..].as_mut_ptr().cast(),
                bytes.len() - read,
            )
        };
        if n == 0 {
            if read == 0 {
                return Ok(());
            }
            return Err(io::Error::other("short child exec error channel"));
        }
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        read += n as usize;
    }
    Err(io::Error::from_raw_os_error(i32::from_ne_bytes(bytes)))
}

unsafe fn apply_raw_action(target: libc::c_int, action: RawAction) -> Result<(), i32> {
    match action {
        RawAction::Inherit => Ok(()),
        RawAction::Null => {
            let flags = if target == libc::STDIN_FILENO {
                libc::O_RDONLY
            } else {
                libc::O_WRONLY
            };
            // SAFETY: plain open of the NUL-terminated null device.
            let fd = unsafe { libc::open(c"/dev/null".as_ptr(), flags) };
            if fd == -1 {
                return Err(current_errno());
            }
            if fd != target {
                // SAFETY: both descriptors are valid; dup2 closes any old
                // target and clears close-on-exec on the new target.
                if unsafe { libc::dup2(fd, target) } == -1 {
                    let errno = current_errno();
                    // SAFETY: close the newly opened temporary descriptor.
                    unsafe {
                        libc::close(fd);
                    }
                    return Err(errno);
                }
                // SAFETY: `fd` was opened by this child just above.
                unsafe {
                    libc::close(fd);
                }
            }
            Ok(())
        }
        RawAction::Dup(source) => {
            if source != target {
                // SAFETY: dup2 on descriptors inherited from the parent;
                // `ensure_fd_above_stdio` guarantees `source > STDERR_FILENO`
                // and `dup2` clears close-on-exec on `target`.
                if unsafe { libc::dup2(source, target) } == -1 {
                    return Err(current_errno());
                }
            } else {
                // Defense in depth: if a caller ever passed `source == target`,
                // clear `FD_CLOEXEC` so the descriptor survives `execve`.
                // SAFETY: plain fcntl on an open descriptor in the child.
                if unsafe { libc::fcntl(target, libc::F_SETFD, 0) } == -1 {
                    return Err(current_errno());
                }
            }
            Ok(())
        }
    }
}

/// Child-side setup before execve.  Async-signal-safe only: no allocation,
/// no locks, no Rust destructors.  Errors are raw errnos returned to
/// `child_entry`, which reports them over the CLOEXEC error pipe.
unsafe fn setup_child(setup: &RawChildSetup) -> Result<(), i32> {
    // SAFETY: setsid has no pointer arguments.
    if unsafe { libc::setsid() } == -1 {
        return Err(current_errno());
    }

    let signals: &[libc::c_int] = if setup.reset_signal_count == 0 {
        &[]
    } else {
        // SAFETY: the parent built this static slice and kept it alive across
        // the launch until exec/exit.
        unsafe { std::slice::from_raw_parts(setup.reset_signals, setup.reset_signal_count) }
    };
    // SAFETY: sigaction is a C POD struct; zero-init clears sa_flags.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_DFL;
    // SAFETY: `action.sa_mask` is a writable sigset_t.
    if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0 {
        return Err(current_errno());
    }
    for &signal in signals {
        // SAFETY: initialized action; restoring default disposition in child.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(current_errno());
        }
    }
    if setup.clear_signal_mask {
        let mut empty = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `empty` is a valid writable sigset_t.
        if unsafe { libc::sigemptyset(empty.as_mut_ptr()) } != 0 {
            return Err(current_errno());
        }
        // SAFETY: initialized empty signal set; clears the child's mask.
        if unsafe { libc::sigprocmask(libc::SIG_SETMASK, empty.as_ptr(), std::ptr::null_mut()) }
            != 0
        {
            return Err(current_errno());
        }
    }

    match setup.stdio {
        RawStdio::Pipes { actions } => {
            for (target, action) in [
                (libc::STDIN_FILENO, actions[0]),
                (libc::STDOUT_FILENO, actions[1]),
                (libc::STDERR_FILENO, actions[2]),
            ] {
                // SAFETY: raw fd actions prepared by the parent.
                unsafe {
                    apply_raw_action(target, action)?;
                }
            }
        }
        RawStdio::Pty {
            tty,
            rows,
            cols,
            merge_stderr,
            stderr_fd,
        } => {
            if stderr_fd >= 0 {
                // SAFETY: `PreparedPty::new` ensures `stderr_fd > STDERR_FILENO`,
                // so `dup2` always duplicates onto fd 2 and clears `FD_CLOEXEC`.
                if unsafe { libc::dup2(stderr_fd, libc::STDERR_FILENO) } == -1 {
                    return Err(current_errno());
                }
            }
            let tty = unsafe { std::ffi::CStr::from_ptr(tty) };
            // SAFETY: runs in the post-setsid/pre-exec child context with
            // prebuilt async-signal-safe inputs.
            if let Err(error) = unsafe {
                crate::emacs_core::process::sys::establish_pty_controlling_terminal(
                    tty,
                    merge_stderr,
                    rows,
                    cols,
                )
            } {
                return Err(error.raw_os_error().unwrap_or(libc::EIO));
            }
        }
    }

    if !setup.cwd.is_null() {
        // SAFETY: parent kept the NUL-terminated path alive.
        if unsafe { libc::chdir(setup.cwd) } == -1 {
            return Err(current_errno());
        }
    }
    Ok(())
}

unsafe extern "C" fn child_entry(setup: *mut RawChildSetup) -> ! {
    // SAFETY: the parent passes a live pointer for the duration of the child's
    // pre-exec phase.
    let setup = unsafe { &*setup };
    // SAFETY: child context; only async-signal-safe syscalls below.
    if let Err(errno) = unsafe { setup_child(setup) } {
        report_child_error(setup.error_fd, errno);
        // SAFETY: `_exit` does not run Rust destructors/atexit handlers.
        unsafe { libc::_exit(127) };
    }
    // SAFETY: prebuilt NUL-terminated exec arguments.
    unsafe { libc::execve(setup.program, setup.argv, setup.envp) };
    let errno = current_errno();
    report_child_error(setup.error_fd, errno);
    // SAFETY: as above.
    unsafe { libc::_exit(127) };
}

fn spawn(launch: UnixLaunch) -> Result<SpawnedChild, SpawnError> {
    let (read_fd, write_fd) = crate::emacs_core::cloexec_pipe::cloexec_pipe_above_stdio()?;
    let setup = RawChildSetup::new(&launch, write_fd.as_raw_fd());
    let spawn_guard = crate::emacs_core::cloexec_pipe::spawn_guard();
    // SAFETY: plain fork; no allocator or lock is used in the child before
    // exec/_exit.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: in the child; `child_entry` never returns.  Do not drop
        // any parent-owned values here (the child exits through execve or
        // `_exit`, so no Rust destructors run).
        unsafe { child_entry(&setup as *const RawChildSetup as *mut RawChildSetup) }
    }
    spawn_guard.release();
    if pid < 0 {
        return Err(io::Error::last_os_error().into());
    }
    drop(write_fd);
    match read_exec_error(read_fd) {
        Ok(()) => finish_spawn(pid, launch.io),
        Err(error) => {
            // The child reported an exec failure and is exiting (or its
            // report could not be read, and it may still be running).
            // This port no longer keeps it, so it is recorded as a
            // deleted child for the deferred collector to reap, as GNU's
            // SIGCHLD handler reaps a `record_deleted_pid` entry
            // (src/process.c:7700-7715); the spawning mutator never
            // blocks in `waitpid`.  `pid` is positive here, so adoption
            // cannot fail.
            if let Ok(child) = SpawnedChild::from_reapable(pid as u32, None, None, None) {
                crate::emacs_core::process::reap::defer_abandoned_child(child);
            }
            Err(error.into())
        }
    }
}
