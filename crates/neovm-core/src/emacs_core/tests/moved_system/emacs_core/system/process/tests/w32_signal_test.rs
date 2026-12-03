//! Windows `signal-process` and `signal-names` contract rows, executed on the
//! `windows-msvc-x86_64` CI runner.
//!
//! GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`) source contract:
//! - `src/process.c:7327-7343` (`abbr_to_signal`): strips exact `"SIG"` or
//!   `"sig"` prefix, ASCII-upcases into a 20-byte buffer, calls `str2sig`.
//! - `src/process.c:7394-7399` (`Finternal_default_signal_process`): signals
//!   `(error "Undefined signal name %s" name)` ONLY when `abbr_to_signal`
//!   fails; otherwise returns `kill (pid, signo)`.
//! - `src/process.c:8617-8636` (`Fsignal_names`): iterates `0..=SIGNUM_BOUND`
//!   with `sig2str`, returning names in descending signal-number order.
//! - `src/conf_post.h:37-39`, `nt/inc/ms-w32.h:323-334`, `nt/inc/signal.h:37`,
//!   and `lib/sig2str.c:43-261`: Windows knows the 16 canonical names
//!   `EXIT` (0), `HUP` (1), `INT` (2), `QUIT` (3), `ILL` (4), `TRAP` (5),
//!   `FPE` (8), `KILL` (9), `SEGV` (11), `PIPE` (13), `ALRM` (14), `TERM` (15),
//!   `CHLD` (18), `PROF` (19), `BREAK` (21), `ABRT` (22), with
//!   `SIGNUM_BOUND = NSIG - 1 = 22`.
//! - `src/w32proc.c:3499-3788` (`sys_kill`): negates negative `pid` to `-pid`;
//!   handles only `0` (liveness probe via `OpenProcess(PROCESS_QUERY_INFORMATION)`
//!   with `pid <= 4` returning `-1`/EPERM), `SIGINT`/`SIGQUIT` (console control
//!   event), `SIGTRAP` (`DebugBreakProcess`), and `SIGKILL`/`SIGHUP`
//!   (`TerminateProcess(..., 0xff)`); all other known signals (including
//!   `SIGTERM`) return `-1` (`errno = EINVAL`) with NO Lisp error.

#[cfg(windows)]
fn eval_signal_form(src: &str) -> String {
    let mut ev = crate::test_utils::new_context();
    let result = ev.eval_str(src);
    crate::emacs_core::format_eval_result(&result)
}

#[cfg(windows)]
struct ChildGuard(std::process::Child);

#[cfg(windows)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Minimal GitHub #926 reproducer: `(signal-process PID 'SIGTERM)` and
/// `(signal-process (- PID) 'SIGTERM)` on Windows must return `-1` without
/// signaling `(error "Undefined signal name SIGTERM")`, as must every other
/// known-but-unhandled Windows signal name; unknown names must still signal
/// `"Undefined signal name ..."`.
#[cfg(windows)]
#[test]
fn windows_signal_process_sigterm_positive_and_negative_pid_returns_minus_one_without_error() {
    crate::test_utils::init_test_tracing();
    // Minimal #926 reproducer: both positive and negative PID with 'SIGTERM
    // must return -1 with no error (before fix, both signal
    // `(error "Undefined signal name SIGTERM")`).
    let minimal = eval_signal_form(
        r#"(let ((pid (emacs-pid)))
             (list
              (condition-case err
                  (signal-process pid 'SIGTERM)
                (error err))
              (condition-case err
                  (signal-process (- pid) 'SIGTERM)
                (error err))))"#,
    );
    assert_eq!(minimal, "OK (-1 -1)");

    let result = eval_signal_form(
        r#"(let ((pid (emacs-pid))
                 (dead 99999999))
             (list
              (signal-process pid 'SIGTERM)
              (signal-process (- pid) 'SIGTERM)
              (signal-process pid 'TERM)
              (signal-process pid 'sigterm)
              (signal-process (- pid) 'term)
              (signal-process dead 'SIGTERM)
              (signal-process (- dead) 'SIGTERM)
              (signal-process pid 'SIGABRT)
              (signal-process (- pid) 'SIGBREAK)
              (signal-process pid 'SIGPIPE)
              (signal-process pid 'SIGALRM)
              (signal-process pid 'SIGCHLD)
              (signal-process pid 'SIGPROF)
              (signal-process pid 'SIGILL)
              (signal-process pid 'SIGFPE)
              (signal-process pid 'SIGSEGV)
              (signal-process pid (intern "15"))
              (signal-process (- pid) (intern "SIG15"))
              (condition-case err
                  (signal-process pid 'SIGUSR1)
                (error err))
              (condition-case err
                  (signal-process pid 'SigTERM)
                (error err))
              (condition-case err
                  (signal-process pid 'no-such-signal)
                (error err))))"#,
    );
    assert_eq!(
        result,
        concat!(
            "OK (-1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 ",
            "(error \"Undefined signal name SIGUSR1\") ",
            "(error \"Undefined signal name SigTERM\") ",
            "(error \"Undefined signal name no-such-signal\"))"
        )
    );
}

/// Signal 0 (`0` / `'EXIT` / `'SIGEXIT`) is a liveness probe on Windows
/// (`src/w32proc.c:3520-3570`): returns `0` for live positive and negative
/// PIDs, `-1` for dead PIDs, and `-1` for reserved `pid <= 4`.
#[cfg(windows)]
#[test]
fn windows_signal_process_zero_probes_live_dead_and_reserved_pids() {
    crate::test_utils::init_test_tracing();
    let result = eval_signal_form(
        r#"(let ((pid (emacs-pid))
                 (dead 99999999))
             (list
              (signal-process pid 0)
              (signal-process (- pid) 0)
              (signal-process pid 'EXIT)
              (signal-process (- pid) 'SIGEXIT)
              (signal-process pid 'exit)
              (signal-process dead 0)
              (signal-process (- dead) 0)
              (signal-process 0 0)
              (signal-process 4 0)
              (signal-process -4 0)))"#,
    );
    assert_eq!(result, "OK (0 0 0 0 0 -1 -1 -1 -1 -1)");
}

/// `(signal-names)` on Windows must match the exact 16-name GNU Windows table
/// (descending signal-number order, `src/process.c:8617-8636`), and every
/// offered name must resolve through `signal-process` without signaling
/// `"Undefined signal name"`.
#[cfg(windows)]
#[test]
fn windows_signal_names_matches_gnu_windows_table_and_all_resolve() {
    crate::test_utils::init_test_tracing();
    let result = eval_signal_form(
        r#"(let ((names (signal-names))
                 (dead 99999999))
             (list
              names
              (mapcar (lambda (name)
                        (signal-process dead (intern name)))
                      names)
              (mapcar (lambda (name)
                        (signal-process dead (intern (concat "SIG" name))))
                      names)
              (member "USR1" names)
              (member "RTMIN" names)))"#,
    );
    assert_eq!(
        result,
        concat!(
            "OK ((\"ABRT\" \"BREAK\" \"PROF\" \"CHLD\" \"TERM\" \"ALRM\" \"PIPE\" \"SEGV\" ",
            "\"KILL\" \"FPE\" \"TRAP\" \"ILL\" \"QUIT\" \"INT\" \"HUP\" \"EXIT\") ",
            "(-1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1) ",
            "(-1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1 -1) ",
            "nil nil)"
        )
    );
}

/// Live child lifecycle on Windows (`src/w32proc.c:3508-3788`):
/// - signal `0` reports `0` while alive,
/// - `SIGTERM` on negative PID returns `-1` without killing the child,
/// - `SIGKILL` (positive PID) and `SIGHUP` (negative PID) terminate the child
///   with exit code `0xff` and return `0`,
/// - `SIGINT`/`SIGQUIT`/`SIGTRAP`/`SIGKILL`/`SIGHUP` on a dead PID return `-1`
///   without error.
#[cfg(windows)]
#[test]
fn windows_signal_process_terminates_live_child_with_sigkill_and_sighup() {
    crate::test_utils::init_test_tracing();
    use std::process::{Command, Stdio};

    let spawn_sleeper = || {
        ChildGuard(
            Command::new("ping.exe")
                .args(["-n", "60", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn ping.exe sleeper"),
        )
    };

    let mut child_kill = spawn_sleeper();
    let pid_kill = child_kill.0.id();
    let probe_and_term = eval_signal_form(&format!(
        "(list (signal-process {pid_kill} 0) \
               (signal-process (- {pid_kill}) 'SIGTERM) \
               (signal-process {pid_kill} 0))"
    ));
    assert_eq!(probe_and_term, "OK (0 -1 0)");
    assert!(
        child_kill.0.try_wait().expect("try_wait").is_none(),
        "SIGTERM must not kill child on Windows"
    );

    let kill_rc = eval_signal_form(&format!("(signal-process {pid_kill} 'SIGKILL)"));
    assert_eq!(kill_rc, "OK 0");
    let status_kill = child_kill.0.wait().expect("wait killed child");
    assert_eq!(
        status_kill.code(),
        Some(0xff),
        "GNU sys_kill terminates with exit code 0xff"
    );

    let mut child_hup = spawn_sleeper();
    let pid_hup = child_hup.0.id();
    let hup_rc = eval_signal_form(&format!("(signal-process (- {pid_hup}) 'SIGHUP)"));
    assert_eq!(hup_rc, "OK 0");
    let status_hup = child_hup.0.wait().expect("wait SIGHUP child");
    assert_eq!(
        status_hup.code(),
        Some(0xff),
        "GNU sys_kill SIGHUP terminates with exit code 0xff"
    );

    let dead_rc = eval_signal_form(
        "(let ((dead 99999999)) \
           (list (signal-process dead 'SIGINT) \
                 (signal-process dead 'SIGQUIT) \
                 (signal-process dead 'SIGTRAP) \
                 (signal-process dead 'SIGKILL) \
                 (signal-process dead 'SIGHUP)))",
    );
    assert_eq!(dead_rc, "OK (-1 -1 -1 -1 -1)");
}
