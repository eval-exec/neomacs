//! File-descriptor mode helpers (per-facility platform module, Unix only).
//!
//! Setting a descriptor non-blocking is `fcntl(F_GETFL)` + `fcntl(F_SETFL, ...
//! | O_NONBLOCK)` on Unix; Windows uses `ioctlsocket(FIONBIO)` on sockets and
//! has no `fcntl`, so this is a Unix-only facility (the call sites -- socket and
//! PTY setup -- are themselves Unix paths). Kept in the PAL so `process.rs`
//! never issues a raw `fcntl`.

use std::os::unix::io::RawFd;

/// Put `fd` into non-blocking mode.
///
/// Unlike the open-coded `F_GETFL`/`F_SETFL` pair this replaces, the read-back
/// is checked: a failed `F_GETFL` returns -1, and OR-ing `O_NONBLOCK` into that
/// would have written an all-ones flag word back. On any valid descriptor the
/// success path is identical to the previous code.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn set_fd_nonblocking(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: `F_GETFL`/`F_SETFL` take no pointer arguments; the caller owns a
    // valid `fd` for the duration of the call.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Duplicate `fd` (`dup(2)`), returning the new descriptor or `None` on failure.
pub(crate) fn dup_fd(fd: RawFd) -> Option<RawFd> {
    // SAFETY: `dup` takes no pointer arguments.
    let new_fd = unsafe { libc::dup(fd) };
    (new_fd != -1).then_some(new_fd)
}

/// Choose the uninitialized buffer size for a raw-fd Unix read of up to
/// `read_len` bytes, querying `FIONREAD` when `read_len > retain_cap` (#896).
pub(crate) fn raw_fd_read_target_len(fd: RawFd, read_len: usize, retain_cap: usize) -> usize {
    if read_len <= retain_cap {
        return read_len;
    }
    let mut avail: libc::c_int = 0;
    // SAFETY: `FIONREAD` writes one `c_int` byte count into `avail` for an open fd.
    let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) };
    if rc == 0 {
        let avail = avail.max(0) as usize;
        avail.clamp(retain_cap, read_len)
    } else {
        read_len
    }
}

/// Choose the initialized buffer size for a Unix datagram `recv_from`,
/// falling back to `retain_cap` if `FIONREAD` fails.
pub(crate) fn unix_datagram_read_target_len(
    fd: RawFd,
    read_len: usize,
    retain_cap: usize,
) -> usize {
    if read_len <= retain_cap {
        return read_len;
    }
    let mut avail: libc::c_int = 0;
    // SAFETY: `FIONREAD` writes one `c_int` byte count into `avail` for an open fd.
    let rc = unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) };
    if rc == 0 {
        let avail = avail.max(0) as usize;
        avail.clamp(retain_cap, read_len)
    } else {
        retain_cap
    }
}

/// Non-blocking readiness check (`poll(fd, POLLIN, 0)`) matching GNU's
/// `FD_ISSET(channel, &Available)` gate (`src/process.c:5993`, #897).
pub(crate) fn fd_poll_ready_for_read(fd: RawFd) -> bool {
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

/// Non-blocking writability check (`poll(fd, POLLOUT, 0)`).
pub(crate) fn fd_poll_ready_for_write(fd: RawFd) -> bool {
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

/// Read up to `buf.len()` bytes from a non-blocking `fd` into uninitialized
/// memory via `libc::read`, retrying on `EINTR` to match GNU `emacs_read`
/// (`src/sysdep.c:2764-2790`).
///
/// On `Ok(n)`, the OS initialized the first `n <= buf.len()` bytes of `buf`.
pub(crate) fn read_raw_fd_uninit(
    fd: RawFd,
    buf: &mut [std::mem::MaybeUninit<u8>],
) -> std::io::Result<usize> {
    let max_count = std::cfg_select! {
        target_os = "macos" => (i32::MAX as usize).min(buf.len()),
        _ => (isize::MAX as usize).min(buf.len()),
    };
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

/// Enlarge a pipe descriptor's kernel buffer to `readmax` where supported
/// (`F_SETPIPE_SZ` on Linux/Android, matching GNU `src/process.c:2223-2227`, #625).
pub(crate) fn enlarge_pipe_fd(fd: RawFd, readmax: usize) {
    std::cfg_select! {
        any(target_os = "linux", target_os = "android") => {
            // SAFETY: `fd` is an open pipe descriptor owned by the caller, and
            // both commands only inspect/resize that pipe's capacity; neither
            // retains the descriptor. Both results are ignored as in GNU.
            let current = unsafe { libc::fcntl(fd, libc::F_GETPIPE_SZ) };
            if readmax as i64 > current as i64 {
                unsafe { libc::fcntl(fd, libc::F_SETPIPE_SZ, readmax as libc::c_int) };
            }
        }
        _ => {
            let _ = (fd, readmax);
        }
    }
}
