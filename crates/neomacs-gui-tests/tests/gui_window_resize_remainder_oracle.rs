#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Attested live GNU 31.1 GUI oracle for odd-remainder distribution when
//! growing and shrinking 2- and 3-window vertical splits on X11 via both
//! explicit frame resizes (`set-frame-size`) and synchronous bar resizes
//! (`tab-bar-mode`).
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const FIXTURE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil
      native-comp-jit-compilation nil
      native-comp-async-report-warnings-errors 'silent
      redisplay-dont-pause t)

(require 'cl-lib)

(defvar gwrr-log nil)

(defun gwrr-snap (label wins)
  (push (format "GWRR %s root=%d h=%S n=%S"
                label
                (window-total-height (frame-root-window))
                (mapcar #'window-total-height wins)
                (mapcar (lambda (w) (round (* 1000 (window-normal-size w)))) wins))
        gwrr-log))

(defun gwrr-set-height (h)
  (set-frame-size (selected-frame) 80 h)
  (let ((i 0))
    (while (and (< i 50) (/= (frame-height) h))
      (accept-process-output nil 0.02)
      (setq i (1+ i))))
  (redisplay t))

(defun gwrr-run ()
  (condition-case err
      (progn
        (sit-for 0.05)
        (setq frame-inhibit-implied-resize t)
        (scroll-bar-mode -1)
        (tool-bar-mode -1)
        (menu-bar-mode -1)
        (tab-bar-mode -1)

        ;; 1. 2-window vertical split + synchronous tab-bar-mode toggle + odd set-frame-size
        (delete-other-windows)
        (gwrr-set-height 31)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (ws (list w0 w1)))
          (redisplay t)
          (gwrr-snap "v2-init-30" ws)
          (tab-bar-mode 1)
          (gwrr-snap "v2-tb-on-pre" ws)
          (tab-bar-mode -1)
          (gwrr-snap "v2-tb-off-pre" ws)
          (gwrr-set-height 32)
          (gwrr-snap "v2-sfs-31" ws)
          (gwrr-set-height 34)
          (gwrr-snap "v2-sfs-33" ws)
          (gwrr-set-height 33)
          (gwrr-snap "v2-sfs-32" ws)
          (gwrr-set-height 30)
          (gwrr-snap "v2-sfs-29" ws))

        ;; 2. 3-window unbalanced split (0.25 / 0.25 / 0.50) + odd set-frame-size
        (delete-other-windows)
        (gwrr-set-height 31)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (w2 (split-window-below))
               (ws (list w0 w2 w1)))
          (redisplay t)
          (gwrr-snap "v3-split-30" ws)
          (gwrr-set-height 32)
          (gwrr-snap "v3-split-31" ws)
          (gwrr-set-height 34)
          (gwrr-snap "v3-split-33" ws)
          (gwrr-set-height 30)
          (gwrr-snap "v3-split-29" ws))

        ;; 3. 3-window balanced split + odd set-frame-size
        (delete-other-windows)
        (gwrr-set-height 31)
        (let* ((w0 (selected-window))
               (w1 (split-window-below))
               (w2 (split-window-below))
               (ws (list w0 w2 w1)))
          (balance-windows)
          (redisplay t)
          (gwrr-snap "v3-bal-30" ws)
          (gwrr-set-height 32)
          (gwrr-snap "v3-bal-31" ws)
          (gwrr-set-height 33)
          (gwrr-snap "v3-bal-32" ws)
          (gwrr-set-height 30)
          (gwrr-snap "v3-bal-29" ws)
          (gwrr-set-height 29)
          (gwrr-snap "v3-bal-28" ws))

        (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
          (dolist (line (nreverse gwrr-log))
            (insert line "\n"))
          (insert "GWRR-DONE\n"))
        (kill-emacs 0))
    (error
     (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
       (insert "ERROR " (prin1-to-string err) "\n"))
     (kill-emacs 1))))

(run-with-idle-timer 0.1 nil #'gwrr-run)
"##;

fn observe(
    root: &Path,
    artifacts: &neomacs_gui_tests::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = artifacts.join("gui-window-resize-remainder.el");
    fs::write(&fixture, FIXTURE_EL).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("gui-window-resize-remainder", &fixture),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("GWRR-DONE"), "{context}");
    output
        .lines()
        .filter(|line| line.starts_with("GWRR "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn gui_vertical_split_odd_remainder_matches_gnu_for_2_and_3_windows_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_gui_tests::TestScratchDir::new("window-resize-remainder-display")
        .expect("create owned display scratch");
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("window-resize-remainder-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("window-resize-remainder-neo")
        .expect("create owned Neo scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let gnu = observe(
        &root,
        &gnu_artifacts,
        GuiBackend::LinuxX11,
        &oracle.executable_path(),
        &gnu_session.env(),
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let actual = observe(
        &root,
        &neo_artifacts,
        GuiBackend::LinuxX11,
        &neo,
        &neo_session.env(),
    );

    assert_eq!(
        actual, gnu,
        "GUI vertical split odd-remainder distribution differs from GNU 31.1\nGNU: {gnu:#?}\nNEO: {actual:#?}"
    );
}
