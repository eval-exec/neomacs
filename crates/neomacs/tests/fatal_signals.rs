#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Fatal-signal parity against the pinned GNU oracle (P4/P6).
//!
//! These run the real `neomacs` binary and GNU 31.1 on a pty whose child is
//! the session leader, so `tcgetpgrp (0) == getpgrp ()` holds and GNU's
//! fatal diagnostic is observable. The batch child visits a file, enables
//! auto-save-mode, modifies it, prints `probe-ready`, then sleeps; the test
//! sends the signal after readiness and records the raw wait status, stderr
//! and the auto-save/visited files.
//!
//! P4 scope (this file): SIGSEGV and SIGBUS. Rust std's stack-overflow
//! handler used to swallow an external `kill -SEGV`/`kill -BUS` (the process
//! stayed alive); the handler installed after std's must make the process die
//! by the signal with GNU's tty diagnostic and `Backtrace:` marker. The
//! orderly shutdown (emergency auto-save) for these signals lands with P3,
//! once threadsig's unified `shut_down_emacs` entry exists; until then these
//! tests assert the GNU death status and output markers, not `#file#`.
#![cfg(target_os = "linux")]

use std::os::fd::RawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn root() -> PathBuf {
    neomacs_infra::crate_root!().join("../..")
}

fn neomacs_binary() -> PathBuf {
    let path = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("target/release-fast/neomacs"));
    assert!(
        path.is_file(),
        "release-pdump-tests needs a release neomacs at {}; build it with \
         `cargo xtask fresh-build --profile release-fast` or set NEOMACS_GUI_TEST_BINARY",
        path.display(),
    );
    path
}

/// The attested GNU 31.1 oracle resolved by the shared test helper
/// (`neomacs_test_oracle::gnu::gnu_oracle()`).
fn gnu_binary() -> PathBuf {
    crate::common::oracle_emacs_path()
}

#[derive(Debug)]
struct Captured {
    status: ExitStatus,
    output: String,
}

fn open_pty() -> (RawFd, RawFd) {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    size.ws_row = 24;
    size.ws_col = 80;
    // SAFETY: openpty writes the two descriptors; the termios pointer is null
    // as `openpty(3)` permits.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &mut size,
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
    // The master reads are polled, never blocking the test thread.
    // SAFETY: F_GETFL/F_SETFL on the owned master descriptor.
    unsafe {
        let flags = libc::fcntl(master, libc::F_GETFL);
        libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    (master, slave)
}

/// Run `binary -Q --batch --eval FORM` with a pty as stdin/stdout/stderr and
/// as its controlling terminal; send `sig` once the child prints
/// `probe-ready`; return its raw status and complete output.
fn run_with_signal(binary: &Path, sig: libc::c_int) -> Captured {
    let directory = tempfile::tempdir().expect("create probe directory");
    let visited = directory.path().join("f.txt");
    std::fs::write(&visited, "base\n").expect("write visited file");
    let form = format!(
        "(progn (find-file {:?}) (auto-save-mode 1) (goto-char (point-max)) \
         (insert \"MODIFIED\") (message \"probe-ready\") (while t (sleep-for 1)))",
        visited.display().to_string(),
    );

    let (master, slave) = open_pty();
    let mut command = Command::new(binary);
    command
        .current_dir(directory.path())
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", form.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe syscalls in the child before exec; the
    // slave fd is owned by this process until the parent closes it.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // Acquire the pty as the new session's controlling terminal; the
            // foreground process group becomes this session's, so GNU's
            // tcgetpgrp/getpgrp test is true.
            if libc::ioctl(slave, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            for fd in [0, 1, 2] {
                if libc::dup2(slave, fd) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn the editor under a pty");
    // The child has its own copy of the slave; the master must see EOF/EIO
    // when the child dies, so close the parent's slave.
    // SAFETY: the slave descriptor is owned by this function.
    unsafe { libc::close(slave) };

    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut sent = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        // SAFETY: a nonblocking read of the owned master descriptor into a
        // live buffer.
        let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read > 0 {
            output.extend_from_slice(&buffer[..read as usize]);
            if !sent
                && output
                    .windows(b"probe-ready".len())
                    .any(|window| window == b"probe-ready")
            {
                sent = true;
                // SAFETY: kill(2) on the child pid with a valid signal.
                let rc = unsafe { libc::kill(child.id() as libc::pid_t, sig) };
                assert_eq!(
                    rc,
                    0,
                    "kill({sig}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        if let Some(status) = child.try_wait().expect("wait for the editor") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the child never died after the signal; output so far:\n{}",
            String::from_utf8_lossy(&output),
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    // Drain what the pty still holds; Linux returns EIO once the slave side
    // is gone, which ends the loop.
    loop {
        // SAFETY: as above.
        let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            break;
        }
        output.extend_from_slice(&buffer[..read as usize]);
    }
    // SAFETY: the master descriptor is owned by this function.
    unsafe { libc::close(master) };
    assert!(sent, "the child never printed probe-ready");
    Captured {
        status,
        output: String::from_utf8_lossy(&output).into_owned(),
    }
}

fn fatal_error_line(output: &str) -> Option<&str> {
    // The pty's ONLCR turns the trailing newline into CRLF; compare the line
    // without the terminal's CR.
    output
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .find(|line| line.starts_with("Fatal error "))
}

/// SIGSEGV/SIGBUS must terminate the process BY THE SIGNAL with GNU's
/// diagnostic, in both engines. The old port stayed alive after either
/// signal because Rust std's stack-overflow handler treats a synthetic
/// delivery as a no-op and returns.
#[test]
fn external_segv_and_bus_kill_both_editors_the_same_way() {
    let neomacs = neomacs_binary();
    let gnu = gnu_binary();
    for (sig, description) in [
        (libc::SIGSEGV, "Fatal error 11: Segmentation fault"),
        (libc::SIGBUS, "Fatal error 7: Bus error"),
    ] {
        let reference = run_with_signal(&gnu, sig);
        let ours = run_with_signal(&neomacs, sig);

        for (engine, capture) in [("gnu", &reference), ("neomacs", &ours)] {
            assert_eq!(
                capture.status.signal(),
                Some(sig),
                "{engine}: expected death by signal {sig}, got {:?}\n{}",
                capture.status,
                capture.output,
            );
            assert_eq!(
                fatal_error_line(&capture.output),
                Some(description),
                "{engine}: missing GNU's tty diagnostic\n{}",
                capture.output,
            );
            assert!(
                capture.output.contains("Backtrace:"),
                "{engine}: missing the Backtrace: marker\n{}",
                capture.output,
            );
        }
        assert_eq!(
            fatal_error_line(&ours.output),
            fatal_error_line(&reference.output),
            "the Fatal error line must match the pinned oracle exactly",
        );
    }
}

/// Run `binary -Q --batch --eval FORM` on a pty, wait for `probe-ready`, sleep
/// briefly so the regex matcher is actively backtracking, then send `sig`.
/// Registers a `kill-emacs-hook` that runs a `string-match` and records its
/// result into a temp file so the caller can verify both that `kill-emacs-hook`
/// ran on `SIGTERM` (GNU `src/emacs.c:3015-3021`) and that regex matching
/// inside `kill-emacs-hook` returns the true match rather than `nil` (B1).
/// Always SIGKILLs the child if it ignores `sig` past the deadline so a failing
/// test never leaves an orphan behind.
fn run_regex_batch_with_signal(
    binary: &Path,
    sig: libc::c_int,
    inhibit_quit: bool,
) -> (Option<ExitStatus>, Duration, String, Option<String>) {
    let dir = tempfile::tempdir().expect("create batch hook dir");
    let hook_path = dir.path().join("hook.txt");
    let hook_setup = format!(
        r#"(add-hook 'kill-emacs-hook (lambda () (let ((m (string-match "needle" "abcneedledef"))) (with-temp-file {path:?} (insert (format "HOOK-RAN:%S\n" m))))))"#,
        path = hook_path.display().to_string(),
    );
    let body = r#"(string-match "\\(\\(?:a\\|a\\)*\\)\\1x" (make-string 60 ?a))"#;
    let form = if inhibit_quit {
        format!(r#"(progn {hook_setup} (message "probe-ready") (let ((inhibit-quit t)) {body}))"#)
    } else {
        format!(r#"(progn {hook_setup} (message "probe-ready") {body})"#)
    };

    let (master, slave) = open_pty();
    let mut command = Command::new(binary);
    command
        .env("RUST_LOG", "off")
        .args(["-Q", "--batch", "--eval", form.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe syscalls in the child before exec; the
    // slave fd is owned by this process until the parent closes it.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(slave, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            for fd in [0, 1, 2] {
                if libc::dup2(slave, fd) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn batch editor under a pty");
    // SAFETY: parent closes its copy of the slave fd.
    unsafe { libc::close(slave) };

    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        // SAFETY: nonblocking read of owned master fd.
        let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read > 0 {
            output.extend_from_slice(&buffer[..read as usize]);
            if output
                .windows(b"probe-ready".len())
                .any(|w| w == b"probe-ready")
            {
                ready = true;
                break;
            }
        }
        if let Some(status) = child.try_wait().expect("poll batch editor") {
            unsafe { libc::close(master) };
            let hook_out = std::fs::read_to_string(&hook_path)
                .ok()
                .map(|s| s.trim().to_string());
            return (
                Some(status),
                Duration::ZERO,
                String::from_utf8_lossy(&output).into_owned(),
                hook_out,
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ready,
        "child never printed probe-ready; output so far:\n{}",
        String::from_utf8_lossy(&output),
    );

    // Give the matcher time to enter deep backtracking.
    std::thread::sleep(Duration::from_millis(200));
    let sent_at = Instant::now();
    // SAFETY: valid pid and signal number.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, sig) };
    assert_eq!(
        rc,
        0,
        "kill({sig}) failed: {}",
        std::io::Error::last_os_error()
    );

    let wait_deadline = sent_at + Duration::from_secs(3);
    let mut status = None;
    while Instant::now() < wait_deadline {
        // SAFETY: nonblocking read of owned master fd.
        let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read > 0 {
            output.extend_from_slice(&buffer[..read as usize]);
        }
        if let Some(st) = child.try_wait().expect("wait for batch editor") {
            status = Some(st);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let elapsed = sent_at.elapsed();
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // SAFETY: master fd is owned by this function.
    unsafe { libc::close(master) };
    let hook_out = std::fs::read_to_string(&hook_path)
        .ok()
        .map(|s| s.trim().to_string());
    (
        status,
        elapsed,
        String::from_utf8_lossy(&output).into_owned(),
        hook_out,
    )
}

/// Batch SIGTERM during an exponential regexp match must terminate promptly
/// with GNU's exact exit status (`SIGTERM` = 15) and run `kill-emacs-hook`
/// (including an inner `string-match`), both normally and under
/// `(let ((inhibit-quit t)) ...)`.
#[test]
fn batch_sigterm_interrupts_pathological_regex_like_gnu() {
    let neomacs = neomacs_binary();
    let gnu = gnu_binary();
    for inhibit_quit in [false, true] {
        let (gnu_status, gnu_elapsed, gnu_out, gnu_hook) =
            run_regex_batch_with_signal(&gnu, libc::SIGTERM, inhibit_quit);
        let gnu_status = gnu_status.unwrap_or_else(|| {
            panic!("gnu ignored SIGTERM (inhibit_quit={inhibit_quit}); output:\n{gnu_out}")
        });
        assert_eq!(
            gnu_status.code(),
            Some(libc::SIGTERM),
            "gnu unexpected exit status on SIGTERM (inhibit_quit={inhibit_quit}): {gnu_status:?}\n{gnu_out}",
        );
        assert_eq!(
            gnu_hook.as_deref(),
            Some("HOOK-RAN:3"),
            "gnu must run kill-emacs-hook on SIGTERM (inhibit_quit={inhibit_quit}); output:\n{gnu_out}",
        );

        let (neo_status, neo_elapsed, neo_out, neo_hook) =
            run_regex_batch_with_signal(&neomacs, libc::SIGTERM, inhibit_quit);
        let neo_status = neo_status.unwrap_or_else(|| {
            panic!(
                "neomacs ignored SIGTERM during long regexp match \
                 (inhibit_quit={inhibit_quit}, elapsed={neo_elapsed:?}); output:\n{neo_out}"
            )
        });
        assert_eq!(
            neo_status.code(),
            gnu_status.code(),
            "neomacs exit code must match GNU oracle on SIGTERM \
             (inhibit_quit={inhibit_quit}, gnu={gnu_status:?} in {gnu_elapsed:?}, \
             neo={neo_status:?} in {neo_elapsed:?})\n{neo_out}",
        );
        assert_eq!(
            neo_hook, gnu_hook,
            "neomacs kill-emacs-hook must run on SIGTERM and return the true match like GNU oracle \
             (inhibit_quit={inhibit_quit})\n{neo_out}",
        );
    }
}

fn run_regex_tui_with_cg_timing(
    binary: &Path,
    form_expr: &str,
    delay_before_cg: Duration,
    wait_timeout: Duration,
) -> (Option<ExitStatus>, Duration, String) {
    let dir = tempfile::tempdir().expect("create tui probe dir");
    let out_path = dir.path().join("result.txt");
    let elisp = format!(
        r#"(progn
  (defun neomacs-test-long-regex ()
    (interactive)
    (with-temp-file {path:?} (insert "START\n"))
    (let ((res (condition-case err
                   (progn {form_expr})
                 (quit 'QUITTED)
                 (error (list 'ERR err)))))
      (with-temp-file {path:?}
        (insert (format "RESULT:%S\n" res)))
      (kill-emacs 0)))
  (global-set-key (kbd "C-c t") #'neomacs-test-long-regex))"#,
        path = out_path.display().to_string(),
    );

    let (master, slave) = open_pty();
    let mut command = Command::new(binary);
    command
        .env("TERM", "xterm-256color")
        .env("RUST_LOG", "off")
        .args(["-nw", "-Q", "--eval", elisp.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe syscalls before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(slave, libc::TIOCSCTTY, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            for fd in [0, 1, 2] {
                if libc::dup2(slave, fd) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if slave > 2 {
                libc::close(slave);
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn tui editor under pty");
    // SAFETY: parent closes its copy of slave fd.
    unsafe { libc::close(slave) };

    let mut buffer = [0u8; 4096];
    let boot_deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_screen = false;
    let mut quiet_since = None;
    while Instant::now() < boot_deadline {
        // SAFETY: nonblocking read of owned master fd.
        let read = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read > 0 {
            saw_screen = true;
            quiet_since = Some(Instant::now());
        } else if saw_screen
            && quiet_since.is_some_and(|t| t.elapsed() >= Duration::from_millis(150))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // Trigger the interactive command: C-c t
    let trigger = [0x03u8, b't'];
    // SAFETY: valid owned master fd and stack buffer.
    let written = unsafe { libc::write(master, trigger.as_ptr().cast(), trigger.len()) };
    assert_eq!(written as usize, trigger.len(), "failed to write C-c t");

    let start_deadline = Instant::now() + Duration::from_secs(5);
    let mut started = false;
    while Instant::now() < start_deadline {
        let _ = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if out_path.is_file() {
            started = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(started, "interactive regex command never reached START");

    std::thread::sleep(delay_before_cg);
    let sent_at = Instant::now();
    let cg = [0x07u8];
    // SAFETY: valid owned master fd and stack buffer.
    let written = unsafe { libc::write(master, cg.as_ptr().cast(), cg.len()) };
    assert_eq!(written as usize, cg.len(), "failed to write C-g");

    let wait_deadline = sent_at + wait_timeout;
    let mut status = None;
    while Instant::now() < wait_deadline {
        let _ = unsafe { libc::read(master, buffer.as_mut_ptr().cast(), buffer.len()) };
        if let Some(st) = child.try_wait().expect("wait for tui editor") {
            status = Some(st);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let elapsed = sent_at.elapsed();
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // SAFETY: owned master fd.
    unsafe { libc::close(master) };
    let contents = std::fs::read_to_string(&out_path).unwrap_or_default();
    (status, elapsed, contents.trim().to_string())
}

fn run_regex_tui_with_cg(binary: &Path, form_expr: &str) -> (Option<ExitStatus>, Duration, String) {
    let wrapped = format!("(progn {form_expr} 'FINISHED)");
    run_regex_tui_with_cg_timing(
        binary,
        &wrapped,
        Duration::from_millis(200),
        Duration::from_secs(3),
    )
}

/// Interactive TUI `C-g` during an exponential `string-match` or
/// `re-search-forward` must signal `quit` promptly, matching GNU 31.1.
#[test]
fn tui_cg_interrupts_pathological_regex_like_gnu() {
    let neomacs = neomacs_binary();
    let gnu = gnu_binary();
    let cases = [
        (
            "string-match",
            r#"(string-match "\\(\\(?:a\\|a\\)*\\)\\1x" (make-string 60 ?a))"#,
        ),
        (
            "re-search-forward",
            r#"(with-temp-buffer (insert (make-string 60 ?a)) (goto-char (point-min)) (re-search-forward "\\(\\(?:a\\|a\\)*\\)\\1x" nil t))"#,
        ),
    ];
    for (name, form) in cases {
        let (gnu_status, gnu_elapsed, gnu_out) = run_regex_tui_with_cg(&gnu, form);
        let gnu_status =
            gnu_status.unwrap_or_else(|| panic!("gnu ignored C-g in {name} (out={gnu_out:?})"));
        assert_eq!(
            gnu_status.code(),
            Some(0),
            "gnu {name} exit: {gnu_status:?}"
        );
        assert_eq!(gnu_out, "RESULT:QUITTED", "gnu {name} did not quit");

        let (neo_status, neo_elapsed, neo_out) = run_regex_tui_with_cg(&neomacs, form);
        let neo_status = neo_status.unwrap_or_else(|| {
            panic!("neomacs ignored C-g in {name} after {neo_elapsed:?} (out={neo_out:?})")
        });
        assert_eq!(
            neo_status.code(),
            Some(0),
            "neomacs {name} exit: {neo_status:?} (gnu={gnu_elapsed:?}, neo={neo_elapsed:?})",
        );
        assert_eq!(
            neo_out, gnu_out,
            "neomacs {name} must signal quit on C-g like GNU oracle",
        );
    }
}

/// Interactive TUI single `C-g` under `(let ((inhibit-quit t)) ...)` during a
/// bounded backtracking `string-match` must NOT abort the match: both GNU 31.1
/// and Neomacs must finish the match (`22`) and record `quit-flag = t`.
#[test]
fn tui_cg_under_inhibit_quit_continues_regex_like_gnu() {
    let neomacs = neomacs_binary();
    let gnu = gnu_binary();
    let form = r#"(let ((inhibit-quit t))
  (let* ((m (string-match "\\(\\(?:a\\|a\\)*\\)\\1x\\|z" (concat (make-string 22 ?a) "z")))
         (qf quit-flag))
    (setq quit-flag nil)
    (list 'COMPLETED m qf)))"#;

    let (gnu_status, gnu_elapsed, gnu_out) = run_regex_tui_with_cg_timing(
        &gnu,
        form,
        Duration::from_millis(100),
        Duration::from_secs(5),
    );
    let gnu_status =
        gnu_status.unwrap_or_else(|| panic!("gnu timed out under inhibit-quit (out={gnu_out:?})"));
    assert_eq!(gnu_status.code(), Some(0), "gnu exit: {gnu_status:?}");
    assert_eq!(
        gnu_out, "RESULT:(COMPLETED 22 t)",
        "gnu must complete regex under inhibit-quit with quit-flag set",
    );

    let (neo_status, neo_elapsed, neo_out) = run_regex_tui_with_cg_timing(
        &neomacs,
        form,
        Duration::from_millis(100),
        Duration::from_secs(5),
    );
    let neo_status = neo_status.unwrap_or_else(|| {
        panic!("neomacs timed out under inhibit-quit after {neo_elapsed:?} (out={neo_out:?})")
    });
    assert_eq!(
        neo_status.code(),
        Some(0),
        "neomacs exit: {neo_status:?} (gnu={gnu_elapsed:?}, neo={neo_elapsed:?})",
    );
    assert_eq!(
        neo_out, gnu_out,
        "neomacs single C-g under inhibit-quit must complete regex like GNU oracle",
    );
}
