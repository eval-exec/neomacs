//! Public image measurements preserve buffer remapping and overlay-string
//! faces, including the explicit-X-LIMIT query path.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::{Value, json};
use std::{fs, path::Path, path::PathBuf, time::Duration};

fn observe(
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    environment: &[(String, String)],
    fontconfig: &Path,
    scenario: &str,
    native: bool,
) -> Value {
    let root = neomacs_infra::workspace_root();
    fs::create_dir_all(artifacts).unwrap();
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        &root,
        artifacts,
        GuiScenario::new(
            "image-face-context",
            root.join("crates/neomacs-gui-tests/fixtures/image-face-context.el"),
        ),
    )
    // This row measures geometry; the separate image-face metrics row proves paint.
    .without_paint_proof()
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fontconfig.display().to_string())
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11")
    .with_env("GDK_SCALE", "1")
    .with_env("GDK_DPI_SCALE", "1")
    .with_env("WINIT_X11_SCALE_FACTOR", "1")
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE",
        artifacts.join("readback.serial").display().to_string(),
    )
    .with_env("NEOMACS_IMAGE_CONTEXT_SCENARIO", scenario)
    .with_env(
        "NEOMACS_IMAGE_CONTEXT_NATIVE",
        if native { "1" } else { "0" },
    );
    for (key, value) in environment {
        plan = plan.with_env(key, value);
    }
    let files = plan.write_manifest().unwrap();
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    assert!(!result.timed_out, "{result:#?}\n{stderr}");
    assert_eq!(result.exit_code, Some(0), "{result:#?}\n{stderr}");
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}\n{stderr}");
    let state: Value = serde_json::from_slice(&fs::read(&files.gui_state).unwrap()).unwrap();
    assert!(state.get("failure").is_none(), "fixture failed: {state}");
    assert_eq!(state["graphic"], true, "real GUI control: {state}");
    assert_eq!(state["font-pixels"], 16, "realized font control: {state}");
    assert!(state["font"].as_str().unwrap().contains("DejaVu Sans Mono"));
    state
}

fn compare(scenario: &str) -> (Value, Value) {
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new(&format!("gui-image-face-context-{scenario}"))
            .unwrap();
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "requires the pinned checked GNU oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let reference_scratch =
        neomacs_test_env::TestScratchDir::new(&format!("gui-image-face-context-{scenario}-gnu"))
            .unwrap();
    let gnu_session =
        neomacs_infra::display::start_xvfb_with_dpi(&artifacts.join("gnu-session"), 1000, 800, 96)
            .unwrap();
    let reference = observe(
        &reference_scratch,
        &oracle.executable_path(),
        gnu_session.env(),
        &fontconfig,
        scenario,
        false,
    );
    drop(gnu_session);
    let actual_scratch =
        neomacs_test_env::TestScratchDir::new(&format!("gui-image-face-context-{scenario}-neo"))
            .unwrap();
    let neo_session =
        neomacs_infra::display::start_xvfb_with_dpi(&artifacts.join("neo-session"), 1000, 800, 96)
            .unwrap();
    let actual = observe(
        &actual_scratch,
        &neo,
        neo_session.env(),
        &fontconfig,
        scenario,
        true,
    );
    assert_eq!(
        actual, reference,
        "live GNU {scenario} image measurements; artifacts={artifacts:?}"
    );
    (reference, actual)
}

fn assert_context_dimensions(state: &Value, scenario: &str) {
    let cases = state["rows"].as_array().expect("image-context cases");
    assert_eq!(cases.len(), if scenario == "remap" { 3 } else { 9 });
    for case in cases {
        let kind = case["kind"].as_str().unwrap();
        let rows = case["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4, "{case}");
        for row in rows {
            let tall = row["tall"].as_bool().unwrap();
            assert_eq!(
                row["font-pixels"],
                if tall { 48 } else { 16 },
                "opened displaying-font control: {row}"
            );
            let expected = match (kind, tall) {
                ("remap-direct", false) => [32, 16],
                ("remap-direct", true) => [96, 48],
                ("own-before" | "own-after" | "remap-before", false) => [42, 23],
                ("own-before" | "own-after", true) => [106, 48],
                ("remap-before", true) => [125, 69],
                _ => panic!("unknown image context: {case}"),
            };
            for key in ["image-before", "image-after"] {
                assert_eq!(
                    row[key],
                    json!([32, 16]),
                    "unremapped default {kind} {key}: {row}"
                );
            }
            for key in [
                "limited-before",
                "limited-after",
                "unlimited-before",
                "unlimited-after",
            ] {
                assert_eq!(row[key], json!(expected), "{kind} {key}: {row}");
            }
        }
    }
}

#[test]
fn remapped_default_face_controls_svg_extent_on_x11() {
    let (reference, actual) = compare("remap");
    assert_context_dimensions(&reference, "remap");
    assert_context_dimensions(&actual, "remap");
}

#[test]
fn overlay_svg_uses_string_face_at_explicit_x_limit_on_x11() {
    let (reference, actual) = compare("overlay");
    assert_context_dimensions(&reference, "overlay");
    assert_context_dimensions(&actual, "overlay");
}
