//! #855 D1b layer 2b: `posn-at-point` via `posn-at-x-y` and `(dx . dy)` offsets
//! against attested GNU Emacs 31.1 on X11.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const CASES: usize = 64;

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/posn-at-point-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("posn-at-point-oracle", &fixture),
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
            // Explicit hang-avoidance cap only; the fixture exits after its
            // last case.
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
    let records: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("POSN-2B "))
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), CASES, "{context}");
    records
}

#[test]
fn posn_at_point_via_posn_at_x_y_and_dx_dy_match_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-posn-at-point-gui-oracle")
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
    let run_scratch_1 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-posn_at_point_gui_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_2 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-posn_at_point_gui_oracle-{}", "neo"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(&root, &run_scratch_2, neo, &session.env());
    let diverging: Vec<String> = gnu
        .iter()
        .zip(&actual)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("  gnu {gnu}\n  neo {neo}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} of {CASES} cases differ from GNU 31.1:\n{}",
        diverging.len(),
        diverging.join("\n")
    );
}
