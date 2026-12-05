#![cfg(unix)]
//! Live attested GNU 31.1 oracle for deferred TTY bar-line resizes.
//!
//! GNU Emacs 31.1 (`a360712c9d`):
//! - `set_menu_bar_lines` (`src/frame.c:222-261`) and `set_tab_bar_lines`
//!   (`src/frame.c:266-282`) call `change_frame_size(f, ..., delay = true, false)`
//!   on TTY frames, deferring root-window resize until `do_pending_window_change`
//!   runs at the start of `redisplay_internal` (`src/xdisp.c:17485`) or inside
//!   interactive `message3_nolog` (`src/xdisp.c:12681`).
//! - `Fframe_parameters` (`src/frame.c:4141-4143`) reports `f->new_height` while
//!   `f->new_size_p` is pending, whereas `frame-text-lines`, `window-total-height`,
//!   `window-edges`, and `window-pixel-edges` retain pre-resize geometry until
//!   `do_pending_window_change` runs.
//! - On TTY frames, `set_menu_bar_lines` clamps positive counts to 1 (Bug#77015).

use neomacs_tui_tests::{
    TuiLaunch, TuiProcessOutcome, TuiSession, TuiTempDirectory, TuiTerminalConfig,
};
use std::{path::PathBuf, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(defvar dbr-log nil)
(defvar dbr-size-changes 0)

(defun dbr-snap (label)
  (let ((w (selected-window))
        (m (minibuffer-window)))
    (list label
          :mb (frame-parameter nil 'menu-bar-lines)
          :tb (frame-parameter nil 'tab-bar-lines)
          :fh (frame-height)
          :ftl (frame-text-lines)
          :fph (frame-pixel-height)
          :fparam-h (frame-parameter nil 'height)
          :w-h (window-total-height w)
          :w-edges (window-edges w)
          :w-px (window-pixel-edges w)
          :m-edges (window-edges m)
          :sc dbr-size-changes)))

(defun dbr-split-snap (label w0 w1 include-children)
  (let ((root (frame-root-window)))
    (list label
          :root (list (window-total-height root) (window-edges root))
          :sum (+ (window-total-height w0) (window-total-height w1))
          :children (when include-children
                      (list (list (window-total-height w0) (window-edges w0))
                            (list (window-total-height w1) (window-edges w1))))
          :sc dbr-size-changes)))

(defun dbr-main ()
  (condition-case err
      (progn
        (delete-other-windows)
        (setq window-size-change-functions
              (list (lambda (_f) (setq dbr-size-changes (1+ dbr-size-changes)))))
        (redisplay t)
        (setq dbr-size-changes 0)
        (push (dbr-snap 'baseline) dbr-log)

        ;; 1. (menu-bar-mode -1): deferred until (redisplay t).
        (menu-bar-mode -1)
        (push (dbr-snap 'mb-off-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'mb-off-post) dbr-log)

        ;; 2. (menu-bar-mode 1): deferred until (redisplay t).
        (setq dbr-size-changes 0)
        (menu-bar-mode 1)
        (push (dbr-snap 'mb-on-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'mb-on-post) dbr-log)

        ;; 3. TTY menu-bar-lines clamps positive integers to 1 (no resize queued).
        (setq dbr-size-changes 0)
        (set-frame-parameter nil 'menu-bar-lines 2)
        (push (dbr-snap 'mb-2-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'mb-2-post) dbr-log)

        ;; 4. (tab-bar-mode 1) and (tab-bar-mode -1): deferred until (redisplay t).
        (set-frame-parameter nil 'menu-bar-lines 0)
        (redisplay t)
        (setq dbr-size-changes 0)
        (tab-bar-mode 1)
        (push (dbr-snap 'tb-on-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'tb-on-post) dbr-log)

        (setq dbr-size-changes 0)
        (tab-bar-mode -1)
        (push (dbr-snap 'tb-off-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'tb-off-post) dbr-log)

        ;; 5. Direct tab-bar-lines = 2 then 0: deferred until (redisplay t).
        (setq dbr-size-changes 0)
        (set-frame-parameter nil 'tab-bar-lines 2)
        (push (dbr-snap 'tb-2-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'tb-2-post) dbr-log)

        (setq dbr-size-changes 0)
        (set-frame-parameter nil 'tab-bar-lines 0)
        (push (dbr-snap 'tb-0-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'tb-0-post) dbr-log)

        ;; 6. Interactive `message' flushes pending resize via do_pending_window_change,
        ;;    while window-size-change-functions still waits for redisplay.
        (setq dbr-size-changes 0)
        (set-frame-parameter nil 'menu-bar-lines 1)
        (push (dbr-snap 'msg-before) dbr-log)
        (message "flush-pending-resize")
        (push (dbr-snap 'msg-after) dbr-log)
        (redisplay t)
        (push (dbr-snap 'msg-post-redisp) dbr-log)

        ;; 7. Toggle off then back on before redisplay: net no-op on redisplay.
        (setq dbr-size-changes 0)
        (menu-bar-mode -1)
        (menu-bar-mode 1)
        (push (dbr-snap 'cancel-pre) dbr-log)
        (redisplay t)
        (push (dbr-snap 'cancel-post) dbr-log)

        ;; 8. Split before redisplay splits the pre-resize 38-line root 19/19;
        ;;    redisplay then expands the combined root to 39 lines (exact child
        ;;    odd-remainder assignment is a separate known difference noted in
        ;;    `gnu_redisplay_mutation_oracle.rs`).
        (setq dbr-size-changes 0)
        (menu-bar-mode -1)
        (let* ((w0 (selected-window))
               (w1 (split-window-below)))
          (push (dbr-split-snap 'split-pre w0 w1 t) dbr-log)
          (redisplay t)
          (push (dbr-split-snap 'split-post w0 w1 nil) dbr-log))

        (with-temp-file (getenv "DBR_OUT")
          (dolist (row (nreverse dbr-log))
            (prin1 row (current-buffer))
            (insert "\n"))))
    (error
     (with-temp-file (getenv "DBR_OUT")
       (insert "ERROR: " (prin1-to-string err) "\n"))))
  (kill-emacs 0))

(setq inhibit-startup-screen t
      initial-scratch-message nil
      native-comp-jit-compilation nil
      native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)
(run-with-timer 0.05 nil #'dbr-main)
"##;

fn run_probe(name: &str, binary: PathBuf, gnu: bool, hooks_policy: &str) -> String {
    let dir = TuiTempDirectory::new("tty-deferred-bar-resize-");
    let script = dir.path().join("probe.el");
    let out = dir.path().join("out.el");
    std::fs::write(&script, PROBE_EL).expect("write deferred bar resize probe");
    let mut launch = TuiLaunch::new(binary.as_os_str()).arg("-nw").arg("-Q");
    if gnu {
        launch = launch.arg("-no-comp-spawn").arg(
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        );
    } else {
        launch = launch.env("NEOMACS_REDISPLAY_GNU_HOOKS", hooks_policy);
    }
    launch = launch
        .arg("-l")
        .arg(&script)
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path())
        .env("DBR_OUT", &out);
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
fn tty_menu_bar_and_tab_bar_resizes_defer_until_redisplay_like_gnu() {
    let gnu = run_probe(
        "GNU",
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        true,
        "on",
    );
    let neo_default = run_probe(
        "Neomacs-default",
        neomacs_tui_tests::neomacs_binary(),
        false,
        "off",
    );
    assert_eq!(
        neo_default, gnu,
        "TTY deferred bar-line resize mismatch (default hooks policy)\nGNU:\n{gnu}\nNEO:\n{neo_default}"
    );
    let neo_gnu_hooks = run_probe(
        "Neomacs-gnu-hooks",
        neomacs_tui_tests::neomacs_binary(),
        false,
        "on",
    );
    assert_eq!(
        neo_gnu_hooks, gnu,
        "TTY deferred bar-line resize mismatch (gnu hooks policy)\nGNU:\n{gnu}\nNEO:\n{neo_gnu_hooks}"
    );
}
