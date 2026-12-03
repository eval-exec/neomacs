//! Signal-name ↔ signal-number mapping and signal delivery for
//! `signal-process`, `signal-names`, and `kill`.
//!
//! A per-facility platform module mirroring GNU Emacs 31.1
//! (`a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! - `src/process.c:7327-7343` (`abbr_to_signal`), `7394-7399`
//!   (`Finternal_default_signal_process`), `8617-8636` (`Fsignal_names`).
//! - `lib/sig2str.c:43-365` (`numname_table`, `str2sig`, `sig2str`) and
//!   `lib/sig2str.h:24-32` (`SIGNUM_BOUND`).
//! - `src/conf_post.h:37-39`, `nt/inc/ms-w32.h:323-334`, `nt/inc/signal.h:37`,
//!   and `src/w32proc.c:3499-3788` (`sys_kill`) on Windows.
//!
//! One typed table per platform drives BOTH `signal-process` name resolution
//! and `(signal-names)` (`read-signal-name` completion), so the names offered
//! are always the names that resolve.

/// GNU `NSIG` on Windows (`nt/inc/ms-w32.h:332-334` and Windows UCRT/MinGW
/// `<signal.h>`). `lib/sig2str.h:28-29` sets `SIGNUM_BOUND = NSIG - 1 = 22`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WINDOWS_NSIG: i32 = 23;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WINDOWS_SIGNUM_BOUND: i32 = WINDOWS_NSIG - 1;

/// Per-signal delivery action implemented by GNU Emacs `sys_kill` on Windows
/// (`src/w32proc.c:3499-3788`).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowsSignalAction {
    /// Signal `0` (`EXIT`): liveness probe via
    /// `OpenProcess(PROCESS_QUERY_INFORMATION)` (`src/w32proc.c:3520-3570`).
    ProbeAlive,
    /// `SIGINT` (2) / `SIGQUIT` (3): console control event via
    /// `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid)`
    /// (`src/w32proc.c:3601-3688`).
    ConsoleBreak,
    /// `SIGTRAP` (5): debugger break via `DebugBreakProcess`
    /// (`src/w32proc.c:3689-3725`).
    DebugBreak,
    /// `SIGHUP` (1) / `SIGKILL` (9): terminate target process via
    /// `TerminateProcess(handle, 0xff)` (`src/w32proc.c:3726-3782`).
    Terminate,
    /// Valid Windows signal name (such as `SIGTERM`) with no delivery mapping
    /// in GNU's `sys_kill`: returns `-1` with `errno = EINVAL` and signals NO
    /// Lisp error (`src/w32proc.c:3511-3518`).
    UnsupportedReturnsEinval,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowsSignalEntry {
    pub(crate) signo: i32,
    pub(crate) name: &'static str,
    pub(crate) action: WindowsSignalAction,
}

/// Complete Windows signal table derived from GNU Emacs 31.1:
/// - `nt/inc/ms-w32.h:323-330`: `SIGHUP=1`, `SIGQUIT=3`, `SIGTRAP=5`,
///   `SIGKILL=9`, `SIGPIPE=13`, `SIGALRM=14`, `SIGCHLD=18`, `SIGPROF=19`.
/// - Windows UCRT/MinGW `<signal.h>` (included via `nt/inc/signal.h:37`):
///   `SIGINT=2`, `SIGILL=4`, `SIGFPE=8`, `SIGSEGV=11`, `SIGTERM=15`,
///   `SIGBREAK=21`, `SIGABRT=22`.
/// - `lib/sig2str.c:43-261` (`numname_table`): maps every `#ifdef SIG*` above
///   plus `{ 0, "EXIT" }`.
///
/// Ordered strictly by ascending `signo` so reversing yields GNU
/// `Fsignal_names`'s descending signal-number order (`src/process.c:8626-8632`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WINDOWS_SIGNALS: &[WindowsSignalEntry] = &[
    WindowsSignalEntry {
        signo: 0,
        name: "EXIT",
        action: WindowsSignalAction::ProbeAlive,
    },
    WindowsSignalEntry {
        signo: 1,
        name: "HUP",
        action: WindowsSignalAction::Terminate,
    },
    WindowsSignalEntry {
        signo: 2,
        name: "INT",
        action: WindowsSignalAction::ConsoleBreak,
    },
    WindowsSignalEntry {
        signo: 3,
        name: "QUIT",
        action: WindowsSignalAction::ConsoleBreak,
    },
    WindowsSignalEntry {
        signo: 4,
        name: "ILL",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 5,
        name: "TRAP",
        action: WindowsSignalAction::DebugBreak,
    },
    WindowsSignalEntry {
        signo: 8,
        name: "FPE",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 9,
        name: "KILL",
        action: WindowsSignalAction::Terminate,
    },
    WindowsSignalEntry {
        signo: 11,
        name: "SEGV",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 13,
        name: "PIPE",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 14,
        name: "ALRM",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 15,
        name: "TERM",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 18,
        name: "CHLD",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 19,
        name: "PROF",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 21,
        name: "BREAK",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
    WindowsSignalEntry {
        signo: 22,
        name: "ABRT",
        action: WindowsSignalAction::UnsupportedReturnsEinval,
    },
];

/// Normalize a Lisp signal symbol name the way GNU `abbr_to_signal`
/// (`src/process.c:7327-7343`) does before calling `str2sig`:
/// - Strip an exact leading `"SIG"` or `"sig"` prefix (mixed case like
///   `"SigTERM"` is not stripped).
/// - Reject empty names and names that do not fit in `char sigbuf[20]`
///   (`len >= 20` after prefix stripping).
/// - Uppercase ASCII letters (`c_toupper`).
fn normalize_signal_abbr(name: &str) -> Option<String> {
    let stripped = name
        .strip_prefix("SIG")
        .or_else(|| name.strip_prefix("sig"))
        .unwrap_or(name);
    if stripped.is_empty() || stripped.len() >= 20 {
        return None;
    }
    Some(stripped.to_ascii_uppercase())
}

/// GNU `lib/sig2str.c:280-286`: a signal name beginning with an ASCII digit
/// parses as a base-10 integer `0..=signum_bound` with no trailing characters.
fn parse_numeric_signal(upper: &str, signum_bound: i32) -> Option<i32> {
    if !upper.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    if !upper.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = upper.parse::<i32>().ok()?;
    (n <= signum_bound).then_some(n)
}

/// Resolve a signal name against the Windows GNU table (compiled
/// unconditionally so Linux unit tests pin the Windows contract too).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_signal_name_number(name: &str) -> Option<i32> {
    let upper = normalize_signal_abbr(name)?;
    if let Some(n) = parse_numeric_signal(&upper, WINDOWS_SIGNUM_BOUND) {
        return Some(n);
    }
    WINDOWS_SIGNALS
        .iter()
        .find(|entry| entry.name == upper)
        .map(|entry| entry.signo)
}

/// Canonical `(signal-names)` list for Windows in GNU's descending
/// signal-number order (`src/process.c:8626-8632`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_signal_names() -> Vec<String> {
    WINDOWS_SIGNALS
        .iter()
        .rev()
        .map(|entry| entry.name.to_string())
        .collect()
}

/// Look up the GNU `sys_kill` delivery action for a Windows signal number.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_signal_action(signo: i32) -> WindowsSignalAction {
    WINDOWS_SIGNALS
        .iter()
        .find(|entry| entry.signo == signo)
        .map_or(WindowsSignalAction::UnsupportedReturnsEinval, |entry| {
            entry.action
        })
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
struct UnixSignalEntry {
    signo: i32,
    canonical: &'static str,
    aliases: &'static [&'static str],
}

/// Unified Unix signal table mirroring `lib/sig2str.c:43-261` (`numname_table`)
/// for the host Unix platform. Preferred names come first for any signal number
/// that has aliases (`ABRT`/`IOT`, `CHLD`/`CLD`, `POLL`/`IO`).
#[cfg(unix)]
const UNIX_SIGNALS: &[UnixSignalEntry] = &[
    UnixSignalEntry {
        signo: 0,
        canonical: "EXIT",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGHUP,
        canonical: "HUP",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGINT,
        canonical: "INT",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGQUIT,
        canonical: "QUIT",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGILL,
        canonical: "ILL",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGTRAP,
        canonical: "TRAP",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGABRT,
        canonical: "ABRT",
        aliases: &["IOT"],
    },
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    UnixSignalEntry {
        signo: libc::SIGEMT,
        canonical: "EMT",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGFPE,
        canonical: "FPE",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGKILL,
        canonical: "KILL",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGSEGV,
        canonical: "SEGV",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGBUS,
        canonical: "BUS",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGPIPE,
        canonical: "PIPE",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGALRM,
        canonical: "ALRM",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGTERM,
        canonical: "TERM",
        aliases: &[],
    },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    UnixSignalEntry {
        signo: libc::SIGSTKFLT,
        canonical: "STKFLT",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGUSR1,
        canonical: "USR1",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGUSR2,
        canonical: "USR2",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGCHLD,
        canonical: "CHLD",
        aliases: &["CLD"],
    },
    UnixSignalEntry {
        signo: libc::SIGURG,
        canonical: "URG",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGSTOP,
        canonical: "STOP",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGTSTP,
        canonical: "TSTP",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGCONT,
        canonical: "CONT",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGTTIN,
        canonical: "TTIN",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGTTOU,
        canonical: "TTOU",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGSYS,
        canonical: "SYS",
        aliases: &[],
    },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    UnixSignalEntry {
        signo: libc::SIGPOLL,
        canonical: "POLL",
        aliases: &["IO"],
    },
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    UnixSignalEntry {
        signo: libc::SIGIO,
        canonical: "IO",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGVTALRM,
        canonical: "VTALRM",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGPROF,
        canonical: "PROF",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGXCPU,
        canonical: "XCPU",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGXFSZ,
        canonical: "XFSZ",
        aliases: &[],
    },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    UnixSignalEntry {
        signo: libc::SIGPWR,
        canonical: "PWR",
        aliases: &[],
    },
    UnixSignalEntry {
        signo: libc::SIGWINCH,
        canonical: "WINCH",
        aliases: &[],
    },
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    UnixSignalEntry {
        signo: libc::SIGINFO,
        canonical: "INFO",
        aliases: &[],
    },
];

#[cfg(unix)]
fn unix_signum_bound() -> i32 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        libc::SIGRTMAX()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        UNIX_SIGNALS
            .iter()
            .map(|entry| entry.signo)
            .max()
            .unwrap_or(31)
    }
}

#[cfg(unix)]
fn unix_sig2str(signum: i32) -> Option<String> {
    if let Some(entry) = UNIX_SIGNALS.iter().find(|entry| entry.signo == signum) {
        return Some(entry.canonical.to_string());
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let rtmin = libc::SIGRTMIN();
        let rtmax = libc::SIGRTMAX();
        if (rtmin..=rtmax).contains(&signum) {
            return if signum <= rtmin + (rtmax - rtmin) / 2 {
                let delta = signum - rtmin;
                if delta == 0 {
                    Some("RTMIN".to_string())
                } else {
                    Some(format!("RTMIN+{delta}"))
                }
            } else {
                let delta = rtmax - signum;
                if delta == 0 {
                    Some("RTMAX".to_string())
                } else {
                    Some(format!("RTMAX-{delta}"))
                }
            };
        }
    }
    None
}

#[cfg(unix)]
pub(crate) fn signal_name_number(name: &str) -> Option<i32> {
    let upper = normalize_signal_abbr(name)?;
    if let Some(n) = parse_numeric_signal(&upper, unix_signum_bound()) {
        return Some(n);
    }
    if let Some(entry) = UNIX_SIGNALS
        .iter()
        .find(|entry| entry.canonical == upper || entry.aliases.contains(&upper.as_str()))
    {
        return Some(entry.signo);
    }
    realtime_signal_name_number(&upper)
}

#[cfg(unix)]
pub(crate) fn signal_names() -> Vec<String> {
    let mut names = Vec::new();
    for signum in (0..=unix_signum_bound()).rev() {
        if let Some(name) = unix_sig2str(signum) {
            names.push(name);
        }
    }
    names
}

#[cfg(unix)]
fn realtime_signal_name_number(name: &str) -> Option<i32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let min = libc::SIGRTMIN();
        let max = libc::SIGRTMAX();
        if name == "RTMIN" {
            return Some(min);
        }
        if name == "RTMAX" {
            return Some(max);
        }
        if let Some(rest) = name.strip_prefix("RTMIN+")
            && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(offset) = rest.parse::<i32>()
        {
            let signal = min.checked_add(offset)?;
            return (signal <= max).then_some(signal);
        }
        if let Some(rest) = name.strip_prefix("RTMAX-")
            && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(offset) = rest.parse::<i32>()
        {
            let signal = max.checked_sub(offset)?;
            return (signal >= min).then_some(signal);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = name;
    None
}

#[cfg(windows)]
pub(crate) fn signal_name_number(name: &str) -> Option<i32> {
    windows_signal_name_number(name)
}

#[cfg(windows)]
pub(crate) fn signal_names() -> Vec<String> {
    windows_signal_names()
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn signal_name_number(name: &str) -> Option<i32> {
    match normalize_signal_abbr(name)?.as_str() {
        "EXIT" | "0" => Some(0),
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn signal_names() -> Vec<String> {
    vec!["EXIT".to_string()]
}

#[cfg(unix)]
static STRSIGNAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serialized `strsignal` lookup for Neomacs callers: holds `STRSIGNAL_LOCK`
/// while copying the returned C string into an owned `String`.
///
/// Note: third-party `portable-pty` also invokes `strsignal` outside this lock
/// (harmless on glibc 2.32+ and Apple libc where `strsignal` uses TLS buffers);
/// a static signal-description table / `sigdescr_np` is tracked as a follow-up.
#[cfg(unix)]
pub(crate) fn raw_signal_description(signum: i32) -> Option<String> {
    let _guard = STRSIGNAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: `STRSIGNAL_LOCK` serializes Neomacs's own `strsignal` calls, and
    // we copy the returned C string before dropping `_guard`.
    unsafe {
        let p = libc::strsignal(signum);
        if p.is_null() {
            None
        } else {
            Some(std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
        }
    }
}

/// A signal number's `strsignal` description with the first character
/// down-cased, matching GNU's `status_message` ("Terminated" -> "terminated").
/// Falls back to "unknown" when `strsignal` yields NULL or off Unix.
pub(crate) fn signal_description(signum: i32) -> String {
    #[cfg(unix)]
    if let Some(s) = raw_signal_description(signum) {
        let mut chars = s.chars();
        return match chars.next() {
            Some(first) => {
                let lowered: String = first.to_lowercase().collect();
                format!("{lowered}{}", chars.as_str())
            }
            None => s,
        };
    }
    let _ = signum;
    "unknown".to_string()
}

/// An errno's `strerror` text, exactly as GNU's `emacs_strerror`
/// (src/sysdep.c) hands it to `emacs_perror`: reentrant `emacs_strerror`
/// verbatim, with a fixed fallback when the number has no description.
pub(crate) fn errno_description(errno: i32) -> String {
    #[cfg(unix)]
    {
        let text = neovm_value::system_vocab::errno::emacs_strerror(errno);
        if !text.is_empty() {
            return text;
        }
    }
    let _ = errno;
    "Invalid error number".to_string()
}

/// Map a `strsignal`-style description (as produced by `portable_pty`'s
/// `ExitStatus`) back to a signal number by scanning the platform's signal
/// table. Both the PTY layer and this lookup call `strsignal`, so the
/// descriptions match exactly.
#[cfg(unix)]
pub(crate) fn signal_number_from_description(name: &str) -> Option<i32> {
    // portable_pty falls back to "Signal N" when strsignal yields NULL.
    if let Some(rest) = name.strip_prefix("Signal ")
        && let Ok(n) = rest.trim().parse::<i32>()
    {
        return Some(n);
    }
    for signum in 1..=64i32 {
        let Some(desc) = raw_signal_description(signum) else {
            continue;
        };
        if desc == name {
            return Some(signum);
        }
    }
    None
}

/// Deliver `signal_num` to a single process.
///
/// - On Unix: `kill(pid, signal_num)`.
/// - On Windows: GNU Emacs `sys_kill` (`src/w32proc.c:3499-3788`).
/// - Elsewhere: degrades to a liveness probe on signal `0` and `-1` otherwise.
#[cfg(unix)]
pub(crate) fn send_signal(pid: i64, signal_num: i32) -> i32 {
    // SAFETY: `kill` takes no pointer arguments.
    unsafe { libc::kill(pid as libc::pid_t, signal_num) }
}

#[cfg(windows)]
pub(crate) fn send_signal(pid: i64, signal_num: i32) -> i32 {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError,
    };
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    use windows_sys::Win32::System::Diagnostics::Debug::DebugBreakProcess;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_ALL_ACCESS, PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE,
        TerminateProcess,
    };

    let action = windows_signal_action(signal_num);
    if matches!(action, WindowsSignalAction::UnsupportedReturnsEinval) {
        return -1;
    }

    // GNU `src/w32proc.c:3505-3509`: "Each process is in its own process group."
    let orig_pid = pid;
    let abs_pid = if pid < 0 {
        let Some(negated) = pid.checked_neg() else {
            return -1;
        };
        negated
    } else {
        pid
    };
    let Ok(win_pid) = u32::try_from(abs_pid) else {
        return -1;
    };

    match action {
        WindowsSignalAction::ProbeAlive => {
            // GNU `src/w32proc.c:3520-3570`: PID 0..=4 return -1 (EPERM).
            if win_pid <= 4 {
                return -1;
            }
            // SAFETY: Win32 kernel32 call with value arguments; returned handle
            // is checked for null before closing.
            let mut proc_hand = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, win_pid) };
            if proc_hand.is_null() {
                match unsafe { GetLastError() } {
                    ERROR_ACCESS_DENIED => return -1,
                    ERROR_INVALID_PARAMETER => {
                        if orig_pid == abs_pid {
                            return -1;
                        }
                        // GNU `src/w32proc.c:3546-3563`: retry once with the
                        // original negative PID cast to 32-bit DWORD.
                        let Ok(orig_i32) = i32::try_from(orig_pid) else {
                            return -1;
                        };
                        proc_hand =
                            unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, orig_i32 as u32) };
                        if proc_hand.is_null() {
                            match unsafe { GetLastError() } {
                                ERROR_ACCESS_DENIED | ERROR_INVALID_PARAMETER => return -1,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !proc_hand.is_null() {
                unsafe {
                    CloseHandle(proc_hand);
                }
            }
            0
        }
        WindowsSignalAction::ConsoleBreak
        | WindowsSignalAction::DebugBreak
        | WindowsSignalAction::Terminate => {
            // GNU `src/w32proc.c:3581-3590`
            let desired_access = match action {
                WindowsSignalAction::DebugBreak => PROCESS_ALL_ACCESS,
                WindowsSignalAction::ConsoleBreak | WindowsSignalAction::Terminate => {
                    PROCESS_TERMINATE
                }
                WindowsSignalAction::ProbeAlive | WindowsSignalAction::UnsupportedReturnsEinval => {
                    unreachable!()
                }
            };
            // SAFETY: Win32 kernel32 handle open/use/close with null check.
            let proc_hand = unsafe { OpenProcess(desired_access, 0, win_pid) };
            if proc_hand.is_null() {
                return -1;
            }
            let rc = match action {
                WindowsSignalAction::ConsoleBreak => {
                    // GNU `src/w32proc.c:3681-3687`
                    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, win_pid) } == 0 {
                        -1
                    } else {
                        0
                    }
                }
                WindowsSignalAction::DebugBreak => {
                    // GNU `src/w32proc.c:3706-3724`
                    if unsafe { DebugBreakProcess(proc_hand) } == 0 {
                        -1
                    } else {
                        0
                    }
                }
                WindowsSignalAction::Terminate => {
                    // GNU `src/w32proc.c:3775-3781`
                    if unsafe { TerminateProcess(proc_hand, 0xff) } == 0 {
                        -1
                    } else {
                        0
                    }
                }
                WindowsSignalAction::ProbeAlive | WindowsSignalAction::UnsupportedReturnsEinval => {
                    unreachable!()
                }
            };
            unsafe {
                CloseHandle(proc_hand);
            }
            rc
        }
        WindowsSignalAction::UnsupportedReturnsEinval => -1,
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn send_signal(pid: i64, signal_num: i32) -> i32 {
    if signal_num == 0 && super::process_is_alive(pid) {
        0
    } else {
        -1
    }
}

/// Deliver `signal_num` to the process group led by `pid` -- GNU signals the
/// whole group for interrupt/quit/stop when CURRENT-GROUP is set. On Unix this
/// is `kill(-pid, signal_num)`; on Windows `sys_kill` treats every process as
/// its own process group (`src/w32proc.c:3507-3509`), so it routes to
/// `send_signal`.
#[cfg(unix)]
pub(crate) fn send_signal_to_group(pid: i64, signal_num: i32) -> i32 {
    // SAFETY: `kill` takes no pointer arguments.
    unsafe { libc::kill(-(pid as libc::pid_t), signal_num) }
}

#[cfg(not(unix))]
pub(crate) fn send_signal_to_group(pid: i64, signal_num: i32) -> i32 {
    send_signal(pid, signal_num)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_signal_table_matches_gnu_ms_w32_and_ucrt_names_and_actions() {
        assert_eq!(
            windows_signal_names(),
            vec![
                "ABRT", "BREAK", "PROF", "CHLD", "TERM", "ALRM", "PIPE", "SEGV", "KILL", "FPE",
                "TRAP", "ILL", "QUIT", "INT", "HUP", "EXIT",
            ]
        );

        // Strictly ascending numbers with unique canonical names.
        for pair in WINDOWS_SIGNALS.windows(2) {
            assert!(pair[0].signo < pair[1].signo);
            assert!(pair[1].signo <= WINDOWS_SIGNUM_BOUND);
        }

        // Every name in (signal-names) resolves with bare, SIG-, sig-, and lowercase forms.
        for entry in WINDOWS_SIGNALS {
            assert_eq!(windows_signal_name_number(entry.name), Some(entry.signo));
            assert_eq!(
                windows_signal_name_number(&entry.name.to_ascii_lowercase()),
                Some(entry.signo)
            );
            assert_eq!(
                windows_signal_name_number(&format!("SIG{}", entry.name)),
                Some(entry.signo)
            );
            assert_eq!(
                windows_signal_name_number(&format!("sig{}", entry.name)),
                Some(entry.signo)
            );
            assert_eq!(
                windows_signal_name_number(&entry.signo.to_string()),
                Some(entry.signo)
            );
            assert_eq!(
                windows_signal_name_number(&format!("SIG{}", entry.signo)),
                Some(entry.signo)
            );
        }

        // Reject mixed-case prefix, out-of-range numbers, empty/overlong names, and Unix-only signals.
        for unknown in [
            "",
            "SIG",
            "sig",
            "SigTERM",
            "sIgTERM",
            "23",
            "SIG23",
            "-1",
            "999",
            "USR1",
            "SIGUSR1",
            "USR2",
            "BUS",
            "STOP",
            "TSTP",
            "CONT",
            "WINCH",
            "RTMIN",
            "RTMAX",
            "00000000000000000015", // 20 bytes after prefix strip -> exceeds sigbuf[20]
        ] {
            assert_eq!(
                windows_signal_name_number(unknown),
                None,
                "expected {unknown:?} to be undefined on Windows"
            );
        }

        // Verify per-signal GNU `sys_kill` dispatch table (`src/w32proc.c:3511-3788`).
        assert_eq!(windows_signal_action(0), WindowsSignalAction::ProbeAlive);
        assert_eq!(windows_signal_action(1), WindowsSignalAction::Terminate);
        assert_eq!(windows_signal_action(2), WindowsSignalAction::ConsoleBreak);
        assert_eq!(windows_signal_action(3), WindowsSignalAction::ConsoleBreak);
        assert_eq!(windows_signal_action(5), WindowsSignalAction::DebugBreak);
        assert_eq!(windows_signal_action(9), WindowsSignalAction::Terminate);
        for unsupported in [-1, 4, 6, 7, 8, 10, 11, 13, 14, 15, 18, 19, 21, 22, 99] {
            assert_eq!(
                windows_signal_action(unsupported),
                WindowsSignalAction::UnsupportedReturnsEinval,
                "expected signo {unsupported} to return EINVAL (-1) on Windows"
            );
        }
    }

    #[test]
    fn host_signal_names_all_round_trip_through_signal_name_number() {
        let names = signal_names();
        assert!(!names.is_empty());
        assert_eq!(names.last().map(String::as_str), Some("EXIT"));
        for name in &names {
            let num = signal_name_number(name)
                .unwrap_or_else(|| panic!("(signal-names) entry {name:?} must resolve"));
            assert_eq!(signal_name_number(&format!("SIG{name}")), Some(num));
            assert_eq!(signal_name_number(&format!("sig{name}")), Some(num));
            assert_eq!(signal_name_number(&name.to_ascii_lowercase()), Some(num));
        }

        // Numeric strings up to platform bound and exact-case prefix rules.
        assert_eq!(signal_name_number("15"), Some(15));
        assert_eq!(signal_name_number("SIG15"), Some(15));
        assert_eq!(signal_name_number("SigTERM"), None);
        assert_eq!(signal_name_number("999"), None);

        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            assert_eq!(signal_name_number("STKFLT"), Some(libc::SIGSTKFLT));
            assert_eq!(signal_name_number("SIGSTKFLT"), Some(libc::SIGSTKFLT));
            assert_eq!(signal_name_number("RTMIN"), Some(libc::SIGRTMIN()));
            assert_eq!(signal_name_number("RTMAX"), Some(libc::SIGRTMAX()));
            assert_eq!(signal_name_number("RTMIN+-1"), None);
            assert_eq!(signal_name_number("RTMAX--1"), None);
        }
    }
}
