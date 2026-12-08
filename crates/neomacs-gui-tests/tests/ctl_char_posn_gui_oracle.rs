//! #855 D1/D2: positions around a control character, against GNU 31.1.
//!
//! The fixture puts point on a character GNU displays through a display
//! vector (`^M', `^A') in eight shapes, with line numbers off and on, and
//! records four positions per case (see `fixtures/ctl-char-posn.el').
//! Each field pins one layer of the fix:
//!
//! * NEXT-POSN-X and HIT pin layer (1): the control character's display
//!   slot, and every later slot on its row, carry the line-number gutter
//!   once.  `posn-at-x-y' and `vertical-motion' read those slots.
//! * POSN-X and PV-X pin layer (2a): GNU `pos_visible_p' reports a
//!   display-vector character at the x its re-walk reaches after the
//!   previous character, which leaves the gutter out when that character
//!   starts its row and is the row's x at a line start.  `posn-at-point'
//!   takes its X from there.
//!
//!   The display-table, `display'-property, `glyphless-char-display' and
//!   hscroll shapes pin which characters take that re-walk and where an
//!   hscroll leaves it (a hidden position answers nil).
//!
//! Out of scope, so not among the shapes: an overlay `display' string, for
//! which GNU reports the gutter-less x through pos_visible_p's display-string
//! branch rather than the display-vector one; R2L paragraphs, whose cursor x
//! already differs from GNU's; and soft-wrapped rows, which wrap at
//! different columns because the two editors' `-Q' windows differ in width.
//!
//! Not compared: `posn-at-point's POINT and object geometry.  GNU builds
//! that posn with `posn-at-x-y' at the reported X, so on a row-start case it
//! names the previous character; Neomacs still builds it from point's own
//! glyph.  That is the structural follow-up (posn-at-point through
//! `posn-at-x-y'), not a layer of this fix.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// Thirty-five shapes, line numbers off and on; one runs without them only.
const CASES: usize = 69;

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/ctl-char-posn.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("ctl-char-posn", &fixture),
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
        .filter(|line| line.starts_with("CTL-CHAR-POSN "))
        .map(str::to_owned)
        .collect();
    assert_eq!(records.len(), CASES, "{context}");
    records
}

#[test]
fn control_char_positions_match_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-ctl-char-posn-gui-oracle")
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
        neomacs_test_env::TestScratchDir::new(&format!("gui-ctl_char_posn_gui_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_2 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-ctl_char_posn_gui_oracle-{}", "neo"))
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
        "{} of {CASES} cases differ from GNU 31.1 \
         (SHAPE LNUM POSN-X PV-X NEXT-POSN-X HIT):\n{}",
        diverging.len(),
        diverging.join("\n")
    );
}
