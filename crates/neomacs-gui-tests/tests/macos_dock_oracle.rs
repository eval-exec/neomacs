//! Lisp results of the Dock functions against GNU Emacs 31.1 (`macos-ns`), with
//! a real window (`src/nsfns.m:3779-3903`). The icon itself is not observed.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

// `sit-for`'s own value is not recorded: Neomacs leaves a `switch-frame` event
// pending after `make-frame` and GNU does not, which these functions do not
// affect.
const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar mac-out nil)
(defmacro mac-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error (list 'signal err)))) mac-out))
(defun mac-run ()
    (mac-step "badge" (list (ns-badge "7") (progn (sit-for 0.3) nil) (ns-badge nil)))
    (mac-step "attention" (list (ns-request-user-attention 'informational) (ns-request-user-attention 'critical) (ns-request-user-attention nil)))
    (mac-step "progress" (list (ns-progress-indicator 0.5) (progn (sit-for 0.5) nil) (ns-progress-indicator 1.0) (ns-progress-indicator 2.0) (ns-progress-indicator 1) (ns-progress-indicator nil)))
    (mac-step "taskbar" (progn (require 'system-taskbar) (system-taskbar-mode 1) (prog1 (list system-taskbar-mode system-taskbar--back-end) (system-taskbar-mode -1))))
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
        GuiScenario::new("macos-dock", &script),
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
fn macos_dock_functions_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-dock-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        "macos-dock-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
