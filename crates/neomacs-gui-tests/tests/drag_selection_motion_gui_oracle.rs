//! #852: a click-and-drag delivers pointer motion to Lisp the way GNU does,
//! GNU vs Neomacs on X11.
//!
//! GNU contract: `x_note_mouse_movement` (src/xterm.c:14740-14773) reports a
//! movement only when the pointer leaves the glyph it was last over
//! (`remember_mouse_glyph`, src/xdisp.c:2779, a 1x1 box when
//! `mouse-fine-grained-tracking` is non-nil), and `frame->mouse_moved` is a
//! flag, not a queue, so each read of input sees at most one movement. The
//! number of drag steps Lisp handles is therefore bounded by the glyph cells
//! the pointer crosses, however many motion events the display sends.
//!
//! The stimulus is the same for both editors: the fixture in
//! `wayland-drag-selection.el` (plain Lisp), a press, 300 `xdotool mousemove`
//! steps along a diagonal and a release, on an Xvfb display with the frame
//! focused. The row requires, for both editors, the handled drag steps to stay
//! within the glyph-cell changes along the path (the fixture computes them
//! with `posn-at-x-y`), and the final region to equal GNU's.
#![cfg(target_os = "linux")]
#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use neomacs_gui_tests::interaction::{
    DesktopDriver, DesktopPoint, DesktopRect, linux::LinuxSession,
};
use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, HangCap,
    ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

fn wait_for(path: &Path, cap: &HangCap, exited: &AtomicBool) -> bool {
    while !cap.is_expired() {
        if path.exists() {
            return true;
        }
        if exited.load(Ordering::Acquire) {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

fn xdotool_output(env: &[(String, String)], args: &[&str]) -> std::process::Output {
    Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .expect("xdotool on PATH (the CI ecosystem profile installs it)")
}

fn xdotool(env: &[(String, String)], args: &[&str]) -> String {
    let output = xdotool_output(env, args);
    assert!(
        output.status.success(),
        "xdotool {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Drive the drag once the fixture is ready: focus the editor's window, wait
/// for the editor to observe the pointer at `(120,40)`, press, sweep 300
/// `mousemove` steps in one `xdotool` invocation (avoiding 300 sequential
/// process spawns that starve the 30 s fixture cap under CPU saturation), and
/// release.
fn drive_drag(
    env: Vec<(String, String)>,
    artifacts: neomacs_test_env::TestScratchDir,
    exited: Arc<AtomicBool>,
) {
    let ready = artifacts.join("ready.json");
    let pointer = artifacts.join("pointer.json");
    let pressed = artifacts.join("pressed.json");
    let cap = HangCap::from_secs(30);
    assert!(
        wait_for(&ready, &cap, &exited),
        "the fixture never became ready"
    );
    let window = loop {
        assert!(
            !exited.load(Ordering::Acquire),
            "editor exited before window appeared"
        );
        let output = xdotool_output(&env, &["search", "--onlyvisible", "--name", "."]);
        let found = String::from_utf8_lossy(&output.stdout);
        if output.status.success()
            && let Some(id) = found.lines().last()
            && !id.is_empty()
        {
            break id.to_owned();
        }
        cap.assert_not_expired("no viewable window");
        thread::sleep(Duration::from_millis(10));
    };
    let dimensions: Value = serde_json::from_slice(&fs::read(&ready).unwrap()).unwrap();
    let mut desktop = LinuxSession::new(
        &env,
        &window,
        DesktopRect {
            x: 0.0,
            y: 0.0,
            width: dimensions["width"].as_f64().expect("frame width"),
            height: dimensions["height"].as_f64().expect("frame height"),
        },
        artifacts.join("unused-popup-trace"),
    )
    .expect("X11 window capture");
    xdotool(&env, &["windowfocus", "--sync", &window]);
    xdotool(
        &env,
        &[
            "mousemove",
            "--window",
            &window,
            "110",
            "40",
            "mousemove",
            "--window",
            &window,
            "120",
            "40",
        ],
    );
    assert!(
        wait_for(&pointer, &cap, &exited),
        "editor never observed pointer at drag start (120, 40)"
    );
    xdotool(&env, &["mousedown", "1"]);
    assert!(wait_for(&pressed, &cap, &exited), "the drag never started");
    // Sweep 300 steps in one `xdotool` process (avoiding 300 fork+execs that
    // starve the 30 s fixture cap under CPU saturation), paced at 4 ms per
    // step so both GNU and Neomacs receive a realistic stream of drag motions
    // across the 85 glyph cells rather than one coalesced burst.
    let mut sweep_args: Vec<String> = Vec::with_capacity(300 * 7);
    for i in 1..=300u32 {
        sweep_args.push("mousemove".to_owned());
        sweep_args.push("--window".to_owned());
        sweep_args.push(window.clone());
        sweep_args.push((120 + 500 * i / 300).to_string());
        sweep_args.push((40 + 500 * i / 300).to_string());
        sweep_args.push("sleep".to_owned());
        sweep_args.push("0.004".to_owned());
    }
    let sweep_refs: Vec<&str> = sweep_args.iter().map(String::as_str).collect();
    xdotool(&env, &sweep_refs);
    xdotool(&env, &["mouseup", "1"]);
    let paint_cap = HangCap::from_secs(30);
    let request = artifacts.join("paint-request.json");
    assert!(
        wait_for(&request, &paint_cap, &exited),
        "no final-state redisplay"
    );
    let boxes: Value = serde_json::from_slice(&fs::read(&request).unwrap()).unwrap();
    let samples = [
        ("cursor", [0xe6, 0x39, 0x46]),
        ("region_start", [0x39, 0x49, 0xab]),
        ("region_end", [0x39, 0x49, 0xab]),
        ("before_region", [0xff, 0xff, 0xff]),
        ("witness", [0x00, 0xc8, 0x5a]),
    ];
    let mut last_counts = Vec::new();
    while !paint_cap.is_expired() && !exited.load(Ordering::Acquire) {
        let capture = desktop
            .capture(&artifacts.join("final-paint.png"))
            .expect("capture the actual X11 window");
        last_counts = samples
            .iter()
            .map(|(name, color)| {
                let rect = boxes[name].as_array().expect("glyph rectangle");
                let coord = |i: usize| rect[i].as_u64().expect("pixel coordinate") as u32;
                let (x, y, width, height) = (coord(0), coord(1), coord(2), coord(3));
                assert!(width > 0 && height > 0, "{name}: empty glyph: {boxes}");
                let (left, top) = capture
                    .mapping
                    .pixel(DesktopPoint {
                        x: x as f64,
                        y: y as f64,
                    })
                    .expect("visible glyph top-left");
                let (right, bottom) = capture
                    .mapping
                    .pixel(DesktopPoint {
                        x: (x + width - 1) as f64,
                        y: (y + height - 1) as f64,
                    })
                    .expect("visible glyph bottom-right");
                let mut count = 0;
                for py in top..=bottom {
                    for px in left..=right {
                        if capture
                            .pixels
                            .get_pixel(px, py)
                            .0
                            .iter()
                            .zip(color)
                            .all(|(a, b)| a.abs_diff(*b) <= 3)
                        {
                            count += 1;
                        }
                    }
                }
                (*name, count)
            })
            .collect();
        if last_counts.iter().all(|(_, count)| *count >= 4) {
            fs::write(artifacts.join("paint-ack"), "painted\n").unwrap();
            return;
        }
    }
    panic!("final state never painted: boxes {boxes}, last color counts {last_counts:?}");
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    editor: &str,
) -> Value {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/wayland-drag-selection.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .unwrap();
    let ready = artifacts.join("ready.json");
    let pointer = artifacts.join("pointer.json");
    let pressed = artifacts.join("pressed.json");
    let out = artifacts.join("result.json");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("drag-selection-motion", &fixture),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env("NEOMACS_DRAG_TEST_READY", ready.to_string_lossy())
    .with_env("NEOMACS_DRAG_TEST_POINTER", pointer.to_string_lossy())
    .with_env("NEOMACS_DRAG_TEST_PRESSED", pressed.to_string_lossy())
    .with_env("NEOMACS_DRAG_TEST_OUT", out.to_string_lossy())
    .with_env(
        "NEOMACS_DRAG_TEST_PAINT_REQUEST",
        artifacts.join("paint-request.json").to_string_lossy(),
    )
    .with_env(
        "NEOMACS_DRAG_TEST_PAINT_ACK",
        artifacts.join("paint-ack").to_string_lossy(),
    )
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let exited = Arc::new(AtomicBool::new(false));
    let driver = thread::spawn({
        let env = session.env().to_vec();
        let artifacts = artifacts.clone();
        let exited = Arc::clone(&exited);
        move || drive_drag(env, artifacts, exited)
    });
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            // Explicit hang-avoidance cap only; the fixture exits after release.
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    exited.store(true, Ordering::Release);
    driver.join().expect("drag driver");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}\nstderr:\n{stderr}"
    );
    serde_json::from_slice(&fs::read(&out).expect("drag result")).unwrap()
}

#[test]
fn drag_motion_reaches_lisp_once_per_glyph_like_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let _artifacts = neomacs_test_env::TestScratchDir::new("gui-drag-selection-motion-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-drag_selection_motion_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(&root, &run_scratch_1, &oracle.executable_path(), "gnu");
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-drag_selection_motion_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(&root, &run_scratch_2, &neo, "neo");

    let bound = |result: &Value| {
        (
            result["move_count"].as_u64().expect("move_count"),
            result["cell_changes"].as_u64().expect("cell_changes"),
        )
    };
    let (gnu_moves, gnu_cells) = bound(&gnu);
    assert!(
        gnu_moves >= 1 && gnu_moves <= gnu_cells,
        "precondition: GNU handles at most one drag step per glyph cell: {gnu}"
    );
    let (neo_moves, neo_cells) = bound(&actual);
    assert!(
        neo_moves >= 1 && neo_moves <= neo_cells,
        "Neomacs handled {neo_moves} drag steps for {neo_cells} glyph-cell changes \
         (GNU {gnu_moves} for {gnu_cells}): {actual}"
    );
    for key in ["final_pt", "final_mk", "region_active"] {
        assert_eq!(actual[key], gnu[key], "{key}: gnu {gnu}\nneo {actual}");
    }
}

/// Motion inside the glyph last reported queues nothing in GNU
/// (`x_note_mouse_movement` returns false), so the wait never returns to
/// `read_char` and never redisplays for it. Redisplay attempts can follow
/// delivered steps, scrolling or timer work; the fixture's glyph-cell count
/// bounds the extra attempts through the final-state pre-hook. GNU `read_char`
/// (keyboard.c:2694-2724) skips intermediate redisplays while input is
/// pending, then redisplays when the queue drains.  Delivered motions are
/// an upper-bound contribution, not a lower bound.  Both editors must
/// naturally redisplay and paint the final selection after the last motion.
#[test]
fn drag_redisplays_only_for_delivered_steps_like_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let _artifacts = neomacs_test_env::TestScratchDir::new("gui-drag-selection-motion-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let run_scratch_3 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-drag_selection_motion_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_3.clone());
    let gnu = observe(&root, &run_scratch_3, &oracle.executable_path(), "gnu");
    let run_scratch_4 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-drag_selection_motion_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_4.clone());
    let actual = observe(&root, &run_scratch_4, &neo, "neo");

    let counts = |result: &Value| {
        (
            result["redisplay_count"].as_u64().expect("redisplay_count"),
            result["move_count"].as_u64().expect("move_count"),
            result["cell_changes"].as_u64().expect("cell_changes"),
        )
    };
    for (editor, result) in [("GNU", &gnu), ("Neomacs", &actual)] {
        let (redisplays, moves, cells) = counts(result);
        assert!(
            moves > 0 && redisplays > 0,
            "{editor}: no drag/redisplay: {result}"
        );
        assert!(
            redisplays <= moves + cells,
            "{editor}: redisplays exceed delivered steps plus glyph cells: {result}"
        );
        assert_eq!(
            result["final_redisplay"],
            serde_json::json!([
                result["final_pt"],
                result["final_mk"],
                result["region_active"],
                result["move_count"]
            ]),
            "{editor}: final selection did not reach redisplay after the last motion: {result}"
        );
        assert_eq!(result["region_active"], true, "{editor}: {result}");
        for (actual, expected) in [("final_pt", "expected_end"), ("final_mk", "expected_start")] {
            assert_eq!(result[actual], result[expected], "{editor}: {result}");
        }
    }
}
