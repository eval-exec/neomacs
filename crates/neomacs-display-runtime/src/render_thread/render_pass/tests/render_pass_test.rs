use super::*;
use neomacs_display_protocol::{DeviceScale, SurfaceState};

fn drawable() -> SurfaceState {
    SurfaceState::from_device_size(800, 600, DeviceScale::new(1.0).unwrap()).unwrap()
}

fn render_with_frame() -> GuiFrameRenderState {
    let mut render = GuiFrameRenderState::new_without_device(
        42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(crate::core::frame_glyphs::FrameGlyphBuffer::with_size(
            800.0, 600.0,
        )),
        None,
        Default::default(),
        Default::default(),
    );
    render
}

#[test]
fn suspended_native_surface_is_window_not_ready_with_or_without_content() {
    let mut render = render_with_frame();
    render.set_surface_state(SurfaceState::Suspended);
    assert_eq!(
        composition_surface(&mut render, SurfaceState::Suspended),
        Err(FrameRenderFailure::WindowNotReady)
    );
    assert!(render.present_mapping().is_none());
    let mut empty = GuiFrameRenderState::new_without_device(
        42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    assert_eq!(
        composition_surface(&mut empty, SurfaceState::Suspended),
        Err(FrameRenderFailure::WindowNotReady)
    );
}

#[test]
fn drawable_native_surface_refreshes_suspended_cached_mapping() {
    let mut render = render_with_frame();
    render.set_surface_state(SurfaceState::Suspended);
    let SurfaceState::Drawable(surface) = drawable() else {
        unreachable!()
    };
    assert_eq!(composition_surface(&mut render, drawable()), Ok(surface));
    assert!(render.present_mapping().is_some());
}

#[test]
fn drawable_surface_without_editor_content_is_still_awaiting_content() {
    let mut render = GuiFrameRenderState::new_without_device(
        42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    assert_eq!(
        composition_surface(&mut render, drawable()),
        Err(FrameRenderFailure::AwaitingContent)
    );
}

const GPU_BUDGET_CHILD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

enum ChildWaitOutcome {
    Exited {
        status: std::process::ExitStatus,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    TimedOut {
        elapsed: std::time::Duration,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
}

fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<ChildWaitOutcome> {
    use std::io::Read;

    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let stdout = stdout_reader.join().unwrap_or_default();
            let stderr = stderr_reader.join().unwrap_or_default();
            return Ok(ChildWaitOutcome::Exited {
                status,
                stdout,
                stderr,
            });
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let stdout = stdout_reader.join().unwrap_or_default();
            let stderr = stderr_reader.join().unwrap_or_default();
            return Ok(ChildWaitOutcome::TimedOut {
                elapsed: started.elapsed(),
                stdout,
                stderr,
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Run the test named `exact` in a child test process under a 1 MiB GPU
/// budget, so the budget never leaks into concurrently running tests.
/// Returns true inside that child, where the caller runs its body. In the
/// parent it requires the child to have run exactly one test and passed:
/// libtest exits successfully when `--exact` matches nothing.
pub(super) fn in_gpu_budget_child(exact: &str) -> bool {
    if std::env::var("NEOMACS_GPU_BUDGET_MB").as_deref() == Ok("1") {
        return true;
    }
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", exact, "--nocapture"])
        .env("NEOMACS_GPU_BUDGET_MB", "1")
        // Headless budget children never open a window; keep Mesa's implicit
        // VK_LAYER_MESA_device_select from blocking in xcb_connect /
        // wl_display_connect on an unresponsive ambient display server.
        .env("NODEVICE_SELECT", "1")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY");
    match run_command_with_timeout(&mut cmd, GPU_BUDGET_CHILD_TIMEOUT).unwrap() {
        ChildWaitOutcome::Exited {
            status,
            stdout,
            stderr,
        } => {
            let stdout = String::from_utf8_lossy(&stdout);
            assert!(
                status.success() && ran_one_passing_test(&stdout),
                "budget child for {exact} did not run exactly one passing test\n{stdout}\n{}",
                String::from_utf8_lossy(&stderr)
            );
        }
        ChildWaitOutcome::TimedOut {
            elapsed,
            stdout,
            stderr,
        } => {
            panic!(
                "GPU busy/unavailable: budget child for {exact} timed out after {elapsed:?} \
                 (limit {GPU_BUDGET_CHILD_TIMEOUT:?})\n{}\n{}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            );
        }
    }
    false
}

/// Whether libtest output reports exactly one passed and no failed test.
fn ran_one_passing_test(stdout: &str) -> bool {
    let mut results = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("test result: ok. "));
    let (Some(counts), None) = (results.next(), results.next()) else {
        return false;
    };
    let count = |label: &str| {
        counts
            .split("; ")
            .find_map(|part| part.strip_suffix(label)?.parse::<u32>().ok())
    };
    count(" passed") == Some(1) && count(" failed") == Some(0)
}

#[test]
fn budget_child_guard_rejects_runs_that_match_no_test() {
    let summary = |passed, filtered| {
        format!(
            "running {passed} test\n\ntest result: ok. {passed} passed; 0 failed; \
             0 ignored; 0 measured; {filtered} filtered out; finished in 0.01s\n"
        )
    };
    assert!(ran_one_passing_test(&summary(1, 41)));
    assert!(!ran_one_passing_test(&summary(0, 42)));
    assert!(!ran_one_passing_test(&summary(2, 40)));
    assert!(!ran_one_passing_test(""));
}

#[cfg(unix)]
#[test]
fn budget_child_wait_times_out_and_kills_stuck_child() {
    let mut cmd = std::process::Command::new("sleep");
    cmd.arg("30");
    let outcome = run_command_with_timeout(&mut cmd, std::time::Duration::from_millis(100))
        .expect("spawn sleep");
    match outcome {
        ChildWaitOutcome::TimedOut { elapsed, .. } => {
            assert!(
                elapsed < std::time::Duration::from_secs(5),
                "timeout should abort promptly, took {elapsed:?}"
            );
        }
        ChildWaitOutcome::Exited { status, .. } => {
            panic!("expected timeout for stuck child, got exit status {status}");
        }
    }
}

#[test]
fn backdrop_blur_demand_and_window_chrome_respect_quality_policy_and_master_opt_out() {
    use crate::render_thread::state::WindowChrome;
    use neomacs_display_protocol::effect_config::EffectsConfig;
    use neomacs_display_protocol::{
        DisplayFrameId, FrameBackdropBlurOverride, FrameGlyphBuffer, NonZeroBlurRadius,
        OsBackdropBlur, OsBackdropMaterial, OsBackdropMode, WindowBackdropBlurConfig,
        WindowBlurRadius,
    };

    // 1. FrameBackdropBlurDemand must honor `accept_derived_effects = false`
    //    (QualityMode::SoftwareCompatibility or neomacs-visual-effects-mode = nil)
    //    even when a child frame explicitly sets per-frame Enabled.
    let mut render = GuiFrameRenderState::new_without_device(
        1,
        false,
        neomacs_display_protocol::frame_time::EventTime::from_observed_instant(
            std::time::Instant::now(),
        ),
    );
    let mut root = FrameGlyphBuffer::with_size(800.0, 600.0);
    root.set_frame_identity(
        DisplayFrameId::new(1),
        DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    render.compositor.child_frames.set_root_frame(Some(&root));
    let mut child = FrameGlyphBuffer::with_size(200.0, 120.0);
    child.set_frame_identity(
        DisplayFrameId::new(2),
        DisplayFrameId::new(1),
        10.0,
        10.0,
        1,
        true,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        0.5,
    );
    child.backdrop_blur = FrameBackdropBlurOverride::Enabled {
        radius: Some(NonZeroBlurRadius::try_new(16.0).unwrap()),
        os_material: None,
    };
    render.compositor.child_frames.update_frame(child);

    let effects = EffectsConfig::default();

    assert!(
        FrameBackdropBlurDemand::for_effects(&effects, &render, &root, true).child_frames,
        "when derived effects are accepted, per-frame Enabled child demands blur"
    );
    assert!(
        !FrameBackdropBlurDemand::for_effects(&effects, &render, &root, false).any(),
        "when derived effects are suppressed (SoftwareCompatibility or master opt-out), per-frame Enabled must not demand blur"
    );

    // 2. WindowChrome::effective_backdrop_blur must return Disabled when master
    //    visual_effects_enabled is false, even for explicit per-frame Enabled overrides.
    let mut chrome = WindowChrome {
        window_backdrop_blur: WindowBackdropBlurConfig {
            enabled: true,
            material: OsBackdropMode::Mica,
            radius: WindowBlurRadius::DEFAULT,
        },
        visual_effects_enabled: true,
        ..WindowChrome::default()
    };
    let explicit_acrylic = FrameBackdropBlurOverride::Enabled {
        radius: None,
        os_material: Some(OsBackdropMaterial::Acrylic),
    };
    assert_eq!(
        chrome.effective_backdrop_blur(explicit_acrylic),
        OsBackdropBlur::Material(OsBackdropMaterial::Acrylic)
    );
    chrome.visual_effects_enabled = false;
    assert_eq!(
        chrome.effective_backdrop_blur(explicit_acrylic),
        OsBackdropBlur::Disabled
    );
}
