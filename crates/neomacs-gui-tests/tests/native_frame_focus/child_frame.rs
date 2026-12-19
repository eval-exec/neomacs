//! Issue #1123: `select-frame-set-input-focus` on a child frame must route real
//! keyboard input (`q`, `C-g`) to the child frame and revert focus to the
//! parent frame when the child frame is deleted.
//!
//! Run against Neomacs:
//! `NEOMACS_GUI_TEST_BACKEND=x11 cargo nextest run -p neomacs-gui-tests --test native_frame_focus -E 'test(child_frame)'`
//! Run against GNU Emacs 31.1 oracle:
//! `NEOMACS_GUI_TEST_BACKEND=x11 NEOMACS_GUI_TEST_BINARY=$PWD/tmp/gnu-emacs-oracle/bin/emacs cargo nextest run -p neomacs-gui-tests --test native_frame_focus -E 'test(child_frame)'`

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;

use super::{
    focus_window, format_run_diagnostics, type_text, wait_for_window, wait_for_x11, xdotool,
};

#[test]
fn child_frame_select_frame_set_input_focus_routes_q_and_ctrl_g() {
    match std::env::var("NEOMACS_GUI_TEST_BACKEND").ok().as_deref() {
        None | Some("x11" | "linux-x11") => {}
        Some("wayland" | "linux-wayland" | "macos" | "windows") => {
            eprintln!("child frame X11 focus test requires NEOMACS_GUI_TEST_BACKEND=x11");
            return;
        }
        Some(other) => panic!("unsupported NEOMACS_GUI_TEST_BACKEND={other:?}"),
    }

    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-child-frame-focus")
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
            "child-frame-focus",
            root.join("crates/neomacs-gui-tests/fixtures/child-frame-focus.el"),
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
        let observation =
            exercise_child_frame_focus(&artifacts, session.env(), || run.is_finished());
        let _ = fs::write(artifacts.join("stop"), "stop");
        (run.join().expect("GUI runner thread"), observation)
    });
    let run = run.expect("child frame focus GUI artifacts");
    assert!(
        observation.is_ok(),
        "{observation:?}; artifacts: {}\n{}",
        artifacts.display(),
        format_run_diagnostics(&run, None)
    );
    assert!(!run.timed_out, "{run:#?}");
    assert_eq!(run.exit_code, Some(0), "{run:#?}");
}

fn exercise_child_frame_focus(
    artifacts: &Path,
    env: &[(String, String)],
    finished: impl Fn() -> bool,
) -> Result<(), String> {
    let ready = wait_until(
        artifacts,
        "ready",
        Duration::from_secs(25),
        &finished,
        |state| state["stage"] == "ready",
    )?;
    let pid = ready["pid"]
        .as_u64()
        .ok_or("fixture did not report its PID")?
        .to_string();
    let primary = wait_for_window(env, &pid, None, &finished)?;
    focus_window(env, &primary)?;

    // Sanity check: parent receives normal typing before any child frame exists.
    type_text(env, "a")?;
    wait_until(
        artifacts,
        "parent-initial",
        Duration::from_secs(12),
        &finished,
        |state| state["parent_text"] == "a",
    )?;

    // 1. Focusable child frame (`no-accept-focus = nil`): `q` must fire in the
    //    child buffer and close the child frame without inserting `q` into parent.
    fs::write(artifacts.join("open-focusable"), "1").map_err(|e| e.to_string())?;
    wait_until(
        artifacts,
        "focusable-open",
        Duration::from_secs(12),
        &finished,
        |state| {
            state["stage"] == "focusable-open"
                && state["child_live"] == Value::Bool(true)
                && state["selected_is_child"] == Value::Bool(true)
        },
    )?;
    // Give the render thread a moment to process `FocusWindow` before sending XTEST key.
    thread::sleep(Duration::from_millis(100));
    xdotool(env, &["key", "--clearmodifiers", "q"])?;
    let after_q = wait_until(
        artifacts,
        "after-focusable-q",
        Duration::from_secs(12),
        &finished,
        |state| {
            state["child_live"] == Value::Bool(false)
                && state["child_events"]
                    .as_array()
                    .is_some_and(|events| events.len() == 1)
        },
    )?;
    assert_eq!(
        after_q["child_events"][0],
        Value::String("focusable:q: *cf-child-focusable*".into()),
        "q must fire in the focusable child buffer: {after_q}"
    );
    assert_eq!(
        after_q["parent_text"], "a",
        "q must not leak into parent buffer: {after_q}"
    );

    // 2. Explicit `select-frame-set-input-focus` on a `(no-accept-focus . t)`
    //    child frame must still route `C-g` to the child frame (GNU Emacs 31.1
    //    `x_focus_frame` contract).
    fs::write(artifacts.join("open-no-accept"), "1").map_err(|e| e.to_string())?;
    wait_until(
        artifacts,
        "no-accept-open",
        Duration::from_secs(12),
        &finished,
        |state| {
            state["stage"] == "no-accept-open"
                && state["child_live"] == Value::Bool(true)
                && state["selected_is_child"] == Value::Bool(true)
        },
    )?;
    thread::sleep(Duration::from_millis(100));
    xdotool(env, &["key", "--clearmodifiers", "ctrl+g"])?;
    let after_cg = wait_until(
        artifacts,
        "after-no-accept-ctrl-g",
        Duration::from_secs(12),
        &finished,
        |state| {
            state["child_live"] == Value::Bool(false)
                && state["child_events"]
                    .as_array()
                    .is_some_and(|events| events.len() == 2)
        },
    )?;
    assert_eq!(
        after_cg["child_events"][1],
        Value::String("no-accept:C-g: *cf-child-no-accept*".into()),
        "C-g must fire in the explicitly focused no-accept-focus child buffer: {after_cg}"
    );

    // 3. After child deletion, focus must revert cleanly to the parent frame.
    thread::sleep(Duration::from_millis(100));
    type_text(env, "b")?;
    wait_until(
        artifacts,
        "parent-after-delete",
        Duration::from_secs(12),
        &finished,
        |state| state["parent_text"] == "ab",
    )?;
    Ok(())
}

fn wait_until(
    artifacts: &Path,
    stage: &str,
    timeout: Duration,
    finished: &impl Fn() -> bool,
    predicate: impl Fn(&Value) -> bool,
) -> Result<Value, String> {
    let deadline = neomacs_gui_tests::HangCap::new(timeout);
    let mut last = Value::Null;
    loop {
        if let Ok(bytes) = fs::read(artifacts.join("state.json"))
            && let Ok(state) = serde_json::from_slice::<Value>(&bytes)
        {
            if predicate(&state) {
                return Ok(state);
            }
            last = state;
        }
        if finished() || deadline.is_expired() {
            return Err(format!("{stage}: timed out; last state {last}"));
        }
        thread::sleep(Duration::from_millis(20));
    }
}
