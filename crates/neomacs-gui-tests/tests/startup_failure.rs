#![cfg_attr(
    target_os = "linux",
    expect(clippy::disallowed_methods, reason = "test scratch under tempdir")
)]
use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::{fs, time::Duration};

#[cfg(target_os = "linux")]
fn apply_gpu_driver_environment(
    command: &mut std::process::Command,
    display_environment: &[(String, String)],
    driver_files: &std::ffi::OsStr,
) {
    command
        .envs(display_environment.iter().map(|(key, value)| (key, value)))
        .env("VK_DRIVER_FILES", driver_files)
        .env("VK_ICD_FILENAMES", driver_files);
}

#[cfg(target_os = "linux")]
fn find_lavapipe_manifest(explicit: Option<PathBuf>, roots: &[PathBuf]) -> Option<PathBuf> {
    explicit.or_else(|| {
        let architecture = match std::env::consts::ARCH {
            "x86" => "i686",
            architecture => architecture,
        };
        let host_manifest = format!("lvp_icd.{architecture}.json");
        roots
            .iter()
            .flat_map(|root| {
                // Mesa now ships the architecture-independent name; older
                // distributions retain the architecture suffix.
                [host_manifest.as_str(), "lvp_icd.json"].map(|name| root.join(name))
            })
            .find(|path| path.is_file())
    })
}

#[cfg(target_os = "linux")]
#[test]
fn lavapipe_manifest_discovery_uses_available_files_and_preserves_override() {
    let fixture = neomacs_test_env::TestScratchDir::new("gui-vulkan-manifest").unwrap();
    let roots = [fixture.join("first"), fixture.join("second")];
    for root in &roots {
        fs::create_dir(root).unwrap();
    }
    assert_eq!(find_lavapipe_manifest(None, &roots), None);
    let generic = roots[1].join("lvp_icd.json");
    fs::write(&generic, "{}").unwrap();
    // A directory cannot impersonate an installed ICD manifest.
    let architecture = match std::env::consts::ARCH {
        "x86" => "i686",
        architecture => architecture,
    };
    let legacy = roots[0].join(format!("lvp_icd.{architecture}.json"));
    fs::create_dir(&legacy).unwrap();
    assert_eq!(find_lavapipe_manifest(None, &roots), Some(generic));
    fs::remove_dir(&legacy).unwrap();
    fs::write(&legacy, "{}").unwrap();
    assert_eq!(find_lavapipe_manifest(None, &roots), Some(legacy));
    let explicit = fixture.join("operator-selected.json");
    assert_eq!(
        find_lavapipe_manifest(Some(explicit.clone()), &roots),
        Some(explicit)
    );
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Vulkan loader, readable procfs wait channels, and Weston.
fn display_loss_exits_while_gpu_driver_discovery_is_pending() {
    check_pending_gpu(GpuStartupAction::LoseDisplay);
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Vulkan loader, procfs wait channels, Xvfb and xdotool.
fn closing_window_exits_successfully_while_gpu_discovery_is_pending() {
    check_pending_gpu(GpuStartupAction::CloseWindow);
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Vulkan ICD, procfs wait channels, Xvfb and xdotool.
fn resize_during_gpu_discovery_reaches_lisp_after_completion() {
    check_pending_gpu(GpuStartupAction::ResizeAndComplete);
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Vulkan ICD, procfs wait channels, Xvfb and xdotool.
fn keyboard_input_during_gpu_discovery_reaches_lisp_after_completion() {
    check_pending_gpu(GpuStartupAction::KeyboardAndComplete);
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Vulkan ICD, procfs wait channels and Xvfb.
fn image_size_reads_dimensions_while_gpu_discovery_is_pending() {
    check_pending_gpu(GpuStartupAction::ImageSizeWhilePending);
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, strum::AsRefStr)]
#[strum(serialize_all = "kebab-case")]
enum GpuStartupAction {
    LoseDisplay,
    CloseWindow,
    ResizeAndComplete,
    KeyboardAndComplete,
    ImageSizeWhilePending,
}

/// Ask WINDOW to close as a window manager does, with a `WM_DELETE_WINDOW`
/// client message.
///
/// `xdotool windowclose` destroys the window instead. The editor treats that
/// as a lost display and exits with status 70, not as a close request.
/// (`xdotool windowquit` sends this message, but only since 3.20210804.)
#[cfg(target_os = "linux")]
fn request_window_close(
    session_env: &[(String, String)],
    window: std::ffi::c_ulong,
) -> Result<(), String> {
    use x11_dl::xlib;

    struct XAuthorityGuard {
        previous: Option<std::ffi::OsString>,
    }
    impl XAuthorityGuard {
        fn enter(session_env: &[(String, String)]) -> Self {
            let previous = std::env::var_os("XAUTHORITY");
            // SAFETY: nextest runs each test in its own process; Drop restores
            // the prior XAUTHORITY before returning.
            unsafe {
                match session_env.iter().find(|(key, _)| key == "XAUTHORITY") {
                    Some((_, value)) => std::env::set_var("XAUTHORITY", value),
                    None => std::env::remove_var("XAUTHORITY"),
                }
            }
            Self { previous }
        }
    }
    impl Drop for XAuthorityGuard {
        fn drop(&mut self) {
            // SAFETY: mirrors `enter` on the test process before returning.
            unsafe {
                match self.previous.as_ref() {
                    Some(value) => std::env::set_var("XAUTHORITY", value),
                    None => std::env::remove_var("XAUTHORITY"),
                }
            }
        }
    }

    struct Connection<'a> {
        xlib: &'a xlib::Xlib,
        display: *mut xlib::Display,
    }
    impl Drop for Connection<'_> {
        fn drop(&mut self) {
            // SAFETY: `display` is the live connection `XOpenDisplay` returned.
            // Closing it flushes the queued message.
            unsafe { (self.xlib.XCloseDisplay)(self.display) };
        }
    }

    let display = session_env
        .iter()
        .find_map(|(key, value)| (key == "DISPLAY").then_some(value.as_str()))
        .ok_or("the X11 session has no DISPLAY")?;
    let xlib = xlib::Xlib::open().map_err(|error| error.to_string())?;
    let name = std::ffi::CString::new(display).map_err(|error| error.to_string())?;
    let _xauth_guard = XAuthorityGuard::enter(session_env);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let raw = unsafe { (xlib.XOpenDisplay)(name.as_ptr()) };
    drop(_xauth_guard);
    if raw.is_null() {
        return Err(format!("could not open X display {display}"));
    }
    let connection = Connection {
        xlib: &xlib,
        display: raw,
    };
    // SAFETY: the connection is live and the atom names are NUL-terminated.
    let intern = |name: &std::ffi::CStr| unsafe {
        (xlib.XInternAtom)(connection.display, name.as_ptr(), xlib::False)
    };
    let mut data = xlib::ClientMessageData::new();
    data.set_long(0, intern(c"WM_DELETE_WINDOW") as std::ffi::c_long);
    data.set_long(1, xlib::CurrentTime as std::ffi::c_long);
    let mut event = xlib::XEvent {
        client_message: xlib::XClientMessageEvent {
            type_: xlib::ClientMessage,
            serial: 0,
            send_event: xlib::True,
            display: connection.display,
            window,
            message_type: intern(c"WM_PROTOCOLS"),
            format: 32,
            data,
        },
    };
    // SAFETY: `event` is a fully initialized client message for `window`.
    let sent = unsafe {
        (xlib.XSendEvent)(
            connection.display,
            window,
            xlib::False,
            xlib::NoEventMask,
            &mut event,
        )
    };
    if sent == 0 {
        return Err("could not encode the close request".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn check_pending_gpu(action: GpuStartupAction) {
    use std::{
        os::unix::fs::OpenOptionsExt,
        process::{Command, Stdio},
    };

    let root = neomacs_infra::workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-startup-state").unwrap();
    let artifacts = artifact_root.join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "startup-pending-gpu-{}-{}",
            action.as_ref(),
            std::process::id()
        ))
        .expect("relative test fixture path"),
    );
    fs::create_dir_all(&artifacts).unwrap();
    // The Vulkan loader classifies paths without .json as directories. Its
    // manifest reader blocks in fopen before checking the file's size.
    let manifest = artifacts.join("pending-driver.json");
    assert!(
        Command::new("mkfifo")
            .arg(&manifest)
            .status()
            .unwrap()
            .success()
    );
    let backend = match action {
        GpuStartupAction::LoseDisplay => GuiBackend::LinuxWayland,
        GpuStartupAction::CloseWindow
        | GpuStartupAction::ResizeAndComplete
        | GpuStartupAction::KeyboardAndComplete
        | GpuStartupAction::ImageSizeWhilePending => GuiBackend::LinuxX11,
    };
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let mut command = Command::new(binary);
    let mut driver_files = manifest.clone().into_os_string();
    command
        .current_dir(&root)
        .arg("-Q")
        .env(
            "WINIT_UNIX_BACKEND",
            if matches!(action, GpuStartupAction::LoseDisplay) {
                "wayland"
            } else {
                "x11"
            },
        )
        .env("WGPU_BACKEND", "vulkan")
        .env("NEOMACS_GUI_GPU_READY_FILE", artifacts.join("lisp-ready"))
        .env("RUST_LOG", "info")
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    let driver = if matches!(
        action,
        GpuStartupAction::ResizeAndComplete
            | GpuStartupAction::KeyboardAndComplete
            | GpuStartupAction::ImageSizeWhilePending
    ) {
        let driver = find_lavapipe_manifest(
            std::env::var_os("NEOMACS_GUI_VULKAN_ICD")
                .map(PathBuf::from)
                .or_else(|| {
                    session
                        .env()
                        .iter()
                        .find(|(key, _)| key == "VK_DRIVER_FILES")
                        .map(|(_, value)| PathBuf::from(value))
                }),
            &[
                PathBuf::from("/run/opengl-driver/share/vulkan/icd.d"),
                PathBuf::from("/usr/share/vulkan/icd.d"),
            ],
        )
        .expect("set NEOMACS_GUI_VULKAN_ICD to a usable native driver manifest");
        driver_files = std::env::join_paths([&manifest, &driver]).unwrap();
        command.arg("-l").arg(root.join(
            if matches!(action, GpuStartupAction::ImageSizeWhilePending) {
                "crates/neomacs-gui-tests/fixtures/startup-gpu-image-size.el"
            } else {
                "crates/neomacs-gui-tests/fixtures/startup-gpu-resize.el"
            },
        ));
        Some(driver)
    } else {
        if matches!(action, GpuStartupAction::LoseDisplay) {
            command.args(["--eval", r#"(while t (sleep-for 1))"#]);
        }
        None
    };
    if matches!(action, GpuStartupAction::KeyboardAndComplete) {
        command
            .env("TMPDIR", artifact_root.path())
            .env("NEOMACS_GUI_GPU_KEY_FILE", artifacts.join("key-observed"))
            .env(
                "NEOMACS_GUI_GPU_RELEASE_FILE",
                artifacts.join("gpu-released"),
            );
    }
    if matches!(action, GpuStartupAction::ImageSizeWhilePending) {
        command
            .env("TMPDIR", artifact_root.path())
            .env("NEOMACS_GUI_GPU_IMAGE_GO", artifacts.join("image-query-go"))
            .env(
                "NEOMACS_GUI_GPU_IMAGE_RESULT",
                artifacts.join("image-result"),
            )
            .env(
                "NEOMACS_GUI_GPU_RELEASE_FILE",
                artifacts.join("gpu-released"),
            );
    }
    // Scenario-specific blocked/mixed ICDs must override the owned display's
    // ordinary software default, including the legacy loader spelling.
    apply_gpu_driver_environment(&mut command, session.env(), &driver_files);
    let mut child = command.spawn().unwrap();
    let result = (|| -> Result<(), String> {
        let tasks = PathBuf::from(format!("/proc/{}/task", child.id()));
        // Source-only debug runtimes can still be loading startup Lisp here.
        // The post-release keyboard deadline remains independently bounded.
        let deadline = if matches!(
            action,
            GpuStartupAction::KeyboardAndComplete | GpuStartupAction::ImageSizeWhilePending
        ) {
            neomacs_gui_tests::HangCap::from_secs(45)
        } else {
            neomacs_gui_tests::HangCap::from_secs(10)
        };
        loop {
            // Unlike opening a FIFO writer, reading wchan cannot release the
            // loader's blocked open. This process has only our GPU FIFO.
            let waiting = fs::read_dir(&tasks)
                .map_err(|error| error.to_string())?
                .filter_map(Result::ok)
                .any(|task| {
                    fs::read_to_string(task.path().join("wchan"))
                        .is_ok_and(|channel| channel.trim() == "wait_for_partner")
                });
            if waiting {
                break;
            }
            if deadline.is_expired() {
                return Err("GPU manifest open was not observed in procfs".into());
            }
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                return Err(format!(
                    "process exited before GPU discovery blocked: {status}"
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if matches!(action, GpuStartupAction::LoseDisplay) {
            drop(session);
        } else {
            if matches!(
                action,
                GpuStartupAction::ResizeAndComplete
                    | GpuStartupAction::KeyboardAndComplete
                    | GpuStartupAction::ImageSizeWhilePending
            ) {
                let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(25));
                while !artifacts.join("lisp-ready").is_file() {
                    if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                        return Err(format!(
                            "Lisp exited before its pending-GPU observation: {status}"
                        ));
                    }
                    if deadline.is_expired() {
                        return Err("Lisp did not reach its pending-GPU observation".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            if matches!(action, GpuStartupAction::ImageSizeWhilePending) {
                fs::write(artifacts.join("image-query-go"), b"query\n")
                    .map_err(|error| error.to_string())?;
                let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
                let observed = loop {
                    if let Ok(value) = fs::read_to_string(artifacts.join("image-result")) {
                        break value;
                    }
                    if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                        return Err(format!("Lisp exited before image-size completed: {status}"));
                    }
                    if deadline.is_expired() {
                        return Err(if artifacts.join("image-result.entered").is_file() {
                            "public image-size entered but did not finish while GPU discovery was blocked"
                                .into()
                        } else {
                            "fixture did not enter public image-size while GPU discovery was blocked"
                                .into()
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                if observed.trim() != "(5 . 3)" {
                    return Err(format!(
                        "image-size while GPU discovery was blocked: {observed}"
                    ));
                }
                let still_blocked = fs::read_dir(&tasks)
                    .map_err(|error| error.to_string())?
                    .filter_map(Result::ok)
                    .any(|task| {
                        fs::read_to_string(task.path().join("wchan"))
                            .is_ok_and(|channel| channel.trim() == "wait_for_partner")
                    });
                if !still_blocked {
                    return Err("GPU acquisition completed before image-size witness".into());
                }
            } else {
                // GPU prelude starts driver discovery before the first native
                // window exists, so `CloseWindow` can observe `wait_for_partner`
                // before `can_create_surfaces` finishes creating and sizing the
                // X11 window. Wait for window setup to finish before sending
                // `xdotool windowclose`, otherwise `windowclose` can destroy
                // the drawable between `create_window` and `surface_size()`.
                if matches!(action, GpuStartupAction::CloseWindow) {
                    let created_deadline = neomacs_gui_tests::HangCap::from_secs(10);
                    while !fs::read_to_string(artifacts.join("stdout.log"))
                        .is_ok_and(|log| log.contains("Render thread: window created"))
                    {
                        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                            return Err(format!(
                                "child exited before finishing native window setup: {status}"
                            ));
                        }
                        if created_deadline.is_expired() {
                            return Err("native window setup did not complete".into());
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let window_deadline = neomacs_gui_tests::HangCap::from_secs(10);
                let window = loop {
                    let mut search = Command::new("xdotool");
                    // `--onlyvisible` filters out unmapped helper/selection
                    // windows (such as `ClipboardService` or invisible child
                    // frames) so actions target the mapped primary window.
                    search.args(["search", "--onlyvisible", "--pid", &child.id().to_string()]);
                    for (key, value) in session.env() {
                        search.env(key, value);
                    }
                    let found = search.output().map_err(|error| error.to_string())?;
                    if let Some(window) = String::from_utf8_lossy(&found.stdout)
                        .lines()
                        .next()
                        .filter(|line| !line.is_empty())
                    {
                        break window.to_owned();
                    }
                    if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                        return Err(format!(
                            "child exited before creating a native window: {status}"
                        ));
                    }
                    if window_deadline.is_expired() {
                        return Err("no native window owned by test child".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                let window = window.as_str();
                if matches!(action, GpuStartupAction::KeyboardAndComplete) {
                    let mut input = Command::new("xdotool");
                    input.args([
                        "windowfocus",
                        "--sync",
                        window,
                        "key",
                        "--clearmodifiers",
                        "z",
                    ]);
                    for (key, value) in session.env() {
                        input.env(key, value);
                    }
                    if !input.status().map_err(|error| error.to_string())?.success() {
                        return Err(
                            "xdotool could not send a key to the owned focused window".into()
                        );
                    }
                    // Keep real driver discovery blocked while native dispatch can
                    // consume the key. Delivery may happen now or be replayed once
                    // the GPU is ready; the post-release fixture accepts either.
                    let _soak = neomacs_gui_tests::NegativeSoak::observe(
                        Duration::from_secs(1),
                        Duration::from_millis(10),
                        || artifacts.join("key-observed").is_file(),
                    );
                }
                if matches!(action, GpuStartupAction::CloseWindow) {
                    let still_blocked = fs::read_dir(&tasks)
                        .map_err(|error| error.to_string())?
                        .filter_map(Result::ok)
                        .any(|task| {
                            fs::read_to_string(task.path().join("wchan"))
                                .is_ok_and(|channel| channel.trim() == "wait_for_partner")
                        });
                    if !still_blocked {
                        return Err("GPU discovery was no longer blocked before windowclose".into());
                    }
                }
                match action {
                    GpuStartupAction::CloseWindow => {
                        request_window_close(
                            session.env(),
                            window.parse().map_err(|error| format!("{error}"))?,
                        )?;
                    }
                    GpuStartupAction::ResizeAndComplete | GpuStartupAction::KeyboardAndComplete => {
                        let mut change = Command::new("xdotool");
                        change.args(["windowsize", window, "901", "603"]);
                        for (key, value) in session.env() {
                            change.env(key, value);
                        }
                        if !change
                            .status()
                            .map_err(|error| error.to_string())?
                            .success()
                        {
                            return Err("xdotool could not change the owned native window".into());
                        }
                    }
                    GpuStartupAction::LoseDisplay | GpuStartupAction::ImageSizeWhilePending => {
                        unreachable!()
                    }
                }
            }
            if let Some(driver) = &driver {
                // Release the deliberately invalid first manifest, then let
                // the loader continue to the real ICD. Future discovery sees
                // a regular manifest at both paths.
                let writer = fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&manifest)
                    .map_err(|error| error.to_string())?;
                let replacement = manifest.with_extension("replacement");
                fs::copy(driver, &replacement).map_err(|error| error.to_string())?;
                fs::rename(replacement, &manifest).map_err(|error| error.to_string())?;
                drop(writer);
                if matches!(
                    action,
                    GpuStartupAction::KeyboardAndComplete | GpuStartupAction::ImageSizeWhilePending
                ) {
                    fs::write(artifacts.join("gpu-released"), b"released\n")
                        .map_err(|error| error.to_string())?;
                }
            }
            // Keep this private X server alive until the process has exited.
            let _session = session;
            let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
            loop {
                if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(format!("native startup action exited with {status}"))
                    };
                }
                if deadline.is_expired() {
                    return Err("native startup action did not finish".into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(5));
        loop {
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                return if status.success() {
                    Err("display loss during GPU startup incorrectly succeeded".into())
                } else {
                    Ok(())
                };
            }
            if deadline.is_expired() {
                return Err("display loss left native dispatch blocked in GPU discovery".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    // Always reap this child, including failures to observe its wait channel.
    let _ = child.kill();
    let _ = child.wait();
    fs::remove_file(manifest).unwrap();
    if result.is_ok() && matches!(action, GpuStartupAction::ResizeAndComplete) {
        assert!(
            fs::read_to_string(artifacts.join("stderr.log"))
                .unwrap()
                .contains("GPU-RESIZE-PASS")
        );
    }
    if result.is_ok() && matches!(action, GpuStartupAction::KeyboardAndComplete) {
        assert_eq!(
            fs::read_to_string(artifacts.join("key-observed")).unwrap(),
            "z\n"
        );
        assert!(
            fs::read_to_string(artifacts.join("stderr.log"))
                .unwrap()
                .contains("GPU-KEYBOARD-PASS")
        );
    }
    assert!(
        result.is_ok(),
        "{}; evidence: {}",
        result.unwrap_err(),
        artifacts.display()
    );
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Fontconfig, and Weston.
fn display_loss_exits_while_initial_font_loading_is_pending() {
    let result = run_with_pending_font(PendingFontAction::LoseDisplay);
    assert!(
        !result.timed_out,
        "display loss left startup blocked: {result:#?}"
    );
    assert!(
        result.exit_code.is_some_and(|code| code != 0),
        "{result:#?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Fontconfig, and Weston.
fn completing_pending_font_loading_starts_the_gui() {
    let result = run_with_pending_font(PendingFontAction::Complete);
    assert!(!result.timed_out, "{result:#?}");
    assert_eq!(result.exit_code, Some(0), "{result:#?}");
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&result.artifacts.gui_state).unwrap()).unwrap();
    assert_eq!(state["buffer_name"], "*neomacs-gui-smoke*");
    assert!(
        result.artifacts.png.exists(),
        "no rendered GUI: {result:#?}"
    );
}

#[cfg(target_os = "linux")]
enum PendingFontAction {
    LoseDisplay,
    Complete,
}

#[cfg(target_os = "linux")]
fn run_with_pending_font(action: PendingFontAction) -> neomacs_gui_tests::GuiRunResult {
    use std::{io::Write, os::unix::fs::OpenOptionsExt, process::Command};

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-startup-failure")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let scenario = match action {
        PendingFontAction::LoseDisplay => "startup-display-loss-pending-font",
        PendingFontAction::Complete => "startup-complete-pending-font",
    };
    let fifo = artifacts.join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "{scenario}-{}.fifo",
            std::process::id()
        ))
        .expect("relative test fixture path"),
    );
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let backend = GuiBackend::LinuxWayland;
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            scenario,
            root.join("crates/neomacs-gui-tests/fixtures/startup-smoke.el"),
        ),
    )
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fifo.display().to_string());
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }

    // These assertions must observe this run, never a previous smoke artifact.
    let outputs = neomacs_gui_tests::GuiArtifactSet::new(&artifacts, backend, scenario);
    for path in [&outputs.png, &outputs.gui_state] {
        if let Err(error) = fs::remove_file(path) {
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        }
    }
    let result = std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            plan.run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(20)),
            )
            .unwrap()
        });
        // A FIFO writer can open only after Fontconfig has opened its reader.
        // Holding it open without bytes keeps the real native file read pending;
        // no production delay, test flag, or startup-log timing is involved.
        let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
        let mut writer = loop {
            match fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(writer) => break writer,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    assert!(!deadline.is_expired(), "Fontconfig never opened the FIFO");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("opening font configuration FIFO: {error}"),
            }
        };
        match action {
            PendingFontAction::LoseDisplay => {
                // Only this test's private compositor is terminated. A responsive
                // native loop must observe loss before a window even exists.
                drop(session);
                let result = run.join().unwrap();
                drop(writer);
                result
            }
            PendingFontAction::Complete => {
                let config = b"<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig><include>/etc/fonts/fonts.conf</include></fontconfig>";
                // Later font users may reopen the configuration. Replace the
                // path first; the evaluator retains its already-open FIFO read.
                let replacement = fifo.with_extension("conf");
                fs::write(&replacement, config).unwrap();
                fs::rename(&replacement, &fifo).unwrap();
                writer.write_all(config).unwrap();
                drop(writer);
                run.join().unwrap()
            }
        }
    });
    fs::remove_file(&fifo).unwrap();
    result
}

#[test]
// Prerequisites: requires a release binary and a native graphical session.
fn exit_during_lisp_startup_preserves_the_requested_status() {
    check_lisp_startup_exit_status(23);
}

#[test]
// Prerequisites: requires a release binary and a native graphical session.
fn successful_exit_during_lisp_startup_remains_successful() {
    check_lisp_startup_exit_status(0);
}

fn startup_backend() -> GuiBackend {
    if cfg!(target_os = "macos") {
        GuiBackend::Macos
    } else if cfg!(windows) {
        GuiBackend::Windows
    } else {
        GuiBackend::LinuxWayland
    }
}

fn check_lisp_startup_exit_status(status: i32) {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-startup-failure")
        .expect("create owned GUI scratch");
    let backend = startup_backend();
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            format!("startup-explicit-exit-{status}"),
            root.join("crates/neomacs-gui-tests/fixtures/startup-smoke.el"),
        ),
    )
    .with_program(binary)
    .with_args([
        "-Q".into(),
        "--eval".into(),
        format!("(kill-emacs {status})"),
    ]);
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(15)),
        )
        .unwrap();
    assert!(!result.timed_out, "{result:#?}");
    assert_eq!(result.exit_code, Some(status), "{result:#?}");
}

#[test]
// Prerequisites: requires a release binary and a native graphical session.
fn evaluator_image_failure_exits_instead_of_waiting_for_initial_window() {
    let root = neomacs_infra::crate_root!().join("../..");
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-startup-failure")
        .expect("create owned GUI scratch");
    let missing_image = artifacts.join("startup-failure-intentionally-missing.pdump");
    assert!(!missing_image.exists(), "test requires an absent image");
    let backend = startup_backend();
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "startup-image-failure",
            root.join("crates/neomacs-gui-tests/fixtures/desktop-font-startup.el"),
        ),
    )
    .with_program(binary)
    // Override the scenario argv: startup must fail before any Lisp fixture
    // or native window can be entered, and must retain the original error.
    .with_args([
        "-Q".to_owned(),
        "--dump-file".to_owned(),
        missing_image.display().to_string(),
    ]);
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(15)),
        )
        .unwrap();
    assert!(!result.timed_out, "{result:#?}");
    assert!(
        result.exit_code.is_some_and(|code| code != 0),
        "{result:#?}"
    );
    let stdout = fs::read_to_string(&result.artifacts.stdout).unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap();
    assert!(
        stdout.contains("final image should load") || stderr.contains("final image should load"),
        "original evaluator failure was lost: {stdout}\n{stderr}",
    );
}

#[cfg(target_os = "linux")]
#[test]
// Prerequisites: requires release binary/pdump, Fontconfig, and Weston.
fn empty_native_font_catalog_reports_startup_failure_without_a_window() {
    let root = neomacs_infra::crate_root!().join("../..");
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-startup-failure")
        .expect("create owned GUI scratch");
    let backend = GuiBackend::LinuxWayland;
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .unwrap();
    let binary = neomacs_test_env::neomacs_binary_path(&root);
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            "startup-no-fonts",
            root.join("crates/neomacs-gui-tests/fixtures/desktop-font-startup.el"),
        ),
    )
    .with_program(binary)
    .with_args(["-Q"])
    .with_env(
        "FONTCONFIG_FILE",
        root.join("crates/neomacs-gui-tests/fixtures/no-system-fonts.conf")
            .display()
            .to_string(),
    );
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(15)),
        )
        .unwrap();
    assert!(!result.timed_out, "{result:#?}");
    assert_eq!(result.exit_code, Some(1), "{result:#?}");
    let stdout = fs::read_to_string(&result.artifacts.stdout).unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap();
    assert!(
        stdout.contains("no usable initial GUI font was found")
            || stderr.contains("no usable initial GUI font was found"),
        "missing font-catalog diagnostic: {stdout}\n{stderr}",
    );
}

#[cfg(target_os = "linux")]
#[test]
fn pending_gpu_fault_driver_overrides_owned_xvfb_defaults_for_both_loader_variables() {
    let defaults = vec![
        ("DISPLAY".to_owned(), "127.0.0.1:123".to_owned()),
        (
            "VK_DRIVER_FILES".to_owned(),
            "/mesa/lvp_icd.x86_64.json".to_owned(),
        ),
        (
            "VK_ICD_FILENAMES".to_owned(),
            "/mesa/lvp_icd.x86_64.json".to_owned(),
        ),
    ];
    for override_files in [
        "/fixture/blocked.json",
        "/fixture/blocked.json:/mesa/lvp_icd.x86_64.json",
    ] {
        let mut command = std::process::Command::new("not-executed");
        apply_gpu_driver_environment(
            &mut command,
            &defaults,
            std::ffi::OsStr::new(override_files),
        );
        for key in ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"] {
            let actual = command.get_envs().find(|(name, _)| *name == key).unwrap().1;
            assert_eq!(actual, Some(std::ffi::OsStr::new(override_files)));
        }
        assert_eq!(
            command
                .get_envs()
                .find(|(name, _)| *name == "DISPLAY")
                .unwrap()
                .1,
            Some(std::ffi::OsStr::new("127.0.0.1:123")),
        );
    }
}
