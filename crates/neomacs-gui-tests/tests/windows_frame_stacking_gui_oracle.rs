//! Live Win32 top-level and child-frame stacking parity against GNU Emacs 31.1
//! (`windows-w32`, `src/w32fns.c:9575-9695`).
#![cfg(target_os = "windows")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar w32-stack-out nil)
(defmacro w32-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error (list 'signal (car err))))) w32-stack-out))
(defun w32-order (&optional frame)
  (mapcar (lambda (f) (frame-parameter f 'name)) (frame-list-z-order frame)))
(defun w32-child (parent name x)
  (make-frame `((parent-frame . ,parent) (name . ,name) (minibuffer . nil)
                (left . ,x) (top . 20) (width . 12) (height . 4) (no-accept-focus . t))))
(defun w32-run ()
  (let* ((a (selected-frame)) b c d c1 c2 c3 g)
    (modify-frame-parameters a '((name . "A")))
    (setq b (make-frame '((name . "B") (width . 32) (height . 10)))
          c (make-frame '((name . "C") (width . 32) (height . 10))))
    (sit-for 0.4)
    (w32-step "b-above-c" (progn (frame-restack b c t) (sit-for 0.2) (w32-order)))
    (w32-step "b-below-c" (progn (frame-restack b c nil) (sit-for 0.2) (w32-order)))
    (w32-step "a-above-c" (progn (frame-restack a c t) (sit-for 0.2) (w32-order)))
    (w32-step "self" (progn (frame-restack a a) (sit-for 0.1) (w32-order)))
    (setq d (make-frame '((name . "D") (width . 32) (height . 10))))
    (sit-for 0.3)
    (w32-step "restack-then-delete"
              (progn (frame-restack a d nil)
                     (delete-frame d t)
                     (sit-for 0.2)
                     (w32-order)))
    (setq c1 (w32-child a "c1" 10)
          c2 (w32-child a "c2" 40)
          c3 (w32-child a "c3" 70))
    (sit-for 0.3)
    (w32-step "c1-above-c2" (progn (frame-restack c1 c2 t) (sit-for 0.1) (w32-order a)))
    (w32-step "c3-below-c2" (progn (frame-restack c3 c2 nil) (sit-for 0.1) (w32-order a)))
    (w32-step "c3-above-c1" (progn (frame-restack c3 c1 t) (sit-for 0.1) (w32-order a)))
    (setq g (w32-child c1 "g" 5))
    (sit-for 0.2)
    ;; Win32 scopes root queries to top-level frames and frame queries to direct children.
    (w32-step "direct-children-scope"
              (list (w32-order) (w32-order a) (w32-order c1) (w32-order g)))
    (w32-step "other-parent"
              (list (frame-restack c1 b t)
                    (frame-restack g c1 t)
                    (frame-restack b g)))
    (delete-frame b t)
    (sit-for 0.1)
    (w32-step "dead-frame" (w32-frame-restack a b)))
  (with-temp-file (getenv "NEOMACS_W32_STACK_RESULT")
    (dolist (line (nreverse w32-stack-out))
      (insert line "\n"))
    (insert "W32-STACK-PASS\n"))
  (kill-emacs 0))
(run-at-time 0.5 nil #'w32-run)
"##;

fn plain_windows_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        return format!(r"\\{}", &text[8..]);
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

#[test]
fn plain_windows_path_strips_verbatim_drive_and_unc_prefixes() {
    assert_eq!(
        plain_windows_path(Path::new(r"\\?\C:\Users\dev\neomacs.exe")),
        r"C:\Users\dev\neomacs.exe"
    );
    assert_eq!(
        plain_windows_path(Path::new(r"\\?\UNC\server\share\neomacs.exe")),
        r"\\server\share\neomacs.exe"
    );
    assert_eq!(
        plain_windows_path(Path::new(r"\\?\unc\server\share\neomacs.exe")),
        r"\\server\share\neomacs.exe"
    );
    assert_eq!(
        plain_windows_path(Path::new(r"C:\Users\dev\neomacs.exe")),
        r"C:\Users\dev\neomacs.exe"
    );
    assert_eq!(
        plain_windows_path(Path::new(r"\\server\share\neomacs.exe")),
        r"\\server\share\neomacs.exe"
    );
}

fn observe(root: &Path, label: &str, binary: &Path) -> String {
    let artifacts = neomacs_test_env::TestScratchDir::new(label).expect("create owned GUI scratch");
    let script = artifacts.join("probe.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write probe script");

    let binary_plain = std::path::PathBuf::from(plain_windows_path(binary));
    let script_plain = plain_windows_path(&script);
    let result_plain = plain_windows_path(&result_path);

    let plan = GuiTestPlan::new(
        GuiBackend::Windows,
        root,
        &artifacts,
        GuiScenario::new("windows-frame-stacking", &script),
    )
    .without_paint_proof()
    .with_program(binary_plain)
    .with_args(["-Q".to_string(), "-l".to_string(), script_plain])
    .with_env("NEOMACS_W32_STACK_RESULT", result_plain);
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .expect("run Win32 frame stacking probe");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{} output:\n{output}\nstderr:\n{stderr}", binary.display());
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("W32-STACK-PASS"), "{context}");
    output
}

#[test]
fn windows_frame_stacking_matches_gnu_oracle() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned windows-w32 GNU Emacs 31.1 oracle"
    );
    let neo = neomacs_test_env::neomacs_binary_path(&root);
    let gnu = observe(
        &root,
        "windows-frame-stacking-gnu",
        &oracle.executable_path(),
    );
    let actual = observe(&root, "windows-frame-stacking-neo", &neo);
    assert_eq!(
        actual, gnu,
        "Win32 frame stacking differs from GNU Emacs 31.1\ngnu:\n{gnu}\nneo:\n{actual}"
    );
}
