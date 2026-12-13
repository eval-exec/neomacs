#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! GNU oracle for GH #840 Wave 2 (W2-2a) narrowing invalidation:
//! `Buffer::automatic_composition_spans_visible_with_symbols` must key its
//! visible-range cache on `BEGV`/`ZV` so a wide cached scan ("cafe\u{0301}xyz")
//! cannot serve a stale subset hit after `(narrow-to-region 1 6)` for
//! end-anchored rules (`\'`), matching GNU `autocmp_chars` (`src/composite.c:947`).

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FIXTURE: &str = "crates/neomacs-gui-tests/fixtures/composition-narrow-visible-cache.el";
const SCENARIO: &str = "composition-narrow-visible-cache";
const RESULT_ENV: &str = "NEOMACS_NARROW_COMP_ORACLE_RESULT";

fn gnu_binary() -> PathBuf {
    neomacs_test_oracle::gnu::gnu_oracle().executable_path()
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

#[test]
// Prerequisites: requires GNU GUI Emacs and Xvfb.
fn narrow_visible_composition_cache_matches_gnu_for_end_anchored_rule() {
    let root = neomacs_infra::crate_root!().join("../..");
    let backend = GuiBackend::LinuxX11;
    let artifact_root = ::neomacs_test_env::TestScratchDir::new(SCENARIO)
        .expect("create owned GUI oracle artifacts");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifact_root)
        .expect("display session should start");

    let scenario = GuiScenario::new(SCENARIO, root.join(FIXTURE));
    let artifacts = GuiArtifactSet::new(&artifact_root, backend, SCENARIO);
    let gnu_result_path = artifact_root.join(
        ::neomacs_test_env::RelativeTestPath::new(format!("{SCENARIO}.gnu-result.el"))
            .expect("validate GNU result filename"),
    );
    let neo_result_path = artifact_root.join(
        ::neomacs_test_env::RelativeTestPath::new(format!("{SCENARIO}.neomacs-result.el"))
            .expect("validate Neomacs result filename"),
    );
    let diff_path = artifact_root.join(
        ::neomacs_test_env::RelativeTestPath::new(format!("{SCENARIO}.diff"))
            .expect("validate oracle diff filename"),
    );
    let _ = std::fs::remove_file(&gnu_result_path);
    let _ = std::fs::remove_file(&neo_result_path);

    let mut gnu_env = vec![
        (
            RESULT_ENV.to_string(),
            gnu_result_path.display().to_string(),
        ),
        ("GDK_BACKEND".to_string(), "x11".to_string()),
        ("GSETTINGS_BACKEND".to_string(), "memory".to_string()),
        ("NO_AT_BRIDGE".to_string(), "1".to_string()),
    ];
    gnu_env.extend(session.env().iter().cloned());
    let gnu_command = CommandSpec {
        program: gnu_binary(),
        args: vec![
            "-Q".to_string(),
            "-l".to_string(),
            root.join(FIXTURE).display().to_string(),
        ],
        env: gnu_env,
    };
    let mut runner = ProcessGuiCommandRunner;
    let gnu_output = runner
        .run(
            &gnu_command,
            &artifacts,
            &GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .expect("GNU narrow-composition oracle should run");
    assert_eq!(
        gnu_output.exit_code,
        Some(0),
        "GNU narrow-composition oracle failed; stderr:\n{}",
        gnu_output.stderr
    );

    let binary = neomacs_binary(&root);
    assert!(
        binary.exists(),
        "build {binary:?} before running the narrow-composition oracle"
    );
    let mut plan = GuiTestPlan::new(backend, &root, &artifact_root, scenario)
        .with_program(binary)
        .with_env(RESULT_ENV, neo_result_path.display().to_string())
        .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .expect("neomacs narrow-composition oracle should run");
    assert_eq!(
        result.exit_code,
        Some(0),
        "neomacs narrow-composition oracle failed; stderr:\n{}",
        result.artifacts.stderr.display()
    );

    let gnu_result = std::fs::read_to_string(&gnu_result_path)
        .unwrap_or_else(|error| panic!("GNU oracle did not write {gnu_result_path:?}: {error}"));
    let neo_result = std::fs::read_to_string(&neo_result_path).unwrap_or_else(|error| {
        panic!("Neomacs oracle did not write {neo_result_path:?}: {error}")
    });

    let mut diff = String::new();
    for (gnu_line, neo_line) in gnu_result.lines().zip(neo_result.lines()) {
        if gnu_line == neo_line {
            diff.push_str(&format!(" {gnu_line}\n"));
        } else {
            diff.push_str(&format!("-{gnu_line}\n+{neo_line}\n"));
        }
    }
    let _ = std::fs::write(&diff_path, &diff);

    let gnu_lines = gnu_result.lines().collect::<Vec<_>>();
    let neo_lines = neo_result.lines().collect::<Vec<_>>();
    assert_eq!(
        neo_lines.len(),
        gnu_lines.len(),
        "oracle row count differs\nGNU:\n{gnu_result}\nNeomacs:\n{neo_result}"
    );
    let divergences = gnu_lines
        .iter()
        .zip(&neo_lines)
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("GNU:     {gnu}\nNeomacs: {neo}"))
        .collect::<Vec<_>>();
    assert!(
        divergences.is_empty(),
        "narrow visible composition rows diverged from GNU in {} case(s):\n\n{}\n\ndiff: {}",
        divergences.len(),
        divergences.join("\n\n"),
        diff_path.display()
    );
}
