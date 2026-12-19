//! The `font-backend` frame parameter on an X11 frame follows GNU's
//! `gui_set_font_backend` and `font_update_drivers` (src/frame.c:5742-5795,
//! src/font.c:3622-3729): its value is the drivers that are on, in the order
//! the request put them, and `font-family-list` walks the reordered driver
//! list.  Verified against attested GNU Emacs 31.1.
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
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    editor: &str,
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/font-backend-parameter.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    let result_path = artifacts.join("records.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new("font-backend-parameter", &fixture),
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
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let records = fs::read_to_string(&result_path).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}\nrecords:\n{records}\nstderr:\n{stderr}"
    );
    records
        .lines()
        .filter_map(|line| line.strip_prefix("FONT-BACKEND "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn font_backend_reorders_the_frame_drivers_like_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let gnu_scratch =
        neomacs_test_env::TestScratchDir::new("gui-font-backend-parameter-gui-oracle-gnu")
            .expect("create owned GUI run scratch");
    let gnu = observe(&root, &gnu_scratch, &oracle.executable_path(), "gnu");
    assert!(
        gnu.iter().any(|row| row.starts_with("set (x) ")),
        "oracle recorded the parameter sequence: {gnu:#?}"
    );
    let neo_scratch =
        neomacs_test_env::TestScratchDir::new("gui-font-backend-parameter-gui-oracle-neo")
            .expect("create owned GUI run scratch");
    let actual = observe(&root, &neo_scratch, &neo, "neo");
    assert_eq!(
        actual, gnu,
        "font-backend diverged from GNU Emacs 31.1 (left: neo, right: gnu)"
    );
}
