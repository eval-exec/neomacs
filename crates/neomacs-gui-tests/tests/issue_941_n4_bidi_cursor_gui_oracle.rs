//! Issue #941 N4 bidi GUI oracle: RTL (`reversed_p = t`) split invisible-text
//! ellipsis cursor placement must match attested GNU Emacs 31.1 cell-for-cell
//! (`src/xdisp.c:18813-18844`, `:18922-18930`).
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
struct N4BidiCursorRecord {
    tag: String,
    point: i64,
    cursor_col: i64,
    cursor_row: i64,
}

fn parse_records(output: &str) -> Vec<N4BidiCursorRecord> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("N4-BIDI-CURSOR "))
        .map(|record| {
            let fields: Vec<&str> = record.split_whitespace().collect();
            let [tag, point, cw, lh, cx, cy] = fields[..] else {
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
            assert!(cx >= 0 && cy >= 0, "missing cursor info in {record}");
            N4BidiCursorRecord {
                tag: tag.to_owned(),
                point: num(point),
                cursor_col: cx.div_euclid(cw),
                cursor_row: cy.div_euclid(lh),
            }
        })
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<N4BidiCursorRecord> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/issue-941-n4-bidi-cursor.el");
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("issue-941-n4-bidi-cursor", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_941_N4_RESULT_FILE",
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
    assert!(output.contains("N4-BIDI-CURSOR-PASS"), "{context}");
    let records = parse_records(&output);
    assert_eq!(records.len(), 24, "expected 24 cursor steps\n{context}");
    records
}

#[test]
fn issue_941_n4_rtl_split_ellipsis_cursor_matches_gnu_gui_x11() {
    let root = neomacs_infra::workspace_root();
    let scratch = neomacs_test_env::TestScratchDir::new("gui-issue-941-n4-bidi-cursor")
        .expect("create owned bidi cursor oracle directory");
    let artifacts = scratch.join("x11");
    let gnu_artifacts = neomacs_test_env::TestScratchDir::new_in(&artifacts, "gnu")
        .expect("create owned GNU bidi cursor run directory");
    let neo_artifacts = neomacs_test_env::TestScratchDir::new_in(&artifacts, "neo")
        .expect("create owned Neomacs bidi cursor run directory");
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
    );
    drop(neo_session);

    assert_eq!(
        actual, gnu,
        "Neomacs GUI RTL split-ellipsis cursor placement diverged from attested GNU Emacs 31.1"
    );
}
