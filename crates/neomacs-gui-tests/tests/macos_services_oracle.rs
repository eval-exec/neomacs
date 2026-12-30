//! Services parity against GNU Emacs 31.1 (`macos-ns`), with a real window
//! (`src/nsfns.m:2331-2380`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

/// The converter ships with macOS and shows no window.
const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defun mac-try (service text)
  (condition-case e (ns-perform-service service text) (quit e) (error e)))
(defun mac-run ()
  (let ((out (list (mac-try "Convert Text to Full Width" "Abc 1")
                   (mac-try "Convert Text to Full Width" "caf\u00e9\nline")
                   (mac-try "Convert Text to Full Width" nil)
                   (mac-try "No Such Service" "x")
                   (mac-try "Convert Text to Full Width" 5)
                   (ns-list-services))))
    (with-temp-file (getenv "NEOMACS_MAC_RESULT")
      (insert (format "%S\nMAC-PASS\n" out))))
  (kill-emacs 0))
(run-at-time 1 nil #'mac-run)
"##;

fn observe(root: &Path, name: &str, binary: &Path) -> String {
    let artifacts = TestScratchDir::new(name).expect("create owned scratch");
    let script = artifacts.join("init.el");
    let result_path = artifacts.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &artifacts,
        GuiScenario::new("macos-services", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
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
fn macos_services_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, "macos-services-gnu", &oracle.executable_path());
    assert!(
        gnu.starts_with("(\"\u{ff21}"),
        "unmet prerequisite: macOS service \"Convert Text to Full Width\" did not return converted text in GNU Emacs:\n{gnu}"
    );
    let neo = observe(
        &root,
        "macos-services-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
