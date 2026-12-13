#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(unix)]
//! Source-backed mutation owners, refreshed against live GNU31.1 per test.
//! Only object identity is normalized; hook sequence/context, pre arguments,
//! geometry, window-end, posn and pre-observer mode-line :eval counts are exact.
//! These six tests are proposed and unexecuted. This is not a parity claim.

use neomacs_tui_tests::{TuiLaunch, TuiProcessOutcome, TuiSession, TuiTerminalConfig};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy)]
enum Scenario {
    TtyHeight,
    TtyWidth,
    RedrawFrame,
    RedrawDisplay,
    HiddenRename,
    KillLocal,
}
impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Self::TtyHeight => "tty-height",
            Self::TtyWidth => "tty-width",
            Self::RedrawFrame => "redraw-frame",
            Self::RedrawDisplay => "redraw-display",
            Self::HiddenRename => "hidden-rename",
            Self::KillLocal => "kill-local",
        }
    }
}

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(defvar d5-hook-order-log nil)
(defvar d5-hook-order-recording nil)
(defvar d5-hook-order-windows nil)
(defvar d5-hook-order-next-window 1)
(defvar d5-hook-order-main nil)
(defvar d5-hook-order-lower nil)

(defun d5-hook-order-normalize (value)
  ;; Identity normalization only. Initial main/minibuffer labels are anchored
  ;; before tracing. A measured action creates at most one unknown live window,
  ;; so encounter labels cannot hide a permutation among newly created windows.
  (cond
   ((windowp value)
    (let ((entry (assq value d5-hook-order-windows)))
      (unless entry
        (setq entry (cons value d5-hook-order-next-window)
              d5-hook-order-next-window (1+ d5-hook-order-next-window))
        (push entry d5-hook-order-windows))
      (list 'window (cdr entry))))
   ((framep value) '(frame root))
   ((consp value) (cons (d5-hook-order-normalize (car value))
                       (d5-hook-order-normalize (cdr value))))
   (t value)))

(defun d5-hook-order-record (scope event args)
  (when d5-hook-order-recording
    (push (list scope event (d5-hook-order-normalize args)
                (buffer-name)
                (d5-hook-order-normalize (selected-window))
                inhibit-redisplay)
          d5-hook-order-log)))

(defun d5-hook-order-callback (scope event)
  (lambda (&rest args) (d5-hook-order-record scope event args)))

(defun d5-hook-order-install (buffers)
  ;; Replace the observer lists explicitly so package/startup callbacks cannot
  ;; obscure the order under test. Local scroll's t marker also exercises the
  ;; global scroll callback; window-change functions invoke defaults separately.
  (setq pre-redisplay-function
        (lambda (windows)
          (d5-hook-order-record 'direct 'pre-redisplay (list windows))))
  (dolist (entry '((window-scroll-functions . scroll)
                   (window-buffer-change-functions . buffer)
                   (window-size-change-functions . size)
                   (window-selection-change-functions . selection)
                   (window-state-change-functions . state)
                   (window-configuration-change-hook . configuration)))
    (let ((symbol (car entry)) (event (cdr entry)))
      (set-default symbol (list (d5-hook-order-callback 'global event)))
      (dolist (buffer buffers)
        (with-current-buffer buffer
          (set (make-local-variable symbol)
               (if (eq symbol 'window-scroll-functions)
                   (list (d5-hook-order-callback 'local event) t)
                 (list (d5-hook-order-callback 'local event))))))))
  (set-default 'window-state-change-hook
               (list (d5-hook-order-callback 'global 'state-hook))))

(defun d5-hook-order-buffer (name)
  (let ((buffer (get-buffer-create name)))
    (with-current-buffer buffer
      (erase-buffer)
      (fundamental-mode)
      (dotimes (i 100) (insert (format "line-%03d abcdefghijklmnop\n" i)))
      (goto-char (point-min))
      (forward-line 10)
      (setq-local mode-line-format
                  (list (list :eval
                              (list 'd5-mutation-mode-line
                                    (list 'quote (intern name))))))
      (setq-local header-line-format nil)
      (setq-local tab-line-format nil)
      (setq-local truncate-lines t)
      (setq-local bidi-paragraph-direction 'left-to-right))
    buffer))


(defvar d5-mutation-counts nil)
(defun d5-mutation-mode-line (name)
  (let ((entry (assq name d5-mutation-counts)))
    (if entry (setcdr entry (1+ (cdr entry)))
      (push (cons name 1) d5-mutation-counts)))
  "ml")

(defun d5-mutation-geometry (window)
  (let* ((buffer (window-buffer window))
         (position (with-current-buffer buffer (point)))
         (posn (posn-at-point position window)))
    (list (d5-hook-order-normalize window)
          (buffer-name buffer)
          (window-edges window) (window-pixel-edges window)
          (window-body-width window) (window-body-height window)
          (window-start window) (window-end window t)
          (and posn (posn-point posn))
          (and posn (posn-x-y posn))
          (and posn (nth 8 posn)))))

(defun d5-mutation-snapshot ()
  ;; Record only the action's redisplay evaluations. GNU posn-at-point below
  ;; separately evaluates visible chrome in pos_visible_p, even on idle rows.
  ;; Keep all positional observers, but freeze counts before invoking them.
  (let ((redisplay-counts
         (mapcar (lambda (name)
                   (list name (or (cdr (assq name d5-mutation-counts)) 0)))
                 '(hook-order-a hook-order-b hook-order-hidden))))
    (list (mapcar #'d5-mutation-geometry
                  (list d5-hook-order-main d5-hook-order-lower
                        (minibuffer-window)))
          redisplay-counts
          (buffer-name) (d5-hook-order-normalize (selected-window)))))

(defun d5-mutation-stage (label action)
  (setq d5-hook-order-log nil d5-mutation-counts nil
        d5-hook-order-recording t)
  (funcall action)
  ;; Isolate recorded redisplay from GNU `Fredisplay' -> `swallow_events (true)'
  ;; background timers (`src/dispnew.c:7028`, `src/keyboard.c:4675-4686').
  (let ((timer-list nil) (timer-idle-list nil))
    (redisplay t))
  (setq d5-hook-order-recording nil)
  (list label (nreverse d5-hook-order-log) (d5-mutation-snapshot)))

(defun d5-hook-order-main ()
  (let ((output (getenv "D5_HOOK_ORDER_OUT"))
        (scenario (getenv "D5_HOOK_ORDER_CASE")))
    (condition-case error-data
        (let* ((_ (dolist (tm (copy-sequence timer-idle-list)) (cancel-timer tm)))
               (buffer-a (d5-hook-order-buffer "hook-order-a"))
               (buffer-b (d5-hook-order-buffer "hook-order-b"))
               (buffer-hidden (d5-hook-order-buffer "hook-order-hidden"))
               (result nil))
          (set-default 'mode-line-format nil)
          (delete-other-windows)
          (switch-to-buffer buffer-a)
          ;; GNU `set_menu_bar_lines' (`src/frame.c:244-246') delays TTY
          ;; root-window expansion via `change_frame_size(..., delay=true)'.
          ;; Under load, the 0.1s startup timer can expire before the first
          ;; idle redisplay runs `do_pending_window_change', leaving root at 38
          ;; lines so `split-window-below' splits 19/19 -> 19/20 instead of
          ;; 20/19. Flush the pending menu-bar resize before splitting.
          (redisplay t)
          (setq d5-hook-order-main (selected-window)
                d5-hook-order-lower (split-window-below)
                d5-hook-order-windows
                (list (cons d5-hook-order-main 0)
                      (cons d5-hook-order-lower 1)
                      (cons (minibuffer-window) 'mini))
                d5-hook-order-next-window 2)
          (set-window-buffer d5-hook-order-lower buffer-b)
          (set-window-start d5-hook-order-main 1)
          (set-window-start d5-hook-order-lower 1)
          (d5-hook-order-install (list buffer-a buffer-b buffer-hidden))
          (redisplay t)
          (redisplay t)
          (cond
           ((member scenario '("tty-height" "tty-width"))
            (let* ((frame (selected-frame))
                   (height-p (equal scenario "tty-height"))
                   (setter (if height-p #'set-frame-height #'set-frame-width))
                   (original (if height-p (frame-height frame) (frame-width frame)))
                   ;; Width grows beyond native terminal width to keep
                   ;; minibuffer separator geometry stable.
                   (changed (if height-p (- original 4) (+ original 7))))
              (push (d5-mutation-stage 'changed
                       (lambda () (funcall setter frame changed t))) result)
              (push (d5-mutation-stage 'same-size
                       (lambda () (funcall setter frame changed t))) result)
              (push (d5-mutation-stage 'restored
                       (lambda () (funcall setter frame original t))) result)))
           ((equal scenario "redraw-frame")
            (push (d5-mutation-stage 'redraw-frame
                     (lambda () (redraw-frame (selected-frame)))) result)
            (push (d5-mutation-stage 'idle-after-redraw #'ignore) result))
           ((equal scenario "redraw-display")
            (push (d5-mutation-stage 'redraw-display #'redraw-display) result)
            (push (d5-mutation-stage 'idle-after-redraw #'ignore) result))
           ((equal scenario "hidden-rename")
            (push (d5-mutation-stage 'hidden-rename
                     (lambda ()
                       (with-current-buffer buffer-hidden
                         (rename-buffer "hook-order-hidden-renamed")))) result)
            (push (d5-mutation-stage 'idle-after-hidden-rename #'ignore) result))
           ((equal scenario "kill-local")
            (push (d5-mutation-stage 'kill-local
                     (lambda () (with-current-buffer buffer-a
                                  (kill-all-local-variables)))) result)
            (push (d5-mutation-stage 'idle-after-local-reset #'ignore) result))
           (t (error "Unknown mutation scenario %S" scenario)))
          (with-temp-file output
            (prin1 (nreverse result) (current-buffer))
            (terpri (current-buffer))))
      (error
       (setq d5-hook-order-recording nil)
       (with-temp-file output
         (insert "ERROR: " (prin1-to-string error-data) "\n"))))
    (kill-emacs 0)))

(setq inhibit-startup-screen t initial-scratch-message nil
      native-comp-jit-compilation nil native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(when (fboundp 'show-paren-mode) (show-paren-mode -1))
(when (fboundp 'global-eldoc-mode) (global-eldoc-mode -1))
(when (fboundp 'blink-cursor-mode) (blink-cursor-mode -1))
(run-with-timer 0.1 nil #'d5-hook-order-main)
"##;

fn run_probe(name: &str, program: PathBuf, scenario: Scenario, extra: &[&str]) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-hook-order-oracle-");
    let script = home.path().join("hook-order-oracle.el");
    std::fs::write(&script, PROBE_EL).expect("write hook-order probe");
    let out = home.path().join("hook-order-oracle.out");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    for arg in extra {
        launch = launch.arg(*arg);
    }
    launch = launch
        .arg("--load")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("D5_HOOK_ORDER_CASE", scenario.name())
        .env("D5_HOOK_ORDER_OUT", &out);
    if name == "Neomacs" {
        launch = launch
            .env("NEOMACS_POSN_OBJECT_EXTENT", "on")
            .env("NEOMACS_MODE_LINE_GATE", "gnu");
    }
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new(
            "xterm-256color",
            if matches!(scenario, Scenario::TtyHeight) {
                41
            } else {
                40
            },
            120,
        ),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} {} probe did not finish; grid:\n{}",
        scenario.name(),
        session.text_grid().join("\n")
    );
    let result = std::fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("{name} {} wrote no trace: {error}", scenario.name()));
    assert!(
        !result.starts_with("ERROR:") && result.contains("pre-redisplay"),
        "{name} {} probe did not produce a valid callback trace: {result}",
        scenario.name()
    );
    result
}

fn assert_order_matches_gnu(scenario: Scenario) {
    // The attested oracle chokepoint every other parity suite uses; a
    // user-level bin symlink does not exist on CI runners and spawned ENOENT.
    let gnu = run_probe(
        "GNU",
        neomacs_melpa_test_support::EmacsRuntime::gnu_emacs().executable,
        scenario,
        &[
            "-no-comp-spawn",
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        ],
    );
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "neomacs binary missing: {}",
        program.display()
    );
    let neo = run_probe("Neomacs", program, scenario, &[]);
    assert_eq!(
        neo,
        gnu,
        "{} callback order/context differs\nGNU:\n{gnu}\nNeomacs:\n{neo}",
        scenario.name()
    );
}

#[test]
fn tty_height_preserves_width_and_same_size_hook_counts_match_gnu() {
    assert_order_matches_gnu(Scenario::TtyHeight);
}

#[test]
fn tty_width_preserves_height_and_same_size_hook_counts_match_gnu() {
    assert_order_matches_gnu(Scenario::TtyWidth);
}

#[test]
fn redraw_frame_targeted_hooks_and_idle_counts_match_gnu() {
    assert_order_matches_gnu(Scenario::RedrawFrame);
}

#[test]
fn redraw_display_targeted_hooks_and_idle_counts_match_gnu() {
    assert_order_matches_gnu(Scenario::RedrawDisplay);
}

#[test]
fn hidden_buffer_rename_preserves_other_mode_line_eval_counts_like_gnu() {
    assert_order_matches_gnu(Scenario::HiddenRename);
}

#[test]
fn kill_all_local_variables_preserves_other_mode_line_eval_counts_like_gnu() {
    assert_order_matches_gnu(Scenario::KillLocal);
}

const SAVE_AND_SIBLINGS_ML_PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(require 'cl-lib)

(defvar d5-save-ml-b1 nil)
(defvar d5-save-ml-b2 nil)
(defvar d5-save-ml-c1 0)
(defvar d5-save-ml-c2 0)

(defun d5-save-ml-write-handler (op &rest args)
  (if (eq op 'write-region)
      nil
    (let ((inhibit-file-name-handlers
           (cons 'd5-save-ml-write-handler
                 (and (eq inhibit-file-name-operation op)
                      inhibit-file-name-handlers)))
          (inhibit-file-name-operation op))
      (apply op args))))

(defun d5-save-ml-main ()
  (let ((output (getenv "D5_SAVE_ML_OUT"))
        (dir (getenv "D5_SAVE_ML_DIR")))
    (condition-case err
        (let* ((f1 (expand-file-name "f1.txt" dir))
               (f2 (expand-file-name "f2.txt" dir))
               (f3 (expand-file-name "f3.txt" dir))
               (f4 (expand-file-name "f4.txt" dir))
               (f5 (expand-file-name "f5.txt" dir))
               (b1 (progn
                     (with-temp-file f1 (insert "hello\n"))
                     (find-file-noselect f1)))
               (b2 (get-buffer-create "*d5-save-ml-other*"))
               (b-hidden (get-buffer-create "*d5-save-ml-hidden*"))
               (results nil))
          (setq d5-save-ml-b1 b1 d5-save-ml-b2 b2)
          (delete-other-windows)
          (redisplay t)
          (let* ((w1 (selected-window))
                 (w2 (split-window-below)))
            (set-window-buffer w1 b1)
            (set-window-buffer w2 b2)
            (setq-default mode-line-format
                          '((:eval (cond ((eq (current-buffer) d5-save-ml-b1)
                                          (setq d5-save-ml-c1 (1+ d5-save-ml-c1)) "M1")
                                         ((eq (current-buffer) d5-save-ml-b2)
                                          (setq d5-save-ml-c2 (1+ d5-save-ml-c2)) "M2")
                                         (t "MX")))))
            (with-current-buffer b1 (kill-local-variable 'mode-line-format))
            (with-current-buffer b2 (kill-local-variable 'mode-line-format))
            (with-current-buffer b-hidden (insert "hidden\n"))
            (cl-labels ((measure (label fn)
                          (select-window w1)
                          (set-buffer b1)
                          (redisplay t)
                          (redisplay)
                          (setq d5-save-ml-c1 0 d5-save-ml-c2 0)
                          (funcall fn)
                          (redisplay)
                          (push (list label d5-save-ml-c1 d5-save-ml-c2) results)))
              (measure 'save-buffer
                       (lambda ()
                         (insert "a")
                         (redisplay)
                         (setq d5-save-ml-c1 0 d5-save-ml-c2 0)
                         (save-buffer)))
              (measure 'write-region-visit-t
                       (lambda ()
                         (write-region (point-min) (point-max) f1 nil t)))
              (measure 'write-region-visit-str
                       (lambda ()
                         (write-region (point-min) (point-max) f2 nil f1)))
              (measure 'write-region-hidden-visit-t
                       (lambda ()
                         (with-current-buffer b-hidden
                           (write-region (point-min) (point-max) f5 nil t))))
              (measure 'write-region-visit-nil
                       (lambda ()
                         (write-region (point-min) (point-max) f2 nil nil)))
              (measure 'write-region-visit-quiet
                       (lambda ()
                         (write-region (point-min) (point-max) f2 nil 'quiet)))
              (measure 'write-region-handler-visit-t
                       (lambda ()
                         (let ((file-name-handler-alist
                                (cons (cons (concat "\\`" (regexp-quote f4) "\\'")
                                            'd5-save-ml-write-handler)
                                      file-name-handler-alist)))
                           (write-region (point-min) (point-max) f4 nil t))
                         (setq buffer-file-name f1)))
              (measure 'set-modified-t
                       (lambda () (set-buffer-modified-p t)))
              (measure 'set-modified-nil
                       (lambda () (set-buffer-modified-p nil)))
              (measure 'set-visited-new
                       (lambda () (set-visited-file-name f3 t nil)))
              (measure 'set-visited-along
                       (lambda () (set-visited-file-name f1 t t)))
              (measure 'set-visited-nil
                       (lambda () (set-visited-file-name nil t nil)))
              (with-current-buffer b1
                (set-visited-file-name f1 t t)
                (set-buffer-modified-p nil))
              (measure 'revert-modified
                       (lambda ()
                         (insert "x")
                         (redisplay)
                         (setq d5-save-ml-c1 0 d5-save-ml-c2 0)
                         (revert-buffer t t)))
              (measure 'revert-unmodified
                       (lambda () (revert-buffer t t)))
              (measure 'do-auto-save-normal
                       (lambda ()
                         (setq buffer-auto-save-file-name (concat f1 ".autosave"))
                         (insert "z")
                         (redisplay)
                         (setq d5-save-ml-c1 0 d5-save-ml-c2 0)
                         (let ((auto-save-visited-file-name nil))
                           (do-auto-save t t))))
              (measure 'do-auto-save-visited
                       (lambda ()
                         (setq buffer-auto-save-file-name f1)
                         (insert "q")
                         (redisplay)
                         (setq d5-save-ml-c1 0 d5-save-ml-c2 0)
                         (let ((auto-save-visited-file-name t))
                           (do-auto-save t t))))))
          (with-temp-file output
            (prin1 (nreverse results) (current-buffer))
            (terpri (current-buffer))))
      (error
       (with-temp-file output
         (insert "ERROR: " (prin1-to-string err) "\n"))))
    (kill-emacs 0)))

(setq inhibit-startup-screen t initial-scratch-message nil
      native-comp-jit-compilation nil native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(run-with-timer 0.1 nil #'d5-save-ml-main)
"##;

fn run_save_ml_probe(name: &str, program: PathBuf, extra: &[&str]) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-save-ml-oracle-");
    let script = home.path().join("save-ml-oracle.el");
    std::fs::write(&script, SAVE_AND_SIBLINGS_ML_PROBE_EL).expect("write save-ml probe");
    let out = home.path().join("save-ml-oracle.out");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    for arg in extra {
        launch = launch.arg(*arg);
    }
    launch = launch
        .arg("--load")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("D5_SAVE_ML_DIR", home.path())
        .env("D5_SAVE_ML_OUT", &out);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 40, 120),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} save-ml probe did not finish; grid:\n{}",
        session.text_grid().join("\n")
    );
    let result = std::fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("{name} save-ml probe wrote no trace: {error}"));
    assert!(
        !result.starts_with("ERROR:"),
        "{name} save-ml probe errored: {result}"
    );
    result
}

#[test]
fn write_region_visiting_and_siblings_mode_line_updates_match_gnu() {
    let gnu = run_save_ml_probe(
        "GNU",
        neomacs_melpa_test_support::EmacsRuntime::gnu_emacs().executable,
        &[
            "-no-comp-spawn",
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        ],
    );
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "neomacs binary missing: {}",
        program.display()
    );
    let neo = run_save_ml_probe("Neomacs", program, &[]);
    assert_eq!(
        neo, gnu,
        "write-region visiting / save-buffer / siblings mode-line updates diverge from GNU 31.1\nGNU:\n{gnu}\nNeomacs:\n{neo}"
    );
}

const IDENTICAL_OVERLAY_AND_DEFAULT_HL_PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(defvar d5-ov-b1 nil)
(defvar d5-ov-b2 nil)
(defvar d5-ov-w1 nil)
(defvar d5-ov-w2 nil)
(defvar d5-ov-ml1 0)
(defvar d5-ov-ml2 0)
(defvar d5-ov-hl1 0)
(defvar d5-ov-hl2 0)
(defvar d5-ov-wh1 0)
(defvar d5-ov-wh2 0)
(defvar d5-ov-ml3 0)
(defvar d5-ov-toggle nil)

(defun d5-ov-main ()
  (let ((output (getenv "D5_OV_OUT")))
    (condition-case err
        (let* ((b1 (get-buffer-create "*d5-ov-b1*"))
               (b2 (get-buffer-create "*d5-ov-b2*"))
               (results nil))
          (setq d5-ov-b1 b1 d5-ov-b2 b2)
          (with-current-buffer b1
            (erase-buffer)
            (insert "alpha one two\nalpha line2\n")
            (goto-char (point-min)))
          (with-current-buffer b2
            (erase-buffer)
            (insert "beta one two\nbeta line2\n")
            (goto-char (point-min)))
          (delete-other-windows)
          (redisplay t)
          (let* ((w1 (selected-window))
                 (w2 (split-window-below)))
            (setq d5-ov-w1 w1 d5-ov-w2 w2)
            (set-window-buffer w1 b1)
            (set-window-buffer w2 b2)
            (setq-default header-line-format nil)
            (with-current-buffer b1
              (kill-local-variable 'header-line-format)
              (setq-local mode-line-format
                          '((:eval (progn (setq d5-ov-ml1 (1+ d5-ov-ml1)) "M1")))))
            (with-current-buffer b2
              (kill-local-variable 'header-line-format)
              (setq-local mode-line-format
                          '((:eval (progn (setq d5-ov-ml2 (1+ d5-ov-ml2)) "M2")))))
            (redisplay t)

            ;; 1. TUI setq-default header-line-format from b1 marks only b1.
            (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-hl1 0 d5-ov-hl2 0)
            (with-current-buffer b1
              (setq-default header-line-format
                            '((:eval (if (eq (current-buffer) d5-ov-b1)
                                         (progn (setq d5-ov-hl1 (1+ d5-ov-hl1)) "H1")
                                       (progn (setq d5-ov-hl2 (1+ d5-ov-hl2)) "H2"))))))
            (redisplay)
            (push (list 'tui-setq-default-hl
                        :hl (list d5-ov-hl1 d5-ov-hl2)
                        :ml (list d5-ov-ml1 d5-ov-ml2))
                  results)
            (setq-default header-line-format nil)
            (force-mode-line-update t)
            (redisplay t)

            ;; 2. Identical overlay rebuild in selected window w1 (b1 only in w1).
            (with-current-buffer b1
              (let ((ov (make-overlay 1 6)))
                (overlay-put ov 'face 'bold)))
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0)
            (with-current-buffer b1
              (remove-overlays 1 6)
              (let ((ov (make-overlay 1 6)))
                (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'ident-ov-w1-ml :ml (list d5-ov-ml1 d5-ov-ml2)) results)

            ;; 3. Identical overlay rebuild in non-selected window w2 (b2).
            (with-current-buffer b2
              (let ((ov (make-overlay 1 5)))
                (overlay-put ov 'face 'bold)))
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0)
            (with-current-buffer b2
              (remove-overlays 1 5)
              (let ((ov (make-overlay 1 5)))
                (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'ident-ov-b2-ml :ml (list d5-ov-ml1 d5-ov-ml2)) results)

            ;; 4. Identical overlay rebuild when b1 is shared in both w1 and w2.
            (set-window-buffer w2 b1)
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0)
            (with-current-buffer b1
              (remove-overlays 1 6)
              (let ((ov (make-overlay 1 6)))
                (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'ident-ov-shared-buf-ml :ml-total d5-ov-ml1) results)
            (set-window-buffer w2 b2)
            (redisplay t)

            ;; 5. Identical overlay rebuild in w1 with display (when ...) text prop.
            (with-current-buffer b1
              (put-text-property 7 10 'display
                                 '(when (progn (setq d5-ov-wh1 (1+ d5-ov-wh1)) t) "XYZ")))
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-wh1 0)
            (with-current-buffer b1
              (remove-overlays 1 6)
              (let ((ov (make-overlay 1 6)))
                (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'ident-ov-w1-text-when
                        :wh-ran (> d5-ov-wh1 0)
                        :ml (list d5-ov-ml1 d5-ov-ml2))
                  results)

            ;; 6. Identical overlay rebuild where the overlay itself carries display (when ...).
            (with-current-buffer b1
              (remove-overlays 1 6)
              (remove-text-properties 7 10 '(display nil))
              (let ((ov (make-overlay 1 6)))
                (overlay-put ov 'display
                             '(when (progn (setq d5-ov-wh1 (1+ d5-ov-wh1)) t) "OV"))))
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-wh1 0)
            (with-current-buffer b1
              (remove-overlays 1 6)
              (let ((ov (make-overlay 1 6)))
                (overlay-put ov 'display
                             '(when (progn (setq d5-ov-wh1 (1+ d5-ov-wh1)) t) "OV"))))
            (redisplay)
            (push (list 'ident-ov-w1-ov-when
                        :wh-ran (> d5-ov-wh1 0)
                        :ml (list d5-ov-ml1 d5-ov-ml2))
                  results)

            ;; 7. Identical overlay rebuild in w2 while untouched w1 has a display (when ...) overlay.
            (with-current-buffer b2
              (put-text-property 6 9 'display
                                 '(when (progn (setq d5-ov-wh2 (1+ d5-ov-wh2)) t) "B2X")))
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-wh1 0 d5-ov-wh2 0)
            (with-current-buffer b2
              (remove-overlays 1 5)
              (let ((ov (make-overlay 1 5)))
                (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'ident-ov-w2-skips-w1-when
                        :w1-wh-ran (> d5-ov-wh1 0)
                        :w2-wh-ran (> d5-ov-wh2 0)
                        :ml (list d5-ov-ml1 d5-ov-ml2))
                  results)

            ;; 8. Same-row point move in selected w1 while non-selected b2 changes:
            ;;    GNU `update_mode_lines != 0` refreshes every non-skipped window,
            ;;    including w1 whose point moved (xdisp.c:20479-20496).
            (with-current-buffer b1
              (remove-overlays (point-min) (point-max))
              (remove-text-properties (point-min) (point-max) '(display nil))
              (erase-buffer)
              (dotimes (i 40) (insert (format "line-%02d alpha\n" i)))
              (goto-char (point-min)))
            (with-current-buffer b2
              (remove-overlays (point-min) (point-max))
              (remove-text-properties (point-min) (point-max) '(display nil))
              (erase-buffer)
              (insert "beta-01\nbeta-02\n")
              (goto-char (point-min)))
            (select-window w1)
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0)
            (with-current-buffer b1 (forward-char 1))
            (with-current-buffer b2
              (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'same-row-pt-move-plus-b2 :ml (list d5-ov-ml1 d5-ov-ml2)) results)

            ;; 9. Untouched window w1 with display (when ...) + display-line-numbers +
            ;;    show-trailing-whitespace under BOTH windows=Some and windows=None
            ;;    (frame_other_windows_changed=false).
            (with-current-buffer b1
              (goto-char (point-min))
              (setq-local display-line-numbers t)
              (setq-local show-trailing-whitespace t)
              (put-text-property 1 6 'display
                                 '(when (progn (setq d5-ov-wh1 (1+ d5-ov-wh1)) nil) . "X")))
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-wh1 0)
            (with-current-buffer b2
              (remove-overlays 1 5)
              (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'untouched-lnum-stw-b2-ov :wh1 d5-ov-wh1 :ml (list d5-ov-ml1 d5-ov-ml2))
                  results)
            (select-window w2)
            (redisplay t)
            (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-wh1 0)
            (with-current-buffer b2
              (remove-overlays 1 5)
              (let ((ov (make-overlay 1 5))) (overlay-put ov 'face 'bold)))
            (redisplay)
            (push (list 'untouched-w1-lnum-stw-sel-w2-ov
                        :wh1 d5-ov-wh1
                        :ml (list d5-ov-ml1 d5-ov-ml2))
                  results)

            ;; 10. window_end changes (display-when expands 1 line into 12 lines)
            ;;     while window_start stays the same: GNU keeps mode-line (xdisp.c:21424-21441).
            (select-window w1)
            (with-current-buffer b1
              (setq-local display-line-numbers nil)
              (setq-local show-trailing-whitespace nil)
              (remove-text-properties (point-min) (point-max) '(display nil))
              (remove-overlays (point-min) (point-max))
              (goto-char (point-min))
              (setq d5-ov-toggle nil)
              (put-text-property
               1 6 'display
               '(when (progn (setq d5-ov-wh1 (1+ d5-ov-wh1)) d5-ov-toggle)
                  . "E1\nE2\nE3\nE4\nE5\nE6\nE7\nE8\nE9\nE10\nE11\nE12"))
              (let ((ov (make-overlay 8 12))) (overlay-put ov 'face 'bold)))
            (redisplay t)
            (let ((ws-before (window-start w1))
                  (we-before (window-end w1 t)))
              (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-wh1 0 d5-ov-toggle t)
              (with-current-buffer b1
                (remove-overlays 8 12)
                (let ((ov (make-overlay 8 12))) (overlay-put ov 'face 'bold)))
              (redisplay)
              (push (list 'wend-changes-wstart-same
                          :ws-same (= ws-before (window-start w1))
                          :we-changed (/= we-before (window-end w1 t))
                          :wh1 (> d5-ov-wh1 0)
                          :ml (list d5-ov-ml1 d5-ov-ml2))
                    results))

            ;; 11. window_start changes while window_end stays at EOB:
            ;;     GNU `try_to_scroll` forces update_mode_line (xdisp.c:21080-21083).
            (with-current-buffer b1
              (erase-buffer)
              (dotimes (i 15) (insert (format "s4-%02d\n" i)))
              (goto-char (point-min))
              (setq d5-ov-toggle nil)
              (put-text-property
               1 5 'display
               '(when d5-ov-toggle . "X1\nX2\nX3\nX4\nX5\nX6"))
              (let ((ov (make-overlay 8 12))) (overlay-put ov 'face 'bold))
              (set-window-start w1 (point-min))
              (goto-char (point-max)))
            (redisplay t)
            (let ((ws-before (window-start w1))
                  (we-before (window-end w1 t)))
              (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-toggle t)
              (with-current-buffer b1
                (remove-overlays 8 12)
                (let ((ov (make-overlay 8 12))) (overlay-put ov 'face 'bold)))
              (redisplay)
              (push (list 'wstart-changes-wend-same
                          :ws-changed (/= ws-before (window-start w1))
                          :we-same (= we-before (window-end w1 t))
                          :ml (list d5-ov-ml1 d5-ov-ml2))
                    results))

            ;; 12. Two frames: shared buffer across frames raises windows=Some,
            ;;     disjoint buffer on selected frame keeps ml (0 0 0).
            (let* ((f1 (selected-frame))
                   (f2 (make-frame))
                   (b3 (get-buffer-create "*d5-ov-b3*")))
              (with-current-buffer b1
                (remove-text-properties (point-min) (point-max) '(display nil))
                (remove-overlays (point-min) (point-max))
                (goto-char (point-min))
                (let ((ov (make-overlay 1 4))) (overlay-put ov 'face 'bold)))
              (set-window-buffer (frame-selected-window f2) b1)
              (select-frame f1)
              (select-window w1)
              (redisplay t)
              (setq d5-ov-ml1 0 d5-ov-ml2 0)
              (with-current-buffer b1
                (remove-overlays 1 4)
                (let ((ov (make-overlay 1 4))) (overlay-put ov 'face 'bold)))
              (redisplay)
              (push (list 'two-frames-shared-b1 :ml (list d5-ov-ml1 d5-ov-ml2)) results)
              (with-current-buffer b3
                (erase-buffer)
                (insert "frame2-line1\nframe2-line2\n")
                (setq-local mode-line-format
                            '((:eval (progn (setq d5-ov-ml3 (1+ d5-ov-ml3)) "M3")))))
              (set-window-buffer (frame-selected-window f2) b3)
              (select-frame f1)
              (select-window w1)
              (redisplay t)
              (setq d5-ov-ml1 0 d5-ov-ml2 0 d5-ov-ml3 0)
              (with-current-buffer b1
                (remove-overlays 1 4)
                (let ((ov (make-overlay 1 4))) (overlay-put ov 'face 'bold)))
              (redisplay)
              (push (list 'two-frames-disjoint-b1 :ml (list d5-ov-ml1 d5-ov-ml2 d5-ov-ml3))
                    results)
              (delete-frame f2)))
          (with-temp-file output
            (prin1 (nreverse results) (current-buffer))
            (terpri (current-buffer))))
      (error
       (with-temp-file output
         (insert "ERROR: " (prin1-to-string err) "\n"))))
    (kill-emacs 0)))

(setq inhibit-startup-screen t initial-scratch-message nil
      native-comp-jit-compilation nil native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(run-with-timer 0.1 nil #'d5-ov-main)
"##;

fn run_identical_overlay_probe(name: &str, program: PathBuf, extra: &[&str]) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-ident-ov-oracle-");
    let script = home.path().join("ident-ov-oracle.el");
    std::fs::write(&script, IDENTICAL_OVERLAY_AND_DEFAULT_HL_PROBE_EL)
        .expect("write ident-ov probe");
    let out = home.path().join("ident-ov-oracle.out");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    for arg in extra {
        launch = launch.arg(*arg);
    }
    launch = launch
        .arg("--load")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("D5_OV_OUT", &out);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 40, 120),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} ident-ov probe did not finish; grid:\n{}",
        session.text_grid().join("\n")
    );
    let result = std::fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("{name} ident-ov probe wrote no trace: {error}"));
    assert!(
        !result.starts_with("ERROR:"),
        "{name} ident-ov probe errored: {result}"
    );
    result
}

#[test]
fn identical_overlay_rebuild_and_default_header_line_match_gnu() {
    let gnu = run_identical_overlay_probe(
        "GNU",
        neomacs_melpa_test_support::EmacsRuntime::gnu_emacs().executable,
        &[
            "-no-comp-spawn",
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        ],
    );
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "neomacs binary missing: {}",
        program.display()
    );
    let neo = run_identical_overlay_probe("Neomacs", program, &[]);
    assert_eq!(
        neo, gnu,
        "identical overlay rebuild / setq-default header-line behavior diverges from GNU 31.1\nGNU:\n{gnu}\nNeomacs:\n{neo}"
    );
}

const ZERO_CHROME_SKIP_PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(defvar zcs-c1 0)
(defvar zcs-c2 0)
(defvar zcs-wh2 0)

(defun zcs-case (label b1 b2 b2-text var &optional wake-all)
  (with-current-buffer b1
    (erase-buffer)
    (insert "buf1-line1\nbuf1-line2\n")
    (goto-char (point-min))
    (kill-local-variable 'header-line-format)
    (kill-local-variable 'mode-line-format)
    (kill-local-variable 'tab-line-format))
  (with-current-buffer b2
    (erase-buffer)
    (insert b2-text)
    (goto-char (point-min))
    (kill-local-variable 'header-line-format)
    (kill-local-variable 'mode-line-format)
    (kill-local-variable 'tab-line-format))
  (setq-default header-line-format nil)
  (setq-default mode-line-format nil)
  (setq-default tab-line-format nil)
  (switch-to-buffer b1)
  (delete-other-windows)
  (let* ((w1 (selected-window))
         (w2 (split-window-below)))
    (set-window-buffer w1 b1)
    (set-window-buffer w2 b2)
    (force-mode-line-update t)
    (redisplay t)
    (redisplay t)
    (setq zcs-c1 0 zcs-c2 0)
    (with-current-buffer b1
      (set-default var
                   '((:eval (progn
                              (if (eq (current-buffer) (get-buffer "*zcs-b1*"))
                                  (setq zcs-c1 (1+ zcs-c1))
                                (setq zcs-c2 (1+ zcs-c2)))
                              " CHROME ")))))
    (redisplay)
    (let ((skip-res (list zcs-c1 zcs-c2)))
      (if wake-all
          (progn
            (setq zcs-c1 0 zcs-c2 0)
            (force-mode-line-update t)
            (redisplay)
            (list label :skip skip-res :wake (list zcs-c1 zcs-c2)))
        (list label :skip skip-res)))))

(defun zcs-main ()
  (let ((output (getenv "ZCS_OUT")))
    (condition-case err
        (let ((b1 (get-buffer-create "*zcs-b1*"))
              (b2 (get-buffer-create "*zcs-b2*"))
              results)
          (delete-other-windows)
          (redisplay t)
          (dolist (spec
                   '((two-lines-hl "buf2-l1\nbuf2-l2\n" header-line-format t)
                     (two-lines-ml "buf2-l1\nbuf2-l2\n" mode-line-format nil)
                     (two-lines-tl "buf2-l1\nbuf2-l2\n" tab-line-format nil)
                     (one-line-no-nl-hl "buf2-only" header-line-format nil)
                     (one-line-no-nl-ml "buf2-only" mode-line-format nil)
                     (one-line-no-nl-tl "buf2-only" tab-line-format nil)
                     (empty-hl "" header-line-format t)
                     (empty-ml "" mode-line-format nil)
                     (empty-tl "" tab-line-format nil)))
            (push (zcs-case (nth 0 spec) b1 b2 (nth 1 spec) (nth 2 spec) (nth 3 spec))
                  results))
          ;; 1-row-tall window with display (when ...) text property
          (with-current-buffer b1
            (erase-buffer)
            (insert "buf1-line1\nbuf1-line2\n")
            (goto-char (point-min)))
          (with-current-buffer b2
            (erase-buffer)
            (insert "ab\ncd\nef\n")
            (goto-char (point-min))
            (put-text-property 1 3 'display
                               '(when (progn (setq zcs-wh2 (1+ zcs-wh2)) t) . "XX")))
          (setq-default header-line-format nil mode-line-format nil tab-line-format nil)
          (switch-to-buffer b1)
          (delete-other-windows)
          (let* ((window-min-height 1)
                 (w1 (selected-window))
                 (w2 (split-window-below -1)))
            (set-window-buffer w1 b1)
            (set-window-buffer w2 b2)
            (force-mode-line-update t)
            (redisplay t)
            (redisplay t)
            (setq zcs-c1 0 zcs-c2 0 zcs-wh2 0)
            (with-current-buffer b1
              (setq-default header-line-format
                            '((:eval (progn
                                       (if (eq (current-buffer) (get-buffer "*zcs-b1*"))
                                           (setq zcs-c1 (1+ zcs-c1))
                                         (setq zcs-c2 (1+ zcs-c2)))
                                       " HL ")))))
            (redisplay)
            (push (list 'one-row-tall-when
                        :w2-h (window-body-height w2)
                        :hl (list zcs-c1 zcs-c2)
                        :wh2 zcs-wh2)
                  results))
          (with-temp-file output
            (prin1 (nreverse results) (current-buffer))
            (terpri (current-buffer))))
      (error
       (with-temp-file output
         (insert "ERROR: " (prin1-to-string err) "\n"))))
    (kill-emacs 0)))

(setq inhibit-startup-screen t initial-scratch-message nil
      native-comp-jit-compilation nil native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)
(when (fboundp 'menu-bar-mode) (menu-bar-mode -1))
(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(run-with-timer 0.1 nil #'zcs-main)
"##;

fn run_zero_chrome_skip_probe(name: &str, program: PathBuf, extra: &[&str]) -> String {
    let home = neomacs_tui_tests::TuiTempDirectory::new("neomacs-zero-chrome-skip-oracle-");
    let script = home.path().join("zero-chrome-skip-oracle.el");
    std::fs::write(&script, ZERO_CHROME_SKIP_PROBE_EL).expect("write zero-chrome-skip probe");
    let out = home.path().join("zero-chrome-skip-oracle.out");
    let mut launch = TuiLaunch::new(program.as_os_str()).arg("-nw").arg("-Q");
    for arg in extra {
        launch = launch.arg(*arg);
    }
    launch = launch
        .arg("--load")
        .arg(&script)
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("ZCS_OUT", &out);
    let mut session = TuiSession::spawn_launch_on_terminal(
        launch,
        name,
        TuiTerminalConfig::new("xterm-256color", 40, 120),
    );
    assert_eq!(
        session.run_to_completion(Duration::from_secs(60)),
        TuiProcessOutcome::Exited,
        "{name} zero-chrome-skip probe did not finish; grid:\n{}",
        session.text_grid().join("\n")
    );
    let result = std::fs::read_to_string(&out)
        .unwrap_or_else(|error| panic!("{name} zero-chrome-skip probe wrote no trace: {error}"));
    assert!(
        !result.starts_with("ERROR:"),
        "{name} zero-chrome-skip probe errored: {result}"
    );
    result
}

#[test]
fn zero_chrome_and_one_row_window_skip_matches_gnu() {
    let gnu = run_zero_chrome_skip_probe(
        "GNU",
        neomacs_melpa_test_support::EmacsRuntime::gnu_emacs().executable,
        &[
            "-no-comp-spawn",
            "--eval=(progn(set'native-comp-jit-compilation())(set'native-comp-async-report-warnings-errors'silent))",
        ],
    );
    let program = neomacs_tui_tests::neomacs_binary();
    assert!(
        program.exists(),
        "neomacs binary missing: {}",
        program.display()
    );
    let neo = run_zero_chrome_skip_probe("Neomacs", program, &[]);
    assert_eq!(
        neo, gnu,
        "zero-chrome / 1-row window skip diverges from GNU 31.1\nGNU:\n{gnu}\nNeomacs:\n{neo}"
    );
}
