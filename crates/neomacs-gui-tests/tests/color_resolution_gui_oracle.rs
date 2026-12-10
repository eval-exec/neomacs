//! GNU GUI color resolution (`x_parse_color` / `XParseColor` / Xcms on Linux,
//! `ns_get_color` on macOS) parity, checked against the attested GNU Emacs 31.1
//! oracle (`linux-gtk3` or `macos-ns`).
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[cfg(target_os = "linux")]
use neomacs_gui_tests::DisplayHarness;
use neomacs_gui_tests::{
    GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiRunStatus, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{fs, path::PathBuf, time::Duration};

#[derive(Clone, Copy)]
enum Engine {
    Neomacs,
    Gnu,
}

#[cfg(target_os = "linux")]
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
        "rgbi-upper",
        "rgbi-mixed",
        "rgbi-mid-1",
        "rgbi-mid-2",
        "rgbi-lower",
        "leading-space",
        "capitalized",
        "trailing-space",
        "wide-hex",
        "short-hex",
        "empty",
        "grey50",
        "light-blue-space",
        "light-blue-camel",
    ] {
        assert_eq!(
            native[key], gnu[key],
            "GUI color resolution diverged for {key}: native={native:#} gnu={gnu:#}"
        );
    }

    // Verify realized face foreground colors in the live Neomacs frame snapshot
    // match GNU's `x_defined_color` contract (unresolved `" red"`, `"red "`,
    // and `""` inherit default blue `#0000FF`, while resolved specs realize;
    // `RGBI:0.5/0.25/0` = `#C18D00` sRGB -> `#884400` linear,
    // `Rgbi:0.25/0.5/0.75` = `#93BBDF` sRGB -> `#4A7FBC` linear).
    let snapshot_txt = native_snapshot.expect("Neomacs text-faces snapshot must be written");
    let lines: Vec<&str> = snapshot_txt.lines().collect();
    for (row_idx, key, expected_fg) in [
        (0usize, "rgb-lower", "fg=#FF0000 bg=#FFFFFF"),
        (1, "rgb-upper", "fg=#FF0000 bg=#FFFFFF"),
        (2, "rgbi-upper", "fg=#FF0000 bg=#FFFFFF"),
        (3, "rgbi-mixed", "fg=#00FF00 bg=#FFFFFF"),
        (4, "rgbi-mid-1", "fg=#884400 bg=#FFFFFF"),
        (5, "rgbi-mid-2", "fg=#4A7FBC bg=#FFFFFF"),
        (6, "rgbi-lower", "fg=#FF0000 bg=#FFFFFF"),
        (7, "leading-space", "fg=#0000FF bg=#FFFFFF"),
        (8, "capitalized", "fg=#FF0000 bg=#FFFFFF"),
        (9, "trailing-space", "fg=#0000FF bg=#FFFFFF"),
        (10, "wide-hex", "fg=#000000 bg=#FFFFFF"),
        (11, "short-hex", "fg=#FFFFFF bg=#FFFFFF"),
        (12, "empty", "fg=#0000FF bg=#FFFFFF"),
        (13, "grey50", "fg=#363636 bg=#FFFFFF"),
        (14, "light-blue-space", "fg=#6BAFCA bg=#FFFFFF"),
        (15, "light-blue-camel", "fg=#6BAFCA bg=#FFFFFF"),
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

#[cfg(target_os = "macos")]
#[test]
fn gnu_and_native_agree_on_macos_ns_color_resolution() {
    let mut run_scratch = Vec::new();
    // Run GNU first so `ns_init_colors` (`src/nsfns.m:2237-2289`) ensures
    // `Emacs.clr` exists in `~/Library/Colors` on a fresh macOS host before
    // both engines read `[NSColorList availableColorLists]`.
    let (gnu, _) = run(Engine::Gnu, &mut run_scratch);
    let (native, native_snapshot) = run(Engine::Neomacs, &mut run_scratch);

    assert_eq!(gnu["passed"], true, "GNU contract failed: {gnu}");
    assert_eq!(native["passed"], true, "Neomacs contract failed: {native}");
    assert_eq!(gnu["graphic"], true, "GNU must run on a graphic frame");
    assert_eq!(
        native["graphic"], true,
        "Neomacs must run on a graphic frame"
    );

    // Every strict-prefix, decimal-triple, empty/whitespace, and NSColorList
    // case matches attested `macos-ns` GNU Emacs 31.1 identically across every
    // field (`defined`, `values`, `xw_defined`, `xw_values`, `spec_values`,
    // `distance`, and `face_fg`): `xw-color-values` rounds with `lrint`
    // (`src/nsfns.m:2642-2643`) while `color-distance` calls `ns_defined_color`
    // (`alloc = false`, `src/xfaces.c:4809`) -> `ns_query_color` truncation
    // (`(unsigned short)(c * 65535)`, `src/nsterm.m:2324-2326`).
    for key in [
        "rgb-lower",
        "rgb-upper",
        "rgbi-upper",
        "rgbi-mixed",
        "rgbi-mid-1",
        "rgbi-mid-2",
        "rgbi-lower",
        "leading-space",
        "capitalized",
        "trailing-space",
        "wide-hex",
        "short-hex",
        "empty",
        "grey50",
        "light-blue-space",
        "light-blue-camel",
        "ns-red",
        "ns-half",
        "ns-mixed",
        "ns-trailing",
        "ns-quarters",
        "ns-short",
        "ns-out-of-range",
        "ns-negative",
        "ns-leading-space",
    ] {
        assert_eq!(
            native[key], gnu[key],
            "macOS NS color resolution diverged for {key}: native={} gnu={}",
            native[key], gnu[key]
        );
    }

    let snapshot_txt = native_snapshot.expect("Neomacs text-faces snapshot must be written");
    let lines: Vec<&str> = snapshot_txt.lines().collect();
    for (row_idx, key, expected_fg) in [
        (0usize, "rgb-lower", "fg=#FF0000 bg=#FFFFFF"),
        (1, "rgb-upper", "fg=#0000FF bg=#FFFFFF"),
        (2, "rgbi-upper", "fg=#0000FF bg=#FFFFFF"),
        (3, "rgbi-mixed", "fg=#0000FF bg=#FFFFFF"),
        (4, "rgbi-mid-1", "fg=#0000FF bg=#FFFFFF"),
        (5, "rgbi-mid-2", "fg=#0000FF bg=#FFFFFF"),
        (6, "rgbi-lower", "fg=#FF0000 bg=#FFFFFF"),
        (16, "ns-red", "fg=#FF0000 bg=#FFFFFF"),
        (17, "ns-half", "fg=#363636 bg=#FFFFFF"),
        (18, "ns-mixed", "fg=#0036FF bg=#FFFFFF"),
        (19, "ns-trailing", "fg=#FF0000 bg=#FFFFFF"),
        (21, "ns-short", "fg=#0000FF bg=#FFFFFF"),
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
    #[cfg(target_os = "linux")]
    let backend = GuiBackend::LinuxX11;
    #[cfg(target_os = "macos")]
    let backend = GuiBackend::Macos;
    #[cfg(target_os = "linux")]
    let session = DisplayHarness::Xvfb.start_session(&artifacts).unwrap();
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "color-resolution",
            root.join("crates/neomacs-gui-tests/fixtures/color-resolution-gui-oracle.el"),
        ),
    )
    .with_program(binary);
    #[cfg(target_os = "linux")]
    {
        plan = plan
            .with_env("GDK_BACKEND", "x11")
            .with_env("WINIT_UNIX_BACKEND", "x11");
        for (key, value) in session.env() {
            plan = plan.with_env(key, value);
        }
    }
    #[cfg(target_os = "macos")]
    {
        plan = plan.without_paint_proof();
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
            let artifacts = GuiArtifactSet::new(&artifacts, backend, "color-resolution");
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
