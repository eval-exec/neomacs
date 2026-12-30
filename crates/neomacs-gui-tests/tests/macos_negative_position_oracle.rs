//! Frame positions counted from the right and bottom edges against GNU Emacs
//! 31.1 (`macos-ns`), with real windows (`gui_figure_window_size` and
//! `gui_set_frame_parameters_1` in `src/frame.c`, `ns_set_offset` in
//! `src/nsterm.m`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil default-frame-alist nil)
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
(defvar f nil)
(defvar made nil)
(defun mac-show (tag frame)
  (mac-say tag (frame-position frame)
           (frame-parameter frame 'left) (frame-parameter frame 'top)))
(defun mac-frame (&rest parameters)
  (make-frame `((width . 40) (height . 10) ,@parameters)))
;; Two turns: start from a known place and apply PARAMETERS, then report.
(defun mac-move (tag &rest parameters)
  (list (lambda ()
          (set-frame-position f 200 300)
          (modify-frame-parameters f parameters))
        (lambda () (mac-show tag f))))
(run-at-time 0.8 nil #'mac-steps
 (append
  (list
   ;; The command line put the first frame at -10-20, with a tool bar.
   (lambda () (mac-show "first" (selected-frame)) (tool-bar-mode -1))
   (lambda ()
     (setq made
           (mapcar
            (lambda (entry) (cons (car entry) (apply #'mac-frame (cdr entry))))
            '(("new-integers" (left . -10) (top . -20))
              ("new-minus" (left . -) (top . -))
              ("new-lists" (left . (- 30)) (top . (- -5)))
              ("new-left" (left . -10))
              ("new-top" (top . -10))
              ("new-mixed" (left . -10) (top . 60))
              ("new-undecorated" (left . -10) (top . -20) (undecorated . t))
              ;; The tool bar makes the window taller after it is placed.
              ("new-tool-bar" (left . -10) (top . -100) (tool-bar-lines . 1))
              ("new-hidden" (left . -10) (top . -20) (visibility . nil))))))
   (lambda ()
     (dolist (entry made) (mac-show (car entry) (cdr entry)))
     (make-frame-visible (cdr (assoc "new-hidden" made))))
   (lambda ()
     (mac-show "new-shown" (cdr (assoc "new-hidden" made)))
     (dolist (entry made) (delete-frame (cdr entry)))
     (setq f (mac-frame))))
  (mac-move "integers" '(left . -10) '(top . -20))
  (mac-move "minus" '(left . -) '(top . -))
  (mac-move "lists" '(left . (- 30)) '(top . (- 40)))
  (mac-move "left-only" '(left . -10))
  (mac-move "top-only" '(top . -10))
  (mac-move "near-left-only" '(left . 50))
  (mac-move "near-top-only" '(top . 70))
  (mac-move "mixed" '(left . -10) '(top . 60))
  (mac-move "resized" '(width . 50) '(height . 14) '(left . -10) '(top . -20))
  (mac-move "off-left" '(left . (+ -30)))
  (list
   ;; `set-frame-position' takes a negative offset literally on NS.
   (lambda () (set-frame-position f -30 60))
   (lambda ()
     (mac-show "literal" f)
     ;; Putting back the reported parameters keeps the frame where it was.
     (let ((left (frame-parameter f 'left)) (top (frame-parameter f 'top)))
       (set-frame-position f 200 300)
       (modify-frame-parameters f `((left . ,left) (top . ,top)))))
   (lambda () (mac-show "restored" f)))))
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
        GuiScenario::new("macos-negative-position", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "--geometry=40x10-10-20".to_string(),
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
        "first ",
        "new-integers ",
        "new-tool-bar ",
        "new-shown ",
        "integers ",
        "minus ",
        "lists ",
        "left-only ",
        "top-only ",
        "near-left-only ",
        "near-top-only ",
        "mixed ",
        "resized ",
        "off-left ",
        "literal ",
        "restored ",
    ] {
        assert!(output.contains(tag), "missing {tag} in {context}");
    }
    output
}

#[test]
fn macos_negative_position_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(
        &root,
        "macos-negative-position-gnu",
        &oracle.executable_path(),
    );
    let neo = observe(
        &root,
        "macos-negative-position-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
