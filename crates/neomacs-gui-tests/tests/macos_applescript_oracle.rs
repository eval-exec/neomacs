//! AppleScript parity against GNU Emacs 31.1 (`macos-ns`), with a real window
//! (`src/nsfns.m:2384-2510`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

/// `early-init.el` runs before the first window exists, and
/// `before-make-frame-hook` while it is being made. Neither call may hang.
///
/// In `early-init.el` GNU signals an error, because it has not opened its
/// display, and Neomacs has. So only the second result is compared.
const EARLY_INIT_EL: &str = r##";;; -*- lexical-binding: t; -*-
(defvar mac-early (condition-case e (ns-do-applescript "1 + 2") (error e)))
(defvar mac-before-frame nil)
(add-hook 'before-make-frame-hook
          (lambda () (setq mac-before-frame (condition-case e (ns-do-applescript "3 + 4") (error e)))))
"##;

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar mac-out nil)
(defmacro mac-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error (list 'signal err)))) mac-out))
(defun mac-run ()
    (mac-step "early" (list (boundp (quote mac-early)) mac-before-frame))
    (mac-step "script" (mapcar (lambda (s) (condition-case e (ns-do-applescript s) (error e)))
      '("1 + 2" "2.5" "2.6" "\"caf\\u00e9\"" "\"caf\u00e9 \U0001F600\"" "\"\"" "{1, 2}" "true" "return" "" "current date" "syntax (" "error \"x\"" "\"5\" as text" "missing value" "99999999999" "{a:1}")))
  (with-temp-file (getenv "NEOMACS_MAC_RESULT") (dolist (l (nreverse mac-out)) (insert l "\n")) (insert "MAC-PASS\n"))
  (kill-emacs 0))
(run-at-time 1 nil #'mac-run)
"##;

fn observe(root: &Path, name: &str, binary: &Path) -> String {
    let artifacts = TestScratchDir::new(name).expect("create owned scratch");
    let script = artifacts.join("init.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write probe");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(artifacts.join("early-init.el"), EARLY_INIT_EL).expect("write early-init");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &artifacts,
        GuiScenario::new("macos-applescript", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([format!("--init-directory={}", artifacts.display())])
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
fn macos_applescript_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-applescript-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        "macos-applescript-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
