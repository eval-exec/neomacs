//! Issue #395: native focus must determine where real keyboard input lands.
//!
//! Run against a fresh release runtime:
//! `NEOMACS_GUI_TEST_BACKEND=x11 cargo nextest run -p neomacs-gui-tests --test native_frame_focus`
//! `NEOMACS_GUI_TEST_BINARY` can also point to GNU Emacs for the same X11 scenario.

#![cfg(target_os = "linux")]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn native_x11_focus_routes_typing_to_the_focused_frame() {
    match std::env::var("NEOMACS_GUI_TEST_BACKEND").ok().as_deref() {
        None | Some("x11" | "linux-x11") => {}
        Some("wayland" | "linux-wayland" | "macos" | "windows") => {
            eprintln!("native focus test requires NEOMACS_GUI_TEST_BACKEND=x11");
            return;
        }
        Some(other) => panic!("unsupported NEOMACS_GUI_TEST_BACKEND={other:?}"),
    }
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-native-frame-focus")
        .expect("create owned GUI scratch");
    let session = DisplayHarness::Xvfb
        .start_session(&artifacts)
        .expect("isolated headless X11 display");
    wait_for_x11(session.env()).expect("X11 client connection");
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        &root,
        &artifacts,
        GuiScenario::new(
            "native-frame-focus",
            root.join("crates/neomacs-gui-tests/fixtures/native-frame-focus.el"),
        ),
    )
    .with_program(binary)
    .with_env("NEOMACS_GUI_FOCUS_CONTROL", artifacts.display().to_string());
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }

    let (run, observation) = thread::scope(|scope| {
        let run = scope.spawn(|| {
            plan.run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(45)),
            )
        });
        let observation = exercise_native_input(&artifacts, session.env(), || run.is_finished());
        // Let the fixture capture its final display even when the behavioral
        // assertion fails. The process runner also enforces a hard deadline.
        fs::write(artifacts.join("stop"), "stop").expect("stop focus fixture");
        (run.join().expect("GUI runner thread"), observation)
    });
    let run = run.expect("focus test GUI artifacts");
    assert!(
        observation.is_ok(),
        "{observation:?}; artifacts: {}\n{}",
        artifacts.display(),
        format_run_diagnostics(&run, None)
    );
    assert!(!run.timed_out, "{run:#?}");
    assert_eq!(run.exit_code, Some(0), "{run:#?}");
}

fn format_run_diagnostics(
    run: &neomacs_gui_tests::GuiRunResult,
    extra_logs: Option<&[(&str, &Path)]>,
) -> String {
    let tail = |path: &Path| -> String {
        match fs::read_to_string(path) {
            Ok(text) => {
                let lines: Vec<&str> = text.lines().collect();
                let start = lines.len().saturating_sub(30);
                lines[start..].join("\n")
            }
            Err(err) => format!("<unreadable {}: {err}>", path.display()),
        }
    };
    let mut out = format!(
        "run: exit_code={:?} timed_out={} status={:?}\n--- stderr tail ---\n{}\n--- stdout tail ---\n{}",
        run.exit_code,
        run.timed_out,
        run.status,
        tail(&run.artifacts.stderr),
        tail(&run.artifacts.stdout),
    );
    if let Some(logs) = extra_logs {
        for (label, path) in logs {
            out.push_str(&format!("\n--- {label} tail ---\n{}", tail(path)));
        }
    }
    out
}

fn exercise_native_input(
    artifacts: &Path,
    env: &[(String, String)],
    finished: impl Fn() -> bool,
) -> Result<(), String> {
    let ready = wait_for_state(artifacts, "ready", 0, &finished)?;
    let pid = ready["pid"]
        .as_u64()
        .ok_or("fixture did not report its PID")?
        .to_string();
    let primary = wait_for_window(env, &pid, None, &finished)?;
    focus_window(env, &primary)?;
    type_text(env, "p")?;
    expect_buffers(artifacts, "initial", "p", "", &finished)?;

    // Use XTEST, not `key --window`: winit ignores XSendEvent-style keys.
    xdotool(env, &["key", "--clearmodifiers", "ctrl+x", "5", "2"])?;
    let secondary = wait_for_window(env, &pid, Some(&primary), &finished)?;
    // Xvfb has no window manager to activate a new window for us. Set and
    // verify actual X input focus without selecting any Lisp frame.
    focus_window(env, &secondary)?;
    type_text(env, "n")?;
    expect_buffers(artifacts, "new-frame", "p", "n", &finished)?;

    focus_window(env, &primary)?;
    type_text(env, "aa")?;
    expect_buffers(artifacts, "focus-primary", "paa", "n", &finished)?;

    focus_window(env, &secondary)?;
    type_text(env, "bb")?;
    expect_buffers(artifacts, "focus-secondary", "paa", "nbb", &finished)?;

    // A held key is keyboard state, not a new press in the next frame.
    // winit replays it as synthetic input on focus gain. GNU Emacs does not
    // insert that replay. Keep this deterministic instead of racing a press
    // against FocusIn and hoping to observe duplicate input.
    focus_window(env, &primary)?;
    xdotool(env, &["keydown", "c"])?;
    expect_buffers(artifacts, "held-key", "paac", "nbb", &finished)?;
    let result = (|| {
        focus_window(env, &secondary)?;
        type_text(env, "d")?;
        expect_buffers(artifacts, "focus-held-key", "paac", "nbbd", &finished)
    })();
    let release = xdotool(env, &["keyup", "c"]);
    result?;
    release?;
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn expect_buffers(
    artifacts: &Path,
    stage: &str,
    primary: &str,
    secondary: &str,
    finished: &impl Fn() -> bool,
) -> Result<(), String> {
    let state = wait_for_state(artifacts, stage, primary.len() + secondary.len(), finished)?;
    fs::write(
        artifacts.join(
            ::neomacs_test_env::RelativeTestPath::new(format!("{stage}.json"))
                .expect("relative test fixture path"),
        ),
        serde_json::to_string_pretty(&state).unwrap(),
    )
    .map_err(|error| error.to_string())?;
    if state["primary"] != primary || state["secondary"] != secondary {
        return Err(format!(
            "{stage}: native keys went to the wrong buffer; expected primary={primary:?}, \
             secondary={secondary:?}; observed {state}"
        ));
    }
    Ok(())
}

fn wait_for_state(
    artifacts: &Path,
    stage: &str,
    text_bytes: usize,
    finished: &impl Fn() -> bool,
) -> Result<Value, String> {
    // Initial cold boot ("ready") waits for process launch, Xvfb/Vulkan/XIM
    // initialization, and the fixture's startup timer under parallel CI load;
    // `finished()` exits immediately if the editor crashes.
    let timeout = if stage == "ready" {
        Duration::from_secs(25)
    } else {
        Duration::from_secs(12)
    };
    let deadline = neomacs_gui_tests::HangCap::new(timeout);
    let mut last = Value::Null;
    loop {
        if let Ok(bytes) = fs::read(artifacts.join("state.json"))
            && let Ok(state) = serde_json::from_slice::<Value>(&bytes)
        {
            let received = state["primary"].as_str().map(str::len).unwrap_or(0)
                + state["secondary"].as_str().map(str::len).unwrap_or(0);
            if received >= text_bytes {
                return Ok(state);
            }
            last = state;
        }
        if finished() || deadline.is_expired() {
            return Err(format!(
                "{stage}: timed out waiting for input; last state {last}"
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_window(
    env: &[(String, String)],
    pid: &str,
    exclude: Option<&str>,
    finished: &impl Fn() -> bool,
) -> Result<String, String> {
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(12));
    loop {
        if let Ok(windows) = xdotool(env, &["search", "--onlyvisible", "--pid", pid])
            && let Some(window) = windows.lines().find(|window| Some(*window) != exclude)
        {
            return Ok(window.to_owned());
        }
        if finished() || deadline.is_expired() {
            return Err(format!(
                "native window for PID {pid} excluding {exclude:?} did not appear"
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_x11(env: &[(String, String)]) -> Result<(), String> {
    // Listening on TCP precedes accepting authenticated X11 clients.
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(5));
    loop {
        match xdotool(env, &["getdisplaygeometry"]) {
            Ok(_) => return Ok(()),
            Err(error) if deadline.is_expired() => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn focus_window(env: &[(String, String)], window: &str) -> Result<(), String> {
    xdotool(env, &["windowfocus", window])?;
    let focused = xdotool(env, &["getwindowfocus"])?;
    if focused.trim() != window {
        return Err(format!("X11 focused {}, expected {window}", focused.trim()));
    }
    eprintln!("Verified native X11 keyboard focus: window {window}");
    Ok(())
}

fn type_text(env: &[(String, String)], text: &str) -> Result<(), String> {
    xdotool(env, &["type", "--clearmodifiers", "--delay", "20", text]).map(|_| ())
}

fn xdotool(env: &[(String, String)], args: &[&str]) -> Result<String, String> {
    let output = Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .map_err(|error| format!("xdotool {args:?}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "xdotool {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[path = "native_frame_focus/ime.rs"]
mod ime;

#[path = "native_frame_focus/wayland.rs"]
mod wayland;
