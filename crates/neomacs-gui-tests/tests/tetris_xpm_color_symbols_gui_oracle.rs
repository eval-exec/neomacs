//! #895: `M-x tetris` (`gamegrid`) XPM `:color-symbols` on a GUI frame, GNU vs
//! Neomacs, by painted pixels.
//!
//! GNU contract (`src/image.c` at the pinned commit `a360712c9d`):
//! `xpm_load_image` records the first `s` symbolic color key (`:6473-6477`) and
//! looks it up via exact `Fassoc` in `:color-symbols` (`:6488-6502`), resolving
//! `"None"` or any X11/hex color spec before falling back to `c`/`g`/`g4`/`m`
//! (`:6503-6511`) or `FRAME_FOREGROUND_PIXEL` (`:6518-6538`).
//!
//! `lisp/play/gamegrid.el` (`gamegrid-colorize-glyph`) builds every cell tile
//! using only symbolic keys (`+ s col1`, `. s col2`, `- s col3`) and passes
//! per-cell colors via `:color-symbols`. Without `:color-symbols` every cell
//! falls back to the frame foreground color (one solid monochrome block).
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

/// Minimum solid-pixel count for each beveled `gamegrid` tile shade and for
/// chromatic tetromino pixels on a 10x20 Tetris board.
const MIN_PIXELS: usize = 500;

/// Exact colors `tetris.el` + `gamegrid-colorize-glyph` paint for the black
/// 10x20 blank playfield (`[0 0 0]` -> `#000000`) and the dark-gray beveled
/// border (`[0.5 0.5 0.5]` at shades 0.6/0.8/1.0 -> `#4c4c4c`, `#666666`,
/// `#7f7f7f`). With `#ffffff` default foreground on `#111111` background, none
/// of these colors appear unless `:color-symbols` actually resolves.
const GAMEGRID_FIELD_COLORS: [(&str, [u8; 3]); 4] = [
    ("blank field #000000", [0x00, 0x00, 0x00]),
    ("border col1 #4c4c4c", [0x4c, 0x4c, 0x4c]),
    ("border col2 #666666", [0x66, 0x66, 0x66]),
    ("border col3 #7f7f7f", [0x7f, 0x7f, 0x7f]),
];

fn observe_tetris_palette(png: &Path, editor: &str) -> Vec<(&'static str, bool)> {
    let image = image::open(png)
        .unwrap_or_else(|error| panic!("{editor}: frame image {}: {error}", png.display()))
        .to_rgb8();
    let mut results: Vec<(&'static str, bool)> = GAMEGRID_FIELD_COLORS
        .iter()
        .map(|(name, rgb)| {
            let count = image.pixels().filter(|pixel| pixel.0 == *rgb).count();
            (*name, count >= MIN_PIXELS)
        })
        .collect();
    // Active + next tetrominoes paint saturated non-gray pixels (yellow, red,
    // green, blue, cyan, magenta, or orange depending on the starting pieces).
    let chromatic = image
        .pixels()
        .filter(|pixel| {
            let [r, g, b] = pixel.0;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            max - min >= 40
        })
        .count();
    results.push(("chromatic tetromino pixels", chromatic >= MIN_PIXELS));
    results
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    binary: &Path,
    session_env: &[(String, String)],
    editor: &str,
) -> Vec<(&'static str, bool)> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/tetris-xpm-color-symbols.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("tetris-xpm-color-symbols", &fixture),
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
    observe_tetris_palette(&result.artifacts.png, editor)
}

fn tetris_xpm_color_symbols_matches_gnu(neo_backend: GuiBackend) {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-tetris-xpm-color-symbols-gui-oracle")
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
        "gui-tetris_xpm_color_symbols_gui_oracle-{}",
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
    assert!(
        gnu.iter().all(|(_, painted)| *painted),
        "precondition: GNU 31.1 M-x tetris must paint border, field, and piece colors: {gnu:?}"
    );

    let neo_session = DisplayHarness::for_backend(neo_backend)
        .start_session(&artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-tetris_xpm_color_symbols_gui_oracle-{}",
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
        "neo",
    );
    assert_eq!(
        actual, gnu,
        "M-x tetris painted XPM :color-symbols palette differs from GNU 31.1"
    );
}

#[test]
fn tetris_xpm_color_symbols_matches_gnu_on_x11() {
    tetris_xpm_color_symbols_matches_gnu(GuiBackend::LinuxX11);
}

#[test]
fn tetris_xpm_color_symbols_matches_gnu_on_wayland() {
    tetris_xpm_color_symbols_matches_gnu(GuiBackend::LinuxWayland);
}
