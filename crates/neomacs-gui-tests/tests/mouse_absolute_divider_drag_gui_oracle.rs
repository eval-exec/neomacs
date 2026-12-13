#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! Issue #971 GNU oracle: `mouse-absolute-pixel-position` must follow the
//! host pointer so `mouse-drag-line` can resize windows by dragging a divider.
//!
//! Neomacs answered `(0 . 0)` from a stub for the `neo` toolkit arm of
//! `mouse-absolute-pixel-position` (lisp/frame.el:2375-2397).
//! `mouse-drag-line` measures growth from that function
//! (lisp/mouse.el:862-871, 908, 974), so a divider drag computed zero growth.
//!
//! GNU 31.1 reads the host pointer in display coordinates
//! (`x_query_pointer` on the root window, src/xfns.c:7205-7228;
//! `GetCursorPos`, src/w32fns.c:9697-9712).  Two rows are checked:
//! - `:abs`: after `(set-frame-position FRAME 120 90)` the host warps the
//!   pointer to screen point `(401, 301)`. Both editors must return that
//!   cons from `mouse-absolute-pixel-position` itself. Subtracting
//!   `native-edges` is not the check: Neomacs adds that origin and the
//!   old fixture subtracted it again.
//! - `:drag`: a real XTest drag of the right divider by 80 pixels grows the
//!   left window by 80 pixels rounded to whole columns (`mouse-drag-line` is
//!   charwise when `window-resize-pixelwise` is nil).  Absolute pixel widths
//!   are not compared because the two editors' default fonts differ.
//!
//! This is a real GNU-parity contract: it is not to be blessed from Neomacs,
//! weakened, or skipped.

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const FIXTURE: &str = "crates/neomacs-gui-tests/fixtures/mouse-absolute-divider-drag-gui-oracle.el";
const SCENARIO: &str = "mouse-absolute-divider-drag-oracle";
const READY_ENV: &str = "NEOMACS_MOUSE_ABS_READY";
const RESULT_ENV: &str = "NEOMACS_MOUSE_ABS_RESULT";
const WARP_ENV: &str = "NEOMACS_MOUSE_ABS_SCREEN_WARP";
const SCREEN_X: i64 = 401;
const SCREEN_Y: i64 = 301;
const DRAG_PX: i64 = 80;
const DRAG_STEPS: i64 = 8;

fn gnu_binary() -> PathBuf {
    neomacs_test_oracle::gnu::gnu_oracle().executable_path()
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn xdotool(env: &[(String, String)], args: &[&str]) -> Output {
    let output = Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .expect("xdotool must be installed for the X11 divider drag oracle");
    assert!(
        output.status.success(),
        "xdotool {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn xdotool_allow_failure(env: &[(String, String)], args: &[&str]) {
    let _ = Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output();
}

/// Pick the largest visible window.  On a bare Xvfb there is no window
/// manager, so the editor's own window is the meaningful one.
fn find_window(env: &[(String, String)]) -> Option<String> {
    let search = Command::new("xdotool")
        .args(["search", "--onlyvisible", "--name", ".*"])
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .ok()?;
    if !search.status.success() {
        return None;
    }
    let ids = String::from_utf8_lossy(&search.stdout);
    let mut best: Option<(u64, String)> = None;
    for id in ids.split_whitespace() {
        let Ok(output) = Command::new("xdotool")
            .args(["getwindowgeometry", "--shell", id])
            .envs(env.iter().map(|(key, value)| (key, value)))
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let geometry = String::from_utf8_lossy(&output.stdout);
        let dimension = |name: &str| {
            geometry
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        let (Some(width), Some(height)) = (dimension("WIDTH="), dimension("HEIGHT=")) else {
            continue;
        };
        if width < 200 || height < 100 {
            continue;
        }
        let area = width * height;
        if best.as_ref().is_none_or(|(best_area, _)| area > *best_area) {
            best = Some((area, id.to_string()));
        }
    }
    best.map(|(_, id)| id)
}

/// Parse the fixture's `(X . Y)` ready payload.
fn parse_point(label: &str, raw: &str) -> (i64, i64) {
    let inner = raw.trim().trim_start_matches('(').trim_end_matches(')');
    let mut parts = inner.split(" . ");
    let mut number = |field: &str| {
        parts
            .next()
            .and_then(|value| value.trim().parse::<i64>().ok())
            .unwrap_or_else(|| panic!("{label} ready {field} is not a number: {raw:?}"))
    };
    (number("x"), number("y"))
}

fn inject_divider_drag(env: &[(String, String)], ready: &Path, warped: &Path, label: &str) {
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(20));
    let payload = loop {
        if let Ok(text) = std::fs::read_to_string(ready)
            && text.trim().ends_with(')')
        {
            break text;
        }
        assert!(
            !deadline.is_expired(),
            "{label} divider fixture did not become ready"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let (x, y) = parse_point(label, &payload);
    let window = loop {
        if let Some(window) = find_window(env) {
            break window;
        }
        assert!(
            !deadline.is_expired(),
            "{label} did not map a visible window"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let window = window.as_str();
    xdotool_allow_failure(env, &["windowfocus", window]);
    xdotool_allow_failure(env, &["windowraise", window]);
    std::thread::sleep(Duration::from_millis(500));
    let (screen_x, screen_y) = (SCREEN_X.to_string(), SCREEN_Y.to_string());
    xdotool(env, &["mousemove", "--sync", &screen_x, &screen_y]);
    std::fs::write(warped, "1")
        .unwrap_or_else(|error| panic!("{label} could not publish the screen warp stamp: {error}"));
    // The fixture samples the absolute position on its next 50ms poll.
    // Leave that sample in place before the divider drag moves the pointer.
    std::thread::sleep(Duration::from_millis(400));
    let (sx, sy) = (x.to_string(), y.to_string());
    xdotool(env, &["mousemove", "--sync", &sx, &sy]);
    std::thread::sleep(Duration::from_millis(200));
    xdotool(env, &["mousedown", "1"]);
    std::thread::sleep(Duration::from_millis(200));
    for step in 1..=DRAG_STEPS {
        let nx = (x + DRAG_PX * step / DRAG_STEPS).to_string();
        xdotool(env, &["mousemove", "--sync", &nx, &sy]);
        std::thread::sleep(Duration::from_millis(60));
    }
    std::thread::sleep(Duration::from_millis(200));
    xdotool(env, &["mouseup", "1"]);
}

#[derive(Debug)]
struct OracleRows {
    absolute: String,
    drag_command: String,
    growth_px: i64,
    column_px: i64,
}

impl OracleRows {
    fn parse(label: &str, raw: &str) -> Self {
        let lines: Vec<&str> = raw.lines().filter(|line| !line.trim().is_empty()).collect();
        assert_eq!(
            lines.len(),
            2,
            "{label} did not record the absolute row and the drag row: {raw:?}"
        );
        let absolute = lines[0]
            .trim()
            .strip_prefix("(:abs ")
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or_else(|| panic!("{label} absolute row is malformed: {:?}", lines[0]))
            .to_string();
        let tokens: Vec<&str> = lines[1]
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .split_whitespace()
            .collect();
        assert_eq!(
            tokens.len(),
            6,
            "{label} drag row is malformed: {:?}",
            lines[1]
        );
        let number = |index: usize, field: &str| {
            tokens[index]
                .parse::<i64>()
                .unwrap_or_else(|_| panic!("{label} {field} is not a number: {:?}", lines[1]))
        };
        Self {
            absolute,
            drag_command: tokens[1].to_string(),
            growth_px: number(3, "growth"),
            column_px: number(5, "column width"),
        }
    }

    /// The GNU contract for one 80-pixel divider drag: the command is
    /// `mouse-drag-vertical-line` and the left window grows by the drag
    /// distance rounded to whole columns.
    fn assert_gnu_drag(&self, label: &str, raw: &str) {
        assert_eq!(
            self.drag_command, "mouse-drag-vertical-line",
            "{label} did not run the divider drag command: {raw}"
        );
        assert!(
            self.column_px > 0 && self.growth_px % self.column_px == 0,
            "{label} charwise drag must grow by whole columns: {raw}"
        );
        assert!(
            (self.growth_px - DRAG_PX).abs() <= self.column_px,
            "{label} left window must grow by the {DRAG_PX}px drag distance \
             within one column (mouse-drag-line, lisp/mouse.el:974): {raw}"
        );
    }
}

#[test]
// Prerequisites: requires GNU GUI Emacs, Xvfb, and xdotool.
fn mouse_absolute_pixel_position_drives_divider_drag_like_gnu() {
    let root = neomacs_infra::crate_root!().join("../..");
    let backend = GuiBackend::LinuxX11;
    let artifact_root =
        neomacs_test_env::TestScratchDir::new("gui-mouse-absolute-divider-drag-gui-oracle")
            .expect("create owned GUI scratch");
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifact_root)
        .expect("Xvfb display session should start");

    let scenario = GuiScenario::new(SCENARIO, root.join(FIXTURE));
    let artifacts = GuiArtifactSet::new(&artifact_root, backend, SCENARIO);
    // Literal children stay inside the scratch root. A `format!` name is not a
    // proved relative component, so the scratch guard would treat the path as
    // unowned. The directory name already isolates this scenario.
    let gnu_ready = artifact_root.join("gnu.ready");
    let gnu_result = artifact_root.join("gnu-result.el");
    let gnu_warp = artifact_root.join("gnu.screen-warp");
    let neo_ready = artifact_root.join("neomacs.ready");
    let neo_result = artifact_root.join("neomacs-result.el");
    let neo_warp = artifact_root.join("neomacs.screen-warp");
    for path in [
        &gnu_ready,
        &gnu_result,
        &gnu_warp,
        &neo_ready,
        &neo_result,
        &neo_warp,
    ] {
        let _ = std::fs::remove_file(path);
    }

    let mut gnu_env = vec![
        (READY_ENV.to_string(), gnu_ready.display().to_string()),
        (RESULT_ENV.to_string(), gnu_result.display().to_string()),
        (WARP_ENV.to_string(), gnu_warp.display().to_string()),
        ("GDK_BACKEND".to_string(), "x11".to_string()),
    ];
    gnu_env.extend(session.env().iter().cloned());
    let gnu_command = CommandSpec {
        program: gnu_binary(),
        args: vec![
            "-Q".to_string(),
            "-l".to_string(),
            root.join(FIXTURE).display().to_string(),
        ],
        env: gnu_env,
    };
    let gnu_input_env = session.env().to_vec();
    let mut runner = ProcessGuiCommandRunner;
    // `thread::scope` joins before `artifact_root` drops, and the injector
    // borrows that owner's paths. A `'static` `thread::spawn` moves those
    // paths out of the guard's view.
    let gnu_output = std::thread::scope(|scope| {
        scope.spawn(|| inject_divider_drag(&gnu_input_env, &gnu_ready, &gnu_warp, "GNU"));
        runner
            .run(
                &gnu_command,
                &artifacts,
                &GuiRunOptions::with_timeout(Duration::from_secs(40)),
            )
            .expect("GNU divider drag oracle should run")
    });
    assert_eq!(
        gnu_output.exit_code,
        Some(0),
        "GNU divider drag oracle failed; stderr:\n{}\nresult:\n{}",
        gnu_output.stderr,
        std::fs::read_to_string(&gnu_result)
            .unwrap_or_else(|error| format!("<no result: {error}>"))
    );

    let binary = neomacs_binary(&root);
    assert!(
        binary.exists(),
        "build {binary:?} before running the GUI divider drag oracle"
    );
    let mut plan = GuiTestPlan::new(backend, &root, &artifact_root, scenario)
        .with_program(binary)
        .with_env(READY_ENV, neo_ready.display().to_string())
        .with_env(RESULT_ENV, neo_result.display().to_string())
        .with_env(WARP_ENV, neo_warp.display().to_string())
        .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let neo_input_env = session.env().to_vec();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| inject_divider_drag(&neo_input_env, &neo_ready, &neo_warp, "Neomacs"));
        plan.run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(40)),
        )
        .expect("Neomacs divider drag oracle should run")
    });
    assert_eq!(
        result.exit_code,
        Some(0),
        "Neomacs divider drag oracle failed; stderr:\n{}",
        std::fs::read_to_string(&result.artifacts.stderr)
            .unwrap_or_else(|_| "<missing stderr>".to_string())
    );

    let gnu_raw = std::fs::read_to_string(&gnu_result)
        .unwrap_or_else(|error| panic!("GNU did not write {gnu_result:?}: {error}"));
    let neo_raw = std::fs::read_to_string(&neo_result)
        .unwrap_or_else(|error| panic!("Neomacs did not write {neo_result:?}: {error}"));

    let gnu = OracleRows::parse("GNU", &gnu_raw);
    let neo = OracleRows::parse("Neomacs", &neo_raw);
    let screen = format!("({SCREEN_X} . {SCREEN_Y})");
    assert_eq!(
        gnu.absolute, screen,
        "GNU absolute pointer must be the screen warp point: {gnu_raw}"
    );
    assert_eq!(
        neo.absolute, gnu.absolute,
        "mouse-absolute-pixel-position diverged from GNU after a screen warp\n\
         GNU:\n{gnu_raw}\nNeomacs:\n{neo_raw}"
    );
    gnu.assert_gnu_drag("GNU", &gnu_raw);
    neo.assert_gnu_drag("Neomacs", &neo_raw);
    if gnu.column_px == neo.column_px {
        assert_eq!(
            neo.growth_px, gnu.growth_px,
            "divider growth diverged from GNU\nGNU:\n{gnu_raw}\nNeomacs:\n{neo_raw}"
        );
    }
}
