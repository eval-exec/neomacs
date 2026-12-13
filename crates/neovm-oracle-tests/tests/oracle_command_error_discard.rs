//! `command-error-default-function` discards queued input before reporting.
//!
//! GNU Emacs 31.1, keyboard.c:1093-1103: the live branch clears the echo
//! area, terminates a pending `*Messages*` fragment, then either dings (a
//! `minibuffer-quit`) or calls `Fdiscard_input` and `bitch_at_user` before
//! `print_error_message`. `Fdiscard_input` (keyboard.c:12405-12425) drops
//! `unread-command-events` and the keyboard buffer, so a key already queued
//! when a command signals must never run afterwards.
//!
//! The row drives a real `-Q -nw` editor through a test-owned terminal:
//! F9 signals an unhandled error while F10 and a 1 s timer are both queued.
//! GNU drops F10 and the timer's marker is written; an editor that keeps F10
//! runs it instead. The script writes the marker to `NEOVM_DISCARD_OUT`.
#![cfg(unix)]

use crate::common;
use neomacs_test_env::{CanonicalEnvironment, CanonicalPin, CanonicalProfile};
use std::{
    fs,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

#[path = "../src/tty_test_terminal.rs"]
mod tty_test_terminal;
use tty_test_terminal::TestTerminal;

const SCRIPT: &str = r#";;; -*- lexical-binding: t; -*-
(let ((out (getenv "NEOVM_DISCARD_OUT")))
  (global-set-key [f9] (lambda () (interactive) (signal 'error "boom")))
  (global-set-key [f10] (lambda () (interactive)
                          (with-temp-file (concat out ".f10") (insert "f10\n"))
                          (kill-emacs 0)))
  (run-with-timer 1.0 nil (lambda ()
                            (with-temp-file (concat out ".alive") (insert "alive\n"))
                            (kill-emacs 0)))
  (setq unread-command-events (list 'f9 'f10)))
"#;

/// Run the probe. `out` is `NEOVM_DISCARD_OUT` without the `.f10`/`.alive`
/// suffix. Returns the timer marker and whether the `f10` marker exists.
///
/// The caller passes paths it joined with literals under a TestScratchDir.
/// A `format!` join inside this function makes the scratch guard drop that
/// proof and reject the call.
fn run_discard_probe(
    script: &Path,
    out: &Path,
    home: &Path,
    tmpdir: &Path,
    binary: &Path,
) -> (String, bool) {
    fs::write(script, SCRIPT).expect("write discard probe");
    let f10 = format!("{}.f10", out.display());
    let alive = format!("{}.alive", out.display());
    let _ = fs::remove_file(&f10);
    let _ = fs::remove_file(&alive);
    fs::create_dir_all(home).expect("home");
    fs::create_dir_all(tmpdir).expect("tmp");
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        home,
        tmpdir,
        common::oracle_sandbox::project_root(),
    )
    .expect("a canonical environment for the live terminal editor");
    let terminal = TestTerminal::with_size(12, 24);
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&terminal.name)
        .expect("open terminal slave");
    let mut command = environment.command(binary);
    command
        .args(["-Q", "-nw", "-l"])
        .arg(script)
        .override_pin(CanonicalPin::Term, "screen-256color")
        .env("NEOVM_DISCARD_OUT", out)
        .env("EMACSNATIVELOADPATH", "/dev/null")
        .env_remove("RUST_LOG")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::from(slave.try_clone().expect("clone slave")))
        .stdout(Stdio::from(slave.try_clone().expect("clone slave")))
        .stderr(Stdio::from(slave))
        .new_session_with_controlling_tty();
    let mut child = command.spawn().expect("spawn -nw editor");
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll editor") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{}: did not exit within 30s", binary.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let screen = String::from_utf8_lossy(&terminal.finish_with_output()).into_owned();
    assert!(
        status.success(),
        "{} exited {status}\n{screen}",
        binary.display()
    );
    let f10_ran = fs::read_to_string(&f10).is_ok();
    let marker = fs::read_to_string(&alive).unwrap_or_else(|error| {
        panic!(
            "{}: timer marker missing: {error}\nprobe output: {screen}",
            binary.display()
        )
    });
    (marker, f10_ran)
}

#[test]
fn default_command_error_discards_queued_input() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("command-error-discard").expect("discard scratch");
    let neo_dir = scratch.path().join("neo");
    fs::create_dir_all(&neo_dir).expect("neo dir");
    let neomacs = common::neomacs_binary_path();
    let (neo, neo_f10) = run_discard_probe(
        &neo_dir.join("probe.el"),
        &neo_dir.join("probe.out"),
        &neo_dir.join("home"),
        &neo_dir.join("tmp"),
        Path::new(&neomacs),
    );
    assert_eq!(
        neo, "alive\n",
        "Neomacs did not keep running after the error"
    );
    assert!(!neo_f10, "Neomacs ran the F10 queued before the error");
    if !common::oracle_mode_runs_live_gnu() {
        return;
    }
    let gnu_dir = scratch.path().join("gnu");
    fs::create_dir_all(&gnu_dir).expect("gnu dir");
    let (gnu, gnu_f10) = run_discard_probe(
        &gnu_dir.join("probe.el"),
        &gnu_dir.join("probe.out"),
        &gnu_dir.join("home"),
        &gnu_dir.join("tmp"),
        &common::oracle_emacs_path(),
    );
    assert_eq!(gnu, "alive\n", "GNU did not keep running after the error");
    assert!(!gnu_f10, "GNU ran the F10 queued before the error");
    assert_eq!(
        neo, gnu,
        "discard-input parity after a default error report"
    );
}
