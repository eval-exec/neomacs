//! Linux X11 geometry of non-default faces, GNU vs Neomacs.
//!
//! GNU contract at the pinned commit (see the fixture):
//! - `frame-char-height` is `FRAME_LINE_HEIGHT` of the frame's default font.
//!   `x_new_font` republishes it when that font changes, including a
//!   proportional family and a bold weight. A face on buffer text does not.
//! - `window-text-pixel-size` measures the display iterator, so
//!   `variable-pitch` and `bold` text contribute their own glyph metrics.
//!
//! Both editors resolve faces through the pinned DejaVu/Ubuntu fontconfig.
//! The five rows are compared field by field.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use neomacs_test_env::TestScratchDir;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const LABELS: [&str; 5] = [
    "default-mono",
    "default-variable",
    "default-bold",
    "text-variable-pitch",
    "text-bold",
];

const NUMBER_FIELDS: [&str; 10] = [
    "char-height",
    "char-width",
    "text-width",
    "text-height",
    "font-size",
    "font-height",
    "font-ascent",
    "font-descent",
    "font-space",
    "font-average",
];

const TEXT_FIELDS: [&str; 3] = ["family", "weight", "file"];

fn rows(value: &Value) -> Vec<&Value> {
    value["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("rows array in {value}"))
        .iter()
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &TestScratchDir,
    binary: &Path,
    session_env: &[(String, String)],
    fontconfig: &Path,
) -> Value {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/face-geometry-x11.el");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new("face-geometry-x11", &fixture),
    )
    .without_paint_proof()
    .with_program(binary)
    .with_env("GDK_BACKEND", "x11")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("FONTCONFIG_FILE", fontconfig.display().to_string());
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(90)),
        )
        .expect("face geometry should run");
    let raw = fs::read_to_string(&result.artifacts.gui_state).unwrap_or_default();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let context = format!("{result:#?}\nstate:\n{raw}\nstderr:\n{stderr}");
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "face geometry failed\n{context}"
    );
    result
        .gui_state
        .clone()
        .or_else(|| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("face geometry wrote no JSON\n{context}"))
}

fn field_text(row: &Value, field: &str) -> String {
    match &row[field] {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => panic!("{field} in {row} is {other}"),
    }
}

/// Emacs `json-encode` may emit `16` or `16.0` for the same font metric.
fn same_number(left: &Value, right: &Value) -> bool {
    if left == right {
        return true;
    }
    match (left.as_i64(), right.as_i64()) {
        (Some(left), Some(right)) => left == right,
        _ => matches!(
            (left.as_f64(), right.as_f64()),
            (Some(left), Some(right)) if left == right
        ),
    }
}

#[test]
fn face_geometry_matches_gnu_on_x11() {
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let root = neomacs_infra::workspace_root();
    let artifacts = TestScratchDir::new("gui-face-geometry-x11").expect("create owned GUI scratch");
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    assert!(neo.is_file(), "build {neo:?} before this row");

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("gnu-session"))
        .expect("GNU X11 session");
    let gnu = observe(
        &root,
        &artifacts,
        &oracle.executable_path(),
        gnu_session.env(),
        &fontconfig,
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("neo-session"))
        .expect("Neomacs X11 session");
    let neo_rows_value = observe(&root, &artifacts, &neo, neo_session.env(), &fontconfig);

    let gnu_rows = rows(&gnu);
    let neo_rows = rows(&neo_rows_value);
    let labels = |records: &[&Value]| -> Vec<String> {
        records.iter().map(|row| field_text(row, "label")).collect()
    };
    assert_eq!(labels(&gnu_rows), LABELS, "GNU recorded every face row");
    assert_eq!(labels(&neo_rows), LABELS, "Neomacs recorded every face row");

    let mut diverging = Vec::new();
    for (gnu_row, neo_row) in gnu_rows.iter().zip(&neo_rows) {
        for field in NUMBER_FIELDS {
            if !same_number(&gnu_row[field], &neo_row[field]) {
                diverging.push(format!(
                    "  {} {field}: gnu {} neo {}",
                    field_text(gnu_row, "label"),
                    gnu_row[field],
                    neo_row[field]
                ));
            }
        }
        for field in TEXT_FIELDS {
            if gnu_row[field] != neo_row[field] {
                diverging.push(format!(
                    "  {} {field}: gnu {} neo {}",
                    field_text(gnu_row, "label"),
                    gnu_row[field],
                    neo_row[field]
                ));
            }
        }
    }
    assert!(
        diverging.is_empty(),
        "non-default face geometry differs from GNU 31.1:\n{}\nGNU:\n{gnu}\nNeomacs:\n{neo_rows_value}",
        diverging.join("\n")
    );

    // The fixture must actually exercise a different face. Width of "MHWmw"
    // separates proportional DejaVu Sans from DejaVu Sans Mono, and the bold
    // file is a different face even when the cell size matches.
    assert_ne!(
        gnu_rows[0]["text-width"], gnu_rows[1]["text-width"],
        "proportional default text must differ in width from the mono default"
    );
    assert_ne!(
        gnu_rows[0]["file"], gnu_rows[2]["file"],
        "the bold default face must open a different font file"
    );
    assert_eq!(
        gnu_rows[3]["char-height"], gnu_rows[0]["char-height"],
        "a variable-pitch text face must leave the frame line height alone"
    );
    assert_ne!(
        gnu_rows[3]["file"], gnu_rows[0]["file"],
        "variable-pitch text must open the proportional face"
    );
    assert_eq!(
        gnu_rows[4]["char-height"], gnu_rows[0]["char-height"],
        "a bold text face must leave the frame line height alone"
    );
    assert_ne!(
        gnu_rows[4]["file"], gnu_rows[0]["file"],
        "bold text must open the bold face"
    );
}
