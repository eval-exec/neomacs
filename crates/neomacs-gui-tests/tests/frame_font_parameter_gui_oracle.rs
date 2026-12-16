//! Explicit GUI frame font requests and default-face font attributes.
//!
//! GNU `gui_set_frame_parameters_1` (src/frame.c:5241-5245) stores the user's
//! explicit `font` frame parameter verbatim on `font-parameter`; the opened
//! font object is retained as the frame's realized font. Setting `:font` on
//! the default face does not set `font-parameter`. Compare the observable
//! frame/face state between the attested GNU oracle and Neomacs.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn run_fixture(
    backend: GuiBackend,
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/frame-font-parameter-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("frame-font-parameter", fixture),
    )
    .with_program(binary)
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("RUST_LOG", "error")
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.display().to_string(),
    );
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let files: GuiArtifactSet = plan.write_manifest().unwrap();
    let output = ProcessGuiCommandRunner
        .run(
            &plan.command_spec(),
            &files,
            &GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert!(
        !output.timed_out,
        "timeout on {}: {files:?}",
        backend.slug()
    );
    assert_eq!(
        output.exit_code,
        Some(0),
        "non-zero exit on {}: stderr={}",
        backend.slug(),
        output.stderr
    );
    let raw = fs::read_to_string(&result_path).expect("fixture wrote result file");
    let lines: Vec<String> = raw
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        lines.last().map(String::as_str),
        Some("FRAME-FONT-PASS"),
        "missing pass sentinel on {}: {raw}",
        backend.slug()
    );
    lines[..lines.len() - 1].to_vec()
}

#[test]
fn explicit_frame_font_and_default_face_font_parameters_match_gnu_on_x11() {
    let root = neomacs_infra::workspace_root();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "frame font parameter oracle test requires the pinned GNU Emacs 31.1 oracle"
    );
    eprintln!("{}", oracle.stamp());

    let session_dir =
        neomacs_test_env::TestScratchDir::new("gui-frame-font-param-x11-session").unwrap();
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(session_dir.join("x11"))
        .unwrap();

    let gnu_dir = neomacs_test_env::TestScratchDir::new("gui-frame-font-param-x11-gnu").unwrap();
    let gnu = run_fixture(
        GuiBackend::LinuxX11,
        &root,
        &gnu_dir,
        oracle.executable_path(),
        x11.env(),
    );
    assert_eq!(
        gnu,
        vec![
            "FONT-PARAM \"DejaVu Sans Mono-10\" string nil".to_owned(),
            "DEFAULT-FACE nil symbol t".to_owned(),
        ],
        "unexpected GNU frame font parameter observation"
    );

    let neo_dir = neomacs_test_env::TestScratchDir::new("gui-frame-font-param-x11-neo").unwrap();
    let actual = run_fixture(GuiBackend::LinuxX11, &root, &neo_dir, neo, x11.env());
    assert_eq!(
        actual, gnu,
        "Neomacs diverged from attested GNU Emacs 31.1 on frame font parameters"
    );
}
