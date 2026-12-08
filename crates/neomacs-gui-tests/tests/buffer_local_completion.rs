//! Issue #559: a local let binding completes text in a live GUI minibuffer.
#![cfg(target_os = "linux")]
use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use std::{fs, path::PathBuf, time::Duration};

#[test]
fn local_case_completion_selects_and_renders_the_candidate() {
    let root = neomacs_infra::workspace_root();
    // This result-scene fence requires compositor wp_presentation feedback.
    // Xvfb's optional Vulkan swapchain timing cannot provide that witness.
    let backend = GuiBackend::LinuxWayland;
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-buffer-local-completion")
        .expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "buffer-local-completion",
            root.join("crates/neomacs-gui-tests/fixtures/buffer-local-completion.el"),
        ),
    )
    .with_program(binary)
    // Keep capture enabled through minibuffer completion and the final result scene.
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env(
        "NEOMACS_GUI_PRESENTATION_RECEIPT",
        artifacts.join("result-presentation.el").to_string_lossy(),
    );
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            // Allow editor startup; the Lisp fixture has its own eight-second watchdog.
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert_eq!(result.exit_code, Some(0));
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
    assert_eq!(
        state,
        serde_json::json!({"passed": true, "selected": "*Messages*"})
    );
    let snapshot = fs::read_to_string(&result.artifacts.frame_snapshot_txt).unwrap();
    assert!(snapshot.contains("Selected: *Messages*"), "{snapshot}");
}
