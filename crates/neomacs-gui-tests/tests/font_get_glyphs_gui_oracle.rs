#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GNU font.c:5362–5489 returns per-character metrics from the opened font.
//! Compare the complete result against live GNU, with both GUI backends using
//! the same pinned font file and calibrated pixel size. Ranges, complete error
//! data, character-domain behavior and valign's width call pattern are included.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    environment: &[(String, String)],
    fontconfig: &Path,
    native: bool,
) -> Value {
    fs::create_dir_all(artifacts).unwrap();
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new(
            "font-get-glyphs",
            root.join("crates/neomacs-gui-tests/fixtures/font-get-glyphs.el"),
        ),
    )
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fontconfig.display().to_string())
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_SCALE", "1")
    .with_env("GDK_DPI_SCALE", "1")
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "64")
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE",
        artifacts.join("readback.serial").display().to_string(),
    )
    .with_env("NEOMACS_FONT_GLYPHS_NATIVE", if native { "1" } else { "0" });
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in environment {
        plan = plan.with_env(key, value);
    }
    let files = plan.write_manifest().unwrap();
    let output = ProcessGuiCommandRunner
        .run(
            &plan.command_spec(),
            &files,
            &GuiRunOptions::with_timeout(Duration::from_secs(35)),
        )
        .unwrap();
    fs::write(&files.stdout, &output.stdout).unwrap();
    fs::write(&files.stderr, &output.stderr).unwrap();
    let stderr = &output.stderr;
    assert!(!output.timed_out, "{files:?}\n{stderr}");
    assert_eq!(output.exit_code, Some(0), "{files:?}\n{stderr}");
    let state: Value = serde_json::from_slice(&fs::read(&files.gui_state).unwrap()).unwrap();
    assert!(state.get("failure").is_none(), "{state}; {files:?}");
    assert_eq!(state["native-engine"], native, "{state}; {files:?}");
    state
}

fn assert_font_control(state: &Value, font: &Path) {
    assert_eq!(state["graphic"], true, "{state}");
    assert_eq!(state["font-object"], true, "{state}");
    assert_eq!(state["font-family"], "DejaVu Sans Mono", "{state}");
    assert_eq!(state["font-pixels"], 16, "{state}");
    assert_eq!(
        fs::canonicalize(state["font-file"].as_str().expect("opened font file")).unwrap(),
        fs::canonicalize(font).unwrap(),
        "both editors must use the pinned source: {state}"
    );
}

fn assert_reference_matrix(state: &Value) {
    let cases = state["cases"].as_array().expect("complete case array");
    assert_eq!(
        cases.len(),
        43,
        "complete glyph API matrix must run: {state}"
    );
    assert_eq!(cases[0]["name"], "reported-string-x", "{state}");
    let outcome = &cases[0]["outcome"];
    assert_eq!(outcome["status"], "ok", "{state}");
    let glyphs = outcome["value"].as_array().expect("glyph result vector");
    assert_eq!(glyphs.len(), 1, "{state}");
    let glyph = glyphs[0]
        .as_array()
        .expect("supported x has a glyph vector");
    assert_eq!(glyph.len(), 10, "{state}");
    assert_eq!(&glyph[..3], &[json!(0), json!(0), json!(120)]);
    assert!(glyph[3].as_i64().is_some_and(|code| code > 0), "{state}");
    assert!(glyph[4].as_i64().is_some_and(|width| width > 0), "{state}");
    for metric in &glyph[5..9] {
        assert!(metric.as_i64().is_some(), "integer metric: {state}");
    }
    assert!(glyph[9].is_null(), "no glyph adjustment: {state}");
    for name in [
        "string-from-range-to-type-error",
        "vector-from-range-to-type-error",
    ] {
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        assert_eq!(case["outcome"]["status"], "error", "{case}");
        assert_eq!(
            case["outcome"]["condition"], "wrong-type-argument",
            "endpoint types precede range validation: {case}"
        );
        assert_eq!(case["outcome"]["data"], json!(["integerp", "bad"]));
    }
    for name in ["string-empty", "vector-empty-invalid", "current-empty"] {
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        assert_eq!(case["outcome"]["status"], "ok", "{case}");
        assert!(case["outcome"]["value"].is_null(), "empty slice: {case}");
    }
    for name in ["valign-x", "valign-space", "valign-bar"] {
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        assert_eq!(case["outcome"]["status"], "ok", "{case}");
        assert!(
            case["outcome"]["value"]
                .as_i64()
                .is_some_and(|width| width > 0),
            "{case}"
        );
    }
    let missing = cases
        .iter()
        .find(|case| case["name"] == "vector-nonunicode")
        .unwrap();
    assert_eq!(missing["outcome"]["status"], "ok", "{missing}");
    assert_eq!(missing["outcome"]["value"], json!([null, null, null]));
    let unshaped = cases
        .iter()
        .find(|case| case["name"] == "no-shaping")
        .unwrap();
    assert_eq!(unshaped["outcome"]["status"], "ok", "{unshaped}");
    assert_eq!(
        unshaped["outcome"]["value"].as_array().map(Vec::len),
        Some(3)
    );
    let retained = &state["retained-font"];
    assert_eq!(retained["ambient-family"], "DejaVu Sans", "{retained}");
    assert_eq!(
        retained["retained-family"], "DejaVu Sans Mono",
        "{retained}"
    );
    assert_eq!(retained["retained-pixels"], 16, "{retained}");
    assert_eq!(retained["before"]["status"], "ok", "{retained}");
    assert_eq!(
        retained["before"]["value"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(
        retained["after"], retained["before"],
        "retained opened-font metrics: {retained}"
    );
}

fn compare(backend: GuiBackend) {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-font-get-glyphs-gui-oracle")
        .expect("create owned GUI scratch");
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let font = neomacs_test_fonts::desktop_fonts()
        .directory()
        .join("DejaVuSansMono.ttf");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "requires the pinned checked GNU oracle"
    );
    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-font_get_glyphs_gui_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let reference = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        &oracle.executable_path(),
        gnu_session.env(),
        &fontconfig,
        false,
    );
    drop(gnu_session);
    assert_font_control(&reference, &font);
    assert_reference_matrix(&reference);
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let neo_session = DisplayHarness::for_backend(backend)
        .start_session(artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-font_get_glyphs_gui_oracle-{}", "neo"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        &root,
        &run_scratch_2,
        backend,
        &binary,
        neo_session.env(),
        &fontconfig,
        true,
    );
    assert_font_control(&actual, &font);
    assert_eq!(
        actual["cases"],
        reference["cases"],
        "live opened-font glyph metrics on {}; {artifacts:?}",
        backend.slug()
    );
    assert_eq!(
        actual["retained-font"], reference["retained-font"],
        "retained opened font versus changed ambient face; {artifacts:?}"
    );
}

#[test]
fn font_get_glyphs_matches_gnu_on_x11() {
    compare(GuiBackend::LinuxX11);
}

#[test]
fn font_get_glyphs_matches_gnu_on_wayland() {
    compare(GuiBackend::LinuxWayland);
}
