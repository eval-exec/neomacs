//! #853 / #879 / #885: `:distant-foreground`, customized
//! `face-near-same-color-threshold`, and face-cache threshold retention until
//! `(clear-face-cache)` on a GUI frame, GNU vs Neomacs, by painted pixels.
//!
//! GNU contract (xfaces.c at the pinned commit): `load_face_colors`, which only
//! `realize_gui_face` calls, replaces the foreground with `:distant-foreground`
//! when `color_distance (bg, fg)` is below `face-near-same-color-threshold`
//! (30000 by default; src/xfaces.c:1417-1424, 4768-4789, 7749).
//!
//! The fixture paints three rows of glyphs on `#c6c7c7`, each an overlay face
//! over a text-property face as in the report:
//! - `#f0f0f0` with `:distant-foreground` `#1b2229`: distance 15486, so GNU
//!   paints `#1b2229`;
//! - `#f0f0f0` without it: GNU paints `#f0f0f0`;
//! - `#4078f2` with `:distant-foreground` `#1b2229`: distance 75282, so GNU
//!   keeps `#4078f2`.
//!
//! The row counts the pixels of each exact color in each editor's frame
//! image. GNU paints all three; Neomacs must paint the same set. Without the
//! distant swap the first row paints `#f0f0f0` and `#1b2229` is missing.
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

/// The glyph colors the fixture can paint, in the order the row reports them.
const GLYPH_COLORS: [(&str, [u8; 3]); 3] = [
    ("distant #1b2229", [0x1b, 0x22, 0x29]),
    ("own #f0f0f0", [0xf0, 0xf0, 0xf0]),
    ("own #4078f2", [0x40, 0x78, 0xf2]),
];

/// Antialiased glyphs still paint solid stems in their exact color; a row of
/// twenty capitals paints several hundred such pixels.
const PAINTED: usize = 100;

fn painted_glyph_colors(png: &Path, editor: &str) -> Vec<(&'static str, bool)> {
    let image = image::open(png)
        .unwrap_or_else(|error| panic!("{editor}: frame image {}: {error}", png.display()))
        .to_rgb8();
    GLYPH_COLORS
        .iter()
        .map(|(name, rgb)| {
            let count = image.pixels().filter(|pixel| pixel.0 == *rgb).count();
            (*name, count >= PAINTED)
        })
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    session_env: &[(String, String)],
    extra_env: &[(&str, &str)],
    editor: &str,
) -> Vec<(&'static str, bool)> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/distant-foreground.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("distant-foreground", &fixture),
    )
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env("GSETTINGS_BACKEND", "memory");
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    for (key, value) in extra_env {
        plan = plan.with_env(*key, *value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            // Explicit hang-avoidance cap only; the fixture exits after 1.5 s.
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}\nstderr:\n{stderr}"
    );
    assert_eq!(result.status, GuiRunStatus::Passed, "{editor}: {result:#?}");
    painted_glyph_colors(&result.artifacts.png, editor)
}

fn distant_foreground_case_matches_gnu(
    neo_backend: GuiBackend,
    case_slug: &str,
    extra_env: &[(&str, &str)],
    expected_gnu: [bool; 3],
) {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-distant-foreground-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-distant_foreground_gui_oracle-{}",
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
        extra_env,
        "gnu",
    );
    drop(gnu_session);
    let expected: Vec<(&'static str, bool)> = GLYPH_COLORS
        .iter()
        .zip(expected_gnu)
        .map(|((name, _), painted)| (*name, painted))
        .collect();
    assert_eq!(
        gnu, expected,
        "precondition ({case_slug}): GNU painted {gnu:?}, expected {expected:?}"
    );
    let neo_session = DisplayHarness::for_backend(neo_backend)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-distant_foreground_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        &root,
        &run_scratch_2,
        neo_backend,
        &neo,
        &neo_session.env(),
        extra_env,
        "neo",
    );
    assert_eq!(
        actual, gnu,
        "{case_slug}: glyph colors painted [distant own-near own-far] differ from GNU 31.1"
    );
}

fn distant_foreground_matches_gnu(neo_backend: GuiBackend) {
    distant_foreground_case_matches_gnu(neo_backend, "default", &[], [true, true, true]);
}

fn distant_foreground_custom_threshold_matches_gnu(neo_backend: GuiBackend) {
    // Threshold 0 disables the distant-foreground swap (distance 15486 >= 0).
    distant_foreground_case_matches_gnu(
        neo_backend,
        "threshold-0",
        &[("NEOMACS_DISTANT_THRESHOLD", "0")],
        [false, true, true],
    );
    // Threshold 100000 widens the swap so the far row (distance 75282) swaps too.
    distant_foreground_case_matches_gnu(
        neo_backend,
        "threshold-100000",
        &[("NEOMACS_DISTANT_THRESHOLD", "100000")],
        [true, true, false],
    );
    // Changing threshold to 0 after initial display plus `(clear-face-cache)`
    // re-realizes faces without the distant swap (`src/xfaces.c:7742-7747`).
    distant_foreground_case_matches_gnu(
        neo_backend,
        "threshold-0-after-clear",
        &[("NEOMACS_DISTANT_THRESHOLD_AFTER_CLEAR", "0")],
        [false, true, true],
    );
}

fn distant_foreground_cache_retention_matches_gnu(neo_backend: GuiBackend) {
    // #885: Changing threshold to 0 after initial display WITHOUT
    // `(clear-face-cache)`, followed by an unrelated buffer-edit relayout,
    // keeps serving the cached realization-time colors (GNU `lookup_face`,
    // `src/xfaces.c:5064-5093`).
    distant_foreground_case_matches_gnu(
        neo_backend,
        "threshold-0-after-edit-no-clear",
        &[("NEOMACS_DISTANT_THRESHOLD_AFTER_EDIT", "0")],
        [true, true, true],
    );
    // Same in the upward direction: raising threshold to 100000 WITHOUT
    // `(clear-face-cache)` keeps `#4078f2` cached across an unrelated relayout.
    distant_foreground_case_matches_gnu(
        neo_backend,
        "threshold-100000-after-edit-no-clear",
        &[("NEOMACS_DISTANT_THRESHOLD_AFTER_EDIT", "100000")],
        [true, true, true],
    );
}

#[test]
fn distant_foreground_matches_gnu_on_x11() {
    distant_foreground_matches_gnu(GuiBackend::LinuxX11);
}

#[test]
fn distant_foreground_matches_gnu_on_wayland() {
    distant_foreground_matches_gnu(GuiBackend::LinuxWayland);
}

#[test]
fn distant_foreground_custom_threshold_matches_gnu_on_x11() {
    distant_foreground_custom_threshold_matches_gnu(GuiBackend::LinuxX11);
}

#[test]
fn distant_foreground_custom_threshold_matches_gnu_on_wayland() {
    distant_foreground_custom_threshold_matches_gnu(GuiBackend::LinuxWayland);
}

#[test]
fn distant_foreground_cache_retention_matches_gnu_on_x11() {
    distant_foreground_cache_retention_matches_gnu(GuiBackend::LinuxX11);
}

#[test]
fn distant_foreground_cache_retention_matches_gnu_on_wayland() {
    distant_foreground_cache_retention_matches_gnu(GuiBackend::LinuxWayland);
}
