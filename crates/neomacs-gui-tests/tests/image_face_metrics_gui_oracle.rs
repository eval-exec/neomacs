//! Intrinsic SVG font-relative dimensions use the displaying face, while
//! image-size continues to use the default face, as GNU image.c specifies.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan, HangCap,
    ProcessGuiCommandRunner,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

fn magenta_bounds(image: &image::RgbImage) -> Option<[u32; 4]> {
    let mut bounds: Option<[u32; 4]> = None;
    for (x, y, pixel) in image.enumerate_pixels() {
        let [red, green, blue] = pixel.0;
        if red >= 0xf0 && green <= 0x10 && blue >= 0xf0 {
            bounds = Some(match bounds {
                None => [x, y, x + 1, y + 1],
                Some([left, top, right, bottom]) => {
                    [left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1)]
                }
            });
        }
    }
    bounds
}

fn read_serial(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn witness_image_ink(state: &Path, serial: &Path, png: &Path, observed: &Path, ack: &Path) {
    let cap = HangCap::from_secs(30);
    let mut inspected = None;
    loop {
        assert!(
            !cap.is_expired(),
            "no fresh SVG image ink: {state:?}, {png:?}"
        );
        if let Ok(bytes) = fs::read(state)
            && let Ok(state) = serde_json::from_slice::<Value>(&bytes)
        {
            assert!(state.get("failure").is_none(), "fixture failed: {state}");
            if let Some(target) = state["target-serial"].as_u64()
                && target > 0
                && let Some(before) = read_serial(serial)
                && before >= target
                && let Ok(bytes) = fs::read(png)
                && inspected.as_deref() != Some(bytes.as_slice())
                && let Ok(image) = image::load_from_memory(&bytes)
                && read_serial(serial) == Some(before)
            {
                // The measurement matrix paints only red. Any magenta ink
                // proves this final SVG was painted, even at the wrong size.
                if let Some(bounds) = magenta_bounds(&image.to_rgb8()) {
                    fs::write(observed, &bytes).expect("preserve first image-ink PNG");
                    fs::write(
                        observed.with_extension("receipt.json"),
                        serde_json::to_vec_pretty(&json!({
                            "target": target, "observed": before, "bounds": bounds,
                            "surface": [image.width(), image.height()],
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                    let pending = ack.with_extension("pending");
                    fs::write(&pending, format!("{before}\n")).unwrap();
                    fs::rename(pending, ack).unwrap();
                    return;
                }
                inspected = Some(bytes);
            }
        }
        thread::yield_now();
    }
}

struct Observation {
    state: Value,
    png: PathBuf,
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    environment: &[(String, String)],
    fontconfig: &Path,
    native: bool,
) -> Observation {
    let backend = GuiBackend::LinuxX11;
    fs::create_dir_all(artifacts).unwrap();
    let serial = artifacts.join("readback.serial");
    let ack = artifacts.join("paint.ack");
    let observed = artifacts.join("observed.png");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new(
            "image-face-metrics",
            root.join("crates/neomacs-gui-tests/fixtures/image-face-metrics.el"),
        ),
    )
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fontconfig.display().to_string())
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11")
    .with_env("GDK_SCALE", "1")
    .with_env("GDK_DPI_SCALE", "1")
    .with_env("WINIT_X11_SCALE_FACTOR", "1")
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE",
        serial.display().to_string(),
    )
    .with_env("NEOMACS_IMAGE_FACE_ACK_FILE", ack.display().to_string())
    .with_env("NEOMACS_IMAGE_FACE_NATIVE", if native { "1" } else { "0" });
    for (key, value) in environment {
        plan = plan.with_env(key, value);
    }
    let files = plan.write_manifest().unwrap();
    let result = if native {
        thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                witness_image_ink(&files.gui_state, &serial, &files.png, &observed, &ack);
            });
            let result = plan
                .run_with(
                    &mut ProcessGuiCommandRunner,
                    GuiRunOptions::with_timeout(Duration::from_secs(60)),
                )
                .unwrap();
            watcher.join().expect("SVG image-ink witness");
            result
        })
    } else {
        plan.run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap()
    };
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    assert!(!result.timed_out, "{result:#?}\n{stderr}");
    assert_eq!(result.exit_code, Some(0), "{result:#?}\n{stderr}");
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}\n{stderr}");
    let state: Value = serde_json::from_slice(&fs::read(&files.gui_state).unwrap()).unwrap();
    assert!(state.get("failure").is_none(), "fixture failed: {state}");
    if native {
        let target = state["target-serial"]
            .as_u64()
            .expect("target presentation");
        let observed = state["observed-serial"]
            .as_u64()
            .expect("observed presentation");
        assert!(target > 0 && observed >= target, "{state}");
    }
    Observation {
        state,
        png: if native { observed } else { files.png },
    }
}

fn assert_face_dimensions(state: &Value) {
    // Both private X servers run at 96dpi and expose only the pinned fonts.
    // Verify the realized control before using the 16px GNU source contract.
    assert_eq!(state["font-pixels"], 16, "realized font control: {state}");
    assert!(state["font"].as_str().unwrap().contains("DejaVu Sans Mono"));
    let cases = state["cases"].as_array().expect("image cases");
    assert_eq!(
        cases.len(),
        45,
        "normal/reverse/flushed orders for fifteen controls"
    );
    for case in cases {
        let kind = case["kind"].as_str().unwrap();
        let rows = case["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4, "{case}");
        for row in rows {
            let tall = row["tall"].as_bool().unwrap();
            let (image, text) = match (kind, tall) {
                (
                    "intrinsic-em"
                    | "intrinsic-em-viewbox"
                    | "empty-em"
                    | "font-attribute"
                    | "near-integer-em"
                    | "relative-font-attribute",
                    false,
                ) => ([32, 16], [32, 16]),
                (
                    "intrinsic-em"
                    | "intrinsic-em-viewbox"
                    | "empty-em"
                    | "font-attribute"
                    | "near-integer-em"
                    | "relative-font-attribute",
                    true,
                ) => ([32, 16], [96, 48]),
                ("inline-font", _) => ([20, 10], [20, 10]),
                ("numeric", _) => ([64, 32], [64, 32]),
                ("spec-em", false) => ([64, 32], [64, 32]),
                ("spec-em", true) => ([64, 32], [192, 96]),
                ("space-width" | "space-align-to", false) => ([32, 16], [32, 19]),
                ("space-width" | "space-align-to", true) => ([32, 16], [96, 57]),
                ("space-height", false) => ([32, 16], [10, 16]),
                ("space-height", true) => ([32, 16], [10, 48]),
                ("space-spec-em-width", false) => ([40, 20], [40, 19]),
                ("space-spec-em-width", true) => ([40, 20], [120, 57]),
                ("space-spec-em-height", false) => ([40, 20], [10, 20]),
                ("space-spec-em-height", true) => ([40, 20], [10, 60]),
                ("space-numeric", false) => ([64, 32], [64, 19]),
                ("space-numeric", true) => ([64, 32], [64, 57]),
                _ => panic!("unknown case: {case}"),
            };
            for key in ["image-before", "image-after"] {
                assert_eq!(row[key], json!(image), "{kind} {key}: {row}");
            }
            for key in ["text-before", "text-after"] {
                assert_eq!(row[key], json!(text), "{kind} {key}: {row}");
            }
        }
    }
    let fractional = state["fractional"].as_array().expect("fractional faces");
    assert_eq!(fractional.len(), 4);
    for row in fractional {
        assert_eq!(row["font-pixels"], 18, "opened font control: {row}");
        assert_eq!(row["image-size"], json!([32, 16]), "{row}");
        assert_eq!(row["text-first"], json!([36, 18]), "{row}");
        assert_eq!(row["text-before"], json!([36, 18]), "{row}");
        assert_eq!(row["text-after"], json!([36, 18]), "{row}");
    }
    for (field, image, text) in [
        ("fractional-spec-em", [42, 21], [48, 24]),
        ("fractional-space-spec-em", [40, 20], [46, 22]),
    ] {
        let rows = state[field].as_array().expect("fractional image operands");
        assert_eq!(rows.len(), 4);
        for row in rows {
            assert_eq!(row["font-pixels"], 18, "{field}: {row}");
            assert_eq!(row["image-size"], json!(image), "{field}: {row}");
            for key in ["text-first", "text-before", "text-after"] {
                assert_eq!(row[key], json!(text), "{field} {key}: {row}");
            }
        }
    }
    assert_eq!(state["paint-image-size"], json!([32, 16]), "{state}");
    assert_eq!(state["paint-text-size"], json!([96, 48]), "{state}");
}

fn assert_painted_dimensions(observation: &Observation) {
    let image = image::open(&observation.png).unwrap().to_rgb8();
    let [left, top, right, bottom] = magenta_bounds(&image).expect("final SVG magenta ink");
    let frame_width = observation.state["frame-size"][0].as_f64().unwrap();
    assert!(frame_width > 0.0);
    let scale = f64::from(image.width()) / frame_width;
    let expected_width = (96.0 * scale).round() as u32;
    let expected_height = (48.0 * scale).round() as u32;
    assert!(
        (right - left).abs_diff(expected_width) <= 1
            && (bottom - top).abs_diff(expected_height) <= 1,
        "displaying-face SVG ink {left},{top}..{right},{bottom}; expected96x48 logical, scale={scale}; PNG={}",
        observation.png.display()
    );
}

#[test]
fn intrinsic_svg_dimensions_follow_displaying_face_on_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-image-face-metrics").unwrap();
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "requires the pinned checked GNU oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let reference_scratch = neomacs_test_env::TestScratchDir::new("gui-image-face-gnu").unwrap();
    let gnu_session =
        neomacs_infra::display::start_xvfb_with_dpi(&artifacts.join("gnu-session"), 1000, 800, 96)
            .unwrap();
    let reference = observe(
        &root,
        &reference_scratch,
        &oracle.executable_path(),
        gnu_session.env(),
        &fontconfig,
        false,
    );
    drop(gnu_session);
    assert_face_dimensions(&reference.state);
    assert_painted_dimensions(&reference);
    let actual_scratch = neomacs_test_env::TestScratchDir::new("gui-image-face-neo").unwrap();
    let neo_session =
        neomacs_infra::display::start_xvfb_with_dpi(&artifacts.join("neo-session"), 1000, 800, 96)
            .unwrap();
    let actual = observe(
        &root,
        &actual_scratch,
        &neo,
        neo_session.env(),
        &fontconfig,
        true,
    );
    assert_eq!(
        actual.state["cases"], reference.state["cases"],
        "live GNU image dimensions; artifacts={artifacts:?}"
    );
    assert_eq!(actual.state["fractional"], reference.state["fractional"]);
    for key in ["fractional-spec-em", "fractional-space-spec-em"] {
        assert_eq!(actual.state[key], reference.state[key], "{key}");
    }
    assert_face_dimensions(&actual.state);
    assert_painted_dimensions(&actual);
}
