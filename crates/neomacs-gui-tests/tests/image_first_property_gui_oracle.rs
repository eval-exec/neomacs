//! Repeated image properties must select the first key before decoding values.
//! API outcomes come from the live checked GNU oracle; painted numeric image
//! bounds independently cover the layout parser, including evaluator-only fixes.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan, HangCap,
    ProcessGuiCommandRunner,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug)]
struct InkBounds {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

fn magenta_bounds(image: &image::RgbImage) -> Option<InkBounds> {
    let mut bounds: Option<InkBounds> = None;
    for (x, y, pixel) in image.enumerate_pixels() {
        let [red, green, blue] = pixel.0;
        if red >= 0xf0 && green <= 0x10 && blue >= 0xf0 {
            bounds = Some(match bounds {
                None => InkBounds {
                    left: x,
                    top: y,
                    right: x + 1,
                    bottom: y + 1,
                },
                Some(old) => InkBounds {
                    left: old.left.min(x),
                    top: old.top.min(y),
                    right: old.right.max(x + 1),
                    bottom: old.bottom.max(y + 1),
                },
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
fn capture_first_image_ink(
    state: &Path,
    serial: &Path,
    png: &Path,
    observed: &Path,
    ack: &Path,
) -> u64 {
    let cap = HangCap::from_secs(30);
    let mut inspected: Option<Vec<u8>> = None;
    loop {
        assert!(
            !cap.is_expired(),
            "no complete fresh image-ink readback; state={state:?}, serial={serial:?}, png={png:?}"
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
                // Readiness asks only whether THIS image has any opaque ink.
                // A wrong 12x6 image qualifies immediately: dimensions are not
                // checked until after the first qualified PNG is preserved.
                if let Some(bounds) = magenta_bounds(&image.to_rgb8()) {
                    fs::write(observed, &bytes).expect("preserve first image-ink PNG");
                    fs::write(
                        observed.with_extension("receipt.json"),
                        serde_json::to_vec_pretty(&json!({
                            "target": target,
                            "observed": before,
                            "bounds": [bounds.left, bounds.top, bounds.right, bounds.bottom],
                            "surface": [image.width(), image.height()],
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                    let pending = ack.with_extension("pending");
                    fs::write(&pending, format!("{before}\n")).unwrap();
                    fs::rename(pending, ack).unwrap();
                    return before;
                }
                // Image uploads may repaint a retained presentation ID.
                // Reinspect changed PNG bytes even when its serial is equal.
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
    backend: GuiBackend,
    binary: &Path,
    environment: &[(String, String)],
    fontconfig: &Path,
    native: bool,
) -> Observation {
    fs::create_dir_all(artifacts).unwrap();
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/image-first-property.el");
    let state = artifacts
        .join(backend.slug())
        .join("image-first-property.gui-state.json");
    let serial = artifacts.join("readback.serial");
    let ack = artifacts.join("paint.ack");
    let observed = artifacts.join("observed.png");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("image-first-property", &fixture),
    )
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fontconfig.display().to_string())
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE",
        serial.display().to_string(),
    )
    .with_env("NEOMACS_IMAGE_FIRST_ACK_FILE", ack.display().to_string())
    .with_env("NEOMACS_IMAGE_FIRST_NATIVE", if native { "1" } else { "0" });
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }
    for (key, value) in environment {
        plan = plan.with_env(key, value);
    }
    let files = plan.write_manifest().unwrap();
    assert_eq!(files.gui_state, state, "harness state path changed");
    let result = if native {
        thread::scope(|scope| {
            let watcher = scope
                .spawn(|| capture_first_image_ink(&state, &serial, &files.png, &observed, &ack));
            let result = plan
                .run_with(
                    &mut ProcessGuiCommandRunner,
                    GuiRunOptions::with_timeout(Duration::from_secs(60)),
                )
                .unwrap();
            let receipt = watcher.join().expect("image-ink publication witness");
            assert!(receipt > 0, "positive native presentation receipt");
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

fn assert_relative_controls(state: &Value) {
    let relative = &state["relative"];
    for key in ["first", "last", "duplicate", "reversed"] {
        assert_eq!(relative[key]["status"], "ok", "{state}");
    }
    assert_ne!(
        relative["first"], relative["last"],
        "controls must differ: {state}"
    );
    assert_eq!(relative["duplicate"], relative["first"], "row F: {state}");
    assert_eq!(
        relative["reversed"], relative["last"],
        "reversed row F: {state}"
    );
}

fn assert_validation_rules(state: &Value) {
    let rules = &state["validation-rules"];
    assert_eq!(rules.as_object().map(|rules| rules.len()), Some(5));
    assert_eq!(rules["svg-control"]["imagep"], true, "{rules}");
    assert_eq!(rules["svg-control"]["size"]["status"], "ok", "{rules}");
    assert_eq!(rules["svg-control"]["size"]["size"], json!([64, 32]));
    assert_eq!(rules["png-file-control"]["imagep"], true, "{rules}");
    for name in [
        "uninterned-type",
        "png-duplicate-file",
        "png-lookalike-duplicate-file",
    ] {
        assert_eq!(rules[name]["imagep"], false, "{name}: {rules}");
        assert_eq!(rules[name]["size"]["status"], "error", "{name}: {rules}");
        assert_eq!(rules[name]["size"]["condition"], "error", "{name}: {rules}");
        assert_eq!(
            rules[name]["size"]["data"],
            json!(["\"Invalid image specification\""]),
            "{name}: {rules}"
        );
    }
}

fn assert_painted_size(observation: &Observation, expected: [u32; 2], backend: GuiBackend) {
    let image = image::open(&observation.png).unwrap().to_rgb8();
    let bounds = magenta_bounds(&image).expect("opaque image ink must be painted");
    let frame_width = observation.state["frame-size"][0]
        .as_f64()
        .expect("frame pixel width");
    assert!(frame_width > 0.0, "{}", observation.state);
    let scale = f64::from(image.width()) / frame_width;
    let expected_width = (f64::from(expected[0]) * scale).round() as u32;
    let expected_height = (f64::from(expected[1]) * scale).round() as u32;
    assert!(
        (bounds.right - bounds.left).abs_diff(expected_width) <= 1
            && (bounds.bottom - bounds.top).abs_diff(expected_height) <= 1,
        "painted duplicate-property image differs on {}: bounds={bounds:?}, expected={expected:?}, scale={scale}; PNG={}",
        backend.slug(),
        observation.png.display()
    );
}

fn compare(backend: GuiBackend) {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-image-first-property-gui-oracle")
        .expect("create owned GUI scratch");
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "requires the pinned checked GNU oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(artifacts.join("gnu-session"))
        .unwrap();
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-image_first_property_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let reference = observe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxX11,
        &oracle.executable_path(),
        gnu_session.env(),
        &fontconfig,
        false,
    );
    drop(gnu_session);
    assert_eq!(
        reference.state["cases"].as_array().map(Vec::len),
        Some(31),
        "complete GNU property matrix"
    );
    assert_eq!(
        reference.state["render-size"],
        json!([40, 20]),
        "GNU numeric first-value control"
    );
    assert_relative_controls(&reference.state);
    assert_validation_rules(&reference.state);
    for key in ["height", "scale"] {
        assert_eq!(reference.state["retained-keys"][key]["removed"], true);
        assert_eq!(reference.state["retained-keys"][key]["same-key"], false);
    }
    assert_eq!(reference.state["validation"]["control"]["status"], "ok");
    assert_eq!(
        reference.state["validation"]["lookalike-duplicate"]["status"],
        "error"
    );
    assert_painted_size(&reference, [40, 20], GuiBackend::LinuxX11);
    let neo_session = DisplayHarness::for_backend(backend)
        .start_session(artifacts.join("neo-session"))
        .unwrap();
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-image_first_property_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(
        &root,
        &run_scratch_2,
        backend,
        &neo,
        neo_session.env(),
        &fontconfig,
        true,
    );
    assert_eq!(
        actual.state["cases"], reference.state["cases"],
        "live property outcomes; {artifacts:?}"
    );
    assert_eq!(
        actual.state["retained-keys"], reference.state["retained-keys"],
        "retained GNU image keys versus newly interned same-name symbols; {artifacts:?}"
    );
    assert_eq!(
        actual.state["validation"], reference.state["validation"],
        "raw XPM validation must still recognize duplicate property names; {artifacts:?}"
    );
    assert_eq!(
        actual.state["validation-rules"], reference.state["validation-rules"],
        "native type identity and recognized-key validation must match GNU; {artifacts:?}"
    );
    assert_relative_controls(&actual.state);
    for key in ["duplicate-property", "reversed-property"] {
        assert_eq!(
            actual.state["relative"][key],
            reference.state["relative"][key]
        );
    }
    assert_eq!(actual.state["render-size"], reference.state["render-size"]);
    assert_painted_size(&actual, [40, 20], backend);
}

#[test]
fn first_image_property_controls_size_and_painted_extent_on_x11() {
    compare(GuiBackend::LinuxX11);
}

#[test]
fn first_image_property_controls_size_and_painted_extent_on_wayland() {
    compare(GuiBackend::LinuxWayland);
}
