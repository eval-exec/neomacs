#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
//! End-to-end GPU Dual Kawase backdrop blur verification over real presented
//! Wayland compositor pixels (`grim`).
//!
//! Covers three observable invariants in one live editor session:
//! 1. Under `QualityMode::Full`, per-frame `(backdrop-blur . t)` +
//!    `(backdrop-blur-radius . 16)` enables genuine GPU Dual Kawase blur behind
//!    a translucent child frame even when global `neomacs-backdrop-blur-mode`
//!    is off, smoothing a sharp white|black vertical seam across a wide
//!    horizontal luminance ramp while pixels above the child frame stay
//!    razor-sharp (and under `QualityMode::SoftwareCompatibility`, the quality
//!    policy suppresses per-frame GPU blur so the seam stays sharp).
//! 2. Live `(modify-frame-parameters popup '((backdrop-blur . disabled)))`
//!    overrides global `(neomacs-backdrop-blur-mode 1)` immediately and snaps
//!    the child frame back to sharp unblurred compositing.
//! 3. Deleting the child frame with frosted mode-line active and a blinking box
//!    cursor preserves stable frosted mode-line pixels across cursor-blink
//!    ticks (`RetainedStatic`).
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn log_tail(log_path: &Path) -> String {
    let text = fs::read_to_string(log_path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(25);
    lines[start..].join("\n")
}

fn wait_for_phase(
    dir: &Path,
    log_path: &Path,
    editor: &mut OwnedChild,
    phase: &str,
    timeout: Duration,
) -> Value {
    let path = dir.join(format!("ready-{phase}.json"));
    let deadline = neomacs_gui_tests::HangCap::new(timeout);
    loop {
        if let Ok(bytes) = fs::read(&path)
            && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        {
            return value;
        }
        if let Ok(Some(status)) = editor.0.try_wait() {
            panic!(
                "neomacs exited early ({status}) before phase '{phase}':\n{}",
                log_tail(log_path)
            );
        }
        assert!(
            !deadline.is_expired(),
            "phase '{phase}' never became ready at {path:?}:\n{}",
            log_tail(log_path)
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn ack_phase(artifacts: &neomacs_test_env::TestScratchDir, phase: &str) {
    let rel = neomacs_test_env::RelativeTestPath::new(format!("ack-{phase}"))
        .expect("relative phase ack name");
    let ack = artifacts.path().join(rel);
    fs::write(&ack, b"ok").expect("write phase ack");
}

fn capture(display_env: &[(String, String)], artifacts: &Path, name: &str) -> image::DynamicImage {
    let output =
        Command::new(std::env::var_os("NEOMACS_GUI_GRIM").unwrap_or_else(|| "grim".into()))
            .arg(artifacts.join(name))
            .envs(display_env.iter().map(|(k, v)| (k.clone(), v.clone())))
            .output()
            .expect("install grim");
    assert!(
        output.status.success(),
        "grim failed for {name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    image::open(artifacts.join(name)).expect("grim wrote readable PNG")
}

/// Average luma (`0.0..=255.0`) of a small vertical column strip centered on `y`
/// to reject single-pixel noise without smearing horizontally.
fn column_luma(img: &image::RgbImage, x: u32, y_center: u32, half_h: u32) -> f64 {
    let y0 = y_center.saturating_sub(half_h);
    let y1 = (y_center + half_h).min(img.height().saturating_sub(1));
    let mut sum = 0.0;
    let mut count = 0u32;
    for y in y0..=y1 {
        let p = img.get_pixel(x, y);
        sum += 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
        count += 1;
    }
    sum / f64::from(count.max(1))
}

/// Count how many columns in `[seam_x - half_span, seam_x + half_span]` have a
/// genuinely intermediate luminance strictly between the far-left and far-right
/// plateau values (within the central 70% of the step height).
fn transition_width_across_seam(
    img: &image::RgbImage,
    seam_x: u32,
    y_center: u32,
    half_h: u32,
    half_span: u32,
) -> (usize, f64, f64) {
    let x_start = seam_x.saturating_sub(half_span);
    let x_end = (seam_x + half_span).min(img.width().saturating_sub(1));
    let left_plateau = column_luma(img, x_start, y_center, half_h);
    let right_plateau = column_luma(img, x_end, y_center, half_h);
    let high = left_plateau.max(right_plateau);
    let low = left_plateau.min(right_plateau);
    let span = high - low;
    if span < 30.0 {
        return (0, left_plateau, right_plateau);
    }
    let lo_thresh = low + span * 0.15;
    let hi_thresh = high - span * 0.15;
    let mut intermediate = 0usize;
    for x in x_start..=x_end {
        let luma = column_luma(img, x, y_center, half_h);
        if luma > lo_thresh && luma < hi_thresh {
            intermediate += 1;
        }
    }
    (intermediate, left_plateau, right_plateau)
}

#[test]
fn live_gpu_backdrop_blur_honors_per_frame_overrides_and_retained_static_mode_line() {
    let root = neomacs_infra::crate_root!().join("../..");
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-backdrop-blur")
        .expect("create owned GUI scratch");
    let session = neomacs_infra::display::start_sway(
        &artifacts,
        r#"
output * resolution 800x600
xwayland disable
seat seat0 fallback true
default_border none
focus_follows_mouse yes
"#,
    )
    .expect("start sway");
    let display_env = session.env().to_vec();
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let log_path = artifacts.join("editor.log");
    let log_file = fs::File::create(&log_path).expect("create editor log");
    let log_file_err = log_file.try_clone().expect("clone editor log handle");

    let mut editor = OwnedChild(
        Command::new(&binary)
            .args(["-Q", "-l"])
            .arg(root.join("crates/neomacs-gui-tests/fixtures/backdrop-blur-gui.el"))
            .envs(display_env.iter().map(|(k, v)| (k.clone(), v.clone())))
            .env_remove("DISPLAY")
            .env("WINIT_UNIX_BACKEND", "wayland")
            .env("WGPU_BACKEND", "vulkan")
            .env("RUST_LOG", "neomacs_display_runtime=info")
            .env("NEOMACS_GUI_BLUR_DIR", artifacts.path())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_file_err))
            .spawn()
            .expect("spawn neomacs"),
    );

    // ---------------------------------------------------------------------
    // Phase 1: per-frame (backdrop-blur . t) + (backdrop-blur-radius . 16)
    // with global neomacs-backdrop-blur-mode OFF.
    // ---------------------------------------------------------------------
    let p1 = wait_for_phase(
        artifacts.path(),
        &log_path,
        &mut editor,
        "child-blur-on",
        Duration::from_secs(25),
    );
    assert_eq!(
        p1["global_blur_mode"].as_bool(),
        Some(false),
        "global blur mode must start off in phase 1: {p1}"
    );
    let seam_x = p1["seam_x"].as_u64().expect("seam_x") as u32;
    let child_y = p1["child_y"].as_u64().expect("child_y") as u32;
    let child_h = p1["child_h"].as_u64().expect("child_h") as u32;
    let mode_line_y = p1["mode_line_y"].as_u64().expect("mode_line_y") as u32;
    let mode_line_h = p1["mode_line_h"].as_u64().expect("mode_line_h") as u32;
    let child_mid_y = child_y + child_h / 2;
    let control_y = (child_y / 2).max(20);

    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    let software_compat = log_text.contains("quality_mode=SoftwareCompatibility");
    assert!(
        software_compat || log_text.contains("quality_mode=Full"),
        "render quality mode must be observable in editor log:\n{}",
        log_tail(&log_path)
    );
    eprintln!(
        "backdrop_blur_gui: quality_mode={}",
        if software_compat {
            "SoftwareCompatibility"
        } else {
            "Full"
        }
    );

    let img1 = capture(&display_env, artifacts.path(), "phase1_child_blur_on.png").to_rgb8();
    let (ctrl_width, ctrl_left, ctrl_right) =
        transition_width_across_seam(&img1, seam_x, control_y, 8, 60);
    let (blur_width, blur_left, blur_right) =
        transition_width_across_seam(&img1, seam_x, child_mid_y, 8, 60);

    assert!(
        ctrl_left > 220.0 && ctrl_right < 35.0,
        "control split row must be sharp white|black (left={ctrl_left:.1}, right={ctrl_right:.1}, seam_x={seam_x})"
    );
    assert!(
        ctrl_width <= 4,
        "unblurred control row must stay razor sharp across seam_x={seam_x} (got transition width {ctrl_width})"
    );
    assert!(
        blur_left > blur_right + 80.0,
        "translucent child frame must transmit white|black backdrop contrast (left={blur_left:.1}, right={blur_right:.1})"
    );
    if software_compat {
        assert!(
            blur_width <= 4,
            "QualityMode::SoftwareCompatibility must suppress per-frame GPU blur (got transition width {blur_width})"
        );
    } else {
        assert!(
            blur_width >= 10,
            "per-frame backdrop-blur child frame must produce a wide smooth Gaussian/Kawase transition across seam_x={seam_x} (got transition width {blur_width}, control={ctrl_width})"
        );
    }
    ack_phase(&artifacts, "child-blur-on");

    // ---------------------------------------------------------------------
    // Phase 2: global (neomacs-backdrop-blur-mode 1) ON, but this child frame
    // explicitly sets (backdrop-blur . disabled) via modify-frame-parameters.
    // ---------------------------------------------------------------------
    let p2 = wait_for_phase(
        artifacts.path(),
        &log_path,
        &mut editor,
        "child-blur-disabled",
        Duration::from_secs(20),
    );
    assert_eq!(
        p2["global_blur_mode"].as_bool(),
        Some(true),
        "global blur mode must be on in phase 2: {p2}"
    );
    assert_eq!(
        p2["popup_blur_param"].as_str(),
        Some("disabled"),
        "popup frame parameter must reflect disabled override: {p2}"
    );

    let img2 = capture(
        &display_env,
        artifacts.path(),
        "phase2_child_blur_disabled.png",
    )
    .to_rgb8();
    let (disabled_width, dis_left, dis_right) =
        transition_width_across_seam(&img2, seam_x, child_mid_y, 8, 60);
    assert!(
        dis_left > dis_right + 80.0,
        "disabled-blur translucent child frame still shows split backdrop (left={dis_left:.1}, right={dis_right:.1})"
    );
    assert!(
        disabled_width <= 4,
        "per-frame (backdrop-blur . disabled) must render a sharp seam (disabled_width={disabled_width})"
    );
    if !software_compat {
        assert!(
            disabled_width * 2 < blur_width,
            "disabling blur must sharply narrow seam transition (disabled_width={disabled_width}, phase1_blur_width={blur_width})"
        );
    }
    ack_phase(&artifacts, "child-blur-disabled");

    // ---------------------------------------------------------------------
    // Phase 3: child frame deleted, frosted mode-line active, blinking box
    // cursor on RetainedStatic fast path — mode-line stays frosted & stable.
    // ---------------------------------------------------------------------
    let _p3 = wait_for_phase(
        artifacts.path(),
        &log_path,
        &mut editor,
        "retained-static-stable",
        Duration::from_secs(20),
    );
    let img3a = capture(&display_env, artifacts.path(), "phase3_blink_a.png").to_rgb8();

    assert!(
        mode_line_h >= 4 && mode_line_y + mode_line_h <= img3a.height(),
        "mode-line bounds must be valid and visible (mode_line_y={mode_line_y}, mode_line_h={mode_line_h}, img_h={})",
        img3a.height()
    );

    if !software_compat {
        // Verify the frosted mode-line actually blends blurred scene backdrop
        // (white left vs black right) rather than painting flat opaque #202020.
        let ml_mid_y = mode_line_y + mode_line_h / 2;
        let ml_left = column_luma(&img3a, seam_x.saturating_sub(60), ml_mid_y, 2);
        let ml_right = column_luma(&img3a, (seam_x + 60).min(img3a.width() - 1), ml_mid_y, 2);
        assert!(
            ml_left > ml_right + 20.0,
            "frosted mode-line under QualityMode::Full must transmit blurred backdrop contrast across seam (ml_left={ml_left:.1}, ml_right={ml_right:.1}, ml_mid_y={ml_mid_y})"
        );
    }

    let x0 = seam_x.saturating_sub(80);
    let x1 = (seam_x + 80).min(img3a.width().saturating_sub(1));
    let _receipt = neomacs_gui_tests::NegativeSoak::observe(
        neomacs_gui_tests::MIN_NEGATIVE_SOAK,
        Duration::from_millis(250),
        || {
            let sample = capture(&display_env, artifacts.path(), "phase3_blink_b.png").to_rgb8();
            let mut max_diff = 0u8;
            for y in mode_line_y..(mode_line_y + mode_line_h) {
                for x in x0..=x1 {
                    let a = img3a.get_pixel(x, y);
                    let b = sample.get_pixel(x, y);
                    for c in 0..3 {
                        max_diff = max_diff.max(a[c].abs_diff(b[c]));
                    }
                }
            }
            assert!(
                max_diff <= 2,
                "frosted mode-line must remain stable across RetainedStatic cursor-blink ticks (max_diff={max_diff})"
            );
            max_diff
        },
    );

    ack_phase(&artifacts, "retained-static-stable");
}
