//! Window stacking parity against GNU Emacs 31.1 (`macos-ns`), with real
//! windows (`src/nsfns.m:1626-1690`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar mac-out nil)
(defmacro mac-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error (list 'signal err)))) mac-out))
(defun mac-order (&optional frame)
  (mapcar (lambda (f) (frame-parameter f 'name)) (frame-list-z-order frame)))
(defun mac-child (parent name x)
  (make-frame `((parent-frame . ,parent) (name . ,name) (minibuffer . nil)
                (left . ,x) (top . 20) (width . 12) (height . 4) (no-accept-focus . t))))
(defun mac-run ()
  (let* ((a (selected-frame)) b c c1 c2 c3 g)
    (modify-frame-parameters a '((name . "A")))
    (setq b (make-frame '((name . "B") (width . 40) (height . 10)))
          c (make-frame '((name . "C") (width . 40) (height . 10))))
    (mac-step "count-now" (length (mac-order)))
    (mac-step "restack-now" (list (frame-restack a c t) (mac-order)))
    (sit-for 0.5)
    (mac-step "settled" (mac-order))
    (mac-step "c-below-b" (list (frame-restack c b) (mac-order)))
    (mac-step "a-below-c" (list (frame-restack a c) (mac-order)))
    (mac-step "a-above-b" (list (frame-restack a b t) (mac-order)))
    (mac-step "self" (list (frame-restack a a) (mac-order)))
    (setq g (make-frame '((name . "D") (width . 40) (height . 10))))
    (sit-for 0.5)
    (mac-step "d-lowest" (list (frame-restack a b t) (frame-restack g c) (mac-order)))
    (mac-step "restack-then-delete" (list (frame-restack a g) (delete-frame g) (mac-order)))
    (mac-step "a-back" (list (frame-restack a b t) (mac-order)))
    (setq c1 (mac-child a "c1" 10) c2 (mac-child a "c2" 40) c3 (mac-child a "c3" 70))
    (sit-for 0.5)
    (mac-step "children" (mac-order a))
    (mac-step "c1-above-c2" (list (frame-restack c1 c2 t) (mac-order a)))
    (mac-step "c3-below-c2" (list (frame-restack c3 c2) (mac-order a)))
    (mac-step "c3-above-c1" (list (frame-restack c3 c1 t) (mac-order a)))
    (setq g (mac-child c1 "g" 5))
    (sit-for 0.3)
    (mac-step "grandchild" (list (mac-order a) (mac-order c1) (mac-order g)))
    (mac-step "other-parent" (list (frame-restack c1 b t) (frame-restack g c1 t) (frame-restack b g)))
    (mac-step "all" (mac-order))
    (make-frame-invisible c1) (sit-for 0.3)
    (mac-step "hidden-child" (list (mac-order a) (mac-order)))
    (make-frame-invisible b t) (sit-for 0.3)
    (mac-step "hidden-frame" (mac-order))
    (mac-step "dead" (progn (delete-frame b) (condition-case e (ns-frame-restack a b) (error (car e)))))
    (mac-step "string" (length (ns-frame-list-z-order "x")))
    (mac-step "own-parent" (modify-frame-parameters a `((parent-frame . ,a))))
    (mac-step "circular-parent" (modify-frame-parameters a `((parent-frame . ,g))))
    (mapc #'delete-frame (list c2 c3 g c1))
    (setq b (make-frame '((name . "E") (width . 40) (height . 10)))
          g (make-frame '((name . "F") (width . 40) (height . 10))))
    (sit-for 0.5)
    (mac-step "new-parent" (progn (modify-frame-parameters g `((parent-frame . ,c)))
                                  (list (mac-order c) (length (mac-order)))))
    (delete-frame g)
    (mac-step "e-lowest" (list (frame-restack a c t) (frame-restack b c) (mac-order)))
    (mac-step "restack-then-delete-first" (list (frame-restack b a t) (delete-frame a t) (mac-order))))
  (with-temp-file (getenv "NEOMACS_MAC_RESULT") (dolist (l (nreverse mac-out)) (insert l "\n")) (insert "MAC-PASS\n"))
  (kill-emacs 0))
(run-at-time 1 nil #'mac-run)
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
        GuiScenario::new("macos-frame-stacking", &script),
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
fn macos_stacking_functions_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-frame-stacking-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        "macos-frame-stacking-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
