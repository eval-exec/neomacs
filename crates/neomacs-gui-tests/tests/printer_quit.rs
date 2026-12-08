use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{path::PathBuf, time::Duration};

#[test]
fn printer_quit_is_caught_before_returning_to_interactive_evaluation() {
    let backend = match std::env::var("NEOMACS_GUI_TEST_BACKEND").as_deref() {
        Ok("wayland") => GuiBackend::LinuxWayland,
        Ok("x11") => GuiBackend::LinuxX11,
        Ok("macos") => GuiBackend::Macos,
        Ok("windows") => GuiBackend::Windows,
        _ => panic!("set NEOMACS_GUI_TEST_BACKEND"),
    };
    let root = neomacs_infra::workspace_root();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-printer-quit")
        .expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "printer-quit",
            root.join("crates/neomacs-gui-tests/fixtures/printer-quit.el"),
        ),
    )
    .with_program(binary)
    // The harness marks a run Passed only when it finds the surface-readback
    // PNG; this scenario reads the JSON/TXT frame snapshots.
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "32");
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    // The scenario's own success marker is the scenario exit status: the
    // harness additionally requires a surface-readback PNG for `Passed`, which
    // macOS does not produce. The frame snapshots below are the assertions that
    // matter here.
    assert_eq!(result.exit_code, Some(0), "{result:#?}");
    assert!(
        !result.timed_out,
        "printer quit must return control to the GUI: {result:#?}"
    );
    let snapshot = std::fs::read_to_string(&result.artifacts.frame_snapshot_json).unwrap();
    assert!(snapshot.contains("*printer-quit*"), "{snapshot}");
    let text = std::fs::read_to_string(&result.artifacts.frame_snapshot_txt).unwrap();
    assert!(text.contains("(caught inside printer)"), "{text}");
    assert!(text.contains("(t 42)"), "{text}");
}
