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
    let mut case_scratch = Vec::new();
    let results = paired_case("following-row", &mut case_scratch);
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

#[test]
fn wrapped_short_face_row_and_default_newline_heights_match_gnu() {
    let mut case_scratch = Vec::new();
    let results = paired_case("wrapped-short", &mut case_scratch);
    let reference = &results[0];
    let plain = reference["plain"]["visible"].as_i64().unwrap();
    let all_short_first = reference["all-short"]["first"].as_i64().unwrap();
    let all_short_second = reference["all-short"]["second"].as_i64().unwrap();
    let default_nl_first = reference["default-newline"]["first"].as_i64().unwrap();
    let default_nl_second = reference["default-newline"]["second"].as_i64().unwrap();
    assert!(
        all_short_first < plain && all_short_second < plain,
        "GNU must size wrapped :height 0.7 rows below default {plain}: {reference}"
    );
    assert_eq!(
        all_short_first, all_short_second,
        "GNU wrapped short-face continuation and short-newline final row must agree: {reference}"
    );
    assert!(
        default_nl_first < plain,
        "GNU wrapped short-face continuation row without newline must stay below default {plain}: {reference}"
    );
    assert_eq!(
        default_nl_second, plain,
        "GNU default-face newline must expand the final wrapped row to default {plain}: {reference}"
    );
    assert_eq!(results[1], results[0], "paired results: {results:#?}");
}

#[test]
fn line_spacing_exact_fit_last_row_scroll_margin_matches_gnu() {
    let mut case_scratch = Vec::new();
    let results = paired_case("line-spacing-scroll-margin", &mut case_scratch);
    let gnu = &results[0]["line-spacing-scroll-margin"];
    for key in ["exact-last", "interior-tall-margin2", "interior-tall"] {
        assert!(
            gnu[key]["window-start"].as_i64().unwrap() > 1,
            "GNU must scroll for {key} tall row inside pixel scroll-margin: {gnu}"
        );
    }
    assert_eq!(
        gnu["margin-zero-last"]["window-start"].as_i64().unwrap(),
        1,
        "GNU must not scroll on an exact-fit last row when scroll-margin is 0: {gnu}"
    );
    assert_eq!(
        results[1]["line-spacing-scroll-margin"], results[0]["line-spacing-scroll-margin"],
        "line-spacing-scroll-margin, paired results: {results:#?}"
    );
}

/// A text row is the max of the glyphs it produced, not the frame default.
///
/// GNU `Fline_pixel_height` (`src/xdisp.c:1545`) measures the whole screen
/// line. `window_text_pixel_size` (`src/xdisp.c:11724`) stops at TO, so the
/// same characters without the newline omit that glyph. `line-height' t on
/// the newline keeps the newline font from raising the row
/// (`src/xdisp.c:33800`). An integer `line-height' is pixels
/// (`src/xdisp.c:33271`). Buffer `line-spacing' is added by the iterator
/// (`src/xdisp.c:3336`).
#[test]
fn produced_glyph_row_heights_match_gnu_on_x11() {
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let mut case_scratch = Vec::new();
    let results = paired_case("produced-row", &mut case_scratch);
    let gnu = &results[0]["produced-row"];
    let default_h = row_px(gnu, "default", "lph");
    let short_h = row_px(gnu, "short-plain", "text-h");
    assert!(
        short_h > 0 && short_h < default_h,
        "GNU :height 0.7 text is shorter than the default line: {gnu}"
    );
    assert_eq!(
        row_px(gnu, "short-plain", "lph"),
        short_h,
        "GNU line-pixel-height of a line with no newline is that text: {gnu}"
    );
    assert_eq!(
        row_px(gnu, "short-two-faces", "text-h"),
        short_h,
        "GNU keeps a second face that does not change height on the short row: {gnu}"
    );
    assert_eq!(
        row_px(gnu, "short-nl", "text-h"),
        short_h,
        "GNU window-text-pixel-size that stops before the newline stays short: {gnu}"
    );
    assert!(
        row_px(gnu, "short-nl", "lph") >= default_h,
        "GNU's default-face newline raises the screen line: {gnu}"
    );
    assert!(
        row_px(gnu, "mixed", "lph") > default_h,
        "GNU's taller face raises the screen line: {gnu}"
    );
    assert_eq!(
        row_px(gnu, "empty", "lph"),
        default_h,
        "GNU's empty line is the default face line: {gnu}"
    );
    assert!(
        row_px(gnu, "spaced", "lph") > default_h,
        "GNU line-spacing adds to the screen line: {gnu}"
    );
    assert!(
        row_px(gnu, "line-height-px", "lph") >= 40,
        "GNU integer line-height is a pixel value: {gnu}"
    );
    assert!(
        row_px(gnu, "line-height-t", "lph") < default_h,
        "GNU line-height t keeps the newline from raising a short row: {gnu}"
    );
    // Selective-display dots and the hscroll `$` are produced glyphs. GNU
    // `gui_produce_glyphs` (`src/xdisp.c:34356`) maxes them into the row.
    // The Greek body is a shorter fontset font; the markers stay the default
    // face, so both rows are taller than `sd2-body`.
    assert!(
        row_px(gnu, "sd2", "lph") > row_px(gnu, "sd2-body", "lph"),
        "GNU selective-display dots use the default face and raise the short Greek row: {gnu}"
    );
    assert!(
        row_px(gnu, "hscroll-marker", "lph") > row_px(gnu, "sd2-body", "lph"),
        "GNU hscroll $ is the default face and raises the short Greek row: {gnu}"
    );
    assert_eq!(
        results[1]["produced-row"], results[0]["produced-row"],
        "produced row metrics differ from GNU 31.1"
    );
}

fn row_px(rows: &serde_json::Value, row: &str, field: &str) -> i64 {
    rows[row][field]
        .as_i64()
        .unwrap_or_else(|| panic!("{row}.{field} in {rows}"))
}

fn assert_hidden_metric_case(case: &str) {
    let mut case_scratch = Vec::new();
    let results = paired_case(case, &mut case_scratch);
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

fn paired_case(
    case: &str,
    case_scratch: &mut Vec<neomacs_test_env::TestScratchDir>,
) -> Vec<serde_json::Value> {
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-line-pixel-height-hscroll-gui-oracle")
            .expect("create owned GUI scratch");
    case_scratch.push(artifacts.clone());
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
        let plan_scratch = neomacs_test_env::TestScratchDir::new("gui-editor-run").unwrap();
        case_scratch.push(plan_scratch.clone());
        let mut plan = GuiTestPlan::new(
            GuiBackend::LinuxX11,
            &root,
            &plan_scratch,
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
