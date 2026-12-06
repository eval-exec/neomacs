//! Issue #913 GUI oracle: invisible-text ellipsis and hidden-point cursor
//! placement (wrapped, split, word-wrapped, full-row wrap, truncated, and
//! display-string rows) must match attested GNU Emacs 31.1 cell-for-cell.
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
struct CursorCaseRecord {
    case: String,
    hscroll: i64,
    cursor_col: i64,
    cursor_row: i64,
}

fn parse_records(output: &str) -> Vec<CursorCaseRecord> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("ELLIPSIS-CURSOR "))
        .map(|record| {
            let fields: Vec<&str> = record.split_whitespace().collect();
            let [case, hscroll, cw, lh, x, y] = fields[..] else {
                panic!("malformed record {record}");
            };
            let num = |s: &str| -> i64 {
                s.parse()
                    .unwrap_or_else(|_| panic!("bad number {s:?} in {record}"))
            };
            let cw = num(cw);
            let lh = num(lh);
            assert!(cw > 0 && lh > 0, "cell dimensions in {record}");
            let x = num(x);
            let y = num(y);
            assert!(x >= 0 && y >= 0, "missing window-cursor-info in {record}");
            CursorCaseRecord {
                case: case.to_owned(),
                hscroll: num(hscroll),
                cursor_col: x.div_euclid(cw),
                cursor_row: y.div_euclid(lh),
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
) -> Vec<CursorCaseRecord> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/issue-913-ellipsis-cursor.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("issue-913-ellipsis-cursor", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_913_RESULT_FILE",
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
    assert!(output.contains("ELLIPSIS-CURSOR-PASS"), "{context}");
    let records = parse_records(&output);
    assert_eq!(records.len(), 29, "expected 29 cursor cases\n{context}");
    records
}

#[test]
fn issue_913_invisible_ellipsis_cursor_matches_gnu_gui_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-issue-913-invisible-ellipsis-cursor-gui-orac")
            .expect("create owned GUI scratch");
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
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-issue_913_invisible_ellipsis_cursor_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        oracle.executable_path(),
        &gnu_session.env(),
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-issue_913_invisible_ellipsis_cursor_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        &root,
        &run_scratch_2,
        GuiBackend::LinuxX11,
        neo,
        &neo_session.env(),
    );
    drop(neo_session);

    assert_eq!(
        actual, gnu,
        "Neomacs GUI cursor placement diverged from attested GNU Emacs 31.1"
    );
}
