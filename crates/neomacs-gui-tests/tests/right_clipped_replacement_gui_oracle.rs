//! GNU xdisp.c:26695 reseats through the pushed iterator at right truncation;
//! forward_to_next_line_start preserves newlines inside replacement strings.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use std::{fs, path::PathBuf, time::Duration};

#[test]
fn right_clipped_display_replacement_keeps_its_later_newline_like_gnu() {
    let mut case_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-right-clipped-replacement-gui-oracle")
            .expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts)
        .expect("owned X11 display");
    let gnu = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/right-clipped-replacement.el");
    let mut results = Vec::new();
    for (editor, program) in [("gnu", gnu), ("neomacs", neo)] {
        let plan_scratch = neomacs_test_env::TestScratchDir::new("gui-editor-run").unwrap();
        case_scratch.push(plan_scratch.clone());
        let mut plan = GuiTestPlan::new(
            GuiBackend::LinuxX11,
            &root,
            &plan_scratch,
            GuiScenario::new("right-clipped-replacement", &fixture),
        )
        .without_paint_proof()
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
            .expect("replacement position probe completed");
        assert!(!result.timed_out, "{editor}: {result:#?}");
        assert_eq!(result.exit_code, Some(0), "{editor}: {result:#?}");
        assert_eq!(result.status, GuiRunStatus::Passed, "{editor}: {result:#?}");
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
        for case in ["short", "right-clipped"] {
            assert_eq!(state[case]["hscroll"], 0, "{editor}: {state}");
            assert_eq!(state[case]["point"], 2, "{editor}: {state}");
            assert_eq!(state[case]["window-start"], 1, "{editor}: {state}");
        }
        results.push(state);
    }

    let reference = &results[0];
    for case in ["short", "right-clipped"] {
        let state = &reference[case];
        let width = state["edges"][2].as_i64().unwrap() - state["edges"][0].as_i64().unwrap();
        let prefix_width =
            state["prefix-length"].as_i64().unwrap() * state["char-width"].as_i64().unwrap();
        assert_eq!(
            prefix_width > width,
            case == "right-clipped",
            "GNU fixture must cross the right edge only in the long case: {reference}"
        );
        assert!(
            state["row1"].is_array(),
            "the pushed newline must create a second row"
        );
        for query in ["direct", "redisplayed"] {
            assert_eq!(
                state[query], reference["short"][query],
                "right clipping must preserve the source position after the string: {reference}"
            );
            assert_eq!(
                state[query][1], state["row1"][2],
                "the source newline must remain on the replacement's second row: {reference}"
            );
            assert!(
                state[query][1].as_i64().unwrap() > state["row0"][2].as_i64().unwrap(),
                "the source position must leave the first display row: {reference}"
            );
        }
    }
    assert_eq!(results[1], results[0], "paired results: {results:#?}");
}
