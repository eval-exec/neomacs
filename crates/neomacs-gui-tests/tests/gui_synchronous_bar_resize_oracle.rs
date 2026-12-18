#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Confirms that GUI bar-line changes remain synchronous (`delay=false` in GNU
//! `x_set_tab_bar_lines` / `x_change_tab_bar_height`, `src/xfns.c:1778-1860`),
//! unaffected by the TTY `set_menu_bar_lines`/`set_tab_bar_lines` deferred
//! resize fix (`src/frame.c:244-246, 279-280`).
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

(defun sbr-run ()
  (condition-case err
      (let ((log nil))
        (delete-other-windows)
        (setq frame-inhibit-implied-resize t)
        (tab-bar-mode -1)
        (redisplay t)
        (let ((base-h (window-total-height))
              (base-top (window-pixel-top)))
          (cl-flet ((record (label)
                      (push (format "SBR %s %d %s %s"
                                    label
                                    (or (frame-parameter nil 'tab-bar-lines) 0)
                                    (cond
                                     ((< (window-total-height) base-h) "shrank")
                                     ((= (window-total-height) base-h) "base")
                                     (t "grew"))
                                    (if (> (window-pixel-top) base-top) "moved" "base"))
                            log)))
            (record "baseline")
            (tab-bar-mode 1)
            (record "tb-on-pre")
            (redisplay t)
            (record "tb-on-post")
            (tab-bar-mode -1)
            (record "tb-off-pre")
            (redisplay t)
            (record "tb-off-post")))
        (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
          (dolist (line (nreverse log))
            (insert line "\n"))
          (insert "SBR-DONE\n"))
        (kill-emacs 0))
    (error
     (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
       (insert "ERROR " (prin1-to-string err) "\n"))
     (kill-emacs 1))))

(require 'cl-lib)
(run-with-timer 0.2 nil #'sbr-run)
"##;

fn observe(
    root: &Path,
    artifacts: &neomacs_gui_tests::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = artifacts.join("gui-synchronous-bar-resize.el");
    fs::write(&fixture, FIXTURE_EL).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("gui-synchronous-bar-resize", &fixture),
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
    assert!(output.contains("SBR-DONE"), "{context}");
    output
        .lines()
        .filter(|line| line.starts_with("SBR "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn gui_tab_bar_resize_remains_synchronous_before_redisplay_like_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_gui_tests::TestScratchDir::new("synchronous-bar-resize-display")
        .expect("create owned display scratch");
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("synchronous-bar-resize-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("synchronous-bar-resize-neo")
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
        "GUI tab-bar pre/post-redisplay resize differs from GNU 31.1\nGNU: {gnu:#?}\nNEO: {actual:#?}"
    );
    // Confirm the synchronous contract directly: both pre-redisplay steps must
    // already reflect the new bar state before `(redisplay t)` runs.
    assert_eq!(actual[1], "SBR tb-on-pre 1 shrank moved");
    assert_eq!(actual[3], "SBR tb-off-pre 0 base base");
}
