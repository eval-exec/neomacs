use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;

use super::super::{
    InitialTtySizeError, initial_tty_cells_from_ioctl, query_terminal_size_cells,
    reported_tty_dimension, tty_attribute_capabilities,
};

/// GNU's `baud_convert` table (`src/sysdep.c:146-150`): termios speed code to
/// bits per second.
const BAUD_CONVERT: [i64; 16] = [
    0, 50, 75, 110, 135, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400,
];

pub(in super::super) fn detect_tty_attribute_capabilities() -> TtyAttributeCapabilities {
    tty_attribute_capabilities(
        &std::env::var("COLORTERM").unwrap_or_default(),
        &std::env::var("TERM").unwrap_or_default(),
        super::super::super::terminal_capabilities::open_terminal_capability_database,
    )
}

pub(in super::super) fn detect_tty_type() -> Option<String> {
    std::env::var("TERM").ok().filter(|value| !value.is_empty())
}

pub(in super::super) fn detect_tty_erase_char() -> Option<u8> {
    // SAFETY: tcgetattr only writes the termios out-parameter, and STDIN
    // is a borrowed descriptor we do not close.
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    let ok = unsafe { libc::tcgetattr(libc::STDIN_FILENO, termios.as_mut_ptr()) } == 0;
    if !ok {
        // Not a terminal (redirected stdin, batch): GNU leaves nil.
        return None;
    }
    let termios = unsafe { termios.assume_init() };
    Some(termios.c_cc[libc::VERASE])
}

pub(in super::super) fn detect_baud_rate() -> i64 {
    // SAFETY: tcgetattr only writes the termios out-parameter, and STDIN is
    // a borrowed descriptor we do not close.
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, termios.as_mut_ptr()) } != 0 {
        // GNU would have `tcgetattr` fail into the `B9600` it pre-filled
        // `sg.c_cflag` with (`src/sysdep.c:426-431`).
        return 9600;
    }
    let termios = unsafe { termios.assume_init() };
    let ospeed = unsafe { libc::cfgetospeed(&termios) };
    let converted = BAUD_CONVERT.get(ospeed as usize).copied().unwrap_or(9600);
    if converted == 0 { 1200 } else { converted }
}

pub(in super::super) fn initial_tty_open_diagnostic(open_failed: bool) -> &'static str {
    if open_failed {
        "Could not open file: /dev/tty"
    } else {
        "Not a tty device: /dev/tty"
    }
}

pub(in super::super) fn initial_tty_open_failure() -> Option<&'static str> {
    match open_dev_tty() {
        Err(_) => Some(initial_tty_open_diagnostic(true)),
        Ok(file) => {
            let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
            // SAFETY: `fd` is owned by `file` for this call. `isatty`
            // does not retain it.
            let is_tty = unsafe { libc::isatty(fd) } == 1;
            if is_tty {
                None
            } else {
                Some(initial_tty_open_diagnostic(false))
            }
        }
    }
}

fn open_dev_tty() -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[expect(
        clippy::disallowed_methods,
        reason = "Daemon/TTY lock, log, or device open; not published content."
    )]
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open("/dev/tty")
}

pub(in super::super) fn initial_tty_winsize_cells() -> (u32, u32) {
    let Ok(file) = std::fs::File::open("/dev/tty") else {
        return (0, 0);
    };
    winsize_from_fd(std::os::fd::AsRawFd::as_raw_fd(&file))
}

/// One `TIOCGWINSZ` on `fd`. Same shape as the secondary terminal's raw read:
/// a failed ioctl is `(0, 0)`, and a successful 0×0 stays `(0, 0)`.
pub(in super::super) fn winsize_from_fd(fd: std::os::fd::RawFd) -> (u32, u32) {
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    // SAFETY: `fd` is borrowed for this call. `TIOCGWINSZ` writes only the
    // zeroed `winsize` and keeps no pointer. A failed call leaves `size` zero,
    // and the branch below discards it.
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size) } == 0 {
        (u32::from(size.ws_col), u32::from(size.ws_row))
    } else {
        (0, 0)
    }
}

pub(in super::super) fn initial_tty_startup_cells() -> Result<(u32, u32), InitialTtySizeError> {
    let (ioctl_cols, ioctl_rows) = initial_tty_winsize_cells();
    let ioctl_cols = reported_tty_dimension(ioctl_cols);
    let ioctl_rows = reported_tty_dimension(ioctl_rows);
    let (co, li) = if ioctl_cols <= 0 || ioctl_rows <= 0 {
        termcap_co_li()
    } else {
        (0, 0)
    };
    initial_tty_cells_from_ioctl(ioctl_cols, ioctl_rows, co, li)
}

/// Termcap `co` and `li` for `TERM`, or -1 when the name or the number is absent.
fn termcap_co_li() -> (i32, i32) {
    let Some(term) = detect_tty_type() else {
        return (-1, -1);
    };
    let Ok(database) = neomacs_terminfo::Database::load(
        &term,
        &[
            neomacs_terminfo::Query::TermcapNumber("co"),
            neomacs_terminfo::Query::TermcapNumber("li"),
        ],
    ) else {
        return (-1, -1);
    };
    (
        database.termcap_number("co").unwrap_or(-1),
        database.termcap_number("li").unwrap_or(-1),
    )
}

pub(in super::super) fn tty_check_terminal_powerful_enough() -> Result<(), String> {
    super::super::super::tty_output::primary().map(|_| ())
}

fn drain_stdout_tty() {
    // GNU `reset_sys_modes` (`src/sysdep.c:1536`) drains buffered output before
    // restoring termios so escape sequences are not lost on mode change.
    loop {
        // SAFETY: `STDOUT_FILENO` is a valid process descriptor; `tcdrain`
        // blocks until output is transmitted or fails with EINTR/ENOTTY.
        let rc = unsafe { libc::tcdrain(libc::STDOUT_FILENO) };
        if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break;
        }
    }
}

pub(in super::super) fn write_primary_enter(set_strings: &[u8]) -> std::io::Result<()> {
    super::super::super::tty_output::primary()
        .map_err(std::io::Error::other)
        .and_then(|caps| {
            let mut stdout = std::io::stdout();
            let (_, height) = query_terminal_size_cells().unwrap_or((80, 24));
            caps.enter_with(height as usize, set_strings)
                .write_to(&mut stdout, caps)
        })
}

pub(in super::super) fn write_primary_leave(reset_strings: &[u8]) {
    if let Ok(caps) = super::super::super::tty_output::primary() {
        let mut stdout = std::io::stdout();
        let _ = caps.leave_with(reset_strings).write_to(&mut stdout, caps);
        drain_stdout_tty();
    }
}

pub(in super::super) fn stuff_tty_input(stuff: &[u8]) {
    // GNU `stuff_buffered_input` (`src/keyboard.c:12485-12512`): push each byte
    // plus `\n` back into the terminal input queue via `TIOCSTI`, silently
    // stopping if the kernel refuses (e.g. `dev.tty.legacy_tiocsti=0`).
    // Limitation: unlike GNU, bytes already read ahead into Neomacs's internal
    // keyboard queue are not re-stuffed into the TTY before suspending.
    for &byte in stuff.iter().chain(std::iter::once(&b'\n')) {
        let ch = byte as libc::c_char;
        // SAFETY: `&ch` points to one initialized `libc::c_char` read by
        // `TIOCSTI`; if `STDIN_FILENO` is closed or not a TTY, the kernel
        // rejects the ioctl with `-1` (`EBADF`/`ENOTTY`).
        if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCSTI as _, &ch) } < 0 {
            break;
        }
    }
}

/// RAII guard mirroring GNU `save_signal_handlers` / `restore_signal_handlers`
/// around `sys_subshell`'s `wait_for_termination` (`src/sysdep.c:674-688,747-753`).
///
/// Installed in the parent AFTER spawning the subshell (so the child does not
/// inherit `SIG_IGN` across `exec`), and restored on drop.
pub(in super::super) struct SubshellSignalGuard {
    saved: [(libc::c_int, libc::sigaction); 4],
    count: usize,
}

impl SubshellSignalGuard {
    pub(in super::super) fn ignore_subshell_signals() -> Self {
        const SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGIO];
        // SAFETY: `sigaction` is a plain C struct; zero-initialization is valid
        // storage before `sigaction(2)` populates each saved slot.
        let mut saved: [(libc::c_int, libc::sigaction); 4] = unsafe { std::mem::zeroed() };
        let mut count = 0;
        for sig in SIGNALS {
            // SAFETY: initialize `ignore` with `SIG_IGN` and an empty mask.
            let mut ignore: libc::sigaction = unsafe { std::mem::zeroed() };
            ignore.sa_sigaction = libc::SIG_IGN;
            unsafe { libc::sigemptyset(&mut ignore.sa_mask) };
            ignore.sa_flags = 0;
            // SAFETY: `sig` is a valid POSIX signal, `ignore` is initialized,
            // and `saved[count].1` is valid writable storage.
            if unsafe { libc::sigaction(sig, &ignore, &mut saved[count].1) } == 0 {
                saved[count].0 = sig;
                count += 1;
            }
        }
        Self { saved, count }
    }
}

impl Drop for SubshellSignalGuard {
    fn drop(&mut self) {
        for &(sig, ref prev) in &self.saved[..self.count] {
            // SAFETY: each `(sig, prev)` was populated by a successful
            // `sigaction(2)` call in `ignore_subshell_signals`.
            unsafe {
                libc::sigaction(sig, prev, std::ptr::null_mut());
            }
        }
    }
}

pub(in super::super) fn send_suspend_signal() {
    // SAFETY: `kill(0, SIGTSTP)` sends SIGTSTP to the caller's process group,
    // matching GNU `sys_suspend` (`src/sysdep.c:633`).
    unsafe {
        libc::kill(0, libc::SIGTSTP);
    }
}
