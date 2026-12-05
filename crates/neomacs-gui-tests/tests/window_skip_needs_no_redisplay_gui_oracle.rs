//! Attested X11 GUI oracle for GNU `needs_no_redisplay(w)` window skipping
//! (`src/xdisp.c:14213-14231, 20479`, F4).
//!
//! Verifies against the pinned GNU Emacs 31.1 oracle (`linux-gtk3`) that
//! untouched windows whose GNU `needs_no_redisplay(w)` is true are skipped
//! without re-evaluating `:eval` forms in `header-line-format`,
//! `tab-line-format`, or `mode-line-format` — including when global
//! `setq-default header-line-format` / `tab-line-format` transitions
//! `nil <-> (:eval ...)` from another buffer — while still waking cleanly
//! on `force-mode-line-update t`, buffer edits, `set-face-attribute`, or a
//! sibling `:eval` side effect mid-pass.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn observe(
    root: &Path,
    artifacts: &Path,
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
    extra_env: &[(&str, &str)],
) -> String {
    let fixture =
        root.join("crates/neomacs-gui-tests/fixtures/window-skip-needs-no-redisplay-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("window-skip-needs-no-redisplay-oracle", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_WSKIP_ORACLE_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    for (key, value) in extra_env {
        plan = plan.with_env(*key, *value);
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
    assert!(output.contains("WSKIP-ORACLE-PASS"), "{context}");
    output
        .lines()
        .next()
        .unwrap_or_else(|| panic!("missing result line\n{context}"))
        .to_owned()
}

#[test]
fn window_skip_needs_no_redisplay_matches_gnu_gui_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = root.join("target/neomacs-gui-tests/window-skip-needs-no-redisplay-oracle/x11");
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
        &artifacts.join("gnu"),
        GuiBackend::LinuxX11,
        oracle.executable_path(),
        &gnu_session.env(),
        &[],
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let actual_default = observe(
        &root,
        &artifacts.join("neo-default"),
        GuiBackend::LinuxX11,
        neo.clone(),
        &neo_session.env(),
        &[("NEOMACS_REDISPLAY_GNU_HOOKS", "off")],
    );
    drop(neo_session);

    assert_eq!(
        actual_default, gnu,
        "Neomacs GUI needs_no_redisplay window-skip parity (default policy) diverged from attested GNU Emacs 31.1"
    );

    let gnu_hooks_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-gnu-hooks-session"))
        .unwrap();
    let actual_gnu_hooks = observe(
        &root,
        &artifacts.join("neo-gnu-hooks"),
        GuiBackend::LinuxX11,
        neo,
        &gnu_hooks_session.env(),
        &[("NEOMACS_REDISPLAY_GNU_HOOKS", "on")],
    );
    drop(gnu_hooks_session);

    assert_eq!(
        actual_gnu_hooks, gnu,
        "Neomacs GUI needs_no_redisplay window-skip parity (GNU hooks policy) diverged from attested GNU Emacs 31.1"
    );
}
