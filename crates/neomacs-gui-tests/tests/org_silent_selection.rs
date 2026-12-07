#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct VirtualKeyboard(Child);
impl Drop for VirtualKeyboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
// Prerequisites: fresh-built binary/runtime, Sway, wtype, and DejaVu Sans Mono.
fn org_region_survives_silent_emphasis_visibility_updates() {
    let root = neomacs_infra::crate_root!().join("../..");
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let artifacts = root.join(format!(
        "tmp/neomacs-gui-tests/org-selection-{}-{}",
        std::process::id(),
        neomacs_gui_tests::unique_nonce()
    ));
    let backend = GuiBackend::LinuxWayland;
    std::fs::create_dir_all(&artifacts).unwrap();
    let ready = artifacts.join("org-silent-selection.ready");
    let readback_serial = artifacts.join("org-silent-selection.readback-serial");
    let _ = std::fs::remove_file(&ready);
    let _ = std::fs::remove_file(&readback_serial);
    let session = neomacs_infra::display::start_sway(
        &artifacts,
        "output * resolution 1000x700\nxwayland disable\nseat seat0 fallback true\n",
    )
    .unwrap();
    // Hold one idle virtual keyboard for the whole session so Sway's headless
    // `seat0` (`WLR_LIBINPUT_NO_DEVICES=1`) advertises
    // `WL_SEAT_CAPABILITY_KEYBOARD` before Neomacs binds the seat and keeps a
    // stable `wl_keyboard` across key injection.
    let _keyboard = VirtualKeyboard(
        Command::new(std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()))
            .args(["-s", "120000"])
            .envs(session.env().iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("install wtype"),
    );
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "org-silent-selection",
            root.join("crates/neomacs-gui-tests/fixtures/org-silent-selection.el"),
        ),
    )
    .with_program(binary)
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE",
        readback_serial.to_string_lossy(),
    )
    .with_env("RUST_LOG", "info")
    .with_env("NEOMACS_SELECTION_READY", ready.to_string_lossy());
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let env = session.env().to_vec();
    let input_artifacts = artifacts.clone();
    let editor_finished = Arc::new(AtomicBool::new(false));
    let input_editor_finished = Arc::clone(&editor_finished);
    let input = std::thread::spawn(move || {
        let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(25));
        while !ready.exists() {
            if input_editor_finished.load(Ordering::Acquire) {
                return;
            }
            assert!(!deadline.is_expired(), "fixture did not become ready");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Wait for both Lisp focus (`frame-focus-state` -> ready file) and
        // Sway's focused native view before injecting keyboard events.
        let runtime = &env
            .iter()
            .find(|(key, _)| key == "XDG_RUNTIME_DIR")
            .unwrap()
            .1;
        let _mapped_editor = crate::wayland_readiness::wait_for_focused_child(
            std::path::Path::new(runtime),
            &input_artifacts,
        );
        if input_editor_finished.load(Ordering::Acquire) {
            return;
        }
        let output = neomacs_gui_tests::run_input_tool(
            {
                let mut command = Command::new(
                    std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()),
                );
                command.envs(env).args([
                    "-k", "Shift_L", "-s", "50", "-M", "ctrl", "-k", "space", "-s", "25", "-k",
                    "n", "-s", "25", "-k", "n", "-s", "25", "-k", "c", "-m", "ctrl", "-s", "25",
                    "-k", "t",
                ]);
                command
            },
            Duration::from_secs(20),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    });
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(40)),
        )
        .unwrap();
    editor_finished.store(true, Ordering::Release);
    input.join().unwrap();
    assert!(!result.timed_out, "{result:#?}");
    assert_eq!(result.exit_code, Some(0), "{result:#?}");
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    let snapshot: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&result.artifacts.frame_snapshot_json).unwrap(),
    )
    .unwrap();
    let window = &snapshot["frames"][0]["window_matrices"][0];
    let origin = &window["text_pixel_bounds"];
    let rows = window["matrix"]["rows"].as_array().unwrap();
    let png = image::open(format!(
        "{}.png",
        result.artifacts.frame_snapshot_json.display()
    ))
    .unwrap()
    .to_rgba8();
    let x = origin["x"].as_f64().unwrap() as u32 + 2;
    let y = origin["y"].as_f64().unwrap() as u32 + rows[1]["pixel_y"].as_f64().unwrap() as u32 + 1;
    assert_eq!(
        png.get_pixel(x, y).0,
        [255, 0, 0, 255],
        "selected emphasis line must retain the red region background"
    );
}
