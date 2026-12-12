#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(unix)]
//! Attested live GNU 31.1 oracle for odd-remainder distribution when growing
//! and shrinking 2- and 3-window vertical splits on TTY frames via both
//! deferred bar-line resizes (`menu-bar-mode` / `tab-bar-mode`) and explicit
//! frame resizes (`set-frame-height`).
//!
//! GNU Emacs 31.1 (`a360712c9d`): `resize_frame_windows` (`src/window.c:5046`)
//! delegates to `window--resize-root-window` -> `window--resize-child-windows`
//! (`lisp/window.el:3101-3284`), which steps by `char-size` and scores each
//! eligible child by `(new_pixel / parent_total) - normal_size`, scanning from
//! LAST child to FIRST child so ties break toward the bottom/right child for
//! both growth and shrinkage.

use neomacs_tui_tests::{
    TuiLaunch, TuiProcessOutcome, TuiSession, TuiTempDirectory, TuiTerminalConfig,
};
use std::{path::PathBuf, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(defvar wrr-log nil)

(defun wrr-snap (label wins)
  (push (list label
              :root (window-total-height (frame-root-window))
              :h (mapcar #'window-total-height wins)
              :e (mapcar #'window-edges wins)
              :n (mapcar (lambda (w) (round (* 1000 (window-normal-size w)))) wins))
        wrr-log))

(defun wrr-main ()
  (condition-case err
      (progn
        ;; 1. 2-window vertical split + deferred bar resize (+1, -1, -1, +1)
        (delete-other-windows)
        (menu-bar-mode 1)
        (tab-bar-mode -1)
        (redisplay t)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (ws (list w0 w1)))
          (redisplay t)
          (wrr-snap 'v2-bar-init ws)
          (menu-bar-mode -1) (redisplay t) (wrr-snap 'v2-bar-grow1 ws)
          (menu-bar-mode 1)  (redisplay t) (wrr-snap 'v2-bar-shrink1 ws)
          (tab-bar-mode 1)   (redisplay t) (wrr-snap 'v2-bar-shrink1b ws)
          (tab-bar-mode -1)  (redisplay t) (wrr-snap 'v2-bar-grow1b ws))

        ;; 2. 2-window vertical split + set-frame-height odd deltas
        (delete-other-windows)
        (menu-bar-mode -1)
        (tab-bar-mode -1)
        (redisplay t)
        (set-frame-height nil 39)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (ws (list w0 w1)))
          (redisplay t)
          (wrr-snap 'v2-fh-38 ws)
          (set-frame-height nil 40) (wrr-snap 'v2-fh-39 ws)
          (set-frame-height nil 42) (wrr-snap 'v2-fh-41 ws)
          (set-frame-height nil 41) (wrr-snap 'v2-fh-40 ws)
          (set-frame-height nil 38) (wrr-snap 'v2-fh-37 ws)
          (set-frame-height nil 35) (wrr-snap 'v2-fh-34 ws))

        ;; 3. 3-window unbalanced split (0.25 / 0.25 / 0.50) + bar & frame resize
        (delete-other-windows)
        (menu-bar-mode 1)
        (tab-bar-mode -1)
        (redisplay t)
        (set-frame-height nil 39)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (w2 (split-window-below))
               (ws (list w0 w2 w1)))
          (redisplay t)
          (wrr-snap 'v3-split-init ws)
          (menu-bar-mode -1) (redisplay t) (wrr-snap 'v3-split-bar-grow1 ws)
          (menu-bar-mode 1)  (redisplay t) (wrr-snap 'v3-split-bar-shrink1 ws)
          (set-frame-height nil 42) (wrr-snap 'v3-split-fh-grow3 ws)
          (set-frame-height nil 37) (wrr-snap 'v3-split-fh-shrink5 ws))

        ;; 4. 3-window balanced split + bar & frame resize odd deltas
        (delete-other-windows)
        (menu-bar-mode 1)
        (tab-bar-mode -1)
        (redisplay t)
        (set-frame-height nil 39)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (w2 (split-window-below))
               (ws (list w0 w2 w1)))
          (balance-windows)
          (redisplay t)
          (wrr-snap 'v3-bal-init ws)
          (menu-bar-mode -1) (redisplay t) (wrr-snap 'v3-bal-bar-grow1 ws)
          (menu-bar-mode 1)  (redisplay t) (wrr-snap 'v3-bal-bar-shrink1 ws)
          (set-frame-height nil 40) (wrr-snap 'v3-bal-fh-39 ws)
          (set-frame-height nil 41) (wrr-snap 'v3-bal-fh-40 ws)
          (set-frame-height nil 42) (wrr-snap 'v3-bal-fh-41 ws)
          (set-frame-height nil 41) (wrr-snap 'v3-bal-fh-40b ws)
          (set-frame-height nil 40) (wrr-snap 'v3-bal-fh-39b ws)
          (set-frame-height nil 39) (wrr-snap 'v3-bal-fh-38b ws)
          (set-frame-height nil 38) (wrr-snap 'v3-bal-fh-37 ws)
          (set-frame-height nil 35) (wrr-snap 'v3-bal-fh-34 ws))

        (with-temp-file (getenv "WRR_OUT")
          (dolist (row (nreverse wrr-log))
            (prin1 row (current-buffer))
            (insert "\n"))))
    (error
     (with-temp-file (getenv "WRR_OUT")
       (insert "ERROR: " (prin1-to-string err) "\n"))))
  (kill-emacs 0))

(setq inhibit-startup-screen t
      initial-scratch-message nil
      native-comp-jit-compilation nil
      native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)
(run-with-timer 0.05 nil #'wrr-main)
"##;

fn run_probe(dir: &TuiTempDirectory, name: &str, binary: PathBuf, gnu: bool) -> String {
    let script = dir.path().join("probe.el");
    let out = dir.path().join("out.el");
    std::fs::write(&script, PROBE_EL).expect("write resize remainder probe");
    let mut launch = TuiLaunch::new(binary.as_os_str()).arg("-nw").arg("-Q");
    if gnu {
        launch = launch.arg("-no-comp-spawn").arg(
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        );
    }
    launch = launch
        .arg("-l")
        .arg(&script)
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path())
        .env("WRR_OUT", &out);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 40, 120),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(25)),
        TuiProcessOutcome::Exited
    );
    std::fs::read_to_string(&out).expect("probe wrote output")
}

#[test]
fn tty_vertical_split_odd_remainder_matches_gnu_for_2_and_3_windows() {
    let gnu_dir = TuiTempDirectory::new("tty-window-resize-remainder-");
    let neo_dir = TuiTempDirectory::new("tty-window-resize-remainder-");
    let gnu = run_probe(
        &gnu_dir,
        "GNU",
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        true,
    );
    let neo = run_probe(
        &neo_dir,
        "Neomacs",
        neomacs_tui_tests::neomacs_binary(),
        false,
    );
    assert_eq!(
        neo, gnu,
        "TTY vertical split odd-remainder distribution mismatch\nGNU:\n{gnu}\nNEO:\n{neo}"
    );
}
