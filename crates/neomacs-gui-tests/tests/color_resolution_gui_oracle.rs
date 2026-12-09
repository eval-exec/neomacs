//! GNU GUI color resolution (`x_parse_color` / `XParseColor`) parity, checked
//! against the attested `linux-gtk3` GNU Emacs 31.1 oracle.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiRunStatus,
    GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{fs, path::PathBuf, time::Duration};

#[derive(Clone, Copy)]
enum Engine {
    Neomacs,
    Gnu,
}

#[test]
fn gnu_and_native_agree_on_gui_color_resolution() {
    let mut run_scratch = Vec::new();
    let (native, native_snapshot) = run(Engine::Neomacs, &mut run_scratch);
    let (gnu, _) = run(Engine::Gnu, &mut run_scratch);

    assert_eq!(gnu["passed"], true, "GNU contract failed: {gnu}");
    assert_eq!(native["passed"], true, "Neomacs contract failed: {native}");
    assert_eq!(gnu["graphic"], true, "GNU must run on a graphic frame");
    assert_eq!(
        native["graphic"], true,
        "Neomacs must run on a graphic frame"
    );

    for key in [
        "rgb-lower",
        "rgb-upper",
        "leading-space",
        "capitalized",
        "trailing-space",
        "wide-hex",
    ] {
        assert_eq!(
            native[key], gnu[key],
            "GUI color resolution diverged for {key}: native={native:#} gnu={gnu:#}"
        );
    }

    // Verify realized face foreground colors in the live Neomacs frame snapshot
    // match GNU's `x_defined_color` contract (unresolved `" red"` / `"red "`
    // inherit default blue `#0000FF`, while resolved specs realize to red/black).
    let snapshot_txt = native_snapshot.expect("Neomacs text-faces snapshot must be written");
    let lines: Vec<&str> = snapshot_txt.lines().collect();
    for (row_idx, key, expected_fg) in [
        (0usize, "rgb-lower", "fg=#FF0000 bg=#FFFFFF"),
        (1, "rgb-upper", "fg=#FF0000 bg=#FFFFFF"),
        (2, "leading-space", "fg=#0000FF bg=#FFFFFF"),
        (3, "capitalized", "fg=#FF0000 bg=#FFFFFF"),
        (4, "trailing-space", "fg=#0000FF bg=#FFFFFF"),
        (5, "wide-hex", "fg=#000000 bg=#FFFFFF"),
    ] {
        let row_line = format!("{row_idx:4}|{key}");
        let pos = lines
            .iter()
            .position(|line| *line == row_line)
            .unwrap_or_else(|| {
                panic!("missing row `{row_line}` in text-faces snapshot:\n{snapshot_txt}")
            });
        let run_line = lines.get(pos + 1).copied().unwrap_or("");
        let expected_run = format!("0-{}", key.len());
        assert!(
            run_line.contains(&expected_run) && run_line.contains(expected_fg),
            "row `{key}` realized face mismatch: got `{run_line}`, expected `{expected_run}` with `{expected_fg}`\n{snapshot_txt}"
        );
    }
}

fn run(
    engine: Engine,
    run_scratch: &mut Vec<neomacs_test_env::TestScratchDir>,
) -> (Value, Option<String>) {
    let root = neomacs_infra::workspace_root();
    let binary = match engine {
        Engine::Neomacs => {
            let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
            let stamp = neomacs_test_env::fresh_build_stamp::verify(&binary, &root.join("lisp"))
                .expect("native GUI binary requires its matching fresh-build stamp");
            assert!(matches!(
                stamp,
                neomacs_test_env::fresh_build_stamp::StampVerdict::Verified { .. }
            ));
            binary
        }
        Engine::Gnu => {
            let oracle = neomacs_test_oracle::gnu::gnu_oracle();
            assert!(
                oracle.is_attested(),
                "GNU control requires the pinned reference"
            );
            let binary = oracle.executable_path();
            let prefix = binary.parent().unwrap().parent().unwrap();
            let check = std::process::Command::new("bash")
                .arg(root.join("scripts/ci/check-gnu-oracle.sh"))
                .arg(&binary)
                .arg("31.1")
                .arg(prefix.join("share/gnu-emacs-oracle/build-manifest"))
                .arg("a360712c9d272d950d8d8255ef74570f7e90b7d9")
                .output()
                .expect("run prescribed GNU oracle check");
            assert!(
                check.status.success(),
                "GNU oracle check failed:\n{}\n{}",
                String::from_utf8_lossy(&check.stdout),
                String::from_utf8_lossy(&check.stderr)
            );
            binary
        }
    };
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-color-resolution-oracle")
        .expect("create owned GUI scratch");
    run_scratch.push(artifacts.clone());
    let session = DisplayHarness::Xvfb.start_session(&artifacts).unwrap();
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        &root,
        &artifacts,
        GuiScenario::new(
            "color-resolution",
            root.join("crates/neomacs-gui-tests/fixtures/color-resolution-gui-oracle.el"),
        ),
    )
    .with_program(binary)
    .with_env("GDK_BACKEND", "x11")
    .with_env("WINIT_UNIX_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let options = GuiRunOptions::with_timeout(Duration::from_secs(60));
    match engine {
        Engine::Neomacs => {
            let result = plan
                .run_with(&mut ProcessGuiCommandRunner, options)
                .unwrap();
            assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
            assert_eq!(result.exit_code, Some(0), "{result:#?}");
            assert!(!result.timed_out, "{result:#?}");
            let state: Value =
                serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
            let snapshot_txt = fs::read_to_string(&result.artifacts.frame_snapshot_txt).unwrap();
            (state, Some(snapshot_txt))
        }
        Engine::Gnu => {
            let artifacts =
                GuiArtifactSet::new(&artifacts, GuiBackend::LinuxX11, "color-resolution");
            fs::create_dir_all(artifacts.json.parent().unwrap()).unwrap();
            let mut command = plan.command_spec();
            command
                .env
                .retain(|(key, _)| !key.starts_with("NEOMACS_") || key == "NEOMACS_GUI_STATE_JSON");
            let output = ProcessGuiCommandRunner
                .run(&command, &artifacts, &options)
                .unwrap();
            assert!(!output.timed_out, "GNU timed out: {output:#?}");
            assert_eq!(output.exit_code, Some(0), "GNU failed: {output:#?}");
            let state: Value =
                serde_json::from_slice(&fs::read(&artifacts.gui_state).unwrap()).unwrap();
            (state, None)
        }
    }
}
