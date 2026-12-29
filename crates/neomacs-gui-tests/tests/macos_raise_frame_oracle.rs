//! `raise-frame` and `lower-frame` parity against GNU Emacs 31.1 (`macos-ns`),
//! with real windows (`src/nsterm.m:1528-1577`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar mac-out nil)
(defvar a) (defvar b) (defvar c) (defvar d) (defvar e) (defvar c1) (defvar c2) (defvar c3)
(defmacro mac-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error (list 'signal err)))) mac-out))
(defun mac-order (&optional frame)
  (mapcar (lambda (f) (frame-parameter f 'name)) (frame-list-z-order frame)))
(defun mac-frame (name &rest parameters)
  (make-frame `((name . ,name) (width . 40) (height . 10) ,@parameters)))
(defun mac-child (parent name x)
  (make-frame `((parent-frame . ,parent) (name . ,name) (minibuffer . nil)
                (left . ,x) (top . 20) (width . 12) (height . 4) (no-accept-focus . t))))
;; The requests of one step reach the window system together.
(defun mac-orders ()
  (setq a (selected-frame))
  (modify-frame-parameters a '((name . "A")))
  (setq b (mac-frame "B") c (mac-frame "C"))
  (mac-step "at-once" (list (raise-frame a) (lower-frame b) (mac-order)))
  (sit-for 0.3)
  (mac-step "raise-b" (list (raise-frame b) (mac-order)))
  (mac-step "lower-b" (list (lower-frame b) (mac-order)))
  (mac-step "default" (progn (select-frame c) (list (raise-frame) (mac-order) (lower-frame) (mac-order))))
  (raise-frame a) (make-frame-invisible b) (sit-for 0.2)
  (mac-step "raise-hidden" (list (frame-visible-p b) (raise-frame b) (frame-visible-p b) (mac-order)))
  (mac-step "hide-raise" (list (make-frame-invisible b) (raise-frame b) (frame-visible-p b) (mac-order)))
  (raise-frame a) (make-frame-invisible b) (sit-for 0.2)
  (mac-step "lower-hidden" (list (lower-frame b) (frame-visible-p b)))
  (mac-step "raise-show" (list (raise-frame a) (eq b (make-frame-visible b)) (mac-order)))
  (mac-step "raise-hide" (list (raise-frame c) (make-frame-invisible c) (frame-visible-p c)))
  (make-frame-visible c) (raise-frame a) (sit-for 0.2)
  (setq d (mac-frame "D")) (sit-for 0.4)
  (mac-step "new" (mac-order))
  (mac-step "raise-delete" (list (raise-frame c) (delete-frame d) (mac-order)))
  (raise-frame a) (sit-for 0.2)
  (setq c1 (mac-child a "c1" 10) c2 (mac-child a "c2" 40) c3 (mac-child a "c3" 70))
  (sit-for 0.4)
  (mac-step "raise-c1" (list (raise-frame c1) (mac-order a) (mac-order)))
  (mac-step "raise-c2" (list (raise-frame c2) (mac-order a)))
  (mac-step "lower-c2" (list (lower-frame c2) (mac-order a) (mac-order)))
  (make-frame-invisible c1) (sit-for 0.2)
  (mac-step "raise-hidden-c1" (list (mac-order a) (raise-frame c1) (frame-visible-p c1) (mac-order a)))
  (raise-frame c) (sit-for 0.2)
  (mac-step "raise-c3" (list (raise-frame c3) (mac-order)))
  (delete-frame c3)
  (mac-step "dead" (list (condition-case e (raise-frame c3) (error (car e)))
                         (condition-case e (lower-frame c3) (error (car e)))))
  (mac-step "type" (list (condition-case e (raise-frame 1) (error e))
                         (condition-case e (lower-frame 1) (error e))))
  (modify-frame-parameters c1 '((no-accept-focus . nil)))
  (setq e (mac-frame "E" '(no-accept-focus . t))))
;; Each step has its own timer, because the command loop has to read the focus
;; events. `activate' tells whether the application stayed active.
(defvar mac-steps
  '(("focus-first" (x-focus-frame a))
    ("focus-b" (raise-frame b))
    ("focus-e" (raise-frame e))
    ("focus-a" (raise-frame a))
    ("focus-lower-a" (lower-frame a))
    ("focus-c2" (raise-frame c2))
    ("focus-c1" (raise-frame c1))
    ("focus-root-of-c1" (raise-frame a))
    ("focus-c" (raise-frame c))
    ("focus-raise-then-focus" (progn (raise-frame a) (x-focus-frame b)))
    ("focus-focus-then-raise" (progn (x-focus-frame b) (raise-frame a)))
    ("focus-select-b" (select-frame-set-input-focus b))
    ("focus-a-again" (raise-frame a))
    ("focus-hide-b" (make-frame-invisible b))
    ("focus-raise-hidden-b" (raise-frame b))))
;; Another application can take the focus while the steps run.
(defvar mac-active t)
(defun mac-next (last)
  (when last
    (unless (memq t (mapcar #'frame-focus-state (frame-list)))
      (setq mac-active nil))
    (mac-step last (frame-parameter nil 'name))
    ;; When the key window hides, AppKit chooses the next one and raises it.
    ;; B can be the key window here only if the application is inactive.
    (mac-step (concat (if (string-search "hid" last) "focus-order-" "order-") last)
              (mac-order)))
  (let ((step (pop mac-steps)))
    (if (null step)
        (progn
          (mac-step "activate" mac-active)
          (with-temp-file (getenv "NEOMACS_MAC_RESULT")
            (dolist (l (nreverse mac-out)) (insert l "\n")) (insert "MAC-PASS\n"))
          (kill-emacs 0))
      (eval (cadr step) t)
      (run-at-time 0.4 nil #'mac-next (car step)))))
(run-at-time 1 nil (lambda () (mac-orders) (run-at-time 0.4 nil #'mac-next nil)))
"##;

fn observe(root: &Path, name: &str, binary: &Path) -> String {
    let artifacts = TestScratchDir::new(name).expect("create owned scratch");
    let script = artifacts.join("probe.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &artifacts,
        GuiScenario::new("macos-raise-frame", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(45)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{} output:\n{output}\nstderr:\n{stderr}", binary.display());
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("MAC-PASS"), "{context}");
    output
}

#[test]
fn macos_raise_and_lower_frame_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-raise-frame-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        "macos-raise-frame-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    // `focus-*' lines depend on the active application, the rest does not.
    let split = |output: &str| -> (Vec<String>, Vec<String>) {
        output
            .lines()
            .map(str::to_string)
            .partition(|line| line.starts_with("activate ") || line.starts_with("focus-"))
    };
    let (gnu_focus, gnu_orders) = split(&gnu);
    let (neo_focus, neo_orders) = split(&neo);
    assert_eq!(neo_orders, gnu_orders);
    let stayed_active = |focus: &[String]| focus.iter().any(|line| line == "activate t");
    if stayed_active(&gnu_focus) && stayed_active(&neo_focus) {
        assert_eq!(neo_focus, gnu_focus);
    } else {
        // Without an active application there are no focus events to compare.
        eprintln!("focus steps not compared: an editor was inactive\n{gnu_focus:?}\n{neo_focus:?}");
    }
}
