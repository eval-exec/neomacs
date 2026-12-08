//! GNU Emacs 31.1 GUI oracle: setting `cursor-color` via
//! `modify-frame-parameters` on an idle frame repaints the cursor pixel color
//! and updates `(face-background 'cursor)` even with `NEOMACS_REDISPLAY_IDLE_SKIP=1`.
//!
//! GNU contract: `x_set_cursor_color` (`src/xfns.c:1482-1546`) updates the
//! cursor and calls `update_face_from_frame_parameter` (`src/xfaces.c:3920-3946`),
//! which writes `cursor` face `:background` and marks `f->face_change = true`
//! and `fset_redisplay (f)`.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, PartialEq, Eq)]
struct CursorColorObservation {
    report: String,
    red_pixels: usize,
    blue_pixels: usize,
}

fn count_cursor_pixels(png: &Path, editor: &str) -> (usize, usize) {
    let image = image::open(png)
        .unwrap_or_else(|error| panic!("{editor}: frame image {}: {error}", png.display()))
        .to_rgb8();
    let mut red = 0usize;
    let mut blue = 0usize;
    for (_, _, pixel) in image.enumerate_pixels() {
        let [r, g, b] = pixel.0;
        if r >= 0xf0 && g <= 0x10 && b <= 0x10 {
            red += 1;
        } else if b >= 0xf0 && r <= 0x10 && g <= 0x10 {
            blue += 1;
        }
    }
    (red, blue)
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    session_env: &[(String, String)],
    editor: &str,
) -> CursorColorObservation {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/frame-cursor-color.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let report_path = artifacts.join("report.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("frame-cursor-color", &fixture),
    )
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env("NEOMACS_REDISPLAY_IDLE_SKIP", "1")
    .with_env("NEOMACS_FCC_REPORT", report_path.display().to_string())
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}\nstderr:\n{stderr}"
    );
    assert_eq!(result.status, GuiRunStatus::Passed, "{editor}: {result:#?}");
    let report = fs::read_to_string(&report_path)
        .unwrap_or_else(|error| panic!("{editor}: read {}: {error}", report_path.display()))
        .trim()
        .to_string();
    let (red_pixels, blue_pixels) = count_cursor_pixels(&result.artifacts.png, editor);
    CursorColorObservation {
        report,
        red_pixels,
        blue_pixels,
    }
}

#[test]
fn frame_cursor_color_repaints_while_idle_like_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-frame-cursor-color-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo_bin = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-frame_cursor_color_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        &oracle.executable_path(),
        &gnu_session.env(),
        "gnu",
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-frame_cursor_color_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let neo = observe(
        &root,
        &run_scratch_2,
        GuiBackend::LinuxX11,
        &neo_bin,
        &neo_session.env(),
        "neo",
    );
    drop(neo_session);

    assert_eq!(
        gnu.report, "(\"#ff0000\" \"#ff0000\")",
        "precondition: GNU syncs cursor-color parameter and cursor face: {gnu:?}"
    );
    assert!(
        gnu.red_pixels > 0 && gnu.blue_pixels == 0,
        "precondition: GNU repainted cursor red and cleared blue: {gnu:?}"
    );
    assert_eq!(
        neo.report, gnu.report,
        "cursor-color / cursor face mismatch vs GNU 31.1: neo={neo:?}, gnu={gnu:?}"
    );
    assert!(
        neo.red_pixels > 0 && neo.blue_pixels == 0,
        "Neomacs must repaint cursor red while idle (NEOMACS_REDISPLAY_IDLE_SKIP=1): \
         neo={neo:?}, gnu={gnu:?}"
    );
}
