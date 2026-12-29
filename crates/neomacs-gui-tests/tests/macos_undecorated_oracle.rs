//! The `undecorated` frame parameter against GNU Emacs 31.1 (`macos-ns`), with
//! real windows (`src/nsterm.m:1961`, `src/nsfns.m:1402`).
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
;; Run each step in its own command-loop turn; abort immediately on any error.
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
;; The text height and the title bar make the outer height. The position is
;; relative to the one the frame had first.
(defun mac-geometry (frame)
  (let ((geometry (frame-geometry frame)))
    (list (frame-parameter frame 'undecorated)
          (cdr (assq 'title-bar-size geometry))
          (cdr (cdr (assq 'outer-size geometry)))
          (frame-text-height frame)
          (equal (frame-position frame) (frame-parameter frame 'mac-position))
          (frame-visible-p frame))))
(defun mac-show (tag) (apply #'mac-say tag (mapcar #'mac-geometry (list a b c))))
(defun mac-frame (name &rest parameters)
  (make-frame `((name . ,name) (width . 40) (height . 10) ,@parameters)))
(tool-bar-mode -1)
(run-at-time 0.8 nil #'mac-steps
 (list
  (lambda () (setq a (selected-frame))
    (modify-frame-parameters a '((name . "A") (width . 40) (height . 10)))
    (setq b (mac-frame "B" '(undecorated . t)) c (mac-frame "C")))
  (lambda () (dolist (f (list a b c)) (set-frame-parameter f 'mac-position (frame-position f)))
    (mac-show "created") (set-frame-parameter c 'undecorated t))
  (lambda () (mac-show "c-off") (set-frame-parameter c 'undecorated nil))
  (lambda () (mac-show "c-on")
    ;; Two toggles in one command batch must not ratchet outer/text height.
    (set-frame-parameter c 'undecorated t)
    (set-frame-parameter c 'undecorated nil))
  (lambda () (mac-show "c-batch-roundtrip") (set-frame-parameter b 'undecorated nil))
  (lambda () (mac-show "b-on") (set-frame-parameter a 'undecorated t))
  (lambda () (mac-show "a-off") (set-frame-parameter a 'undecorated nil))
  (lambda () (mac-show "a-on") (make-frame-invisible c))
  (lambda () (set-frame-parameter c 'undecorated t))
  (lambda () (mac-show "hidden-off") (make-frame-visible c))
  (lambda () (mac-show "shown-off"))))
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
        GuiScenario::new("macos-undecorated", &script),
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
        "created ",
        "c-off ",
        "c-on ",
        "c-batch-roundtrip ",
        "b-on ",
        "a-off ",
        "a-on ",
        "hidden-off ",
        "shown-off ",
    ] {
        assert!(output.contains(tag), "missing {tag} in {context}");
    }
    output
}

#[test]
fn macos_undecorated_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-undecorated-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        "macos-undecorated-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
