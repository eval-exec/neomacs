//! Child PTY terminal setup (per-facility platform module, Unix only).
//!
//! `configure_child_pty_tty_fd` puts a freshly-opened child PTY slave into the
//! mode GNU Emacs uses for subprocesses (`child_setup_tty`, `src/sysdep.c` /
//! `src/callproc.c:1649-1650`): output post-processing on, NL->CR-NL off, echo
//! off, signals on, canonical mode with erase/kill disabled and EOF = C-d. The
//! case-mapping (`IUCLC`/`OLCUC`) and tab-expansion (`TAB3`) flags exist only
//! on Linux/Android, gated inside exactly as GNU's `#ifdef IUCLC` / `#ifdef
//! OLCUC`. This is a Unix-only facility (Windows has no termios/PTY here), so
//! the whole module is `#[cfg(unix)]`.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::RawFd;

fn close_fd(fd: RawFd) {
    unsafe {
        libc::close(fd);
    }
}

fn set_cc(settings: &mut libc::termios, index: usize, value: u8) {
    if index < settings.c_cc.len() {
        settings.c_cc[index] = value;
    }
}

/// Configure an already-open PTY slave descriptor with GNU's `child_setup_tty`
/// settings (`src/sysdep.c`, called from `src/callproc.c:1649-1650`).
///
/// Uses only async-signal-safe syscalls (`tcgetattr`, `tcsetattr`) and performs
/// no heap allocations, so it is safe in the post-fork/pre-exec child context.
///
/// # Safety
/// `fd` must be an open PTY slave file descriptor in the current process.
unsafe fn configure_child_pty_tty_fd(fd: RawFd) -> std::io::Result<()> {
    let mut settings = unsafe {
        let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
        if libc::tcgetattr(fd, settings.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        settings.assume_init()
    };

    settings.c_oflag |= libc::OPOST;
    settings.c_oflag &= !libc::ONLCR;
    settings.c_lflag &= !libc::ECHO;
    settings.c_lflag |= libc::ISIG;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        settings.c_iflag &= !libc::IUCLC;
        settings.c_oflag &= !libc::OLCUC;
    }
    settings.c_iflag &= !libc::ISTRIP;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        settings.c_oflag &= !libc::TAB3;
    }
    settings.c_cflag = (settings.c_cflag & !libc::CSIZE) | libc::CS8;
    set_cc(&mut settings, libc::VERASE, 0);
    set_cc(&mut settings, libc::VKILL, 0);
    settings.c_lflag |= libc::ICANON;
    set_cc(&mut settings, libc::VEOF, 4);

    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &settings) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Make the PTY slave at `tty` the child's controlling terminal, configure its
/// GNU `child_setup_tty` termios and initial window size (`rows` x `cols`), and
/// attach it to fds 0/1 (and fd 2 when `merge_stderr` is `true`).
///
/// Runs inside the spawn driver's forked child between fork and exec, so it
/// uses only async-signal-safe syscalls and never allocates. `setsid` is assumed already done (the child is a session leader
/// with no controlling tty), matching GNU's `emacs_spawn` + `child_setup`
/// (`src/callproc.c:1556-1659`): open the slave, make it the controlling
/// terminal (`TIOCSCTTY`), configure termios and window size (needed on Darwin
/// where closing the parent's slave before spawn resets both termios and
/// winsize on next open), and `dup2` it onto stdin/stdout (plus stderr when
/// `merge_stderr` is `true`; otherwise leaving fd 2 on the separate stderr
/// pipe, GNU's `forkin`/`forkout` = pty, `forkerr` = stderr-pipe arrangement).
///
/// # Safety
/// Must only be called from a post-fork, pre-exec child context (or an
/// equivalent `posix_spawn` child context), where running async-signal-safe
/// syscalls on the child's fds is sound.
pub(crate) unsafe fn establish_pty_controlling_terminal(
    tty: &std::ffi::CStr,
    merge_stderr: bool,
    rows: u16,
    cols: u16,
) -> std::io::Result<()> {
    let slave = unsafe { libc::open(tty.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
    if slave < 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[allow(clippy::cast_lossless)]
    if unsafe { libc::ioctl(slave, libc::TIOCSCTTY as _, 0) } == -1 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(slave) };
        return Err(err);
    }
    if let Err(err) = unsafe { configure_child_pty_tty_fd(slave) } {
        unsafe { libc::close(slave) };
        return Err(err);
    }
    let winsize = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    #[allow(clippy::cast_lossless)]
    if unsafe { libc::ioctl(slave, libc::TIOCSWINSZ as _, &winsize) } == -1 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(slave) };
        return Err(err);
    }
    if unsafe { libc::dup2(slave, libc::STDIN_FILENO) } == -1
        || unsafe { libc::dup2(slave, libc::STDOUT_FILENO) } == -1
        || (merge_stderr && unsafe { libc::dup2(slave, libc::STDERR_FILENO) } == -1)
    {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(slave) };
        return Err(err);
    }
    let keep_max = if merge_stderr {
        libc::STDERR_FILENO
    } else {
        libc::STDOUT_FILENO
    };
    if slave > keep_max {
        unsafe { libc::close(slave) };
    }
    Ok(())
}

/// The foreground process-group id of the terminal open on `fd` (`TIOCGPGRP`),
/// or `None` if `fd` is not a tty or has no foreground group. This is GNU's
/// `emacs_get_tty_pgrp` probe, used by `process-running-child-p`.
pub(crate) fn fd_foreground_pgrp(fd: RawFd) -> Option<i32> {
    let mut gid: libc::pid_t = -1;
    // SAFETY: `TIOCGPGRP` writes the pgrp through the provided `&mut gid`.
    let ok = unsafe { libc::ioctl(fd, libc::TIOCGPGRP as _, &mut gid) } != -1;
    (ok && gid != -1).then_some(gid)
}

/// Like [`fd_foreground_pgrp`] but for a tty given by path: open it read-only,
/// probe, and close. Used when a process has no live PTY master fd but does
/// know its controlling tty's name.
pub(crate) fn tty_path_foreground_pgrp(path: &OsStr) -> Option<i32> {
    let c_path = std::ffi::CString::new(path.as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid C string; the tty is opened read-only.
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY, 0) };
    if fd == -1 {
        return None;
    }
    let gid = fd_foreground_pgrp(fd);
    close_fd(fd);
    gid
}
