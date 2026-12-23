//! Unified close-on-exec pipe creation and spawn synchronization seam.
//!
//! Every internal pipe created by `neovm-system` (`callproc::spawn`,
//! `make-pipe-process`, `spawn_child_pipe`, and `os_signal`'s wake pipe) goes
//! through this module so `FD_CLOEXEC` protection is never duplicated or
//! accidentally omitted:
//!
//! * On Unix platforms with kernel `pipe2` (Linux, Android, BSDs statically;
//!   macOS 27+ probed once at runtime via `dlsym`), pipes are created with a
//!   single atomic `pipe2(fds, O_CLOEXEC [| O_NONBLOCK])` syscall and
//!   [`spawn_guard`] is lock-free.
//! * On Unix platforms without `pipe2` (such as macOS 10.15–26), pipes fall
//!   back to `pipe()` + `fcntl(F_SETFD, FD_CLOEXEC)` under the exclusive side
//!   of an `RwLock` while [`spawn_guard`] holds the shared side around
//!   `posix_spawn`/`fork`. Concurrent spawns still run in parallel, internal
//!   pipes cannot leak into unrelated concurrent children (preventing stdout
//!   EOF / exec-error pipe hangs), and launcher-provided non-`FD_CLOEXEC`
//!   descriptors are preserved as in GNU Emacs (`src/callproc.c:1332-1419`).

use std::io;

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// How this process creates close-on-exec pipes on Unix.
#[cfg(all(unix, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipeCreationStrategy {
    /// Atomic kernel `pipe2(fds, O_CLOEXEC)` — lock-free spawns.
    AtomicPipe2,
    /// `pipe()` + `fcntl(F_SETFD, FD_CLOEXEC)` synchronized against spawns.
    #[allow(dead_code)]
    SynchronizedPipe,
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))
))]
static CLOEXEC_PIPE_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(target_os = "macos")]
mod darwin_pipe2 {
    use std::io;
    use std::sync::OnceLock;

    pub(super) type Pipe2Fn = unsafe extern "C" fn(*mut libc::c_int, libc::c_int) -> libc::c_int;

    #[derive(Clone, Copy)]
    pub(super) enum Backend {
        AtomicPipe2(Pipe2Fn),
        SynchronizedPipe,
    }

    static BACKEND: OnceLock<Backend> = OnceLock::new();

    pub(super) fn backend() -> Backend {
        *BACKEND.get_or_init(probe_backend)
    }

    // SAFETY: `Pipe2Fn` is an `extern "C"` function-pointer type.
    unsafe impl crate::emacs_core::foreign_fn::ForeignFnAbi for Pipe2Fn {}

    fn probe_backend() -> Backend {
        // SAFETY: macOS 27+ `<sys/unistd.h>` declares `int pipe2(int [2], int)`;
        // older releases define no `pipe2` (the lookup is `None`).
        let Some(pipe2) =
            (unsafe { crate::emacs_core::foreign_fn::dlsym_default::<Pipe2Fn>(c"pipe2") })
        else {
            return Backend::SynchronizedPipe;
        };
        let mut probe: [libc::c_int; 2] = [-1, -1];
        // SAFETY: `probe` is a valid two-element out array.
        let rc = unsafe { pipe2(probe.as_mut_ptr(), libc::O_CLOEXEC) };
        if rc == 0 {
            // SAFETY: both descriptors were opened by the probe just above.
            unsafe {
                libc::close(probe[0]);
                libc::close(probe[1]);
            }
            Backend::AtomicPipe2(pipe2)
        } else if io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS) {
            Backend::SynchronizedPipe
        } else {
            // Transient failure such as EMFILE still proves the syscall exists.
            Backend::AtomicPipe2(pipe2)
        }
    }
}

/// Guard held around `posix_spawn` / `fork` so concurrent non-atomic `pipe()`
/// creation cannot expose unmarked internal pipe descriptors to a new child.
///
/// On platforms with atomic `pipe2` (including macOS 27+), this is a zero-cost
/// `LockFree` value.
#[cfg(unix)]
pub(crate) enum SpawnPipeGuard<'a> {
    LockFree,
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    )))]
    Locked(#[allow(dead_code)] std::sync::RwLockReadGuard<'a, ()>),
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    _Marker(std::marker::PhantomData<&'a ()>),
}

#[cfg(unix)]
impl SpawnPipeGuard<'_> {
    /// Explicitly end the spawn guard scope after `posix_spawn` or `fork` returns.
    pub(crate) fn release(self) {}
}

/// Acquire the spawn-side pipe guard before calling `posix_spawn` or `fork`.
#[cfg(unix)]
pub(crate) fn spawn_guard() -> SpawnPipeGuard<'static> {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        SpawnPipeGuard::LockFree
    }
    #[cfg(target_os = "macos")]
    {
        match darwin_pipe2::backend() {
            darwin_pipe2::Backend::AtomicPipe2(_) => SpawnPipeGuard::LockFree,
            darwin_pipe2::Backend::SynchronizedPipe => SpawnPipeGuard::Locked(
                CLOEXEC_PIPE_LOCK
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "macos",
    )))]
    {
        SpawnPipeGuard::Locked(
            CLOEXEC_PIPE_LOCK
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// Create a close-on-exec pipe `(read_end, write_end)`.
#[cfg(unix)]
pub(crate) fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    cloexec_pipe_with_flags(false)
}

/// Create a non-blocking, close-on-exec pipe `(read_end, write_end)`.
#[cfg(unix)]
pub(crate) fn nonblocking_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    cloexec_pipe_with_flags(true)
}

#[cfg(unix)]
fn cloexec_pipe_with_flags(nonblocking: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let flags = if nonblocking {
        libc::O_CLOEXEC | libc::O_NONBLOCK
    } else {
        libc::O_CLOEXEC
    };

    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        let mut fds: [libc::c_int; 2] = [-1, -1];
        // SAFETY: `fds` is a valid two-element out array.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` succeeded, so both descriptors are open and owned here.
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    #[cfg(target_os = "macos")]
    {
        match darwin_pipe2::backend() {
            darwin_pipe2::Backend::AtomicPipe2(pipe2) => {
                let mut fds: [libc::c_int; 2] = [-1, -1];
                // SAFETY: `fds` is a valid two-element out array; `pipe2` was
                // verified at initialization.
                if unsafe { pipe2(fds.as_mut_ptr(), flags) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: `pipe2` succeeded, so both descriptors are open and owned here.
                Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
            }
            darwin_pipe2::Backend::SynchronizedPipe => synchronized_cloexec_pipe(nonblocking),
        }
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "macos",
    )))]
    {
        let _ = flags;
        synchronized_cloexec_pipe(nonblocking)
    }
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))
))]
fn synchronized_cloexec_pipe(nonblocking: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = {
        let mut fds: [libc::c_int; 2] = [-1, -1];
        let _pipe_guard = CLOEXEC_PIPE_LOCK
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `fds` is a valid two-element out array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: plain fcntl on freshly opened descriptors.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
                let error = io::Error::last_os_error();
                // SAFETY: both descriptors are owned here and must be closed
                // on the error path.
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                return Err(error);
            }
        }
        // SAFETY: `pipe` succeeded and both descriptors are owned exclusively here.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    };
    if nonblocking {
        set_nonblocking(&read)?;
        set_nonblocking(&write)?;
    }
    Ok((read, write))
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))
))]
fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: plain `fcntl` on an open descriptor owned by this function's caller.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Move a child-bound descriptor out of the stdio range (`0..=2`) atomically
/// with `F_DUPFD_CLOEXEC`, so later `dup2` actions can never clobber another
/// slot or leave `FD_CLOEXEC` set when `source == target`.
#[cfg(unix)]
pub(crate) fn ensure_fd_above_stdio(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > libc::STDERR_FILENO {
        return Ok(fd);
    }
    // SAFETY: `fd` is a valid open descriptor; `F_DUPFD_CLOEXEC` atomically
    // allocates a fresh close-on-exec descriptor >= 3.
    let duplicated = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if duplicated == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `duplicated` is a fresh descriptor returned by fcntl.
    let duplicated = unsafe { OwnedFd::from_raw_fd(duplicated) };
    drop(fd);
    Ok(duplicated)
}

/// Create a close-on-exec pipe whose endpoints are guaranteed `> STDERR_FILENO`.
#[cfg(unix)]
pub(crate) fn cloexec_pipe_above_stdio() -> io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = cloexec_pipe()?;
    Ok((ensure_fd_above_stdio(read)?, ensure_fd_above_stdio(write)?))
}

/// Create an `os_pipe` pair routed through the unified close-on-exec pipe seam
/// on Unix (and `os_pipe::pipe()` on non-Unix platforms).
pub(crate) fn os_pipe() -> io::Result<(os_pipe::PipeReader, os_pipe::PipeWriter)> {
    #[cfg(unix)]
    {
        let (read, write) = cloexec_pipe()?;
        Ok((
            os_pipe::PipeReader::from(read),
            os_pipe::PipeWriter::from(write),
        ))
    }
    #[cfg(not(unix))]
    {
        os_pipe::pipe()
    }
}

#[cfg(all(unix, test))]
pub(crate) fn pipe_strategy_for_test() -> PipeCreationStrategy {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        PipeCreationStrategy::AtomicPipe2
    }
    #[cfg(target_os = "macos")]
    {
        match darwin_pipe2::backend() {
            darwin_pipe2::Backend::AtomicPipe2(_) => PipeCreationStrategy::AtomicPipe2,
            darwin_pipe2::Backend::SynchronizedPipe => PipeCreationStrategy::SynchronizedPipe,
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "macos",
    )))]
    {
        PipeCreationStrategy::SynchronizedPipe
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn is_cloexec(fd: libc::c_int) -> bool {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_ne!(flags, -1, "F_GETFD failed on fd {fd}");
        (flags & libc::FD_CLOEXEC) != 0
    }

    fn is_nonblocking(fd: libc::c_int) -> bool {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_ne!(flags, -1, "F_GETFL failed on fd {fd}");
        (flags & libc::O_NONBLOCK) != 0
    }

    #[test]
    fn cloexec_pipe_sets_cloexec_and_transfers_bytes() {
        let (read, write) = cloexec_pipe().expect("cloexec_pipe");
        assert!(is_cloexec(read.as_raw_fd()));
        assert!(is_cloexec(write.as_raw_fd()));
        assert!(!is_nonblocking(read.as_raw_fd()));
        assert!(!is_nonblocking(write.as_raw_fd()));

        let mut reader = std::fs::File::from(read);
        let mut writer = std::fs::File::from(write);
        writer.write_all(b"seam-ok").expect("write");
        drop(writer);
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).expect("read");
        assert_eq!(buf, b"seam-ok");
    }

    #[test]
    fn nonblocking_cloexec_pipe_sets_both_flags() {
        let (read, write) = nonblocking_cloexec_pipe().expect("nonblocking_cloexec_pipe");
        assert!(is_cloexec(read.as_raw_fd()));
        assert!(is_cloexec(write.as_raw_fd()));
        assert!(is_nonblocking(read.as_raw_fd()));
        assert!(is_nonblocking(write.as_raw_fd()));

        // Empty non-blocking read must immediately return EAGAIN/WouldBlock.
        let mut byte = [0u8; 1];
        let mut reader = std::fs::File::from(read);
        let err = reader.read(&mut byte).expect_err("empty nonblocking read");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        drop(write);
    }

    #[test]
    fn cloexec_pipe_above_stdio_keeps_fds_above_stderr() {
        let (read, write) = cloexec_pipe_above_stdio().expect("cloexec_pipe_above_stdio");
        assert!(read.as_raw_fd() > libc::STDERR_FILENO);
        assert!(write.as_raw_fd() > libc::STDERR_FILENO);
        assert!(is_cloexec(read.as_raw_fd()));
        assert!(is_cloexec(write.as_raw_fd()));
    }

    #[test]
    fn os_pipe_wrapper_sets_cloexec_on_both_ends() {
        let (mut reader, mut writer) = os_pipe().expect("os_pipe");
        assert!(is_cloexec(reader.as_raw_fd()));
        assert!(is_cloexec(writer.as_raw_fd()));
        writer.write_all(b"hello-os-pipe").expect("write");
        drop(writer);
        let mut buf = String::new();
        reader.read_to_string(&mut buf).expect("read");
        assert_eq!(buf, "hello-os-pipe");
    }

    #[test]
    fn spawn_guard_matches_strategy() {
        let guard = spawn_guard();
        match pipe_strategy_for_test() {
            PipeCreationStrategy::AtomicPipe2 => {
                assert!(matches!(guard, SpawnPipeGuard::LockFree));
            }
            PipeCreationStrategy::SynchronizedPipe => {
                assert!(!matches!(guard, SpawnPipeGuard::LockFree));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn synchronized_pipe_fallback_sets_cloexec_and_optional_nonblocking() {
        let (r1, w1) = synchronized_cloexec_pipe(false).expect("blocking synchronized pipe");
        assert!(is_cloexec(r1.as_raw_fd()));
        assert!(is_cloexec(w1.as_raw_fd()));
        assert!(!is_nonblocking(r1.as_raw_fd()));
        assert!(!is_nonblocking(w1.as_raw_fd()));

        let (r2, w2) = synchronized_cloexec_pipe(true).expect("nonblocking synchronized pipe");
        assert!(is_cloexec(r2.as_raw_fd()));
        assert!(is_cloexec(w2.as_raw_fd()));
        assert!(is_nonblocking(r2.as_raw_fd()));
        assert!(is_nonblocking(w2.as_raw_fd()));
    }
}
