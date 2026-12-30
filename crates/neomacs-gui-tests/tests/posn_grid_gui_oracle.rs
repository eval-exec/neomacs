//! `posn-at-x-y` over a grid of coordinates, against GNU 31.1.
//!
//! GNU answers it and a mouse event with one function (`make_lispy_position`,
//! src/keyboard.c), and so does Neomacs. The fixture covers the text area in
//! buffers of fourteen shapes, the fringes and margins beside them, and the
//! scroll bars, borders and dividers of split windows.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use neomacs_test_env::TestScratchDir;
use std::{fs, path::Path, time::Duration};

#[cfg(target_os = "linux")]
const BACKEND: GuiBackend = GuiBackend::LinuxX11;
#[cfg(target_os = "macos")]
const BACKEND: GuiBackend = GuiBackend::Macos;

fn observe(root: &Path, editor: &str, binary: &Path) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/posn-grid.el");
    let scratch = TestScratchDir::new(&format!("gui-posn-grid-{editor}"))
        .expect("create owned GUI run scratch");
    let session = DisplayHarness::for_backend(BACKEND)
        .start_session(scratch.join("session"))
        .unwrap();
    let result_path = scratch.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        BACKEND,
        root,
        &scratch,
        GuiScenario::new("posn-grid", &fixture),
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
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            // Only to end a hang; the fixture exits by itself.
            GuiRunOptions::with_timeout(Duration::from_secs(90)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{editor}: {result:#?}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    let mut lines: Vec<String> = output.lines().map(str::to_owned).collect();
    assert_eq!(lines.pop().as_deref(), Some("POSN-GRID-DONE"), "{context}");
    lines
}

#[test]
fn positions_match_gnu_all_over_a_window() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned GUI oracle"
    );
    let gnu = observe(&root, "gnu", &oracle.executable_path());
    let neo = observe(&root, "neo", &neomacs_test_env::neomacs_binary_path(&root));
    assert_eq!(gnu.len(), neo.len());
    let diverging: Vec<String> = gnu
        .iter()
        .zip(&neo)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("  gnu {gnu}\n  neo {neo}"))
        .collect();
    assert!(
        diverging.is_empty(),
        "{} of {} positions differ from GNU 31.1:\n{}",
        diverging.len(),
        gnu.len(),
        diverging.join("\n")
    );
}
