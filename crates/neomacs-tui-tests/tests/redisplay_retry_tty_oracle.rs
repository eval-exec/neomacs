#![cfg(unix)]
//! GNU oracle for `-nw` (TTY) `redisplay_internal` retry semantics:
//!
//! - Fresh TTY frame first display runs `pre-redisplay-function` once (no GTK
//!   toolbar/scrollbar realization).
//! - Mid-pass `(redraw-frame)` on the single-window fast path retries once via
//!   `src/xdisp.c:18054-18067` (`count=2`).
//! - Creating a second non-top TTY frame mid-pass (`make-frame` + restoring the
//!   selected frame) does NOT raise cause 52 (`windows_or_buffers_changed = 52`
//!   -> `t`) because GNU `frame_redisplay_p` (`src/frame.c:452-491`) counts
//!   only each terminal's top frame.

use std::path::PathBuf;
use std::time::Duration;

use neomacs_tui_tests::{TuiLaunch, TuiProcessOutcome, TuiSession, TuiTerminalConfig};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t -*-
(let ((out (getenv "NEOMACS_TTY_RETRY_ORACLE_OUT"))
      (res nil))
  ;; 1. Fresh TTY first display vs second display.
  (let ((n 0))
    (setq pre-redisplay-function (lambda (_w) (setq n (1+ n))))
    (redisplay t)
    (let ((first n))
      (setq n 0)
      (redisplay t)
      (setq pre-redisplay-function nil)
      (push (format "tty-first-display %S" (list :first first :second n)) res)))

  ;; 2. Mid-pass (redraw-frame) inside window-scroll-functions on single-window fast path.
  (let ((did nil) (n 0))
    (erase-buffer)
    (dotimes (i 60) (insert (format "line %d\n" i)))
    (goto-char (point-min))
    (redisplay t)
    (let ((hook (lambda (_w _s)
                  (unless did
                    (setq did t)
                    (redraw-frame)))))
      (add-hook 'window-scroll-functions hook)
      (goto-char (point-max))
      (setq pre-redisplay-function (lambda (_w) (setq n (1+ n))))
      (redisplay t)
      (setq pre-redisplay-function nil)
      (remove-hook 'window-scroll-functions hook)
      (push (format "tty-redraw-in-scroll %S" (list :count n)) res)))

  ;; 3. Mid-pass make-frame on TTY inside window-configuration-change-hook:
  ;;    a second non-top TTY frame must not trigger cause-52 (`t`) all-windows retry.
  (let* ((f1 (selected-frame))
         (_w2 (split-window))
         (did nil)
         (args nil)
         (f2 nil)
         (hook (lambda ()
                 (unless did
                   (setq did t)
                   (setq f2 (make-frame))
                   (select-frame f1)))))
    (add-hook 'window-configuration-change-hook hook)
    (setq pre-redisplay-function (lambda (w) (push (if (eq w t) 'all 'scoped) args)))
    (redisplay t)
    (setq pre-redisplay-function nil)
    (remove-hook 'window-configuration-change-hook hook)
    (when f2 (delete-frame f2))
    (delete-other-windows)
    (push (format "tty-make-frame-no-cause52 %S"
                  (list :saw-all-on-retry (and (> (length args) 1) (eq (car args) 'all))
                        :top-is-f1 (eq (selected-frame) f1)))
          res))

  (with-temp-file out
    (insert (mapconcat #'identity (nreverse res) "\n") "\n")))
(kill-emacs 0)
"##;

fn run_probe(
    name: &str,
    program: PathBuf,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-tty-retry-oracle-");
    let script = home.path().join("tty-retry-oracle.el");
    std::fs::write(&script, PROBE_EL).expect("write probe");
    let out = home.path().join("tty-retry-oracle.out");
    let eval_arg = format!("(load {:?} nil t)", script.to_string_lossy());
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    for arg in extra_args {
        launch = launch.arg(*arg);
    }
    launch = launch
        .arg("--eval")
        .arg(&eval_arg)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("NEOMACS_TTY_RETRY_ORACLE_OUT", &out);
    for (k, v) in extra_env {
        launch = launch.env(*k, *v);
    }
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 24, 80),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} did not finish the probe; grid:\n{}",
        session.text_grid().join("\n")
    );
    std::fs::read_to_string(&out).unwrap_or_else(|error| panic!("{name} wrote no output: {error}"))
}

#[test]
fn tty_redisplay_retry_matches_gnu() {
    let gnu = run_probe(
        "GNU",
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        &[
            "-no-comp-spawn",
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        ],
        &[],
    );
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "neomacs binary not found at {}",
        program.display()
    );
    for (label, extra_env) in [
        ("legacy", &[][..]),
        ("gnu-hooks", &[("NEOMACS_REDISPLAY_GNU_HOOKS", "1")][..]),
    ] {
        let neo = run_probe(label, program.clone(), &[], extra_env);
        assert_eq!(
            neo, gnu,
            "TTY redisplay retry ({label}) diverged from GNU 31.1:\nGNU:\n{gnu}\nNeomacs ({label}):\n{neo}"
        );
    }
}
