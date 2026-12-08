//! X11 `frame-monitor-workarea` and `display-monitor-attributes-list` workarea
//! parity against GNU Emacs 31.1 (`linux-gtk3`).
//!
//! GNU Emacs 31.1 contract (`src/xfns.c:5998-6746`, `src/frame.c:7134-7185`):
//! - On X11 with an active EWMH window manager (`_NET_SUPPORTING_WM_CHECK`
//!   pointing to a live window whose own `_NET_SUPPORTING_WM_CHECK` matches,
//!   and `_NET_SUPPORTED` listing the hint):
//!   - `_GTK_WORKAREAS_D<current_desktop>` takes precedence when
//!     `_GTK_WORKAREAS` is supported and contains a rectangle intersecting the
//!     monitor's geometry.
//!   - Otherwise `_NET_WORKAREA` at `4 * current_desktop` (defaulting to
//!     desktop 0 when `_NET_CURRENT_DESKTOP` is unset) is intersected with the
//!     primary monitor's geometry (falling back to full monitor geometry when
//!     disjoint).
//! - Live updates to `_NET_WORKAREA`, `_NET_CURRENT_DESKTOP`, and
//!   `_GTK_WORKAREAS_D<n>` are reflected immediately on subsequent
//!   `frame-monitor-workarea` / `display-monitor-attributes-list` calls without
//!   firing `display-monitors-changed-functions`.
//! - When no active EWMH WM check is present, stale root `_NET_WORKAREA`
//!   properties are ignored and full monitor geometry is returned.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use neomacs_infra::display::start_xvfb_with_dpi;
use std::{
    ffi::{CString, c_ulong},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use x11_dl::xlib;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkareaStep {
    step: String,
    geometry: [i64; 4],
    workarea: [i64; 4],
    alist_workarea: [i64; 4],
    monitors_changed_hooks: i64,
}

/// Holds a minimal EWMH `_NET_SUPPORTING_WM_CHECK` child window on a private
/// Xvfb display and sets initial root properties so GTK3's
/// `gdk_x11_screen_supports_net_wm_hint` treats the display as managed by an
/// EWMH window manager.
struct EwmhWorkareaStub {
    xlib: xlib::Xlib,
    display: *mut xlib::Display,
    wm_window: xlib::Window,
}

impl EwmhWorkareaStub {
    fn attach(
        session_env: &[(String, String)],
        advertise_ewmh: bool,
        initial_workarea: [u32; 4],
    ) -> Self {
        let display_str = session_env
            .iter()
            .find(|(k, _)| k == "DISPLAY")
            .map(|(_, v)| v.as_str())
            .expect("Xvfb session must define DISPLAY");
        let prev_xauth = std::env::var_os("XAUTHORITY");
        // SAFETY: nextest runs each test in an isolated process; restore XAUTHORITY below.
        unsafe {
            match session_env.iter().find(|(k, _)| k == "XAUTHORITY") {
                Some((_, val)) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
        let xlib = xlib::Xlib::open().expect("libX11 must load on Linux");
        let display_c = CString::new(display_str).expect("DISPLAY cstring");
        // SAFETY: short-lived connection to the test's private Xvfb, closed in Drop.
        let display = unsafe { (xlib.XOpenDisplay)(display_c.as_ptr()) };
        unsafe {
            match prev_xauth {
                Some(val) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
        assert!(
            !display.is_null(),
            "XOpenDisplay({display_str}) must succeed on private Xvfb"
        );

        let wm_window = unsafe {
            let screen = (xlib.XDefaultScreen)(display);
            let root = (xlib.XRootWindow)(display, screen);
            let intern = |name: &[u8]| {
                let c = CString::new(name).unwrap();
                (xlib.XInternAtom)(display, c.as_ptr(), xlib::False)
            };

            let a_check = intern(b"_NET_SUPPORTING_WM_CHECK");
            let a_supported = intern(b"_NET_SUPPORTED");
            let a_desktop = intern(b"_NET_CURRENT_DESKTOP");
            let a_workarea = intern(b"_NET_WORKAREA");
            let a_gtk_workareas = intern(b"_GTK_WORKAREAS");

            let wm_win = if advertise_ewmh {
                let win = (xlib.XCreateSimpleWindow)(display, root, 0, 0, 1, 1, 0, 0, 0);
                let win_val: c_ulong = win;
                (xlib.XChangeProperty)(
                    display,
                    root,
                    a_check,
                    xlib::XA_WINDOW,
                    32,
                    xlib::PropModeReplace,
                    (&win_val as *const c_ulong).cast(),
                    1,
                );
                (xlib.XChangeProperty)(
                    display,
                    win,
                    a_check,
                    xlib::XA_WINDOW,
                    32,
                    xlib::PropModeReplace,
                    (&win_val as *const c_ulong).cast(),
                    1,
                );
                let supported: [c_ulong; 3] = [a_desktop, a_workarea, a_gtk_workareas];
                (xlib.XChangeProperty)(
                    display,
                    root,
                    a_supported,
                    xlib::XA_ATOM,
                    32,
                    xlib::PropModeReplace,
                    supported.as_ptr().cast(),
                    supported.len() as i32,
                );
                win
            } else {
                0
            };

            let work: [c_ulong; 4] = initial_workarea.map(c_ulong::from);
            (xlib.XChangeProperty)(
                display,
                root,
                a_workarea,
                xlib::XA_CARDINAL,
                32,
                xlib::PropModeReplace,
                work.as_ptr().cast(),
                work.len() as i32,
            );
            (xlib.XSync)(display, xlib::False);
            wm_win
        };

        Self {
            xlib,
            display,
            wm_window,
        }
    }
}

impl Drop for EwmhWorkareaStub {
    fn drop(&mut self) {
        unsafe {
            if self.wm_window != 0 {
                (self.xlib.XDestroyWindow)(self.display, self.wm_window);
            }
            (self.xlib.XCloseDisplay)(self.display);
        }
    }
}

fn parse(output: &str) -> Vec<WorkareaStep> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("WORKAREA "))
        .map(|record| {
            let fields: Vec<&str> = record.split_whitespace().collect();
            assert_eq!(fields.len(), 14, "malformed WORKAREA record: {record}");
            let num = |idx: usize| -> i64 {
                fields[idx]
                    .parse()
                    .unwrap_or_else(|_| panic!("non-integer {:?} in {record}", fields[idx]))
            };
            WorkareaStep {
                step: fields[0].to_owned(),
                geometry: [num(1), num(2), num(3), num(4)],
                workarea: [num(5), num(6), num(7), num(8)],
                alist_workarea: [num(9), num(10), num(11), num(12)],
                monitors_changed_hooks: num(13),
            }
        })
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    session_env: &[(String, String)],
    mode: &str,
) -> (Vec<WorkareaStep>, String) {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/monitor-workarea-x11.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("monitor-workarea-x11", &fixture),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("NEOMACS_WORKAREA_MODE", mode)
    .with_env("GDK_BACKEND", "x11")
    .with_env("GSETTINGS_BACKEND", "memory");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
    (parse(&output), output)
}

fn neo_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

#[test]
fn x11_frame_monitor_workarea_matches_gnu_across_ewmh_and_gtk_workareas() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-monitor-workarea-x11-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);

    let gnu_session = start_xvfb_with_dpi(&artifacts.join("gnu-session"), 1280, 720, 96)
        .expect("start Xvfb for GNU oracle");
    let _gnu_wm = EwmhWorkareaStub::attach(gnu_session.env(), true, [0, 28, 1280, 644]);
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-monitor_workarea_x11_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let (gnu, gnu_out) = observe(
        &root,
        &run_scratch_1,
        &oracle.executable_path(),
        gnu_session.env(),
        "ewmh",
    );
    drop(_gnu_wm);
    drop(gnu_session);

    let neo_session = start_xvfb_with_dpi(&artifacts.join("neo-session"), 1280, 720, 96)
        .expect("start Xvfb for Neomacs");
    let _neo_wm = EwmhWorkareaStub::attach(neo_session.env(), true, [0, 28, 1280, 644]);
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-monitor_workarea_x11_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let (actual, neo_out) = observe(&root, &run_scratch_2, &neo, neo_session.env(), "ewmh");

    assert_eq!(
        actual, gnu,
        "X11 workarea steps differ from GNU 31.1\ngnu:\n{gnu_out}\nneo:\n{neo_out}"
    );
    assert_eq!(
        actual.first().map(|s| s.workarea),
        Some([0, 28, 1280, 644]),
        "startup step must subtract EWMH workarea struts\n{neo_out}"
    );
    assert!(
        actual.iter().all(|s| s.monitors_changed_hooks == 0),
        "workarea-only property changes must not fire display-monitors-changed-functions\n{neo_out}"
    );
}

#[test]
fn x11_frame_monitor_workarea_ignores_stale_property_without_ewmh_wm_check_like_gnu() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-monitor-workarea-x11-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);

    let gnu_session = start_xvfb_with_dpi(&artifacts.join("gnu-session"), 1280, 720, 96)
        .expect("start Xvfb for GNU oracle");
    let _gnu_prop = EwmhWorkareaStub::attach(gnu_session.env(), false, [0, 28, 1280, 644]);
    let run_scratch_3 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-monitor_workarea_x11_gui_oracle-{}",
        "gnu"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_3.clone());
    let (gnu, gnu_out) = observe(
        &root,
        &run_scratch_3,
        &oracle.executable_path(),
        gnu_session.env(),
        "no-wm",
    );
    drop(_gnu_prop);
    drop(gnu_session);

    let neo_session = start_xvfb_with_dpi(&artifacts.join("neo-session"), 1280, 720, 96)
        .expect("start Xvfb for Neomacs");
    let _neo_prop = EwmhWorkareaStub::attach(neo_session.env(), false, [0, 28, 1280, 644]);
    let run_scratch_4 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-monitor_workarea_x11_gui_oracle-{}",
        "neo"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_4.clone());
    let (actual, neo_out) = observe(&root, &run_scratch_4, &neo, neo_session.env(), "no-wm");

    assert_eq!(
        actual, gnu,
        "X11 workarea without EWMH WM check differs from GNU 31.1\ngnu:\n{gnu_out}\nneo:\n{neo_out}"
    );
    assert_eq!(
        actual.first().map(|s| s.workarea),
        Some([0, 0, 1280, 720]),
        "without active EWMH WM check, workarea must fall back to full geometry\n{neo_out}"
    );
}
