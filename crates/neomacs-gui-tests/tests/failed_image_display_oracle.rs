#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Attested GNU Emacs 31.1 GUI oracle for failed-image display geometry,
//! measurement (`window-text-pixel-size` / `posn-at-point`), and hollow-box
//! rendering (`src/image.c:3568-3583`, `src/xterm.c:10283-10286`, `6737-6752`).
//!
//! All test GIF data is generated in code into a tempdir (never tracked).

#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    GuiRunStatus, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

const RED: [u8; 3] = [0xff, 0x00, 0x00];
const GREEN: [u8; 3] = [0x00, 0xff, 0x00];
const BLUE: [u8; 3] = [0x00, 0x00, 0xff];
const YELLOW: [u8; 3] = [0xff, 0xff, 0x00];
const MAGENTA: [u8; 3] = [0xff, 0x00, 0xff];
const ORANGE: [u8; 3] = [0xff, 0x80, 0x00];
const SKY: [u8; 3] = [0x00, 0x80, 0xff];

/// Build a 48x48 GIF whose image descriptor extends outside the logical screen
/// (left=48, width=1 -> right=49 > 48). Its header probes cleanly as 48x48,
/// then decode fails; layout and measurement must collapse to GNU's 30x30
/// failed-image box rather than keeping the 48x48 provisional slot.
fn build_oob_48x48_gif() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&48u16.to_le_bytes());
    out.extend_from_slice(&48u16.to_le_bytes());
    out.push(0x80); // GCT with 2 entries
    out.push(0);
    out.push(0);
    out.extend_from_slice(&[0xff, 0x80, 0x00, 0x00, 0x00, 0x00]);
    // 1x1 subimage placed at left=48 (outside 48x48 screen) with valid 1-pixel LZW.
    out.push(0x2c);
    out.extend_from_slice(&48u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(0x00);
    out.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00]);
    out.push(0x3b);
    out
}

fn color_bbox_and_count(img: &image::RgbaImage, rgb: [u8; 3]) -> (usize, Option<(u32, u32)>) {
    let mut count = 0usize;
    let mut min_x = u32::MAX;
    let mut max_x = 0u32;
    let mut min_y = u32::MAX;
    let mut max_y = 0u32;
    for (x, y, p) in img.enumerate_pixels() {
        if [p[0], p[1], p[2]] == rgb {
            count += 1;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    }
    let dims = (count > 0).then(|| (max_x - min_x + 1, max_y - min_y + 1));
    (count, dims)
}

#[test]
fn failed_image_display_geometry_and_hollow_box_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-failed-image-display-oracle")
        .expect("create owned GUI scratch");
    let img_dir = artifacts.join("images");
    fs::create_dir_all(&img_dir).unwrap();
    fs::write(img_dir.join("oob-48x48.gif"), build_oob_48x48_gif()).unwrap();

    let fixture =
        root.join("crates/neomacs-gui-tests/fixtures/failed-image-display-oracle/init.el");

    // 1. Attested GNU Emacs 31.1 oracle run (NEOVM_FORCE_ORACLE_PATH required).
    let gnu_program = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu"))
        .unwrap();
    let gnu_state_path = artifacts.join("gnu-state.json");
    let gnu_png_path = artifacts.join("gnu-export.png");
    let mut gnu_cmd = CommandSpec {
        program: gnu_program,
        args: vec!["-Q".into(), "--load".into(), fixture.display().to_string()],
        env: vec![
            ("GDK_BACKEND".into(), "x11".into()),
            ("GSETTINGS_BACKEND".into(), "memory".into()),
            (
                "NEOMACS_FAILED_IMAGE_DIR".into(),
                img_dir.display().to_string(),
            ),
            (
                "NEOMACS_GUI_STATE_JSON".into(),
                gnu_state_path.display().to_string(),
            ),
            (
                "NEOMACS_GNU_EXPORT_PNG".into(),
                gnu_png_path.display().to_string(),
            ),
        ],
    };
    gnu_cmd.env.extend(gnu_session.env().iter().cloned());
    let gnu_output = ProcessGuiCommandRunner
        .run(
            &gnu_cmd,
            &GuiArtifactSet::new(&artifacts, GuiBackend::LinuxX11, "gnu"),
            &GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert!(!gnu_output.timed_out, "GNU: {gnu_output:#?}");
    assert_eq!(gnu_output.exit_code, Some(0), "GNU: {gnu_output:#?}");
    let gnu: serde_json::Value =
        serde_json::from_slice(&fs::read(&gnu_state_path).unwrap()).unwrap();
    assert_eq!(gnu["native-engine"], serde_json::json!(false), "{gnu}");
    assert_eq!(gnu["graphic"], serde_json::json!(true), "{gnu}");
    assert_eq!(gnu["sz-missing"], serde_json::json!([30, 30]), "{gnu}");
    assert_eq!(gnu["wtps-missing"], serde_json::json!([30, 30]), "{gnu}");
    assert_eq!(gnu["wtps-margined"], serde_json::json!([30, 30]), "{gnu}");
    assert_eq!(gnu["wtps-sized"], serde_json::json!([40, 36]), "{gnu}");
    assert_eq!(gnu["wtps-oob"], serde_json::json!([30, 30]), "{gnu}");
    assert_eq!(gnu["adv-missing"], serde_json::json!(30), "{gnu}");
    assert_eq!(gnu["adv-margined"], serde_json::json!(30), "{gnu}");
    assert_eq!(gnu["adv-sized"], serde_json::json!(40), "{gnu}");
    assert_eq!(gnu["adv-oob"], serde_json::json!(30), "{gnu}");

    let gnu_pixels = image::open(&gnu_png_path)
        .expect("GNU x-export-frames PNG must exist")
        .to_rgba8();

    // 2. Neomacs run: captures both Elisp state and surface readback PNG.
    let backend = match std::env::var("NEOMACS_GUI_TEST_BACKEND").as_deref() {
        Ok("wayland") => GuiBackend::LinuxWayland,
        _ => GuiBackend::LinuxX11,
    };
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts.join("native"))
        .unwrap();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new("failed-image-display-oracle", &fixture),
    )
    .with_program(binary)
    .with_env("NEOMACS_FAILED_IMAGE_DIR", img_dir.display().to_string())
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000");
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert_eq!(result.exit_code, Some(0));

    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
    assert_eq!(state["native-engine"], serde_json::json!(true), "{state}");
    assert_eq!(state["graphic"], serde_json::json!(true), "{state}");
    for key in [
        "sz-missing",
        "sz-margined",
        "sz-sized",
        "sz-oob",
        "wtps-missing",
        "wtps-margined",
        "wtps-sized",
        "wtps-oob",
        "adv-missing",
        "adv-margined",
        "adv-sized",
        "adv-oob",
    ] {
        assert_eq!(
            state[key], gnu[key],
            "failed-image display/measurement mismatch for {key}: neo={state} gnu={gnu}"
        );
    }

    let neo_pixels = image::open(&result.artifacts.png)
        .expect("Neomacs readback PNG exists")
        .to_rgba8();

    // Direct GNU vs Neomacs pixel parity on every hollow box outline and interior:
    // - 30x30 hollow 1px box: 116 outline pixels (30+30+28+28), 784 interior pixels (28*28)
    // - 40x36 hollow 1px box: 148 outline pixels (40+40+34+34)
    let checks = [
        ("missing 30x30 outline", RED, (116, Some((30, 30)))),
        ("missing 30x30 interior", GREEN, (784, Some((28, 28)))),
        ("margined 30x30 outline", BLUE, (116, Some((30, 30)))),
        ("margined 30x30 interior", YELLOW, (784, Some((28, 28)))),
        ("sized 40x36 outline", MAGENTA, (148, Some((40, 36)))),
        ("oob-48x48->30x30 outline", ORANGE, (116, Some((30, 30)))),
        ("oob-48x48->30x30 interior", SKY, (784, Some((28, 28)))),
    ];
    for (label, rgb, expected) in checks {
        let gnu_got = color_bbox_and_count(&gnu_pixels, rgb);
        let neo_got = color_bbox_and_count(&neo_pixels, rgb);
        assert_eq!(gnu_got, expected, "GNU oracle failed-box check ({label})");
        assert_eq!(
            neo_got, gnu_got,
            "Neomacs failed-box mismatch vs GNU ({label}): neo={neo_got:?} gnu={gnu_got:?}"
        );
    }
}

/// Build a valid binary P6 PPM image filled with one solid RGB color.
fn build_solid_ppm(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = format!("P6\n{width} {height}\n255\n").into_bytes();
    out.reserve((width * height * 3) as usize);
    for _ in 0..(width * height) {
        out.extend_from_slice(&rgb);
    }
    out
}

/// Attested GNU Emacs 31.1 GUI oracle for left-to-right row paint order between
/// inline media (both `FailedPlaceholder` hollow boxes and real textured
/// `FrameGlyph::Image` quads) and immediately adjacent overhanging italic text
/// (`src/xdisp.c:32117-32119`, `src/xterm.c:10944-11029`).
#[test]
fn inline_media_row_paint_order_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-inline-media-paint-order")
        .expect("create owned GUI scratch");
    let img_dir = artifacts.join("images");
    fs::create_dir_all(&img_dir).unwrap();
    fs::write(
        img_dir.join("solid-blue-30x30.ppm"),
        build_solid_ppm(30, 30, BLUE),
    )
    .unwrap();
    fs::write(
        img_dir.join("solid-magenta-30x30.ppm"),
        build_solid_ppm(30, 30, MAGENTA),
    )
    .unwrap();

    let fixture =
        root.join("crates/neomacs-gui-tests/fixtures/inline-media-paint-order-oracle/init.el");

    // 1. Attested GNU Emacs 31.1 oracle run (NEOVM_FORCE_ORACLE_PATH required).
    let gnu_program = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("gnu"))
        .unwrap();
    let gnu_state_path = artifacts.join("gnu-state.json");
    let gnu_png_path = artifacts.join("gnu-export.png");
    let mut gnu_cmd = CommandSpec {
        program: gnu_program,
        args: vec!["-Q".into(), "--load".into(), fixture.display().to_string()],
        env: vec![
            ("GDK_BACKEND".into(), "x11".into()),
            ("GSETTINGS_BACKEND".into(), "memory".into()),
            (
                "NEOMACS_PAINT_ORDER_DIR".into(),
                img_dir.display().to_string(),
            ),
            (
                "NEOMACS_GUI_STATE_JSON".into(),
                gnu_state_path.display().to_string(),
            ),
            (
                "NEOMACS_GNU_EXPORT_PNG".into(),
                gnu_png_path.display().to_string(),
            ),
        ],
    };
    gnu_cmd.env.extend(gnu_session.env().iter().cloned());
    let gnu_output = ProcessGuiCommandRunner
        .run(
            &gnu_cmd,
            &GuiArtifactSet::new(&artifacts, GuiBackend::LinuxX11, "gnu"),
            &GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert!(!gnu_output.timed_out, "GNU: {gnu_output:#?}");
    assert_eq!(gnu_output.exit_code, Some(0), "GNU: {gnu_output:#?}");
    let gnu: serde_json::Value =
        serde_json::from_slice(&fs::read(&gnu_state_path).unwrap()).unwrap();
    assert_eq!(gnu["sz-failed"], serde_json::json!([30, 30]), "{gnu}");
    assert_eq!(gnu["sz-blue"], serde_json::json!([30, 30]), "{gnu}");
    assert_eq!(gnu["sz-magenta"], serde_json::json!([30, 30]), "{gnu}");

    let gnu_pixels = image::open(&gnu_png_path)
        .expect("GNU x-export-frames PNG must exist")
        .to_rgba8();

    // 2. Neomacs run: captures both Elisp state and surface readback PNG.
    let backend = match std::env::var("NEOMACS_GUI_TEST_BACKEND").as_deref() {
        Ok("wayland") => GuiBackend::LinuxWayland,
        _ => GuiBackend::LinuxX11,
    };
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts.join("native"))
        .unwrap();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new("inline-media-paint-order-oracle", &fixture),
    )
    .with_program(binary)
    .with_env("NEOMACS_PAINT_ORDER_DIR", img_dir.display().to_string())
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000");
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert_eq!(result.exit_code, Some(0));

    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
    assert_eq!(state["native-engine"], serde_json::json!(true), "{state}");
    assert_eq!(state["graphic"], serde_json::json!(true), "{state}");
    for key in ["sz-failed", "sz-blue", "sz-magenta"] {
        assert_eq!(state[key], gnu[key], "size mismatch for {key}");
    }

    let neo_pixels = image::open(&result.artifacts.png)
        .expect("Neomacs readback PNG exists")
        .to_rgba8();

    // Row 0: 30x30 failed-image hollow box (116 pure red border pixels if untouched)
    // immediately followed by italic `X` (negative left bearing) -> following `X`
    // MUST paint over the right border, reducing pure red border pixels below 116.
    let (gnu_red, gnu_red_dims) = color_bbox_and_count(&gnu_pixels, RED);
    let (neo_red, neo_red_dims) = color_bbox_and_count(&neo_pixels, RED);
    assert_eq!(gnu_red_dims, Some((30, 30)), "GNU failed-box bbox");
    assert_eq!(neo_red_dims, Some((30, 30)), "Neomacs failed-box bbox");
    assert!(
        gnu_red < 116,
        "GNU oracle must show following italic X overdrawing failed-box right border (got {gnu_red}/116)"
    );
    assert!(
        neo_red < 116,
        "Neomacs must paint following italic X over failed-box right border like GNU (gnu={gnu_red}, neo={neo_red}, untouched=116)"
    );

    // Row 1: 30x30 real textured solid blue image (900 pure blue pixels if untouched)
    // immediately followed by italic `X` -> following `X` MUST paint over the right edge.
    let (gnu_blue, gnu_blue_dims) = color_bbox_and_count(&gnu_pixels, BLUE);
    let (neo_blue, neo_blue_dims) = color_bbox_and_count(&neo_pixels, BLUE);
    assert_eq!(gnu_blue_dims, Some((30, 30)), "GNU blue image bbox");
    assert_eq!(neo_blue_dims, Some((30, 30)), "Neomacs blue image bbox");
    assert!(
        gnu_blue < 900,
        "GNU oracle must show following italic X overdrawing blue image right edge (got {gnu_blue}/900)"
    );
    assert!(
        neo_blue < 900,
        "Neomacs must paint following italic X over real image right edge like GNU (gnu={gnu_blue}, neo={neo_blue}, untouched=900)"
    );

    // Row 2: preceding italic `f` (positive right overhang) immediately before a
    // 30x30 solid magenta image -> image paints AFTER `f` in left-to-right row order,
    // so all 900 magenta pixels stay intact (catches a naive "all media behind all text" fix).
    let (gnu_magenta, gnu_magenta_dims) = color_bbox_and_count(&gnu_pixels, MAGENTA);
    let (neo_magenta, neo_magenta_dims) = color_bbox_and_count(&neo_pixels, MAGENTA);
    assert_eq!(gnu_magenta_dims, Some((30, 30)), "GNU magenta image bbox");
    assert_eq!(
        neo_magenta_dims,
        Some((30, 30)),
        "Neomacs magenta image bbox"
    );
    assert_eq!(
        gnu_magenta, 900,
        "GNU oracle must paint magenta image over preceding italic f overhang"
    );
    assert_eq!(
        neo_magenta, gnu_magenta,
        "Neomacs must paint magenta image over preceding italic f overhang like GNU (gnu={gnu_magenta}, neo={neo_magenta})"
    );
}
