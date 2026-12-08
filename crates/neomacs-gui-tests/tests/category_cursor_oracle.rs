//! Category-symbol face change followed by a cursor move, on X11.
//!
//! GNU keeps the current glyph row: `Fput` sets no redisplay flag
//! (fns.c:2729-2737) and `try_cursor_movement` does not rebuild rows
//! (xdisp.c:19867-19902). `window-line-height` reads that matrix
//! (window.c:2082-2089).

#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{fs, path::PathBuf, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CategoryRow {
    attach: i64,
    after_put: i64,
    after_move: i64,
    after_force: i64,
}

#[test]
fn n832_category_face_put_then_cursor_move_keeps_the_row() {
    let mut run_scratch = Vec::new();
    let backend = GuiBackend::LinuxX11;
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-category-cursor-oracle")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let run_scratch_3 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-category_cursor_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_3.clone());
    let gnu = observe(
        "gnu",
        &root,
        &run_scratch_3,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_4 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-category_cursor_oracle-{}", "neo"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_4.clone());
    let actual = observe("neo", &root, &run_scratch_4, neo, &session.env());
    assert_eq!(
        gnu.after_move, gnu.attach,
        "GNU rebuilt the category row on a cursor move: {gnu:?}"
    );
    assert_eq!(
        actual.after_move, actual.attach,
        "cursor move re-laid the category row: neo {actual:?} gnu {gnu:?}"
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pr923GuardRow {
    before_h: i64,
    after_h: i64,
    fresh_h: i64,
    after_pos: String,
    fresh_pos: String,
}

/// Guard row for PR #923 (GUI oracle twin): a 256-run `syntax-table` buffer
/// transitions `category` from absent to present via `put-text-property` alone;
/// both `window-line-height` and `pos-visible-in-window-p` must update to match
/// a fresh buffer with the category from the start, agreeing with GNU on X11.
#[test]
fn pr923_absent_to_present_category_updates_row_height_and_position_like_gnu() {
    let mut run_scratch = Vec::new();
    let backend = GuiBackend::LinuxX11;
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-category-cursor-oracle")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let run_scratch_1 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-category_cursor_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe_pr923(
        "gnu",
        &root,
        &run_scratch_1,
        oracle.executable_path(),
        &session.env(),
    );
    let run_scratch_2 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-category_cursor_oracle-{}", "neo"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe_pr923("neo", &root, &run_scratch_2, neo, &session.env());
    assert!(
        gnu.after_h > gnu.before_h,
        "GNU did not grow row 0 for (:height 200) category: {gnu:?}"
    );
    assert_eq!(
        gnu.after_h, gnu.fresh_h,
        "GNU incremental vs fresh row 0 height mismatch: {gnu:?}"
    );
    assert_eq!(
        gnu.after_pos, gnu.fresh_pos,
        "GNU incremental vs fresh pos-visible-in-window-p mismatch: {gnu:?}"
    );
    assert!(
        actual.after_h > actual.before_h,
        "Neomacs did not grow row 0 for (:height 200) category: neo {actual:?} gnu {gnu:?}"
    );
    assert_eq!(
        actual.after_h, actual.fresh_h,
        "Neomacs incremental vs fresh row 0 height mismatch: neo {actual:?} gnu {gnu:?}"
    );
    assert_eq!(
        actual.after_pos, actual.fresh_pos,
        "Neomacs incremental vs fresh pos-visible-in-window-p mismatch: neo {actual:?} gnu {gnu:?}"
    );
    assert_eq!(
        actual, gnu,
        "PR #923 category guard diverged from GNU: neo {actual:?} gnu {gnu:?}"
    );
}

fn observe_pr923(
    label: &str,
    root: &std::path::Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Pr923GuardRow {
    let fixture =
        root.join("crates/neomacs-gui-tests/fixtures/pr923-category-absent-to-present-oracle.el");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("pr923-category-guard", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(25)),
        )
        .unwrap();
    assert!(!result.timed_out, "{label}: {result:#?}");
    assert_eq!(result.exit_code, Some(0), "{label}: {result:#?}");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap();
    let line = stderr
        .lines()
        .find(|line| line.contains("PR923-GUARD"))
        .unwrap_or_else(|| panic!("{label}: missing PR923-GUARD line: {stderr}"));
    let extract = |key: &str| -> String {
        let rest = line
            .split_once(&format!("{key}="))
            .unwrap_or_else(|| panic!("{label}: missing {key} in {line}"))
            .1;
        if rest.starts_with('(') {
            let end = rest
                .find(')')
                .unwrap_or_else(|| panic!("{label}: unterminated list for {key} in {line}"));
            rest[..=end].to_string()
        } else {
            rest.split_whitespace().next().unwrap_or("").to_string()
        }
    };
    Pr923GuardRow {
        before_h: extract("before-h").parse().expect("before-h"),
        after_h: extract("after-h").parse().expect("after-h"),
        fresh_h: extract("fresh-h").parse().expect("fresh-h"),
        after_pos: extract("after-pos"),
        fresh_pos: extract("fresh-pos"),
    }
}

fn observe(
    label: &str,
    root: &std::path::Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> CategoryRow {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/n832-category-cursor-oracle.el");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("n832-category-cursor", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(25)),
        )
        .unwrap();
    assert!(!result.timed_out, "{label}: {result:#?}");
    assert_eq!(result.exit_code, Some(0), "{label}: {result:#?}");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap();
    parse_category_row(label, &stderr)
}

fn parse_category_row(label: &str, stderr: &str) -> CategoryRow {
    let line = stderr
        .lines()
        .find(|line| line.contains("CATEGORY-ROW"))
        .unwrap_or_else(|| panic!("{label}: missing CATEGORY-ROW line: {stderr}"));
    CategoryRow {
        attach: first_height(label, line, "attach"),
        after_put: first_height(label, line, "put"),
        after_move: first_height(label, line, "move"),
        after_force: first_height(label, line, "force"),
    }
}

fn first_height(label: &str, line: &str, key: &str) -> i64 {
    let rest = line
        .split_once(&format!("{key}="))
        .unwrap_or_else(|| panic!("{label}: missing {key} in {line}"))
        .1;
    let token = rest.split_whitespace().next().unwrap_or("");
    let digits: String = token
        .trim_start_matches('(')
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("{label}: no height in {key}={token} from {line}"))
}
