#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! GNU Emacs 31.1 GUI oracle for motion/position snapshot admission across
//! point-dependent and Lisp-dependent display classes (`(when ...)` display
//! specs, explicit `cursor` text properties, non-face overlays,
//! `line-prefix`/`wrap-prefix`, pending `fontification-functions`, and
//! overlay arrows, and live overlay string property lists).

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FIXTURE: &str = "crates/neomacs-gui-tests/fixtures/motion-snapshot-admission-oracle.el";
const SCENARIO: &str = "motion-snapshot-admission-oracle";
const LIVE_PLIST_FIXTURE: &str =
    "crates/neomacs-gui-tests/fixtures/cached-vertical-motion-live-plist.el";
const LIVE_PLIST_CASE_ENV: &str = "NEOMACS_LIVE_PLIST_MOTION_CASE";
const RESULT_ENV: &str = "NEOMACS_MOTION_SNAPSHOT_ADMISSION_RESULT";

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
fn motion_snapshot_admission_matches_gnu() {
    check_motion_fixture(
        SCENARIO,
        FIXTURE,
        None,
        &[
            "7-overlay-live-plist warm=(2 7) raw=(3 6) forced=(3 6) display=t",
            "7-overlay-exhausted motion=(2 5)",
            "8-buffer-live-plist warm=(2 7) raw=(2 10) visible_changed=t posn_changed=t invisible=t",
            "8-string-live-plist display changed=t",
            "8-string-live-plist overlay-display changed=t",
            "8-string-live-plist line-prefix changed=t",
            "8-string-live-plist wrap-prefix changed=t",
            "9-overlay-targets before-string motion=((3 6) (3 6) (4 7))",
            "9-overlay-targets after-string motion=((3 6) (3 6) (4 7))",
            "9-overlay-exhausted-wrap motion=(2 5)",
        ],
    );
}

#[test]
fn cached_vertical_motion_observes_a_live_plist_rename() {
    check_motion_fixture(
        "cached-vertical-motion-live-plist",
        LIVE_PLIST_FIXTURE,
        Some("exact"),
        &["((2 7) (2 7) (2 10) t)"],
    );
}

#[test]
fn repeated_vertical_motion_observes_a_live_plist_rename() {
    check_motion_fixture(
        "repeated-vertical-motion-live-plist",
        LIVE_PLIST_FIXTURE,
        Some("dotimes"),
        &["((2 7) (2 7) (2 10) t)"],
    );
}

fn check_motion_fixture(
    scenario_name: &str,
    fixture: &str,
    live_plist_case: Option<&str>,
    expected_rows: &[&str],
) {
    let root = neomacs_infra::crate_root!().join("../..");
    let backend = GuiBackend::LinuxX11;
    let artifact_root =
        neomacs_test_env::TestScratchDir::new(scenario_name).expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifact_root)
        .expect("display session should start");

    let scenario = GuiScenario::new(scenario_name, root.join(fixture));
    let artifacts = GuiArtifactSet::new(&artifact_root, backend, scenario_name);
    let gnu_result_path = artifact_root.join("motion-snapshot-admission.gnu-result.el");
    let neo_result_path = artifact_root.join("motion-snapshot-admission.neomacs-result.el");
    let diff_path = artifact_root.join("motion-snapshot-admission.diff");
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
    if let Some(case) = live_plist_case {
        gnu_env.push((LIVE_PLIST_CASE_ENV.to_string(), case.to_string()));
    }
    gnu_env.extend(session.env().iter().cloned());
    let gnu_command = CommandSpec {
        program: gnu_binary(),
        args: vec![
            "-Q".to_string(),
            "-l".to_string(),
            root.join(fixture).display().to_string(),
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
        .expect("GNU motion-snapshot-admission oracle should run");
    assert_eq!(
        gnu_output.exit_code,
        Some(0),
        "GNU motion-snapshot-admission oracle failed; stderr:\n{}",
        gnu_output.stderr
    );

    let binary = neomacs_binary(&root);
    assert!(
        binary.exists(),
        "build {binary:?} before running the motion-snapshot-admission oracle"
    );
    let mut plan = GuiTestPlan::new(backend, &root, &artifact_root, scenario)
        .with_program(binary)
        .with_env(RESULT_ENV, neo_result_path.display().to_string())
        .with_env("GDK_BACKEND", "x11");
    if let Some(case) = live_plist_case {
        plan = plan.with_env(LIVE_PLIST_CASE_ENV, case);
    }
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .expect("neomacs motion-snapshot-admission oracle should run");
    assert_eq!(
        result.exit_code,
        Some(0),
        "neomacs motion-snapshot-admission oracle failed; stderr:\n{}",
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
    for expected in expected_rows {
        assert!(
            gnu_lines.contains(expected),
            "GNU did not exercise the recorded geometry change {expected:?}\n{gnu_result}"
        );
    }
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
        "motion-snapshot-admission rows diverged from GNU in {} case(s):\n\n{}\n\ndiff: {}",
        divergences.len(),
        divergences.join("\n\n"),
        diff_path.display()
    );
}
