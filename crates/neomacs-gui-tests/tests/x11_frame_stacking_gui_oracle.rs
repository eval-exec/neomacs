//! Live X11 top-level and child-frame stacking parity against GNU Emacs 31.1
//! (`linux-gtk3`, `src/xfns.c:7040-7202`).
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use neomacs_infra::display::start_xvfb_with_dpi;
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar x11-stack-out nil)
(defmacro x11-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error (list 'signal (car err))))) x11-stack-out))
(defun x11-order (&optional frame)
  (mapcar (lambda (f) (frame-parameter f 'name)) (frame-list-z-order frame)))
(defun x11-child (parent name x)
  (make-frame `((parent-frame . ,parent) (name . ,name) (minibuffer . nil)
                (left . ,x) (top . 20) (width . 12) (height . 4) (no-accept-focus . t))))
(defun x11-run ()
  (let* ((a (selected-frame)) b c d c1 c2 c3 g)
    (modify-frame-parameters a '((name . "A")))
    (setq b (make-frame '((name . "B") (width . 32) (height . 10)))
          c (make-frame '((name . "C") (width . 32) (height . 10))))
    (sit-for 0.4)
    (x11-step "b-above-c" (progn (frame-restack b c t) (sit-for 0.2) (x11-order)))
    (x11-step "b-below-c" (progn (frame-restack b c nil) (sit-for 0.2) (x11-order)))
    (x11-step "a-above-c" (progn (frame-restack a c t) (sit-for 0.2) (x11-order)))
    (x11-step "self" (progn (frame-restack a a) (sit-for 0.1) (x11-order)))
    (setq d (make-frame '((name . "D") (width . 32) (height . 10))))
    (sit-for 0.3)
    (x11-step "restack-then-delete"
              (progn (frame-restack a d nil)
                     (delete-frame d)
                     (sit-for 0.2)
                     (x11-order)))
    (setq c1 (x11-child a "c1" 10)
          c2 (x11-child a "c2" 40)
          c3 (x11-child a "c3" 70))
    (sit-for 0.3)
    (x11-step "c1-above-c2" (progn (frame-restack c1 c2 t) (sit-for 0.1) (x11-order a)))
    (x11-step "c3-below-c2" (progn (frame-restack c3 c2 nil) (sit-for 0.1) (x11-order a)))
    (x11-step "c3-above-c1" (progn (frame-restack c3 c1 t) (sit-for 0.1) (x11-order a)))
    (setq g (x11-child c1 "g" 5))
    (sit-for 0.2)
    ;; X11 scopes root queries to top-level frames and frame queries to direct children.
    (x11-step "direct-children-scope"
              (list (x11-order) (x11-order a) (x11-order c1) (x11-order g)))
    (x11-step "other-parent"
              (list (frame-restack c1 b t)
                    (frame-restack g c1 t)
                    (frame-restack b g)))
    (x11-step "open-display-name"
              (equal (x-frame-list-z-order (frame-parameter a 'display))
                     (x-frame-list-z-order)))
    (delete-frame b)
    (sit-for 0.1)
    (x11-step "dead-frame" (x-frame-restack a b)))
  (with-temp-file (getenv "NEOMACS_X11_STACK_RESULT")
    (dolist (line (nreverse x11-stack-out))
      (insert line "\n"))
    (insert "X11-STACK-PASS\n"))
  (kill-emacs 0))
(run-at-time 0.5 nil #'x11-run)
"##;

fn observe(root: &Path, label: &str, binary: &Path) -> String {
    let artifacts = neomacs_test_env::TestScratchDir::new(label).expect("create owned GUI scratch");
    let session = start_xvfb_with_dpi(&artifacts.join("xvfb"), 1280, 800, 96)
        .expect("start Xvfb for X11 frame stacking oracle");
    let script = artifacts.join("probe.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write probe script");

    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("x11-frame-stacking", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env("WINIT_UNIX_BACKEND", "x11")
    .with_env("GDK_BACKEND", "x11")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env(
        "NEOMACS_X11_STACK_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .expect("run X11 frame stacking probe");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{} output:\n{output}\nstderr:\n{stderr}", binary.display());
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("X11-STACK-PASS"), "{context}");
    output
}

#[test]
fn x11_frame_stacking_matches_gnu_oracle() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned linux-gtk3 GNU Emacs 31.1 oracle"
    );
    let neo = neomacs_test_env::neomacs_binary_path(&root);
    let gnu = observe(&root, "x11-frame-stacking-gnu", &oracle.executable_path());
    let actual = observe(&root, "x11-frame-stacking-neo", &neo);
    assert_eq!(
        actual, gnu,
        "X11 frame stacking differs from GNU Emacs 31.1\ngnu:\n{gnu}\nneo:\n{actual}"
    );
}
