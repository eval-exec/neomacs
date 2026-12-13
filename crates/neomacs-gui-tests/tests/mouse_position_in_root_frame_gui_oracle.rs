#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! GNU oracle coverage for `mouse-position-in-root-frame` on a graphical
//! frame.
//!
//! The same fixture runs under GNU Emacs and Neomacs on one X11 display, and
//! the two result files are compared line by line.
//!
//! The contract pinned here, from GNU 31.1: `Fmouse_position_in_root_frame`
//! (src/frame.c:7010-7039) takes `mouse-position` (after
//! `mouse-position-function`) and adds the frame's and every parent frame's
//! `left_pos`/`top_pos`; the reference build reads nil coordinates as zero and
//! returns nil for a non-frame value. Neomacs previously answered nil from a
//! stub, so `mouse-drag-line` could not resize windows on a tty
//! (lisp/mouse.el:862-871, issue #660).
//!
//! This is a real GNU-parity contract: it is not to be blessed from Neomacs,
//! weakened, or skipped.

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FIXTURE: &str =
    "crates/neomacs-gui-tests/fixtures/mouse-position-in-root-frame-gui-oracle.el";
const SCENARIO: &str = "mouse-position-in-root-frame-oracle";
const RESULT_ENV: &str = "NEOMACS_MOUSE_ROOT_ORACLE_RESULT";

fn gnu_binary() -> PathBuf {
    neomacs_test_oracle::gnu::gnu_oracle().executable_path()
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn write_diff(path: &Path, gnu: &str, neo: &str) {
    let mut diff = String::new();
    for (gnu_line, neo_line) in gnu.lines().zip(neo.lines()) {
        if gnu_line == neo_line {
            diff.push_str(&format!(" {gnu_line}\n"));
        } else {
            diff.push_str(&format!("-{gnu_line}\n+{neo_line}\n"));
        }
    }
    let _ = std::fs::write(path, diff);
}

#[test]
// Prerequisites: requires GNU GUI Emacs and Xvfb.
fn mouse_position_in_root_frame_matches_gnu() {
    let root = neomacs_infra::crate_root!().join("../..");
    let backend = GuiBackend::LinuxX11;
    let artifact_root =
        neomacs_test_env::TestScratchDir::new("gui-mouse-position-in-root-frame-gui-oracle")
            .expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifact_root)
        .expect("display session should start");

    let scenario = GuiScenario::new(SCENARIO, root.join(FIXTURE));
    let artifacts = GuiArtifactSet::new(&artifact_root, backend, SCENARIO);
    let gnu_result_path = artifact_root.join(format!("{SCENARIO}.gnu-result.el"));
    let neo_result_path = artifact_root.join(format!("{SCENARIO}.neomacs-result.el"));
    let diff_path = artifact_root.join(
        ::neomacs_test_env::RelativeTestPath::new(format!("{SCENARIO}.diff"))
            .expect("relative test fixture path"),
    );
    let _ = std::fs::remove_file(&gnu_result_path);
    let _ = std::fs::remove_file(&neo_result_path);

    // GNU Emacs writes the oracle file itself; the neomacs side gets the same
    // variable through the plan below.
    let mut gnu_env = vec![
        (
            RESULT_ENV.to_string(),
            gnu_result_path.display().to_string(),
        ),
        ("GDK_BACKEND".to_string(), "x11".to_string()),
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
            &GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .expect("GNU mouse-position-in-root-frame oracle should run");
    assert_eq!(
        gnu_output.exit_code,
        Some(0),
        "GNU mouse-position-in-root-frame oracle failed; stderr:\n{}",
        gnu_output.stderr
    );

    let binary = neomacs_binary(&root);
    assert!(
        binary.exists(),
        "build {binary:?} before running the GUI mouse-position-in-root-frame oracle"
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
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .expect("neomacs mouse-position-in-root-frame oracle should run");
    assert_eq!(
        result.exit_code,
        Some(0),
        "neomacs mouse-position-in-root-frame oracle failed; stderr:\n{}",
        result.artifacts.stderr.display()
    );

    let gnu_result = std::fs::read_to_string(&gnu_result_path)
        .unwrap_or_else(|error| panic!("GNU oracle did not write {gnu_result_path:?}: {error}"));
    let neo_result = std::fs::read_to_string(&neo_result_path).unwrap_or_else(|error| {
        panic!("Neomacs oracle did not write {neo_result_path:?}: {error}")
    });

    write_diff(&diff_path, &gnu_result, &neo_result);

    let gnu_lines = gnu_result.lines().collect::<Vec<_>>();
    let neo_lines = neo_result.lines().collect::<Vec<_>>();
    assert_eq!(
        neo_lines.len(),
        gnu_lines.len(),
        "oracle case count differs\nGNU:\n{gnu_result}\nNeomacs:\n{neo_result}"
    );

    let mut divergences = Vec::new();
    for (gnu_line, neo_line) in gnu_lines.iter().zip(&neo_lines) {
        if neo_line != gnu_line {
            divergences.push(format!("GNU:     {gnu_line}\nNeomacs: {neo_line}"));
        }
    }
    assert!(
        divergences.is_empty(),
        "mouse-position-in-root-frame state diverged from GNU in {} case(s):\n\n{}\n\ndiff: {}",
        divergences.len(),
        divergences.join("\n\n"),
        diff_path.display()
    );
}
