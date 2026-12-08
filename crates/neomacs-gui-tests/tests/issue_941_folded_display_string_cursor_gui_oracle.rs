//! Issue #941 GUI oracle: moving point across a folded outline heading with a
//! trailing blank-line `'display` string (the indent-bars row shape via
//! `char-property-alias-alist`), or across any display/overlay-string newline,
//! must keep `window-cursor-info` aligned with `posn-at-point` and match
//! attested GNU Emacs 31.1 cell-for-cell.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct FoldCursorRecord {
    tag: String,
    point: i64,
    cursor_col: i64,
    cursor_row: i64,
    posn_col: i64,
    posn_row: i64,
}

fn parse_records(output: &str) -> Vec<FoldCursorRecord> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("FOLD-DISP-CURSOR "))
        .map(|record| {
            let fields: Vec<&str> = record.split_whitespace().collect();
            let [tag, point, cw, lh, cx, cy, px, py] = fields[..] else {
                panic!("malformed record {record}");
            };
            let num = |s: &str| -> i64 {
                s.parse()
                    .unwrap_or_else(|_| panic!("bad number {s:?} in {record}"))
            };
            let cw = num(cw);
            let lh = num(lh);
            assert!(cw > 0 && lh > 0, "cell dimensions in {record}");
            let cx = num(cx);
            let cy = num(cy);
            let px = num(px);
            let py = num(py);
            assert!(
                cx >= 0 && cy >= 0 && px >= 0 && py >= 0,
                "missing cursor or posn info in {record}"
            );
            FoldCursorRecord {
                tag: tag.to_owned(),
                point: num(point),
                cursor_col: cx.div_euclid(cw),
                cursor_row: cy.div_euclid(lh),
                posn_col: px.div_euclid(cw),
                posn_row: py.div_euclid(lh),
            }
        })
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_gui_tests::TestScratchDir,
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
    run_results: &mut Vec<neomacs_gui_tests::GuiRunResult>,
) -> Vec<FoldCursorRecord> {
    let fixture =
        root.join("crates/neomacs-gui-tests/fixtures/issue-941-folded-display-string-cursor.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("issue-941-folded-display-string-cursor", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_941_RESULT_FILE",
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
    assert!(output.contains("FOLD-DISP-CURSOR-PASS"), "{context}");
    let records = parse_records(&output);
    assert_eq!(records.len(), 38, "expected 38 cursor steps\n{context}");
    run_results.push(result);
    records
}

#[test]
fn issue_941_folded_display_string_cursor_matches_gnu_gui_x11() {
    let root = neomacs_infra::workspace_root();
    let mut run_results = Vec::new();
    let artifacts = neomacs_gui_tests::TestScratchDir::new("gui-issue-941-sessions")
        .expect("create owned display-session scratch");
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("gui-issue-941-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("gui-issue-941-neo")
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
        oracle.executable_path(),
        &gnu_session.env(),
        &mut run_results,
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let actual = observe(
        &root,
        &neo_artifacts,
        GuiBackend::LinuxX11,
        neo,
        &neo_session.env(),
        &mut run_results,
    );
    drop(neo_session);

    for (actual_rec, gnu_rec) in actual.iter().zip(gnu.iter()) {
        assert_eq!(actual_rec.tag, gnu_rec.tag);
        assert_eq!(actual_rec.point, gnu_rec.point);
        assert_eq!(
            (actual_rec.cursor_col, actual_rec.cursor_row),
            (gnu_rec.cursor_col, gnu_rec.cursor_row),
            "Neomacs GUI window-cursor-info diverged from attested GNU Emacs 31.1 at step {:?} (gnu {:?})",
            actual_rec,
            gnu_rec
        );
        // On right-truncated clipped-ellipsis rows (`n1-*`), GNU itself reports
        // `posn-at-point` past `window-cursor-info` at EOL (`n1-eol`: 101 vs 100).
        // Verify full `posn-at-point` + `window-cursor-info` equality on every
        // non-truncated step (all 25 #941 steps + all 10 N2 wrapped-string steps).
        if !actual_rec.tag.starts_with("n1-") {
            assert_eq!(
                (actual_rec.cursor_col, actual_rec.cursor_row),
                (actual_rec.posn_col, actual_rec.posn_row),
                "Neomacs window-cursor-info disagreed with posn-at-point at step {:?}",
                actual_rec
            );
            assert_eq!(
                actual_rec, gnu_rec,
                "Neomacs GUI cursor/posn placement diverged from attested GNU Emacs 31.1"
            );
        }
    }
}
