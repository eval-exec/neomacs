#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! M-CTXMENU: right-click popup menus must appear, on GNU's terms.
//!
//! GNU contract (source, emacs-31.1 a360712c):
//! - A mouse key bound to a menu keymap pops the menu from `read_char'
//!   itself: `read_char_x_menu_prompt' (src/keyboard.c:10094) fires when
//!   the previous event was a mouse event and the pending map is a
//!   keymap (call site src/keyboard.c:2921), so the DOWN click opens the
//!   menu at the pointer.  `context-menu-entry' (lisp/mouse.el:689-703)
//!   is this shape, and `C-down-mouse-3' (mouse.el:3805) likewise.
//! - `x-popup-menu' displays old-fashioned list menus
//!   (src/menu.c:1352-1364, `list_of_panes') and lists of keymaps
//!   (src/menu.c:1318-1345, `keymap_panes'), not just single keymaps.
//!   `mouse-buffer-menu', flyspell-emacs-popup, and other list-form
//!   callers rely on it.
//!
//! The same X11 input sequence is injected into GNU Emacs and Neomacs on
//! one Xvfb display; each editor is checked against the contract.  The
//! "menu appeared" oracle is a screenshot diff, so the assertion does
//! not depend on either editor's menu implementation details.

use neomacs_gui_tests::{
    CommandSpec, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions,
    ProcessGuiCommandRunner,
};
#[path = "native_menus/popup_trace.rs"]
#[allow(unused_imports)]
mod popup_trace;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const FIXTURE: &str = "crates/neomacs-gui-tests/fixtures/ctxmenu-popup.el";
const SCENARIO: &str = "ctxmenu-popup-oracle";
const READY_ENV: &str = "NEOMACS_CTXMENU_READY";
const RESULT_ENV: &str = "NEOMACS_CTXMENU_RESULT";
const STOP_ENV: &str = "NEOMACS_CTXMENU_STOP";
const SPLIT_EDGES_ENV: &str = "NEOMACS_CTXMENU_SPLIT_EDGES";

fn gnu_binary() -> PathBuf {
    neomacs_test_oracle::gnu::gnu_oracle().executable_path()
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn xdotool(env: &[(String, String)], args: &[&str]) {
    let output = Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .expect("xdotool must be installed for the context menu oracle");
    assert!(
        output.status.success(),
        "xdotool {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn xdotool_allow_failure(env: &[(String, String)], args: &[&str]) {
    let _ = Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output();
}

/// Pick the largest visible top-level child of the X11 root window.
/// Using `xwininfo -root -children` instead of `xdotool search --name ".*"`
/// guarantees the root window itself is never selected on a bare Xvfb.
fn find_window(env: &[(String, String)]) -> Option<String> {
    xwininfo_visible_top_level(env)
        .into_iter()
        .filter(|info| info.width >= 200 && info.height >= 100)
        .max_by_key(|info| u64::from(info.width) * u64::from(info.height))
        .map(|info| info.id.to_string())
}

fn capture(env: &[(String, String)], artifacts: &Path, name: &str) -> image::RgbImage {
    let path = artifacts.join(format!("{name}.png"));
    let output = Command::new("import")
        .args(["-window", "root"])
        .arg(&path)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "screenshot {name} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    image::open(&path).unwrap().to_rgb8()
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// The bounding box of pixels that changed more than the tolerance, over
/// the whole screen: whatever menu or window appeared.
fn changed_rect(before: &image::RgbImage, after: &image::RgbImage) -> Option<Rect> {
    let (width, height) = (before.width(), before.height());
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for y in 0..height {
        for x in 0..width {
            if before
                .get_pixel(x, y)
                .0
                .iter()
                .zip(after.get_pixel(x, y).0)
                .any(|(a, b)| a.abs_diff(b) > 8)
            {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
    }
    (right > left && bottom > top).then(|| Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// Per-editor selection clicks, as offsets from the pointer that opened the
/// menu.  GTK (GNU) and the neomacs popup draw different row heights, so the
/// first selectable row sits at a different distance under each.
#[derive(Clone, Copy)]
struct SelectOffsets {
    case1: (i32, i32),
    case2: (i32, i32),
    case2b: (i32, i32),
}

const GNU_SELECTS: SelectOffsets = SelectOffsets {
    case1: (70, 45),
    case2: (70, 55),
    case2b: (70, 48),
};

const NEO_SELECTS: SelectOffsets = SelectOffsets {
    // Popup top-left anchors at the opening click (#986): 24px rows. Case 1
    // (and split-window case 4) is title 0-24, item 24-48; case 2 adds the
    // pane-label row (item 48-72); case 2b's first pane item is row 24-48
    // (the separator comes after it).
    case1: (40, 36),
    case2: (40, 60),
    case2b: (40, 36),
};

/// How the test reads the newly opened native popup's frame-relative top-left.
enum PopupOriginSource {
    /// X11 (GNU GTK3 and Neomacs X11): diff `xwininfo -root -children` around
    /// the click and subtract the editor frame's root origin.
    X11,
    /// Wayland (Neomacs under Weston): read `xdg_popup .configure(x, y, ...)`
    /// from `WAYLAND_DEBUG=1` output.
    Wayland(PathBuf),
}

#[derive(Clone, Copy, Debug)]
struct CaseObservation {
    click: (i32, i32),
    changed: Option<Rect>,
    popup_origin: Option<(i32, i32)>,
}

#[derive(Clone, Copy, Debug)]
struct RunObservations {
    case1: CaseObservation,
    case2: CaseObservation,
    case2b: CaseObservation,
    case3: CaseObservation,
    case4_split_text: CaseObservation,
    case5_split_header: CaseObservation,
}

fn parse_xid(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u64>().ok()
    }
}

#[derive(Clone, Copy, Debug)]
struct X11WindowInfo {
    id: u64,
    abs_x: i32,
    abs_y: i32,
    width: u32,
    height: u32,
    viewable: bool,
}

fn xwininfo_query(env: &[(String, String)], window_id: &str) -> Option<X11WindowInfo> {
    let id = parse_xid(window_id)?;
    let output = Command::new("xwininfo")
        .args(["-id", window_id])
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let parse_i32 = |prefix: &str| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(prefix))
            .and_then(|value| value.trim().parse::<i32>().ok())
    };
    let parse_u32 = |prefix: &str| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(prefix))
            .and_then(|value| value.trim().parse::<u32>().ok())
    };
    let viewable = text
        .lines()
        .any(|line| line.trim() == "Map State: IsViewable");
    Some(X11WindowInfo {
        id,
        abs_x: parse_i32("Absolute upper-left X:")?,
        abs_y: parse_i32("Absolute upper-left Y:")?,
        width: parse_u32("Width:")?,
        height: parse_u32("Height:")?,
        viewable,
    })
}

fn xwininfo_visible_top_level(env: &[(String, String)]) -> Vec<X11WindowInfo> {
    let output = Command::new("xwininfo")
        .args(["-root", "-children"])
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .expect("xwininfo must be installed for the context menu oracle");
    assert!(
        output.status.success(),
        "xwininfo -root -children failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            trimmed
                .starts_with("0x")
                .then(|| trimmed.split_whitespace().next())
                .flatten()
        })
        .filter_map(|id| xwininfo_query(env, id))
        .filter(|info| info.viewable && info.width > 10 && info.height > 10)
        .collect()
}

fn parse_split_edges(path: &Path) -> [i32; 8] {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read split edges {path:?}: {err}"));
    let nums: Vec<i32> = text
        .split_whitespace()
        .map(|tok| tok.parse::<i32>().expect("integer pixel edge"))
        .collect();
    assert_eq!(
        nums.len(),
        8,
        "expected 8 split edge integers, got {text:?}"
    );
    nums.try_into().unwrap()
}

/// Inject the repro sequence once the fixture signals readiness: right
/// click on a keymap binding, two list-form popups, the armed
/// `context-menu-mode' right click, then split-window bottom-right text and
/// header-line clicks (#986).  Each menu is located both by screenshot diff
/// and by its native popup window / xdg_popup origin in frame pixels.
fn inject_sequence(
    env: &[(String, String)],
    ready: &Path,
    split_edges: &Path,
    artifacts: &Path,
    stop: &Path,
    label: &str,
    selects: SelectOffsets,
    origin_source: PopupOriginSource,
) -> RunObservations {
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(20));
    while !ready.exists() {
        assert!(
            !deadline.is_expired(),
            "{label} fixture did not become ready"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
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
    std::thread::sleep(Duration::from_millis(800));
    let frame_info = xwininfo_query(env, window);
    let frame_xid = frame_info.map(|info| info.id);
    let frame_origin = frame_info
        .map(|info| (info.abs_x, info.abs_y))
        .unwrap_or((0, 0));
    let observations = artifacts.to_path_buf();
    let open_select_and_close = |case: &str,
                                 before: &image::RgbImage,
                                 x: i32,
                                 y: i32,
                                 button: &str,
                                 select: Option<(i32, i32)>|
     -> CaseObservation {
        let x11_before: Vec<u64> = match &origin_source {
            PopupOriginSource::X11 => xwininfo_visible_top_level(env)
                .into_iter()
                .map(|info| info.id)
                .collect(),
            PopupOriginSource::Wayland(_) => Vec::new(),
        };
        let wayland_before = match &origin_source {
            PopupOriginSource::Wayland(path) => std::fs::read_to_string(path)
                .ok()
                .map(|log| popup_trace::configured(&log).len())
                .unwrap_or(0),
            PopupOriginSource::X11 => 0,
        };
        xdotool(
            env,
            &[
                "mousemove",
                "--window",
                window,
                &x.to_string(),
                &y.to_string(),
            ],
        );
        xdotool(env, &["click", button]);
        std::thread::sleep(Duration::from_millis(700));
        let shot = capture(env, &observations, case);
        let rect = changed_rect(before, &shot);
        let popup_origin = match &origin_source {
            PopupOriginSource::X11 => xwininfo_visible_top_level(env)
                .into_iter()
                .find(|info| Some(info.id) != frame_xid && !x11_before.contains(&info.id))
                .map(|info| (info.abs_x - frame_origin.0, info.abs_y - frame_origin.1)),
            PopupOriginSource::Wayland(path) => {
                std::fs::read_to_string(path).ok().and_then(|log| {
                    popup_trace::configured(&log)
                        .get(wayland_before)
                        .map(|r| (r.x, r.y))
                })
            }
        };
        if rect.is_some() {
            if let Some((dx, dy)) = select {
                xdotool(
                    env,
                    &[
                        "mousemove",
                        "--window",
                        window,
                        &(x + dx).to_string(),
                        &(y + dy).to_string(),
                    ],
                );
                xdotool(env, &["click", "1"]);
                std::thread::sleep(Duration::from_millis(400));
                let settled = capture(env, &observations, &format!("{case}-settled"));
                if changed_rect(&shot, &settled).is_none() {
                    // The click landed on a non-selectable row and the
                    // menu is still up: close it explicitly.
                    xdotool_allow_failure(env, &["key", "--clearmodifiers", "Escape"]);
                    std::thread::sleep(Duration::from_millis(300));
                }
            } else {
                xdotool_allow_failure(env, &["key", "--clearmodifiers", "Escape"]);
                std::thread::sleep(Duration::from_millis(300));
            }
        }
        CaseObservation {
            click: (x, y),
            changed: rect,
            popup_origin,
        }
    };
    let baseline = capture(env, &observations, "00-baseline");
    // Case 1: [down-mouse-3] bound to a menu keymap; title row then the
    // item, so the item sits ~45px below the pointer (GTK) or ~36px
    // (neomacs's 24px rows).
    let case1 = open_select_and_close("01-case1-open", &baseline, 60, 40, "3", Some(selects.case1));
    // Case 2: old-fashioned list menu via `x-popup-menu'; title, pane
    // label, then the item (~55px below the pointer on GTK, ~60px on
    // neomacs).
    let base2 = capture(env, &observations, "10-base2");
    let case2 = open_select_and_close("11-case2-open", &base2, 60, 120, "2", Some(selects.case2));
    // Case 2b: list of keymaps; the pane title, then the first item
    // (~48px down on GTK, ~36px on neomacs: between the panes GTK draws
    // the pane separator, and a click there dismisses nothing — it hits
    // no item row).
    let base3 = capture(env, &observations, "20-base3");
    let case2b =
        open_select_and_close("21-case2b-open", &base3, 60, 160, "2", Some(selects.case2b));
    // Case 3: arm context-menu-mode and right-click like the report.
    // Appearance + position; the context menu's row layout varies.
    xdotool(env, &["key", "--clearmodifiers", "ctrl+c"]);
    std::thread::sleep(Duration::from_millis(150));
    xdotool(env, &["key", "--clearmodifiers", "c"]);
    std::thread::sleep(Duration::from_millis(400));
    let base4 = capture(env, &observations, "30-base4");
    let case3 = open_select_and_close("31-case3-open", &base4, 300, 200, "3", None);

    // Cases 4 & 5 (#986): split into 4 quadrants with header-lines and click
    // the bottom-right window's text area and header-line.
    xdotool(env, &["key", "--clearmodifiers", "ctrl+c"]);
    std::thread::sleep(Duration::from_millis(150));
    xdotool(env, &["key", "--clearmodifiers", "s"]);
    let split_deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
    while !split_edges.exists() {
        assert!(
            !split_deadline.is_expired(),
            "{label} fixture did not write split window edges"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(400));
    let [_ol, ot, _or, _ob, il, it, _ir, _ib] = parse_split_edges(split_edges);
    assert!(
        il > 100 && it > 100,
        "{label}: bottom-right window must have non-zero origin, got inside=({il}, {it})"
    );
    let base5 = capture(env, &observations, "40-base5-split");
    let case4_split_text = open_select_and_close(
        "41-case4-split-text",
        &base5,
        il + 40,
        it + 20,
        "3",
        Some(selects.case1),
    );
    let header_y = ot + ((it - ot) / 2).max(2);
    let base6 = capture(env, &observations, "50-base6-split-header");
    let case5_split_header = open_select_and_close(
        "51-case5-split-header",
        &base6,
        il + 40,
        header_y,
        "3",
        None,
    );

    let show = |obs: &CaseObservation| {
        let changed = match obs.changed {
            Some(rect) => format!("Some({},{},{}x{})", rect.x, rect.y, rect.width, rect.height),
            None => "None".to_string(),
        };
        let origin = match obs.popup_origin {
            Some((x, y)) => format!("({x},{y})"),
            None => "None".to_string(),
        };
        format!(
            "click=({},{}) origin={origin} changed={changed}",
            obs.click.0, obs.click.1
        )
    };
    let summary = format!(
        "{label} observations: case1=[{}] case2=[{}] case2b=[{}] case3=[{}] case4_split_text=[{}] case5_split_header=[{}]",
        show(&case1),
        show(&case2),
        show(&case2b),
        show(&case3),
        show(&case4_split_text),
        show(&case5_split_header),
    );
    std::fs::write(
        artifacts.join(
            ::neomacs_test_env::RelativeTestPath::new(format!("{label}-observations.txt"))
                .expect("relative test fixture path"),
        ),
        &summary,
    )
    .unwrap();
    eprintln!("{summary}");
    std::fs::write(stop, "stop").unwrap();
    RunObservations {
        case1,
        case2,
        case2b,
        case3,
        case4_split_text,
        case5_split_header,
    }
}

struct EditorRun {
    observations_path: PathBuf,
    observations: RunObservations,
    result: String,
}

/// The GNU leg runs the attested gtk3 oracle as a plain X11 client of the
/// harness Xvfb, exactly like the original repro.
fn run_gnu(
    program: PathBuf,
    session_env: &[(String, String)],
    artifact_root: &Path,
    runner: &mut ProcessGuiCommandRunner,
) -> EditorRun {
    let label = "gnu";
    let artifacts = artifact_root.join(label);
    std::fs::create_dir_all(&artifacts).unwrap();
    let ready = artifacts.join("ready");
    let split_edges = artifacts.join("split-edges");
    let result = artifacts.join("result.el");
    let stop = artifacts.join("stop");
    for path in [&ready, &split_edges, &result, &stop] {
        let _ = std::fs::remove_file(path);
    }
    let observations_path = artifacts.join(format!("{label}-observations.txt"));

    let mut env: Vec<(String, String)> = vec![
        (READY_ENV.to_string(), ready.display().to_string()),
        (
            SPLIT_EDGES_ENV.to_string(),
            split_edges.display().to_string(),
        ),
        (RESULT_ENV.to_string(), result.display().to_string()),
        (STOP_ENV.to_string(), stop.display().to_string()),
        ("GDK_BACKEND".to_string(), "x11".to_string()),
    ];
    env.extend(session_env.iter().cloned());

    let input_env = env.clone();
    let input_ready = ready.clone();
    let input_split_edges = split_edges.clone();
    let input_stop = stop.clone();
    let input_artifacts = artifacts.clone();
    let input = std::thread::spawn(move || {
        inject_sequence(
            &input_env,
            &input_ready,
            &input_split_edges,
            &input_artifacts,
            &input_stop,
            label,
            GNU_SELECTS,
            PopupOriginSource::X11,
        )
    });

    let command = CommandSpec {
        program,
        args: vec![
            "-Q".to_string(),
            "-l".to_string(),
            neomacs_infra::crate_root!()
                .join("../..")
                .join(FIXTURE)
                .display()
                .to_string(),
        ],
        env,
    };
    let output = runner
        .run(
            &command,
            &GuiArtifactSet::new(&artifact_root, GuiBackend::LinuxX11, SCENARIO),
            &GuiRunOptions::with_timeout(Duration::from_secs(90)),
        )
        .expect("GNU context menu run should start");
    let observations = input.join().expect("input injection must not panic");
    assert!(
        output.exit_code == Some(0),
        "GNU exited {:?}; stderr:\n{}",
        output.exit_code,
        output.stderr
    );
    let result_text = std::fs::read_to_string(&result)
        .unwrap_or_else(|error| panic!("GNU did not write {result:?}: {error}"));
    EditorRun {
        observations_path,
        observations,
        result: result_text,
    }
}

/// The Wayland Neomacs leg runs under Weston (X11 backend, kiosk shell) on a
/// private Xvfb, verifying native `xdg_popup` anchoring.
fn run_neomacs(root: &Path, program: PathBuf, artifact_root: &Path) -> EditorRun {
    let label = "neomacs-wayland";
    let artifacts = artifact_root.join(label);
    let _ = std::fs::remove_dir_all(&artifacts);
    std::fs::create_dir_all(&artifacts).unwrap();
    let ready = artifacts.join("ready");
    let split_edges = artifacts.join("split-edges");
    let result = artifacts.join("result.el");
    let stop = artifacts.join("stop");
    let observations_path = artifacts.join(format!("{label}-observations.txt"));

    // Keep the handle alive: this short alias avoids Unix socket path limits.
    let directory = std::fs::File::open(&artifacts).unwrap();
    let runtime = format!("/proc/{}/fd/{}", std::process::id(), directory.as_raw_fd());
    // The compositor's X11 backend enables its output through MIT-SHM, which
    // an X server denies to TCP clients; the local socket is the only
    // transport that carries it.
    let display =
        neomacs_infra::display::start_local_xvfb_with_size(&artifacts, 1280, 800).unwrap();
    let log = std::fs::File::create(artifacts.join("weston.log")).unwrap();
    let compositor =
        Command::new(std::env::var_os("NEOMACS_GUI_WESTON").unwrap_or_else(|| "weston".into()))
            .args([
                "--backend=x11",
                "--renderer=pixman",
                "--shell=kiosk-shell.so",
                "--no-config",
                "--width=1000",
                "--height=700",
                "--socket=ctxmenu-test",
            ])
            .envs(display.env().iter().map(|(k, v)| (k, v)))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env_remove("WAYLAND_DISPLAY")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("install Weston with X11 backend and kiosk shell");
    let mut compositor = OwnedChild(compositor);
    wait_until("Wayland socket", &artifacts, || {
        compositor_alive(&mut compositor, &artifacts);
        artifacts.join("ctxmenu-test").exists().then_some(())
    });

    let wayland_log = artifacts.join("wayland.log");
    let editor = Command::new(program)
        .args(["-Q", "-l"])
        .arg(root.join(FIXTURE))
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", "ctxmenu-test")
        .env_remove("DISPLAY")
        .env("WINIT_UNIX_BACKEND", "wayland")
        // Pin the software Vulkan backend the rest of the suite presents
        // through: the runner image has no EGL screen.
        .env("WGPU_BACKEND", "vulkan")
        .env(READY_ENV, artifacts.join("ready").display().to_string())
        .env(SPLIT_EDGES_ENV, split_edges.display().to_string())
        .env(
            RESULT_ENV,
            artifacts.join("result.el").display().to_string(),
        )
        .env(STOP_ENV, artifacts.join("stop").display().to_string())
        .env("WAYLAND_DEBUG", "1")
        .env("RUST_LOG", "warn,neomacs_display_runtime=debug")
        .env("NEOMACS_LOG_FILE", artifacts.join("neomacs.log"))
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::File::create(&wayland_log).unwrap()))
        .stdin(Stdio::null())
        .spawn()
        .expect("fresh-build the editor runtime");
    let mut editor = OwnedChild(editor);

    // Lisp readiness can precede the first GPU swap; Weston maps the click
    // target only after the first content commit, so wait for the surface's
    // compositor frame callback before sending input.
    wait_until("fixture readiness", &artifacts, || {
        compositor_alive(&mut compositor, &artifacts);
        editor_alive(&mut editor, &artifacts);
        let presented = std::fs::read_to_string(&wayland_log)
            .ok()
            .map(|log| popup_trace::primary_surface_presented(&log))
            .unwrap_or(false);
        (ready.exists() && presented).then_some(())
    });

    let input_env: Vec<(String, String)> = display.env().to_vec();
    let input_ready = ready.clone();
    let input_split_edges = split_edges.clone();
    let input_stop = stop.clone();
    let input_artifacts = artifacts.clone();
    let input_wayland_log = wayland_log.clone();
    let input = std::thread::spawn(move || {
        inject_sequence(
            &input_env,
            &input_ready,
            &input_split_edges,
            &input_artifacts,
            &input_stop,
            label,
            NEO_SELECTS,
            PopupOriginSource::Wayland(input_wayland_log),
        )
    });
    let observations = input.join().expect("input injection must not panic");

    let status = wait_until("editor shutdown", &artifacts, || {
        editor.0.try_wait().unwrap()
    });
    assert!(
        status.success(),
        "neomacs exited {status}; artifacts: {}",
        artifacts.display()
    );
    let result_text = std::fs::read_to_string(&result)
        .unwrap_or_else(|error| panic!("neomacs did not write {result:?}: {error}"));
    EditorRun {
        observations_path,
        observations,
        result: result_text,
    }
}

/// The X11 Neomacs leg runs directly on Xvfb, verifying native X11
/// `WindowType::Popup` override-redirect windows anchored via winit's
/// `WindowPositioner`.
fn run_neomacs_x11(root: &Path, program: PathBuf, artifact_root: &Path) -> EditorRun {
    let label = "neomacs-x11";
    let artifacts = artifact_root.join(label);
    let _ = std::fs::remove_dir_all(&artifacts);
    std::fs::create_dir_all(&artifacts).unwrap();
    let ready = artifacts.join("ready");
    let split_edges = artifacts.join("split-edges");
    let result = artifacts.join("result.el");
    let stop = artifacts.join("stop");
    let observations_path = artifacts.join(format!("{label}-observations.txt"));

    let display =
        neomacs_infra::display::start_local_xvfb_with_size(&artifacts, 1280, 800).unwrap();
    let editor = Command::new(program)
        .args(["-Q", "-l"])
        .arg(root.join(FIXTURE))
        .envs(display.env().iter().map(|(k, v)| (k, v)))
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("WINIT_UNIX_BACKEND", "x11")
        .env("WGPU_BACKEND", "vulkan")
        .env(READY_ENV, ready.display().to_string())
        .env(SPLIT_EDGES_ENV, split_edges.display().to_string())
        .env(RESULT_ENV, result.display().to_string())
        .env(STOP_ENV, stop.display().to_string())
        .env("RUST_LOG", "warn,neomacs_display_runtime=debug")
        .env("NEOMACS_LOG_FILE", artifacts.join("neomacs.log"))
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(artifacts.join("stderr.log")).unwrap(),
        ))
        .stdin(Stdio::null())
        .spawn()
        .expect("fresh-build the editor runtime");
    let mut editor = OwnedChild(editor);

    wait_until("X11 fixture readiness", &artifacts, || {
        editor_alive(&mut editor, &artifacts);
        ready.exists().then_some(())
    });

    let input_env: Vec<(String, String)> = display.env().to_vec();
    let input_ready = ready.clone();
    let input_split_edges = split_edges.clone();
    let input_stop = stop.clone();
    let input_artifacts = artifacts.clone();
    let input = std::thread::spawn(move || {
        inject_sequence(
            &input_env,
            &input_ready,
            &input_split_edges,
            &input_artifacts,
            &input_stop,
            label,
            NEO_SELECTS,
            PopupOriginSource::X11,
        )
    });
    let observations = input.join().expect("input injection must not panic");

    let status = wait_until("X11 editor shutdown", &artifacts, || {
        editor.0.try_wait().unwrap()
    });
    assert!(
        status.success(),
        "neomacs-x11 exited {status}; artifacts: {}",
        artifacts.display()
    );
    let result_text = std::fs::read_to_string(&result)
        .unwrap_or_else(|error| panic!("neomacs-x11 did not write {result:?}: {error}"));
    EditorRun {
        observations_path,
        observations,
        result: result_text,
    }
}

/// Kill a child when the handle drops; the suite must not leak compositors.
struct OwnedChild(std::process::Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn compositor_alive(child: &mut OwnedChild, artifacts: &Path) {
    if let Some(status) = child.0.try_wait().unwrap() {
        panic!(
            "compositor exited unexpectedly: {status}; artifacts: {}",
            artifacts.display()
        );
    }
}

fn editor_alive(child: &mut OwnedChild, artifacts: &Path) {
    if let Some(status) = child.0.try_wait().unwrap() {
        panic!(
            "neomacs exited before input: {status}; log: {:?}; artifacts: {}",
            std::fs::read_to_string(artifacts.join("neomacs.log"))
                .unwrap_or_else(|_| "<missing>".into()),
            artifacts.display()
        );
    }
}

fn wait_until<T>(what: &str, artifacts: &Path, poll: impl FnMut() -> Option<T>) -> T {
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(30));
    let mut poll = poll;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(
            !deadline.is_expired(),
            "timed out waiting for {what}; artifacts: {}",
            artifacts.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn observed(run: &EditorRun) -> String {
    std::fs::read_to_string(&run.observations_path)
        .unwrap_or_else(|error| panic!("observations missing: {error}"))
}

/// Assert that the popup painted visible pixels AND its native top-left
/// anchored at the opening click (within 4px for toolkit border rounding;
/// catches both the 8px left-fringe shift and multi-hundred-pixel split-window
/// misplacement from GH #986).
fn assert_popup_anchored(label: &str, case: &str, obs: CaseObservation) {
    assert!(
        obs.changed.is_some(),
        "{label} {case}: popup must paint visible pixels on screen (obs={obs:?})"
    );
    let (px, py) = obs.popup_origin.unwrap_or_else(|| {
        panic!("{label} {case}: missing native popup window/xdg_popup origin (obs={obs:?})")
    });
    let dx = px - obs.click.0;
    let dy = py - obs.click.1;
    assert!(
        dx.abs() <= 4 && dy.abs() <= 4,
        "{label} {case}: popup top-left ({px}, {py}) must anchor at click ({}, {}) (delta ({dx}, {dy})); obs={obs:?}",
        obs.click.0,
        obs.click.1
    );
}

/// The keymap-menu half of the GNU contract: menus popped by a mouse key
/// bound to a menu keymap, read through `read_char' itself.  This is the
/// `read_char_x_menu_prompt' path (src/keyboard.c:2921/10094).
fn assert_keymap_menu_contract(label: &str, run: &EditorRun) {
    let observations = observed(run);
    let events = run.result.trim();
    println!("{label} events: {events}");
    println!("{label} {observations}");
    assert_popup_anchored(label, "case1 (single-window text)", run.observations.case1);
    assert!(
        events.contains("keymap-choose"),
        "{label}: selecting the popped menu item must run its command; events: {events:?}"
    );
    if events.contains("(context-menu-mode-armed t)") {
        assert_popup_anchored(label, "case3 (context-menu-mode)", run.observations.case3);
    }
    assert!(
        events.contains("split-windows-armed"),
        "{label}: split-window setup must complete; events: {events:?}"
    );
    assert_popup_anchored(
        label,
        "case4 (split bottom-right text, #986)",
        run.observations.case4_split_text,
    );
    assert!(
        events.matches("keymap-choose").count() >= 2,
        "{label}: selecting the item in the bottom-right split window must run ctxmenu-choose; events: {events:?}"
    );
    assert_popup_anchored(
        label,
        "case5 (split bottom-right header-line, #986)",
        run.observations.case5_split_header,
    );
}

/// The list-menu half: `x-popup-menu' displaying old-fashioned list menus
/// (`list_of_panes', src/menu.c:1352-1364) and lists of keymaps
/// (`keymap_panes', src/menu.c:1318-1345).
fn assert_list_menu_contract(label: &str, run: &EditorRun) {
    let observations = observed(run);
    let events = run.result.trim();
    println!("{label} events: {events}");
    println!("{label} {observations}");
    assert_popup_anchored(label, "case2 (list menu)", run.observations.case2);
    assert!(
        events.contains("(call 1 choose)"),
        "{label}: the list menu selection must return the item value `choose'; events: {events:?}"
    );
    assert_popup_anchored(label, "case2b (keymap list menu)", run.observations.case2b);
    // A dismissal records nothing at all, not nil: GNU's xmenu.c:2152
    // makes Cancel with a `t' position equivalent to C-g ("Make `Cancel'
    // equivalent to C-g" — `quit', which condition-case does not catch
    // and menu.c:1132 does not mark MENU_FOR_CLICK).  So the selection
    // click must land on an item row; the offset above aims at the first
    // selectable row, under the pane title and past the pane separator.
    assert!(
        events.contains("(call 2"),
        "{label}: the keymap-list popup must return a selection, not a quit; events: {events:?}"
    );
    let call2 = events
        .split("(call 2")
        .nth(1)
        .unwrap_or("missing")
        .split(')')
        .next()
        .unwrap_or("unterminated");
    assert!(
        !call2.trim().is_empty() && call2.trim() != "nil" && !events.contains("(error 2"),
        "{label}: the keymap-list selection must return a value; events: {events:?}"
    );
}

/// The GNU contract, asserted identically for GNU Emacs and Neomacs.
fn assert_contract(label: &str, run: &EditorRun) {
    assert_keymap_menu_contract(label, run);
    assert_list_menu_contract(label, run);
}

#[test]
// Prerequisites: requires GNU GUI Emacs, Xvfb, xdotool, xwininfo, ImageMagick,
// and Weston (X11 backend, kiosk shell) for the Wayland leg.
fn right_click_menu_popups_behave_like_gnu() {
    let root = neomacs_infra::crate_root!().join("../..");
    let backend = GuiBackend::LinuxX11;
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-ctxmenu-popup-gui-oracle")
        .expect("create owned GUI scratch");
    std::fs::create_dir_all(&artifact_root).unwrap();
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifact_root)
        .expect("Xvfb display session should start");
    let mut runner = ProcessGuiCommandRunner;

    let gnu = run_gnu(gnu_binary(), session.env(), &artifact_root, &mut runner);
    assert_contract("GNU", &gnu);
    drop(session);

    let binary = neomacs_binary(&root);
    assert!(
        binary.exists(),
        "build {binary:?} before running the context menu oracle"
    );
    let neo_wayland = run_neomacs(&root, binary.clone(), &artifact_root);
    assert_contract("Neomacs-Wayland", &neo_wayland);

    let neo_x11 = run_neomacs_x11(&root, binary, &artifact_root);
    assert_contract("Neomacs-X11", &neo_x11);
}
