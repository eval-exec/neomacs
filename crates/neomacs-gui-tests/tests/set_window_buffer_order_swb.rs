//! swb order r2: GNU `set_window_buffer` installs the buffer and runs its
//! bookkeeping before the fallible fringe / scroll-bar setters, and applies
//! margins LAST (src/window.c:4347-4411, 4473). The reviewer's 77-row probe
//! (tmp/v10x/integ-inbox/swb-order-REVIEW-62f86a5847.md) runs against the
//! attested GNU 31.1 X11 oracle.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const CASES: usize = 77;

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/set-window-buffer-order-swb.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("set-window-buffer-order-swb", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(90)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(
        output.contains("(end "),
        "fixture must reach its final row: {context}"
    );
    let records: Vec<String> = output
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), CASES, "{context}");
    records
}

#[test]
fn set_window_buffer_chrome_order_matches_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-set-window-buffer-order-swb")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    let gnu_scratch = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-set-window-buffer-order-swb-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(gnu_scratch.clone());
    let gnu = observe(
        &root,
        &gnu_scratch,
        oracle.executable_path(),
        &session.env(),
    );
    let neo_scratch = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-set-window-buffer-order-swb-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(neo_scratch.clone());
    let actual = observe(&root, &neo_scratch, neo, &session.env());
    let diverging: Vec<String> = gnu
        .iter()
        .zip(&actual)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("  gnu {gnu}\n  neo {neo}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} of {CASES} swb chrome-order rows differ from GNU 31.1:\n{}",
        diverging.len(),
        diverging.join("\n")
    );
}
