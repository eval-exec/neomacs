//! Changing the `parent-frame` parameter against GNU Emacs 31.1 (`macos-ns`),
//! with real windows (`src/nsterm.m:1996`, `src/frame.c:3930`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar mac-out nil)
(defun mac-say (tag &rest values) (push (format "%s %S" tag values) mac-out))
(defun mac-finish (code)
  (with-temp-file (getenv "NEOMACS_MAC_RESULT")
    (dolist (l (nreverse mac-out)) (insert l "\n"))
    (when (zerop code) (insert "MAC-PASS\n")))
  (kill-emacs code))
;; Run each step in its own command-loop turn; abort immediately on any unexpected error.
(defun mac-steps (steps)
  (condition-case err
      (progn
        (funcall (car steps))
        (if (cdr steps)
            (run-at-time 0.4 nil #'mac-steps (cdr steps))
          (mac-finish 0)))
    (error
     (mac-say "error" err)
     (mac-finish 1))))
(defvar a) (defvar b) (defvar c)
(defun mac-name (frame) (and frame (frame-parameter frame 'name)))
(defun mac-order () (mapcar #'mac-name (frame-list-z-order)))
;; `frame-restack' moves windows, so the order shows whether each one exists.
(defun mac-show (tag)
  (mac-say tag (mapcar (lambda (f) (list (mac-name f) (mac-name (frame-parameter f 'parent-frame))
                                         (frame-visible-p f)
                                         (frame-text-width f) (frame-text-height f)))
                       (list b c))
           (length (mac-order))
           ;; `frame-restack' orders frames with one parent.
           (unless (or (frame-parameter b 'parent-frame) (frame-parameter c 'parent-frame))
             (frame-restack b a t) (frame-restack c b t) (mac-order))))
(defun mac-frame (name &rest parameters)
  (make-frame `((name . ,name) (minibuffer . nil) ,@parameters)))
(defun mac-parent (frame parent) (set-frame-parameter frame 'parent-frame parent))
(tool-bar-mode -1)
(run-at-time 0.8 nil #'mac-steps
 (list
  (lambda () (setq a (selected-frame)) (set-frame-parameter a 'name "A")
    (setq b (mac-frame "B") c (mac-frame "C" `(parent-frame . ,a) '(left . 20) '(top . 60))))
  (lambda () (dolist (f (list b c)) (set-frame-size f 30 8)))
  (lambda () (mac-show "start") (mac-parent c nil))
  (lambda () (mac-show "c-top") (mac-parent c b))
  (lambda () (mac-show "c-in-b") (mac-parent c a))
  (lambda () (mac-show "c-in-a") (mac-parent b a))
  (lambda () (mac-show "b-in-a") (mac-parent b c))
  (lambda () (mac-show "b-in-c") (mac-parent b nil) (mac-parent c nil))
  (lambda () (mac-show "all-top")
    ;; Top-level -> child -> top-level in one command batch must keep B's window.
    (mac-parent b a) (mac-parent b nil))
  (lambda () (mac-show "b-roundtrip")
    (mac-say "refused"
             (mapcar (lambda (p) (condition-case e (mac-parent c p) (error e))) (list 'x 5 c))
             (mac-name (frame-parameter c 'parent-frame)))
    (delete-frame b) (mac-say "dead" (condition-case e (mac-parent c b) (error e))))))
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
        GuiScenario::new("macos-parent-frame", &script),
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
    assert!(
        !output.lines().any(|line| line.starts_with("error ")),
        "{context}"
    );
    assert!(output.contains("MAC-PASS"), "{context}");
    for tag in [
        "start ",
        "c-top ",
        "c-in-b ",
        "c-in-a ",
        "b-in-a ",
        "b-in-c ",
        "all-top ",
        "b-roundtrip ",
        "refused ",
        "dead ",
    ] {
        assert!(output.contains(tag), "missing {tag} in {context}");
    }
    output
}

#[test]
fn macos_parent_frame_changes_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-parent-frame-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        "macos-parent-frame-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
