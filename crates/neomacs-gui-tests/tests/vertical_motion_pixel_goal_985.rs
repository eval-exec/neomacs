//! #985: float COLS in `vertical-motion` keeps its pixel precision against
//! attested GNU Emacs 31.1 on X11.
//!
//! `(space :align-to ...)` rows end at a pixel x that is not a multiple of
//! `frame-char-width`, so `line-move-visual`'s float goal column carries a
//! sub-column pixel target. GNU converts it with `window_column_x`
//! (src/indent.c:2176-2186) and stops by per-glyph pixel x
//! (src/xdisp.c:10374-10390); this row is the issue's package-free reproducer.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// 23 original motion/hscroll rows plus the F1 GUI C-e set (6), F2 scaled
/// line-number field (6), F6 CUR-COL (5) and F5 non-displayed buffer (6).
const CASES: usize = 46;

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/vertical-motion-pixel-goal-985.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("vertical-motion-pixel-goal-985", &fixture),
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
    assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
    let records: Vec<String> = output
        .lines()
        .filter(|line| line.starts_with("VM985 "))
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), CASES, "{context}");
    records
}

#[test]
fn vertical_motion_float_cols_keeps_pixel_precision_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-vertical-motion-pixel-goal-985")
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
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-vertical_motion_pixel_goal_985-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-vertical_motion_pixel_goal_985-{}",
        "neo"
    ))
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
        "{} of {CASES} #985 GUI motion cases differ from GNU 31.1:\n{}",
        diverging.len(),
        diverging.join("\n")
    );
}
