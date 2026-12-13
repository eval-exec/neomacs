#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(unix)]
//! Live GNU Emacs 31.1 oracle for `Fredisplay` -> `swallow_events (true)`
//! (`src/dispnew.c:7021-7034`, `src/keyboard.c:4675-4686`, `:8049-8063`,
//! `:3637-3714`).
//!
//! Each case disables unrelated `-Q` background timers so only the explicit
//! deterministic test timer can fire, then compares the timer side effect,
//! `pre-redisplay-function` pass trace, and `(redisplay)` return value against
//! live GNU Emacs 31.1.

use std::path::PathBuf;
use std::time::Duration;

use neomacs_tui_tests::{TuiLaunch, TuiProcessOutcome, TuiSession, TuiTerminalConfig};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t initial-scratch-message nil
      native-comp-jit-compilation nil native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t resize-mini-windows nil)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(when (fboundp 'show-paren-mode) (show-paren-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))

(defvar se-log nil)
(defvar se-recording nil)

(defun se-note (entry)
  (when se-recording
    (push entry se-log)))

(defun se-main ()
  (let ((case-name (getenv "SE_CASE"))
        (out (getenv "SE_OUT"))
        (ready (getenv "SE_READY"))
        (sent (getenv "SE_SENT")))
    (condition-case err
        (progn
          (dolist (tm (copy-sequence timer-idle-list)) (cancel-timer tm))
          (dolist (tm (copy-sequence timer-list)) (cancel-timer tm))
          (delete-other-windows)
          (switch-to-buffer (get-buffer-create "swallow-events-probe"))
          (erase-buffer)
          (fundamental-mode)
          (insert "hello\n")
          (setq-local mode-line-format nil header-line-format nil tab-line-format nil)
          ;; Cancel any undo-auto--boundary-timer created by `(insert ...)'.
          (dolist (tm (copy-sequence timer-list)) (cancel-timer tm))
          (setq pre-redisplay-function
                (lambda (windows)
                  (se-note (list 'pre windows))))
          (redisplay t)
          (redisplay t)
          (setq se-log nil se-recording t)
          (cond
           ((equal case-name "non-idle-force-t")
            (run-with-timer 0 nil
                            (lambda ()
                              (se-note 'timer-fired)
                              (force-mode-line-update t)))
            (let ((ret (redisplay t)))
              (se-note (list 'ret ret))))
           ((equal case-name "non-idle-force-nil")
            (run-with-timer 0 nil
                            (lambda ()
                              (se-note 'timer-fired)
                              (force-mode-line-update t)))
            (let ((ret (redisplay)))
              (se-note (list 'ret ret))))
           ((equal case-name "non-idle-no-dirty-force-nil")
            (run-with-timer 0 nil
                            (lambda ()
                              (se-note 'timer-fired)))
            (let ((ret (redisplay)))
              (se-note (list 'ret ret))))
           ((equal case-name "idle-force-t")
            (run-with-idle-timer 0 nil
                                 (lambda ()
                                   (se-note 'idle-timer-fired)
                                   (force-mode-line-update t)))
            (let ((ret (redisplay t)))
              (se-note (list 'ret ret))))
           ((equal case-name "pty-input-pending")
            (with-temp-file ready (insert "ready\n"))
            (let ((deadline (+ (float-time) 10.0)))
              (while (and (not (file-exists-p sent)) (< (float-time) deadline))
                (let ((tick (+ (float-time) 0.005)))
                  (while (< (float-time) tick)))))
            (let ((deadline (+ (float-time) 5.0)))
              (while (and (not (input-pending-p)) (< (float-time) deadline))
                (let ((tick (+ (float-time) 0.005)))
                  (while (< (float-time) tick)))))
            (se-note (list 'before-pending (input-pending-p)))
            (run-with-timer 0 nil
                            (lambda ()
                              (se-note 'timer-fired)
                              (force-mode-line-update t)))
            (let ((ret (redisplay t)))
              (se-note (list 'ret ret (input-pending-p)))))
           ((equal case-name "unread-command-events")
            (let ((unread-command-events (list ?a)))
              (run-with-timer 0 nil
                              (lambda ()
                                (se-note 'timer-fired)
                                (force-mode-line-update t)))
              (let ((ret (redisplay t)))
                (se-note (list 'ret ret (input-pending-p))))))
           ((equal case-name "quit-flag")
            (let ((inhibit-quit t))
              (setq quit-flag t)
              (run-with-timer 0 nil
                              (lambda ()
                                (se-note 'timer-fired)
                                (force-mode-line-update t)))
              (let ((ret (redisplay t)))
                (se-note (list 'ret ret quit-flag)))
              (setq quit-flag nil)))
           ((equal case-name "executing-kbd-macro")
            (let ((executing-kbd-macro [?a]))
              (run-with-timer 0 nil
                              (lambda ()
                                (se-note 'timer-fired)
                                (force-mode-line-update t)))
              (let ((ret (redisplay t)))
                (se-note (list 'ret ret)))))
           ((equal case-name "green-worker-thread")
            ;; Omit `(force-mode-line-update t)` here because Neomacs's TTY
            ;; frontend intentionally returns `Busy` off Main's display OS
            ;; thread (C4b-redisplay R4 review S1, `frame_layout.rs:312-320`),
            ;; which leaves dirty marks for Main's next redisplay. Both GNU and
            ;; Neomacs still run the timer on the worker and run both the
            ;; `swallow_events (true)` pass and the `Fredisplay` pass.
            (setq pre-redisplay-function
                  (lambda (windows)
                    (se-note (list 'pre windows
                                   (if (eq (current-thread) main-thread) 'main 'worker)))))
            (run-with-timer 0 nil
                            (lambda ()
                              (se-note (list 'timer-on
                                             (if (eq (current-thread) main-thread) 'main 'worker)))))
            (let* ((th (make-thread (lambda () (redisplay t))))
                   (ret (thread-join th)))
              (se-note (list 'ret ret))))
           ((equal case-name "timer-throws")
            (run-with-timer 0 nil
                            (lambda ()
                              (se-note 'before-throw)
                              (throw 'se-throw-tag 'thrown-val)))
            (let ((caught (catch 'se-throw-tag
                            (redisplay t))))
              (se-note (list 'ret caught))))
           ((equal case-name "self-rearming-timer")
            (setq pre-redisplay-function nil)
            (let ((max-lisp-eval-depth 120)
                  (count 0)
                  (rearm nil))
              (setq rearm
                    (lambda ()
                      (setq count (1+ count))
                      (when (< count 300)
                        (run-with-timer 0 nil rearm)
                        (redisplay t))))
              (run-with-timer 0 nil rearm)
              (let* ((ret (redisplay t))
                     (msgs (with-current-buffer "*Messages*" (buffer-string))))
                (dolist (tm (copy-sequence timer-list)) (cancel-timer tm))
                (se-note (list 'ret ret
                               'nested (> count 1)
                               'stopped-before-cap (< count 300)
                               'depth-error (and (string-match-p "max-lisp-eval-depth" msgs) t)
                               'timer-error (and (string-match-p "Error running timer" msgs) t))))))
           ((equal case-name "delete-frame-noelisp")
            (setq se-recording nil)
            (let* ((f (make-frame))
                   (hook-log nil)
                   (delete-frame-functions
                    (list (lambda (dead)
                            (push (list (eq dead f) (frame-live-p dead)) hook-log)))))
              (dolist (tm (copy-sequence timer-list)) (cancel-timer tm))
              (dolist (tm (copy-sequence timer-idle-list)) (cancel-timer tm))
              (redisplay t)
              (setq se-log nil se-recording t)
              (delete-frame f 'noelisp)
              (se-note (list 'before-redisplay hook-log))
              (let ((ret (redisplay)))
                (se-note (list 'after-redisplay hook-log))
                (se-note (list 'ret ret)))))
           ((equal case-name "idle-not-idle-command")
            (local-set-key
             (kbd "z")
             (lambda ()
               (interactive)
               (condition-case err
                   (progn
                     (dolist (tm (copy-sequence timer-idle-list)) (cancel-timer tm))
                     (dolist (tm (copy-sequence timer-list)) (cancel-timer tm))
                     (setq se-log nil se-recording t)
                     (se-note (list 'idle-before (not (null (current-idle-time)))))
                     (run-with-idle-timer 0 nil
                                          (lambda ()
                                            (se-note 'idle-timer-fired)
                                            (force-mode-line-update t)))
                     (let ((ret (redisplay)))
                       (se-note (list 'ret ret (not (null (current-idle-time))))))
                     (setq se-recording nil)
                     (with-temp-file out
                       (let ((print-length nil) (print-level nil))
                         (prin1 (nreverse se-log) (current-buffer))
                         (insert "\n"))))
                 (error
                  (setq se-recording nil)
                  (with-temp-file out
                    (insert "ERROR: " (prin1-to-string err) "\n"))))
               (kill-emacs 0)))
            (setq se-recording nil)
            (with-temp-file ready (insert "ready\n")))
           (t (error "Unknown swallow-events scenario %S" case-name)))
          (unless (equal case-name "idle-not-idle-command")
            (setq se-recording nil)
            (with-temp-file out
              (let ((print-length nil) (print-level nil))
                (prin1 (nreverse se-log) (current-buffer))
                (insert "\n")))))
      (error
       (setq se-recording nil)
       (with-temp-file out
         (insert "ERROR: " (prin1-to-string err) "\n"))))
    (unless (equal case-name "idle-not-idle-command")
      (kill-emacs 0))))

(run-with-timer 0.1 nil #'se-main)
"##;

fn run_probe(
    name: &str,
    program: PathBuf,
    scenario: &str,
    gnu: bool,
    send_pty_key: Option<&[u8]>,
) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-swallow-events-oracle-");
    let script = home.path().join("swallow-events.el");
    let out = home.path().join("swallow-events.out");
    let ready = home.path().join("ready");
    let sent = home.path().join("sent");
    std::fs::write(&script, PROBE_EL).expect("write swallow-events oracle");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    if gnu {
        launch = launch.arg("-no-comp-spawn").arg(
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        );
    }
    launch = launch
        .arg("--load")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("SE_CASE", scenario)
        .env("SE_OUT", &out)
        .env("SE_READY", &ready)
        .env("SE_SENT", &sent);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 24, 80),
    );
    if let Some(bytes) = send_pty_key {
        session.read_until(Duration::from_secs(20), |_| ready.exists());
        assert!(
            ready.exists(),
            "{name} {scenario} never signaled readiness; grid:\n{}",
            session.text_grid().join("\n")
        );
        session.send(bytes);
        std::fs::write(&sent, "done\n").expect("write sent handshake");
    }
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} {scenario} did not finish; grid:\n{}",
        session.text_grid().join("\n")
    );
    let result = std::fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("{name} {scenario} wrote no trace: {error}"));
    assert!(
        !result.starts_with("ERROR:") && result.contains("(ret "),
        "{name} {scenario} produced invalid trace: {result}"
    );
    result
}

fn assert_swallow_events_matches_gnu(scenario: &str, send_pty_key: Option<&[u8]>) {
    let gnu = run_probe(
        "GNU",
        neomacs_tui_tests::oracle::gnu_oracle_program(),
        scenario,
        true,
        send_pty_key,
    );
    let neo = run_probe(
        "Neomacs",
        neomacs_tui_tests::neomacs_binary(),
        scenario,
        false,
        send_pty_key,
    );
    assert_eq!(
        neo, gnu,
        "{scenario} swallow_events/redisplay trace differs\nGNU:\n{gnu}\nNeomacs:\n{neo}"
    );
}

#[test]
fn non_idle_timer_force_t_matches_gnu() {
    assert_swallow_events_matches_gnu("non-idle-force-t", None);
}

#[test]
fn non_idle_timer_force_nil_matches_gnu() {
    assert_swallow_events_matches_gnu("non-idle-force-nil", None);
}

#[test]
fn non_idle_timer_no_dirty_force_nil_matches_gnu() {
    assert_swallow_events_matches_gnu("non-idle-no-dirty-force-nil", None);
}

#[test]
fn idle_timer_while_idle_matches_gnu() {
    assert_swallow_events_matches_gnu("idle-force-t", None);
}

#[test]
fn pty_input_pending_runs_timer_but_skips_extra_pass_like_gnu() {
    assert_swallow_events_matches_gnu("pty-input-pending", Some(b"x"));
}

#[test]
fn unread_command_events_still_runs_extra_pass_like_gnu() {
    assert_swallow_events_matches_gnu("unread-command-events", None);
}

#[test]
fn quit_flag_short_circuits_timers_and_extra_pass_like_gnu() {
    assert_swallow_events_matches_gnu("quit-flag", None);
}

#[test]
fn executing_kbd_macro_still_runs_swallow_events_before_returning_nil_like_gnu() {
    assert_swallow_events_matches_gnu("executing-kbd-macro", None);
}

#[test]
fn green_worker_thread_redisplay_runs_ripe_timer_like_gnu() {
    assert_swallow_events_matches_gnu("green-worker-thread", None);
}

#[test]
fn idle_timer_does_not_fire_from_non_idle_command_like_gnu() {
    assert_swallow_events_matches_gnu("idle-not-idle-command", Some(b"z"));
}

#[test]
fn timer_callback_throw_propagates_out_of_redisplay_like_gnu() {
    assert_swallow_events_matches_gnu("timer-throws", None);
}

#[test]
fn self_rearming_zero_delay_timer_hits_lisp_depth_not_rust_stack_like_gnu() {
    assert_swallow_events_matches_gnu("self-rearming-timer", None);
}

#[test]
fn delete_frame_noelisp_runs_delete_frame_functions_on_redisplay_like_gnu() {
    assert_swallow_events_matches_gnu("delete-frame-noelisp", None);
}
