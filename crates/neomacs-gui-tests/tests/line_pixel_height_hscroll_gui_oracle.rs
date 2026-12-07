//! GNU xdisp.c:25894-25986 measures the skipped prefix with glyph output
//! disabled, then seeds the visible row with its ascent/descent maxima.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use std::{fs, path::PathBuf, time::Duration};

#[test]
fn line_pixel_height_keeps_the_metrics_of_hscrolled_text_like_gnu() {
    assert_hidden_metric_case("tall");
}

#[test]
fn line_pixel_height_keeps_hidden_content_under_newline_height_t_like_gnu() {
    assert_hidden_metric_case("tall-content");
}

#[test]
fn line_pixel_height_keeps_hidden_glyph_after_overlay_before_string_like_gnu() {
    assert_hidden_metric_case("tall-before-string");
}

#[test]
fn line_pixel_height_keeps_hidden_overlay_string_metrics_like_gnu() {
    assert_hidden_metric_case("tall-overlay");
}

#[test]
fn line_pixel_height_keeps_hidden_display_replacement_metrics_like_gnu() {
    assert_hidden_metric_case("tall-replacement");
}

#[test]
fn line_pixel_height_keeps_metrics_when_hscroll_enters_replacement_string_like_gnu() {
    assert_hidden_metric_case("tall-replacement-boundary");
}

#[test]
fn hscrolled_row_does_not_inherit_previous_tall_row_metrics_like_gnu() {
    let results = paired_case("following-row");
    let reference = &results[0];
    assert!(
        reference["tall-first"]["first"].as_i64().unwrap()
            > reference["plain-first"]["first"].as_i64().unwrap(),
        "GNU must realize the first row's tall face: {reference}"
    );
    for query in ["second", "query"] {
        assert_eq!(
            reference["tall-first"][query], reference["plain-first"][query],
            "GNU row metrics reset at the newline: {reference}"
        );
    }
    assert_eq!(results[1], results[0], "paired results: {results:#?}");
}

fn assert_hidden_metric_case(case: &str) {
    let results = paired_case(case);
    let reference = &results[0];
    assert!(
        reference[case]["visible"].as_i64().unwrap()
            > reference["plain"]["visible"].as_i64().unwrap(),
        "GNU must realize the taller prefix for {case}: {reference}"
    );
    for state in &results {
        assert_eq!(state[case]["hscroll"], 180, "{case}: {state}");
    }
    for query in ["direct", "redisplayed", "row-height"] {
        assert_eq!(
            reference[case][query], reference[case]["visible"],
            "GNU hidden-prefix metric contract for {case}: {reference}"
        );
    }
    assert_eq!(
        results[1], results[0],
        "{case}, paired results: {results:#?}"
    );
}

fn paired_case(case: &str) -> Vec<serde_json::Value> {
    let root = neomacs_infra::workspace_root();
    let artifacts = root.join(format!(
        "tmp/line-height-hscroll-{}-{}",
        std::process::id(),
        neomacs_gui_tests::unique_nonce()
    ));
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("owned X11 display");
    let gnu = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/line-pixel-height-hscroll.el");
    let mut results = Vec::new();
    for (editor, program) in [("gnu", gnu), ("neomacs", neo)] {
        let mut plan = GuiTestPlan::new(
            GuiBackend::LinuxX11,
            &root,
            artifacts.join(editor),
            GuiScenario::new("line-height-hscroll", &fixture),
        )
        .without_paint_proof()
        .with_env("NEOMACS_HSCROLL_CASE", case)
        .with_program(program)
        .with_env("GDK_BACKEND", "x11")
        .with_env("GSETTINGS_BACKEND", "memory");
        for (key, value) in session.env() {
            plan = plan.with_env(key, value);
        }
        let result = plan
            .run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(30)),
            )
            .expect("line-height probe completed");
        assert!(!result.timed_out, "{editor}: {result:#?}");
        assert_eq!(result.exit_code, Some(0), "{editor}: {result:#?}");
        assert_eq!(result.status, GuiRunStatus::Passed, "{editor}: {result:#?}");
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
        results.push(state);
    }
    results
}
