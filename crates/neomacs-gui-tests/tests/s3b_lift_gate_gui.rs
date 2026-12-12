//! S3b hosted-Green lift-gate GUI integration rows (CUT4C-PLAN §1 items 6–7).
//!
//! Each row runs the real Neomacs GUI binary under `NEOVM_THREADS=green` on a
//! private headless Xvfb or Sway session, verifies that `make-thread` actually
//! spawns a hosted Green carrier rather than falling back to Sim, and asserts
//! real native window/display/input outcomes using `HangCap`-bounded settled
//! waits (no fixed sleeps).
//!
//! Covered lift-gate rows:
//! - 6(a) R5 row 7 on the real `MainNativePump::run`: a Green worker lays out
//!   (real cursor-source capture, buffer insert, `(redisplay t)`, and
//!   `posn-at-point`) while main drives an actual blocking host-service turn
//!   in the hosted GUI World, matching main's layout result; and while a worker
//!   is parked mid-layout in `fontification-functions`, main's own redisplay
//!   and real X11 input complete promptly without blocking on the Baton;
//! - 6(b) `font-at` from a worker matches main on a realized fontset;
//! - 6(c) `SystemFontsChanged` while a worker is in `read-event` and main is
//!   parked in `thread-join`: real display host applies the update on main and
//!   the worker's keys arrive in order;
//! - 6(d) worker `set-frame-position`, `make-frame-invisible`/`-visible`,
//!   `fullscreen`, `x-focus-frame`, and `alpha` drive the real native window
//!   (observed via `xwininfo` on X11 and `swaymsg -t get_tree` on Wayland);
//! - 6(e) worker `set-frame-size` and `modify-frame-parameters` `width`/`height`
//!   resize the real native window and `frame-pixel-width`/`-height` agree with
//!   the window manager as on main;
//! - 6(f) worker `font-family-list`, `font-get-system-font`, and
//!   `clear-font-cache` answer from the real font catalog identically to main;
//! - 7(a) worker `x-popup-menu` + Escape signals `(quit (quit))` on both the
//!   attested GNU 31.1 oracle and hosted Green;
//! - 7(c) worker `while-no-input` + real key `x`: main always inserts `"x"`
//!   and the worker returns `t` or `done` without consuming the key (matched
//!   against the attested GNU 31.1 oracle).
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{DisplayHarness, DisplaySession, GuiBackend, HangCap, run_input_tool};
use serde_json::Value as JsonValue;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn scenario_dir(_root: &Path, name: &str) -> neomacs_test_env::TestScratchDir {
    let dir = neomacs_test_env::TestScratchDir::new(&format!("gui-s3b-lift-gate-gui-{name}"))
        .expect("create owned GUI scratch");
    fs::create_dir_all(&dir).expect("create s3b lift-gate artifact directory");
    dir
}

fn wait_until<T>(
    cap: &HangCap,
    label: &str,
    artifacts: &Path,
    mut probe: impl FnMut() -> Option<T>,
) -> T {
    loop {
        if let Some(value) = probe() {
            return value;
        }
        cap.assert_not_expired(format!("{label}; artifacts: {}", artifacts.display()));
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_exit(cap: &HangCap, label: &str, artifacts: &Path, child: &mut ChildGuard) {
    let status = wait_until(cap, label, artifacts, || child.0.try_wait().unwrap());
    if !status.success() {
        let stderr = fs::read_to_string(artifacts.join("stderr.log")).unwrap_or_default();
        let log = fs::read_to_string(artifacts.join("neomacs.log")).unwrap_or_default();
        panic!(
            "{label} failed with {status}; artifacts: {}\n--- stderr ---\n{stderr}\n--- neomacs.log (tail) ---\n{}",
            artifacts.display(),
            log.lines()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn spawn_x11_editor(
    binary: &Path,
    script: &Path,
    session: &DisplaySession,
    artifacts: &Path,
    extra_env: &[(&str, &str)],
) -> ChildGuard {
    let mut cmd = Command::new(binary);
    cmd.args(["-Q", "-l"])
        .arg(script)
        .envs(session.env().iter().map(|(k, v)| (k, v)))
        .env("GDK_BACKEND", "x11")
        .env("GSETTINGS_BACKEND", "memory")
        .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
        .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
        .stdin(Stdio::null());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    ChildGuard(cmd.spawn().expect("spawn X11 editor"))
}

fn x11_tool_output(session: &DisplaySession, tool: &str, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(tool);
    cmd.args(args)
        .envs(session.env().iter().map(|(k, v)| (k, v)));
    let output = run_input_tool(cmd, Duration::from_secs(15));
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn wait_for_x11_window(
    cap: &HangCap,
    session: &DisplaySession,
    artifacts: &Path,
    child: &mut ChildGuard,
) -> String {
    wait_until(cap, "X11 Emacs window", artifacts, || {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "editor exited before its X11 window appeared; artifacts: {}",
            artifacts.display()
        );
        let out = x11_tool_output(session, "xdotool", &["search", "--class", "Emacs"])?;
        out.lines()
            .next()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    })
}

fn wait_for_x11_focus(
    cap: &HangCap,
    session: &DisplaySession,
    artifacts: &Path,
    child: &mut ChildGuard,
) -> String {
    wait_until(cap, "X11 visible focused window", artifacts, || {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "editor exited before its X11 window focused; artifacts: {}",
            artifacts.display()
        );
        // Use `--onlyvisible` so GTK3's hidden unmapped leader window in GNU
        // Emacs is never chosen over the real top-level frame window.
        let out = x11_tool_output(
            session,
            "xdotool",
            &["search", "--onlyvisible", "--class", "Emacs"],
        )?;
        let wid = out
            .lines()
            .map(str::trim)
            .find(|id| {
                !id.is_empty()
                    && read_xwin_geometry(session, id)
                        .is_some_and(|geom| geom.map_state == "IsViewable")
            })?
            .to_owned();
        let _ = x11_tool_output(session, "xdotool", &["windowfocus", "--sync", &wid]);
        let focused = x11_tool_output(session, "xdotool", &["getwindowfocus"])?;
        (focused == wid).then_some(wid)
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct XWinGeometry {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    map_state: String,
}

fn read_xwin_geometry(session: &DisplaySession, window_id: &str) -> Option<XWinGeometry> {
    let text = x11_tool_output(session, "xwininfo", &["-id", window_id])?;
    let mut x = None;
    let mut y = None;
    let mut width = None;
    let mut height = None;
    let mut map_state = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Absolute upper-left X:") {
            x = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("Absolute upper-left Y:") {
            y = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("Width:") {
            width = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("Height:") {
            height = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("Map State:") {
            map_state = Some(rest.trim().to_owned());
        }
    }
    Some(XWinGeometry {
        x: x?,
        y: y?,
        width: width?,
        height: height?,
        map_state: map_state?,
    })
}

fn start_sway_session(artifacts: &Path, extra_cfg: &str) -> (DisplaySession, PathBuf) {
    let cfg = format!(
        "output HEADLESS-1 resolution 1280x800\nxwayland disable\nseat seat0 fallback true\ndefault_border none\n{extra_cfg}\n"
    );
    let display = neomacs_infra::display::start_sway(artifacts, &cfg).expect("install sway");
    let runtime = display
        .env()
        .iter()
        .find(|(k, _)| k == "XDG_RUNTIME_DIR")
        .expect("Sway XDG_RUNTIME_DIR")
        .1
        .clone();
    let cap = HangCap::from_secs(15);
    let ipc = wait_until(&cap, "Sway IPC socket", artifacts, || {
        fs::read_dir(artifacts)
            .ok()?
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().starts_with("sway-ipc."))
            .map(|e| PathBuf::from(&runtime).join(e.file_name()))
    });
    (display, ipc)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SwayWindow {
    focused: bool,
    fullscreen_mode: i64,
    width: i64,
    height: i64,
}

fn sway_find_window(ipc: &Path, pid: u32) -> Option<SwayWindow> {
    let output = Command::new("swaymsg")
        .arg("-s")
        .arg(ipc)
        .args(["-t", "get_tree"])
        .output()
        .expect("install swaymsg");
    if !output.status.success() {
        return None;
    }
    let tree: JsonValue = serde_json::from_slice(&output.stdout).ok()?;
    fn walk(node: &JsonValue, pid: u32) -> Option<SwayWindow> {
        if node.get("pid").and_then(JsonValue::as_u64) == Some(u64::from(pid)) {
            let rect = node.get("rect")?;
            return Some(SwayWindow {
                focused: node
                    .get("focused")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false),
                fullscreen_mode: node
                    .get("fullscreen_mode")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(0),
                width: rect.get("width")?.as_i64()?,
                height: rect.get("height")?.as_i64()?,
            });
        }
        for key in ["nodes", "floating_nodes"] {
            if let Some(children) = node.get(key).and_then(JsonValue::as_array) {
                for child in children {
                    if let Some(found) = walk(child, pid) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }
    walk(&tree, pid)
}

fn send_wtype_keys(display: &DisplaySession, keys: &[&str]) {
    let mut cmd =
        Command::new(std::env::var_os("NEOMACS_GUI_WTYPE").unwrap_or_else(|| "wtype".into()));
    // Activate the newly created virtual keyboard before meaningful keys;
    // Sway can otherwise deliver the first press as wl_keyboard.enter's
    // held-key state instead of a discrete key event (same idiom as
    // close_confirmation.rs).
    cmd.args(["-k", "Shift_L", "-s", "50"])
        .args(keys)
        .envs(display.env().iter().map(|(k, v)| (k, v)));
    let output = run_input_tool(cmd, Duration::from_secs(20));
    assert!(
        output.status.success(),
        "wtype failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read_json_file(path: &Path) -> JsonValue {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid json in {}: {e}\n{text}", path.display()))
}

/// CUT4C-PLAN §1 item 6(a): C4b-redisplay R5 row 7 lifted onto the real
/// `MainNativePump::run` in a hosted GUI World (`NEOVM_THREADS=green`).
///
/// Part A proves that while main's OS thread is actively inside
/// `MainNativePump::run` holding the host-service turn marker (serving worker
/// `w-pump`'s blocking `(read-event)`), a second Green worker `w-layout` runs
/// a real GUI layout + cursor-source capture (`insert`, `(redisplay t)`, and
/// `posn-at-point`) on its own OS thread, produces the exact same layout result
/// as main, and main's pump then delivers a real X11 keystroke to `w-pump`.
///
/// Part B proves that while a Green worker `w-mid` is parked mid-layout inside
/// `fontification-functions` (holding the World redisplay marker), main's own
/// `(redisplay t)` and real X11 input (`read-event`) complete within a tight
/// bound without blocking on the Baton, and releasing `w-mid` finishes cleanly
/// with no crash.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_lift_gate_6a_worker_layout_on_real_main_native_pump() {
    let root = neomacs_infra::workspace_root();
    let artifacts = scenario_dir(&root, "6a-r5-pump");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start Xvfb");
    let layout_done_path = artifacts.join("layout-done");
    let mid_ready_path = artifacts.join("mid-ready");
    let exit_ack_path = artifacts.join("exit-ack");
    let result_path = artifacts.join("result.json");
    let script_path = artifacts.join("probe.el");
    fs::write(
        &script_path,
        r#";; -*- lexical-binding: t; -*-
(run-with-idle-timer
 0.1 nil
 (lambda ()
   (setq inhibit-startup-screen t)
   (switch-to-buffer (get-buffer-create "*s3b-6a*"))
   (fundamental-mode)
   (let ((measure-layout
          (lambda ()
            (with-current-buffer "*s3b-6a*"
              (erase-buffer)
              (insert "R5-6A-LINE-1\nR5-6A-LINE-2-WORKERTEXT\n")
              (goto-char 24)
              (redisplay t)
              (let* ((w (selected-window))
                     (p (posn-at-point (point) w))
                     (xy (posn-x-y p))
                     (cr (posn-actual-col-row p)))
                (list (point)
                      (window-end w t)
                      (car xy)
                      (cdr xy)
                      (car cr)
                      (cdr cr)
                      (posn-point p)))))))
     ;; 1. Baseline layout measurement on main.
     (let* ((before-tasks (length (directory-files "/proc/self/task")))
            (main-layout (funcall measure-layout))
            (pump-entered nil)
            (pump-exited nil)
            (pump-still-active-after-layout nil)
            (inside-tasks 0)
            (worker-layout nil)
            ;; Part A: w-pump enters a blocking host-service turn (read-event),
            ;; putting main's OS thread inside `MainNativePump::run` with the
            ;; host-service turn marker open. While w-pump is STILL blocked
            ;; waiting for the harness's X11 key 'k' (with `blink-cursor-mode`
            ;; enabled, so windowfocus triggers `handle-focus-in` ->
            ;; `neomacs--sync-cursor-blink` -> `neomacs--effect-set` on the
            ;; worker), w-layout performs a real GUI layout + cursor-source
            ;; capture + posn-at-point on its worker OS thread and signals
            ;; S3B_LAYOUT_DONE.
            (w-pump (make-thread
                     (lambda ()
                       (setq inside-tasks (length (directory-files "/proc/self/task")))
                       (setq pump-entered t)
                       (let ((ev nil))
                         (while (not (eql ev ?k))
                           (setq ev (read-event nil nil 30)))
                         (setq pump-exited t)
                         ev))
                     "s3b-6a-pump"))
            (w-layout (make-thread
                       (lambda ()
                         (let ((n 0))
                           (while (and (null pump-entered) (< n 200000))
                             (thread-yield)
                             (setq n (1+ n))))
                         (dotimes (_ 8) (thread-yield))
                         (setq worker-layout (funcall measure-layout))
                         (setq pump-still-active-after-layout (not pump-exited))
                         (with-temp-file (getenv "S3B_LAYOUT_DONE")
                           (insert "done"))
                         t)
                       "s3b-6a-layout"))
            (pump-key (thread-join w-pump))
            (_layout-ok (thread-join w-layout)))
       ;; Part B: w-mid parks mid-layout inside `fontification-functions`
       ;; holding the World redisplay marker. Main's own `(redisplay t)` and
       ;; real X11 `read-event` must complete promptly without blocking on the
       ;; Baton, and releasing w-mid must complete cleanly.
       (with-current-buffer "*s3b-6a*"
         (erase-buffer)
         (insert "seed\n"))
       (redisplay t)
       (redisplay t)
       (let ((mid-parked nil)
             (mid-go nil)
             (main-pre 0)
             (orig-pre pre-redisplay-function)
             (orig-fontify fontification-functions))
         (setq pre-redisplay-function
               (lambda (_w)
                 (when (eq (current-thread) main-thread)
                   (setq main-pre (1+ main-pre)))))
         (with-current-buffer "*s3b-6a*"
           (put-text-property (point-min) (point-max) 'fontified nil))
         (setq fontification-functions
               (list (lambda (_pos)
                       (unless (eq (current-thread) main-thread)
                         (setq mid-parked t)
                         (while (null mid-go)
                           (thread-yield))))))
         (let* ((w-mid (make-thread
                        (lambda ()
                          (with-current-buffer "*s3b-6a*"
                            (goto-char (point-max))
                            (let ((beg (point)))
                              (insert "R5MIDLAYOUT\n")
                              (put-text-property beg (point) 'fontified nil)))
                          (redisplay t))
                        "s3b-6a-mid"))
                (_wait (let ((n 0))
                         (while (and (null mid-parked) (< n 200000))
                           (thread-yield)
                           (setq n (1+ n)))))
                (t0 (float-time))
                (main-redisplay (redisplay t))
                (_ready (with-temp-file (getenv "S3B_MID_READY")
                          (insert "ready")))
                (main-key (let ((ev nil)
                                (deadline (+ (float-time) 10.0)))
                            (while (and (not (eql ev ?x))
                                        (< (float-time) deadline))
                              (setq ev (read-event nil nil 2)))
                            ev))
                (mid-elapsed-ms (round (* 1000.0 (- (float-time) t0))))
                (_release (setq mid-go t))
                (mid-ret (thread-join w-mid)))
           (setq fontification-functions orig-fontify
                 pre-redisplay-function orig-pre)
           (let ((mid-text-present
                  (with-current-buffer "*s3b-6a*"
                    (save-excursion
                      (goto-char (point-min))
                      (if (search-forward "R5MIDLAYOUT" nil t) t :false)))))
             (with-temp-file (getenv "S3B_RESULT")
               (insert
                (json-serialize
                 `((before_tasks . ,before-tasks)
                   (inside_tasks . ,inside-tasks)
                   (main_layout . ,(vconcat main-layout))
                   (worker_layout . ,(vconcat worker-layout))
                   (layouts_equal . ,(if (equal main-layout worker-layout) t :false))
                   (pump_still_active_after_layout
                    . ,(if pump-still-active-after-layout t :false))
                   (pump_key . ,pump-key)
                   (mid_parked . ,(if mid-parked t :false))
                   (main_redisplay . ,(if main-redisplay t :false))
                   (main_pre . ,main-pre)
                   (main_key . ,main-key)
                   (mid_elapsed_ms . ,mid-elapsed-ms)
                   (mid_ret . ,(if mid-ret t :false))
                   (mid_text_present . ,mid-text-present)))))
             (while (not (file-exists-p (getenv "S3B_EXIT_ACK")))
               (accept-process-output nil 0.02))
             (kill-emacs 0))))))))
"#,
    )
    .unwrap();

    let cap = HangCap::from_secs(45);
    let mut editor = spawn_x11_editor(
        &neomacs_binary(&root),
        &script_path,
        &session,
        &artifacts,
        &[
            ("NEOVM_THREADS", "green"),
            ("S3B_LAYOUT_DONE", layout_done_path.to_str().unwrap()),
            ("S3B_MID_READY", mid_ready_path.to_str().unwrap()),
            ("S3B_EXIT_ACK", exit_ack_path.to_str().unwrap()),
            ("S3B_RESULT", result_path.to_str().unwrap()),
        ],
    );
    let wid = wait_for_x11_window(&cap, &session, &artifacts, &mut editor);

    // Part A: wait until w-layout finished laying out while w-pump is still
    // blocked in read-event on MainNativePump::run, then deliver X11 key 'k'.
    wait_until(
        &cap,
        "6(a) worker layout done while main drives MainNativePump::run",
        &artifacts,
        || {
            assert!(
                editor.0.try_wait().unwrap().is_none(),
                "6(a) editor exited before Part A completed; artifacts: {}",
                artifacts.display()
            );
            layout_done_path.exists().then_some(())
        },
    );
    let _ = x11_tool_output(&session, "xdotool", &["windowfocus", "--sync", &wid]);
    assert!(x11_tool_output(&session, "xdotool", &["key", "--window", &wid, "k"]).is_some());

    // Part B: wait until w-mid is parked mid-layout in fontification-functions
    // and main is ready for input, then deliver X11 key 'x'.
    wait_until(
        &cap,
        "6(a) worker parked mid-layout and main ready for input",
        &artifacts,
        || {
            assert!(
                editor.0.try_wait().unwrap().is_none(),
                "6(a) editor exited before Part B completed; artifacts: {}",
                artifacts.display()
            );
            mid_ready_path.exists().then_some(())
        },
    );
    let _ = x11_tool_output(&session, "xdotool", &["windowfocus", "--sync", &wid]);
    assert!(x11_tool_output(&session, "xdotool", &["key", "--window", &wid, "x"]).is_some());

    wait_until(&cap, "6(a) result file", &artifacts, || {
        result_path.exists().then_some(())
    });
    fs::write(&exit_ack_path, "ok").unwrap();
    wait_for_exit(&cap, "6(a) editor exit", &artifacts, &mut editor);

    let data = read_json_file(&result_path);
    assert!(
        data["inside_tasks"].as_u64().unwrap() > data["before_tasks"].as_u64().unwrap(),
        "hosted Green lift must spawn a carrier OS thread (got {data})"
    );
    assert_eq!(
        data["layouts_equal"],
        JsonValue::Bool(true),
        "worker layout on real MainNativePump::run must equal main: {data}"
    );
    assert_eq!(data["worker_layout"], data["main_layout"], "{data}");
    assert!(
        data["worker_layout"][2].as_i64().unwrap() > 0
            && data["worker_layout"][3].as_i64().unwrap() > 0
            && data["worker_layout"][5].as_i64().unwrap() == 1,
        "worker layout must measure real multi-line GUI coordinates: {data}"
    );
    assert_eq!(
        data["pump_still_active_after_layout"],
        JsonValue::Bool(true),
        "w-pump must still be blocked on MainNativePump::run when w-layout finishes: {data}"
    );
    assert_eq!(
        data["pump_key"].as_i64(),
        Some(i64::from(b'k')),
        "MainNativePump::run must deliver real X11 key 'k' to w-pump: {data}"
    );
    assert_eq!(
        data["mid_parked"],
        JsonValue::Bool(true),
        "w-mid must park mid-layout inside fontification-functions: {data}"
    );
    assert_eq!(
        data["main_redisplay"],
        JsonValue::Bool(true),
        "main's (redisplay t) must return while w-mid is parked mid-layout: {data}"
    );
    assert_eq!(
        data["main_pre"].as_i64(),
        Some(0),
        "main's (redisplay t) must return before its hook while w-mid holds redisplay: {data}"
    );
    assert_eq!(
        data["main_key"].as_i64(),
        Some(i64::from(b'x')),
        "main's UI input must receive real X11 key 'x' while w-mid is mid-layout: {data}"
    );
    assert!(
        data["mid_elapsed_ms"].as_i64().unwrap() < 4000,
        "main redisplay + input must complete within bound while worker is mid-layout: {data}"
    );
    assert_eq!(
        data["mid_ret"],
        JsonValue::Bool(true),
        "w-mid's parked layout must complete cleanly once released: {data}"
    );
    assert_eq!(
        data["mid_text_present"],
        JsonValue::Bool(true),
        "w-mid's inserted text must persist in buffer: {data}"
    );
}

/// CUT4C-PLAN §1 item 6(b): `font-at` from a hosted Green worker answers
/// identically to main on a realized fontset.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_lift_gate_6b_worker_font_at_matches_main() {
    let root = neomacs_infra::workspace_root();
    let artifacts = scenario_dir(&root, "6b-font-at");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start Xvfb");
    let result_path = artifacts.join("result.json");
    let script_path = artifacts.join("probe.el");
    fs::write(
        &script_path,
        r#";; -*- lexical-binding: t; -*-
(progn
  (with-current-buffer "*scratch*"
    (erase-buffer)
    (insert "Hello world ABC 123\n"))
  (redisplay t)
  (let* ((before-tasks (length (directory-files "/proc/self/task")))
         (desc (lambda (f)
                 (list (if (fontp f) t :false)
                       (format "%s" (font-get f :family))
                       (or (font-get f :size) 0)
                       (format "%s" (font-get f :weight))
                       (or (font-xlfd-name f) ""))))
         (main-desc (with-current-buffer "*scratch*" (funcall desc (font-at 1))))
         (w-out (thread-join
                 (make-thread
                  (lambda ()
                    (let ((inside-tasks (length (directory-files "/proc/self/task")))
                          (worker-desc (with-current-buffer "*scratch*"
                                         (funcall desc (font-at 1)))))
                      (list inside-tasks worker-desc)))
                  "s3b-6b"))))
    (with-temp-file (getenv "S3B_RESULT")
      (insert
       (json-serialize
        `((before_tasks . ,before-tasks)
          (inside_tasks . ,(nth 0 w-out))
          (main_font . ,(vconcat main-desc))
          (worker_font . ,(vconcat (nth 1 w-out)))
          (equal . ,(if (equal main-desc (nth 1 w-out)) t :false)))))))
  (kill-emacs 0))
"#,
    )
    .unwrap();

    let cap = HangCap::from_secs(45);
    let mut editor = spawn_x11_editor(
        &neomacs_binary(&root),
        &script_path,
        &session,
        &artifacts,
        &[
            ("NEOVM_THREADS", "green"),
            ("S3B_RESULT", result_path.to_str().unwrap()),
        ],
    );
    wait_for_exit(&cap, "6(b) editor exit", &artifacts, &mut editor);

    let data = read_json_file(&result_path);
    assert!(
        data["inside_tasks"].as_u64().unwrap() > data["before_tasks"].as_u64().unwrap(),
        "hosted Green lift must spawn a carrier OS thread (got {data})"
    );
    assert_eq!(data["main_font"][0], JsonValue::Bool(true), "{data}");
    assert_eq!(data["worker_font"], data["main_font"], "{data}");
    assert_eq!(data["equal"], JsonValue::Bool(true), "{data}");
}

/// CUT4C-PLAN §1 item 6(f): `(font-family-list)`, `(font-get-system-font)`, and
/// `(clear-font-cache)` from a hosted Green worker answer from the real font
/// catalog identically to main.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_lift_gate_6f_worker_font_catalog_matches_main() {
    let root = neomacs_infra::workspace_root();
    let artifacts = scenario_dir(&root, "6f-font-catalog");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start Xvfb");
    let result_path = artifacts.join("result.json");
    let script_path = artifacts.join("probe.el");
    fs::write(
        &script_path,
        r#";; -*- lexical-binding: t; -*-
(progn
  (redisplay t)
  (let* ((before-tasks (length (directory-files "/proc/self/task")))
         (main-fams (font-family-list))
         (main-sys (font-get-system-font))
         (w-out (thread-join
                 (make-thread
                  (lambda ()
                    (let* ((inside-tasks (length (directory-files "/proc/self/task")))
                           (wfams (font-family-list))
                           (wsys (font-get-system-font))
                           (_ (clear-font-cache))
                           (wfams-after (font-family-list)))
                      (list inside-tasks
                            (length wfams)
                            (if (equal wfams main-fams) t :false)
                            (if (and (car wfams) (member (car wfams) wfams)) t :false)
                            (if (equal wsys main-sys) t :false)
                            (length wfams-after)
                            (if (equal wfams-after main-fams) t :false))))
                  "s3b-6f"))))
    (with-temp-file (getenv "S3B_RESULT")
      (insert
       (json-serialize
        `((before_tasks . ,before-tasks)
          (inside_tasks . ,(nth 0 w-out))
          (main_count . ,(length main-fams))
          (worker_count . ,(nth 1 w-out))
          (fams_equal . ,(nth 2 w-out))
          (first_is_member . ,(nth 3 w-out))
          (sysfont_equal . ,(nth 4 w-out))
          (worker_after_clear_count . ,(nth 5 w-out))
          (fams_after_clear_equal . ,(nth 6 w-out)))))))
  (kill-emacs 0))
"#,
    )
    .unwrap();

    let cap = HangCap::from_secs(45);
    let mut editor = spawn_x11_editor(
        &neomacs_binary(&root),
        &script_path,
        &session,
        &artifacts,
        &[
            ("NEOVM_THREADS", "green"),
            ("S3B_RESULT", result_path.to_str().unwrap()),
        ],
    );
    wait_for_exit(&cap, "6(f) editor exit", &artifacts, &mut editor);

    let data = read_json_file(&result_path);
    assert!(
        data["inside_tasks"].as_u64().unwrap() > data["before_tasks"].as_u64().unwrap(),
        "hosted Green lift must spawn a carrier OS thread (got {data})"
    );
    assert!(data["main_count"].as_u64().unwrap() > 0, "{data}");
    assert_eq!(data["worker_count"], data["main_count"], "{data}");
    assert_eq!(data["fams_equal"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["first_is_member"], JsonValue::Bool(true), "{data}");
    assert_eq!(data["sysfont_equal"], JsonValue::Bool(true), "{data}");
    assert_eq!(
        data["worker_after_clear_count"], data["main_count"],
        "{data}"
    );
    assert_eq!(
        data["fams_after_clear_equal"],
        JsonValue::Bool(true),
        "{data}"
    );
}

/// CUT4C-PLAN §1 item 6(d): a hosted Green worker's `set-frame-position`,
/// `make-frame-invisible`/`make-frame-visible`, `fullscreen`, `x-focus-frame`,
/// and `alpha` drive the real native window (verified via `xwininfo` on X11
/// and `swaymsg -t get_tree` on headless Sway).
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_lift_gate_6d_worker_frame_controls_move_real_window() {
    let root = neomacs_infra::workspace_root();
    let binary = neomacs_binary(&root);

    // Part A (X11): position + invisible/visible observed through real xwininfo.
    {
        let artifacts = scenario_dir(&root, "6d-x11");
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start Xvfb");
        let step_dir = artifacts.join("steps");
        fs::create_dir_all(&step_dir).unwrap();
        let result_path = artifacts.join("result.json");
        let script_path = artifacts.join("probe.el");
        fs::write(
            &script_path,
            r#";; -*- lexical-binding: t; -*-
(progn
  (defun s3b-await-file (path)
    (while (not (file-exists-p path))
      (sit-for 0.02)))
  ;; Task ids, not a count. A length drops when a short-lived thread exits
  ;; between the two samples (seen: before 138, inside 80) even though the
  ;; worker's own id is new.
  (defun s3b-task-ids ()
    (let (ids)
      (dolist (name (directory-files "/proc/self/task"))
        (unless (or (string= name ".") (string= name ".."))
          (setq ids (cons name ids))))
      (vconcat ids)))
  (let* ((steps (getenv "S3B_STEPS"))
         (before-tasks (s3b-task-ids))
         (f (selected-frame)))
    (redisplay t)
    (let ((w-out
           (thread-join
            (make-thread
             (lambda ()
               (let ((inside-tasks (s3b-task-ids)))
                 (set-frame-position f 120 80)
                 (with-temp-file (expand-file-name "pos-done" steps) (insert "1"))
                 (s3b-await-file (expand-file-name "pos-ack" steps))
                 (while (not (equal (frame-position f) '(120 . 80)))
                   (sit-for 0.02))
                 (let ((pos (frame-position f)))
                   (make-frame-invisible f t)
                   (with-temp-file (expand-file-name "invis-done" steps) (insert "1"))
                   (s3b-await-file (expand-file-name "invis-ack" steps))
                   (let ((vis-off (frame-visible-p f)))
                     (make-frame-visible f)
                     (with-temp-file (expand-file-name "vis-done" steps) (insert "1"))
                     (s3b-await-file (expand-file-name "vis-ack" steps))
                     (list inside-tasks
                           (car pos) (cdr pos)
                           (if vis-off t :false)
                           (if (frame-visible-p f) t :false))))))
             "s3b-6d-x11"))))
      (with-temp-file (getenv "S3B_RESULT")
        (insert
         (json-serialize
          `((before_tasks . ,before-tasks)
            (inside_tasks . ,(nth 0 w-out))
            (pos_x . ,(nth 1 w-out))
            (pos_y . ,(nth 2 w-out))
            (vis_off . ,(nth 3 w-out))
            (vis_on . ,(nth 4 w-out))))))))
  (kill-emacs 0))
"#,
        )
        .unwrap();

        let cap = HangCap::from_secs(45);
        let mut editor = spawn_x11_editor(
            &binary,
            &script_path,
            &session,
            &artifacts,
            &[
                ("NEOVM_THREADS", "green"),
                ("S3B_STEPS", step_dir.to_str().unwrap()),
                ("S3B_RESULT", result_path.to_str().unwrap()),
            ],
        );
        let wid = wait_for_x11_window(&cap, &session, &artifacts, &mut editor);

        wait_until(&cap, "worker pos-done", &artifacts, || {
            step_dir.join("pos-done").exists().then_some(())
        });
        let moved = wait_until(&cap, "X11 window moved to (120, 80)", &artifacts, || {
            let g = read_xwin_geometry(&session, &wid)?;
            (g.x == 120 && g.y == 80).then_some(g)
        });
        assert_eq!((moved.x, moved.y), (120, 80));
        fs::write(step_dir.join("pos-ack"), "ok").unwrap();

        wait_until(&cap, "worker invis-done", &artifacts, || {
            step_dir.join("invis-done").exists().then_some(())
        });
        let unmapped = wait_until(&cap, "X11 window unmapped", &artifacts, || {
            let g = read_xwin_geometry(&session, &wid)?;
            (g.map_state == "IsUnMapped").then_some(g)
        });
        assert_eq!(unmapped.map_state, "IsUnMapped");
        fs::write(step_dir.join("invis-ack"), "ok").unwrap();

        wait_until(&cap, "worker vis-done", &artifacts, || {
            step_dir.join("vis-done").exists().then_some(())
        });
        let remapped = wait_until(&cap, "X11 window remapped", &artifacts, || {
            let g = read_xwin_geometry(&session, &wid)?;
            (g.map_state == "IsViewable").then_some(g)
        });
        assert_eq!(remapped.map_state, "IsViewable");
        fs::write(step_dir.join("vis-ack"), "ok").unwrap();

        wait_for_exit(&cap, "6(d) X11 editor exit", &artifacts, &mut editor);
        let data = read_json_file(&result_path);
        let before = data["before_tasks"].as_array().expect("before_tasks ids");
        let inside = data["inside_tasks"].as_array().expect("inside_tasks ids");
        assert!(
            inside.iter().any(|tid| !before.contains(tid)),
            "worker added no task id; {data}"
        );
        assert_eq!(data["pos_x"], JsonValue::from(120), "{data}");
        assert_eq!(data["pos_y"], JsonValue::from(80), "{data}");
        assert_eq!(data["vis_off"], JsonValue::Bool(false), "{data}");
        assert_eq!(data["vis_on"], JsonValue::Bool(true), "{data}");
    }

    // Part B (headless Sway): real WM fullscreen, focus, and alpha.
    {
        let artifacts = scenario_dir(&root, "6d-sway");
        let (display, ipc) =
            start_sway_session(&artifacts, "for_window [app_id=\".*\"] floating enable");
        let step_dir = artifacts.join("steps");
        fs::create_dir_all(&step_dir).unwrap();
        let result_path = artifacts.join("result.json");
        let script_path = artifacts.join("probe.el");
        fs::write(
            &script_path,
            r#";; -*- lexical-binding: t; -*-
(progn
  ;; The worker waits here while the main thread is inside `thread-join`.
  ;; Yield so the display loop can ack the compositor configure; otherwise
  ;; Sway keeps the old fullscreen size until the hang cap.
  (defun s3b-await-file (path)
    (while (not (file-exists-p path))
      (thread-yield)
      (sit-for 0.02)))
  (let* ((steps (getenv "S3B_STEPS"))
         (f (selected-frame)))
    (redisplay t)
    (with-temp-file (expand-file-name "init-done" steps) (insert "1"))
    (s3b-await-file (expand-file-name "init-ack" steps))
    (let ((w-out
           (thread-join
            (make-thread
             (lambda ()
               (modify-frame-parameters f '((fullscreen . fullboth)))
               (with-temp-file (expand-file-name "fs-on-done" steps) (insert "1"))
               (s3b-await-file (expand-file-name "fs-on-ack" steps))
               (let ((fs-on (format "%s" (frame-parameter f 'fullscreen))))
                 (modify-frame-parameters f '((fullscreen . nil)))
                 (with-temp-file (expand-file-name "fs-off-done" steps) (insert "1"))
                 (s3b-await-file (expand-file-name "fs-off-ack" steps))
                 (modify-frame-parameters f '((alpha . (75 . 75))))
                 (x-focus-frame f)
                 (with-temp-file (expand-file-name "focus-done" steps) (insert "1"))
                 (s3b-await-file (expand-file-name "focus-ack" steps))
                 (list fs-on
                       (format "%s" (frame-parameter f 'fullscreen))
                       (format "%S" (frame-parameter f 'alpha)))))
             "s3b-6d-sway"))))
      (with-temp-file (getenv "S3B_RESULT")
        (insert
         (json-serialize
          `((fs_on . ,(nth 0 w-out))
            (fs_off . ,(nth 1 w-out))
            (alpha . ,(nth 2 w-out))))))))
  (kill-emacs 0))
"#,
        )
        .unwrap();

        // One cap for the whole Sway half. 45s expired once under CPU
        // saturation while fullscreen had already turned on and the
        // unfullscreen configure had not landed yet.
        let cap = HangCap::from_secs(90);
        let mut cmd = Command::new(&binary);
        cmd.args(["-Q", "-l"])
            .arg(&script_path)
            .envs(display.env().iter().map(|(k, v)| (k, v)))
            .env_remove("DISPLAY")
            .env("WINIT_UNIX_BACKEND", "wayland")
            .env("WGPU_BACKEND", "vulkan")
            .env("NEOVM_THREADS", "green")
            .env("S3B_STEPS", &step_dir)
            .env("S3B_RESULT", &result_path)
            .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
            .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
            .stdin(Stdio::null());
        let mut editor = ChildGuard(cmd.spawn().expect("spawn Wayland editor"));
        let pid = editor.0.id();

        wait_until(&cap, "Sway init-done", &artifacts, || {
            step_dir.join("init-done").exists().then_some(())
        });
        let initial = wait_until(&cap, "Sway initial window", &artifacts, || {
            sway_find_window(&ipc, pid)
        });
        assert_eq!(initial.fullscreen_mode, 0, "{initial:?}");
        fs::write(step_dir.join("init-ack"), "ok").unwrap();

        wait_until(&cap, "worker fs-on-done", &artifacts, || {
            step_dir.join("fs-on-done").exists().then_some(())
        });
        let fs_on = wait_until(&cap, "Sway fullscreen_mode == 1", &artifacts, || {
            let w = sway_find_window(&ipc, pid)?;
            (w.fullscreen_mode == 1 && w.width == 1280 && w.height == 800).then_some(w)
        });
        assert_eq!(
            (fs_on.fullscreen_mode, fs_on.width, fs_on.height),
            (1, 1280, 800)
        );
        fs::write(step_dir.join("fs-on-ack"), "ok").unwrap();

        wait_until(&cap, "worker fs-off-done", &artifacts, || {
            step_dir.join("fs-off-done").exists().then_some(())
        });
        let fs_off = wait_until(&cap, "Sway fullscreen_mode == 0", &artifacts, || {
            let w = sway_find_window(&ipc, pid)?;
            (w.fullscreen_mode == 0 && w.width < 1280).then_some(w)
        });
        assert_eq!(fs_off.fullscreen_mode, 0);
        fs::write(step_dir.join("fs-off-ack"), "ok").unwrap();

        wait_until(&cap, "worker focus-done", &artifacts, || {
            step_dir.join("focus-done").exists().then_some(())
        });
        let focused = wait_until(&cap, "Sway focused == true", &artifacts, || {
            let w = sway_find_window(&ipc, pid)?;
            w.focused.then_some(w)
        });
        assert!(focused.focused);
        fs::write(step_dir.join("focus-ack"), "ok").unwrap();

        wait_for_exit(&cap, "6(d) Sway editor exit", &artifacts, &mut editor);
        let data = read_json_file(&result_path);
        assert_eq!(data["fs_on"], JsonValue::from("fullboth"), "{data}");
        assert_eq!(data["fs_off"], JsonValue::from("nil"), "{data}");
        assert_eq!(data["alpha"], JsonValue::from("(75 . 75)"), "{data}");
    }
}

/// CUT4C-PLAN §1 item 6(e): a hosted Green worker's `set-frame-size` and
/// `(modify-frame-parameters nil '((width . W) (height . H)))` resize the real
/// native window, and `frame-pixel-width`/`-height` then agree with the window
/// manager just as on main.
#[test]
fn s3b_lift_gate_6e_worker_frame_resizes_match_real_window_manager() {
    let root = neomacs_infra::workspace_root();
    let binary = neomacs_binary(&root);

    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
    )]
    fn run_resize_probe(
        root: &Path,
        binary: &Path,
        on_worker: bool,
    ) -> (JsonValue, Vec<(i32, i32)>) {
        let label = if on_worker { "6e-worker" } else { "6e-main" };
        let artifacts = scenario_dir(root, label);
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start Xvfb");
        let step_dir = artifacts.join("steps");
        fs::create_dir_all(&step_dir).unwrap();
        let result_path = artifacts.join("result.json");
        let script_path = artifacts.join("probe.el");
        let runner_form = if on_worker {
            r#"(thread-join (make-thread body "s3b-6e"))"#
        } else {
            r#"(funcall body)"#
        };
        fs::write(
            &script_path,
            format!(
                r#";; -*- lexical-binding: t; -*-
(progn
  (defun s3b-await-file (path)
    (while (not (file-exists-p path))
      (sit-for 0.02)))
  (defun s3b-await-frame-px-change (f prev-px)
    ;; GNU Emacs 31.1 (`src/gtkutil.c:1255-1275`, `src/xterm.c:28432-28476`):
    ;; when `x-wait-for-event-timeout` (default 0.1s) expires under CPU load
    ;; before ConfigureNotify arrives, `frame-pixel-width`/`height` still
    ;; report the previous size until Emacs processes the resize event.
    ;; `s1-ack`/`s2-ack` only prove Xorg applied the resize (`xwininfo`), not
    ;; that Emacs has drained ConfigureNotify yet; settle boundedly in Lisp.
    (let ((deadline (+ (float-time) 5.0))
          (cur (list (frame-pixel-width f) (frame-pixel-height f))))
      (while (and (equal cur prev-px) (< (float-time) deadline))
        (sit-for 0.02)
        (setq cur (list (frame-pixel-width f) (frame-pixel-height f))))
      cur))
  (let* ((steps (getenv "S3B_STEPS"))
         (f (selected-frame))
         (body
          (lambda ()
            (let ((init-px (list (frame-pixel-width f) (frame-pixel-height f))))
              (with-temp-file (expand-file-name "init-done" steps) (insert "1"))
              (s3b-await-file (expand-file-name "init-ack" steps))
              (set-frame-size f 90 30)
              (with-temp-file (expand-file-name "s1-done" steps) (insert "1"))
              (s3b-await-file (expand-file-name "s1-ack" steps))
              (let ((s1-px (s3b-await-frame-px-change f init-px)))
                (modify-frame-parameters f '((width . 100) (height . 35)))
                (with-temp-file (expand-file-name "s2-done" steps) (insert "1"))
                (s3b-await-file (expand-file-name "s2-ack" steps))
                (let ((s2-px (s3b-await-frame-px-change f s1-px)))
                  (list init-px s1-px s2-px)))))))
    (redisplay t)
    (let ((out {runner_form}))
      (with-temp-file (getenv "S3B_RESULT")
        (insert
         (json-serialize
          `((init_px . ,(vconcat (nth 0 out)))
            (s1_px . ,(vconcat (nth 1 out)))
            (s2_px . ,(vconcat (nth 2 out)))))))))
  (kill-emacs 0))
"#
            ),
        )
        .unwrap();

        let cap = HangCap::from_secs(45);
        let mut editor = spawn_x11_editor(
            binary,
            &script_path,
            &session,
            &artifacts,
            &[
                ("NEOVM_THREADS", "green"),
                ("S3B_STEPS", step_dir.to_str().unwrap()),
                ("S3B_RESULT", result_path.to_str().unwrap()),
            ],
        );
        let wid = wait_for_x11_window(&cap, &session, &artifacts, &mut editor);

        wait_until(&cap, "init-done", &artifacts, || {
            step_dir.join("init-done").exists().then_some(())
        });
        let g0 = wait_until(&cap, "initial X11 geometry", &artifacts, || {
            read_xwin_geometry(&session, &wid)
        });
        fs::write(step_dir.join("init-ack"), "ok").unwrap();

        wait_until(&cap, "s1-done", &artifacts, || {
            step_dir.join("s1-done").exists().then_some(())
        });
        let g1 = wait_until(&cap, "X11 resize after set-frame-size", &artifacts, || {
            let g = read_xwin_geometry(&session, &wid)?;
            (g.width != g0.width || g.height != g0.height).then_some(g)
        });
        fs::write(step_dir.join("s1-ack"), "ok").unwrap();

        wait_until(&cap, "s2-done", &artifacts, || {
            step_dir.join("s2-done").exists().then_some(())
        });
        let g2 = wait_until(
            &cap,
            "X11 resize after modify-frame-parameters",
            &artifacts,
            || {
                let g = read_xwin_geometry(&session, &wid)?;
                (g.width != g1.width || g.height != g1.height).then_some(g)
            },
        );
        fs::write(step_dir.join("s2-ack"), "ok").unwrap();

        wait_for_exit(&cap, label, &artifacts, &mut editor);
        (
            read_json_file(&result_path),
            vec![
                (g0.width, g0.height),
                (g1.width, g1.height),
                (g2.width, g2.height),
            ],
        )
    }

    let (main_px, main_wm) = run_resize_probe(&root, &binary, false);
    let (worker_px, worker_wm) = run_resize_probe(&root, &binary, true);

    assert_eq!(worker_wm, main_wm, "real X11 window sizes must match main");
    assert_eq!(worker_px, main_px, "frame-pixel-* must match main");
    // X11 window width matches frame-pixel-width at every step, and height
    // delta matches frame-pixel-height delta (constant menu/tool bar chrome).
    let chrome_h = worker_wm[0].1 - worker_px["init_px"][1].as_i64().unwrap() as i32;
    for (key, wm) in [
        ("init_px", worker_wm[0]),
        ("s1_px", worker_wm[1]),
        ("s2_px", worker_wm[2]),
    ] {
        assert_eq!(worker_px[key][0].as_i64().unwrap() as i32, wm.0, "{key}");
        assert_eq!(
            worker_px[key][1].as_i64().unwrap() as i32 + chrome_h,
            wm.1,
            "{key}"
        );
    }
}

/// CUT4C-PLAN §1 item 6(c) (S3b.1 class 8): a real `SystemFontsChanged` event
/// arrives while a hosted Green worker is parked in `read-event` and main is
/// parked in `thread-join`. The real display host applies the system-font
/// update on main and the worker receives its keys in order.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_lift_gate_6c_worker_read_event_services_system_fonts_and_preserves_key_order() {
    let root = neomacs_infra::workspace_root();
    let artifacts = scenario_dir(&root, "6c-system-fonts");
    let schemas = artifacts.join("schemas");
    let config = artifacts.join("settings-config");
    fs::create_dir_all(&schemas).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::copy(
        root.join("crates/neomacs-gui-tests/fixtures/desktop-font-live.gschema.xml"),
        schemas.join("desktop-font-live.gschema.xml"),
    )
    .unwrap();
    assert!(
        Command::new("glib-compile-schemas")
            .arg(&schemas)
            .status()
            .expect("install glib-compile-schemas")
            .success()
    );

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start Xvfb");
    let ready_path = artifacts.join("ready");
    let font_applied_path = artifacts.join("font-applied");
    let key1_path = artifacts.join("key1");
    let exit_ack_path = artifacts.join("exit-ack");
    let result_path = artifacts.join("result.json");
    let script_path = artifacts.join("probe.el");
    fs::write(
        &script_path,
        r#";; -*- lexical-binding: t; -*-
(run-with-idle-timer
 0.1 nil
 (lambda ()
   (let* ((before (font-get-system-font))
          (w (make-thread
              (lambda ()
                (with-temp-file (getenv "S3B_READY") (insert "ready"))
                (let ((keys nil))
                  ;; Pump `read-event' on the worker while main is parked in
                  ;; `thread-join' until the real display host applies the
                  ;; SystemFontsChanged event on main.
                  (while (not (equal (font-get-system-font) "DejaVu Sans Mono 16"))
                    (let ((ev (read-event nil nil 0.05)))
                      (when ev (push ev keys))))
                  (with-temp-file (getenv "S3B_FONT_APPLIED") (insert "applied"))
                  (while (< (length keys) 1)
                    (let ((ev (read-event nil nil 30)))
                      (when ev (push ev keys))))
                  (with-temp-file (getenv "S3B_KEY1") (insert "k1"))
                  (while (< (length keys) 2)
                    (let ((ev (read-event nil nil 30)))
                      (when ev (push ev keys))))
                  (nreverse keys)))
              "s3b-6c-w"))
          (keys (thread-join w))
          (after (font-get-system-font)))
     (with-temp-file (getenv "S3B_RESULT")
       (insert
        (json-serialize
         `((before . ,before)
           (after . ,after)
           (keys . ,(vconcat keys))))))
     (while (not (file-exists-p (getenv "S3B_EXIT_ACK")))
       (accept-process-output nil 0.02))
     (kill-emacs 0))))
"#,
    )
    .unwrap();

    let cap = HangCap::from_secs(45);
    let mut editor = spawn_x11_editor(
        &neomacs_binary(&root),
        &script_path,
        &session,
        &artifacts,
        &[
            ("NEOVM_THREADS", "green"),
            ("GSETTINGS_BACKEND", "keyfile"),
            ("GSETTINGS_SCHEMA_DIR", schemas.to_str().unwrap()),
            ("XDG_CONFIG_HOME", config.to_str().unwrap()),
            ("S3B_READY", ready_path.to_str().unwrap()),
            ("S3B_FONT_APPLIED", font_applied_path.to_str().unwrap()),
            ("S3B_KEY1", key1_path.to_str().unwrap()),
            ("S3B_EXIT_ACK", exit_ack_path.to_str().unwrap()),
            ("S3B_RESULT", result_path.to_str().unwrap()),
        ],
    );
    let wid = wait_for_x11_window(&cap, &session, &artifacts, &mut editor);
    wait_until(&cap, "worker ready in read-event", &artifacts, || {
        ready_path.exists().then_some(())
    });

    assert!(
        Command::new("gsettings")
            .args([
                "set",
                "org.gnome.desktop.interface",
                "monospace-font-name",
                "DejaVu Sans Mono 16",
            ])
            .env("GSETTINGS_BACKEND", "keyfile")
            .env("GSETTINGS_SCHEMA_DIR", &schemas)
            .env("XDG_CONFIG_HOME", &config)
            .status()
            .expect("install gsettings")
            .success()
    );
    wait_until(
        &cap,
        "SystemFontsChanged applied on main while worker in read-event",
        &artifacts,
        || font_applied_path.exists().then_some(()),
    );

    let _ = x11_tool_output(&session, "xdotool", &["windowfocus", "--sync", &wid]);
    assert!(x11_tool_output(&session, "xdotool", &["key", "--window", &wid, "a"]).is_some());
    wait_until(&cap, "worker read first key 'a'", &artifacts, || {
        key1_path.exists().then_some(())
    });
    assert!(x11_tool_output(&session, "xdotool", &["key", "--window", &wid, "b"]).is_some());

    wait_until(&cap, "6(c) result file", &artifacts, || {
        result_path.exists().then_some(())
    });
    fs::write(&exit_ack_path, "ok").unwrap();
    wait_for_exit(&cap, "6(c) editor exit", &artifacts, &mut editor);

    let data = read_json_file(&result_path);
    assert_eq!(data["before"], JsonValue::from("Ubuntu Mono 13"), "{data}");
    assert_eq!(
        data["after"],
        JsonValue::from("DejaVu Sans Mono 16"),
        "{data}"
    );
    assert_eq!(data["keys"], serde_json::json!([97, 98]), "{data}");
}

/// CUT4C-PLAN §1 item 7(a): `x-popup-menu` from a worker + Escape produces
/// `(quit (quit))` on both the attested GNU 31.1 oracle and hosted Green.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn s3b_lift_gate_7a_worker_x_popup_menu_escape_signals_quit_like_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );

    let popup_form = r#";; -*- lexical-binding: t; -*-
(run-with-idle-timer
 0.2 nil
 (lambda ()
   (defvar r7-p 'unset)
   (let ((w (make-thread
             (lambda ()
               (setq r7-p
                     (condition-case e
                         (progn
                           (run-at-time 0.3 nil
                                        (lambda ()
                                          (with-temp-file (getenv "R6_READY")
                                            (insert "ready"))))
                           (x-popup-menu (list '(10 10) (selected-window))
                                         '("R7" ("Pane" ("Alpha" . alpha) ("Beta" . beta)))))
                       (error (list 'error e))
                       (quit (list 'quit e)))))
             "popup-w")))
     (thread-join w)
     (with-temp-file (getenv "R5_RESULT")
       (princ "OK " (current-buffer))
       (prin1 (list :popup r7-p) (current-buffer)))
     (kill-emacs 0))))
"#;

    // 1. Attested GNU 31.1 oracle on private Xvfb + xdotool Escape.
    let gnu_result = {
        let artifacts = scenario_dir(&root, "7a-gnu");
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start Xvfb");
        let ready_path = artifacts.join("ready");
        let result_path = artifacts.join("result");
        let script_path = artifacts.join("popup.el");
        fs::write(&script_path, popup_form).unwrap();

        let cap = HangCap::from_secs(45);
        let mut gnu = spawn_x11_editor(
            &oracle.executable_path(),
            &script_path,
            &session,
            &artifacts,
            &[
                ("R6_READY", ready_path.to_str().unwrap()),
                ("R5_RESULT", result_path.to_str().unwrap()),
            ],
        );
        wait_until(&cap, "GNU 7(a) ready", &artifacts, || {
            ready_path.exists().then_some(())
        });
        assert!(x11_tool_output(&session, "xdotool", &["key", "Escape"]).is_some());
        wait_for_exit(&cap, "GNU 7(a) exit", &artifacts, &mut gnu);
        fs::read_to_string(&result_path).unwrap().trim().to_owned()
    };
    assert_eq!(gnu_result, "OK (:popup (quit (quit)))");

    // 2. Hosted Green Neomacs on private headless Sway + wtype Escape.
    let neo_result = {
        let artifacts = scenario_dir(&root, "7a-neo");
        let (display, _ipc) = start_sway_session(&artifacts, "");
        let ready_path = artifacts.join("ready");
        let result_path = artifacts.join("result");
        let wayland_log = artifacts.join("wayland.log");
        let script_path = artifacts.join("popup.el");
        fs::write(&script_path, popup_form).unwrap();

        let cap = HangCap::from_secs(45);
        let mut cmd = Command::new(neomacs_binary(&root));
        cmd.args(["-Q", "-l"])
            .arg(&script_path)
            .envs(display.env().iter().map(|(k, v)| (k, v)))
            .env_remove("DISPLAY")
            .env("WINIT_UNIX_BACKEND", "wayland")
            .env("WGPU_BACKEND", "vulkan")
            .env("WAYLAND_DEBUG", "1")
            .env("NEOVM_THREADS", "green")
            .env("R6_READY", &ready_path)
            .env("R5_RESULT", &result_path)
            .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
            .stderr(fs::File::create(&wayland_log).unwrap())
            .stdin(Stdio::null());
        let mut neo = ChildGuard(cmd.spawn().expect("spawn Wayland Neomacs"));

        wait_until(
            &cap,
            "Neo 7(a) ready + configured xdg_popup",
            &artifacts,
            || {
                assert!(
                    neo.0.try_wait().unwrap().is_none(),
                    "Neomacs exited before popup was ready; artifacts: {}",
                    artifacts.display()
                );
                if !ready_path.exists() {
                    return None;
                }
                let log = fs::read_to_string(&wayland_log).ok()?;
                let configured = log.lines().any(|line| {
                    let clean = neomacs_gui_tests::interaction::strip_ansi(line);
                    clean.contains("xdg_popup") && clean.contains(".configure(")
                });
                configured.then_some(())
            },
        );
        send_wtype_keys(&display, &["-k", "Escape"]);
        wait_for_exit(&cap, "Neo 7(a) exit", &artifacts, &mut neo);
        fs::read_to_string(&result_path).unwrap().trim().to_owned()
    };
    assert_eq!(neo_result, gnu_result);
}

/// CUT4C-PLAN §1 item 7(c): `while-no-input` on a worker while main is idle in
/// its command loop and receives real key `x`: main always self-inserts `"x"`,
/// the worker returns `t` or `done` (never consuming the key), matching the
/// attested GNU 31.1 oracle contract.
#[test]
fn s3b_lift_gate_7c_worker_while_no_input_never_consumes_main_key() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );

    let wni_form = r#";; -*- lexical-binding: t; -*-
(progn
  (setq inhibit-startup-screen t)
  (switch-to-buffer "*scratch*")
  (defvar r8-w 'unset)
  (defvar r8-pmax nil)
  (defvar r8-started nil)
  (defvar r8-focus-timer nil)
  (setq r8-focus-timer
        (run-with-timer
         0.05 0.05
         (lambda ()
           (when (and (not r8-started) (frame-focus-state))
             (setq r8-started t)
             (cancel-timer r8-focus-timer)
             (switch-to-buffer "*scratch*")
             (goto-char (point-max))
             (setq r8-pmax (point-max))
             (when (getenv "R6_KEY_SEEN")
               (add-hook 'after-change-functions
                         (lambda (&rest _)
                           (when (and (> (point-max) r8-pmax)
                                      (not (file-exists-p (getenv "R6_KEY_SEEN"))))
                             (with-temp-file (getenv "R6_KEY_SEEN")
                               (insert "seen"))))
                         nil t))
             (make-thread (lambda ()
                            (setq r8-w (while-no-input (sleep-for 2) 'done)))
                          "wni-w")
             (run-at-time
              0.2 nil
              (lambda ()
                (with-temp-file (getenv "R6_READY") (insert "ready"))))
             (run-at-time
              2.8 nil
              (lambda ()
                (with-temp-file (getenv "R5_RESULT")
                  (insert
                   (json-serialize
                    `((worker . ,(format "%S" r8-w))
                      (main_inserted . ,(with-current-buffer "*scratch*"
                                          (buffer-substring-no-properties r8-pmax (point-max))))))))
                (kill-emacs 0))))))))
"#;

    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
    )]
    fn run_wni(
        root: &Path,
        label: &str,
        binary: &Path,
        extra_env: &[(&str, &str)],
        form: &str,
        retry_gnu_delivery: bool,
    ) -> JsonValue {
        let artifacts = scenario_dir(root, label);
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start Xvfb");
        let ready_path = artifacts.join("ready");
        let key_seen_path = artifacts.join("key-seen");
        let result_path = artifacts.join("result.json");
        let script_path = artifacts.join("wni.el");
        fs::write(&script_path, form).unwrap();

        let mut env: Vec<(&str, &str)> = extra_env.to_vec();
        env.push(("R6_READY", ready_path.to_str().unwrap()));
        env.push(("R6_KEY_SEEN", key_seen_path.to_str().unwrap()));
        env.push(("R5_RESULT", result_path.to_str().unwrap()));

        let cap = HangCap::from_secs(45);
        let mut editor = spawn_x11_editor(binary, &script_path, &session, &artifacts, &env);
        // Keep asserting X11 focus while waiting for the editor's own
        // `(frame-focus-state)` to flip to `t` and publish `R6_READY`.
        wait_until(&cap, "7(c) focused and ready", &artifacts, || {
            let _ = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
            ready_path.exists().then_some(())
        });
        let _ = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
        if retry_gnu_delivery {
            // On bare Xvfb, GTK3 in the GNU oracle can occasionally drop an
            // XTest keystroke despite IsViewable + FocusIn. Verify delivery
            // via `R6_KEY_SEEN` and retry every ~20 poll ticks under HangCap
            // on the GNU twin only.
            let mut poll_ticks: u32 = 0;
            wait_until(&cap, "7(c) GNU oracle received key 'x'", &artifacts, || {
                if key_seen_path.exists() {
                    return Some(());
                }
                assert!(
                    editor.0.try_wait().unwrap().is_none(),
                    "GNU oracle exited before receiving key 'x'; artifacts: {}",
                    artifacts.display()
                );
                if poll_ticks.is_multiple_of(20) {
                    let _ = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
                    assert!(x11_tool_output(&session, "xdotool", &["key", "x"]).is_some());
                }
                poll_ticks += 1;
                None
            });
        } else {
            // Omit `--window` so xdotool uses XTest instead of synthetic
            // XSendEvent. Never retry Neomacs: a swallowed key must fail.
            assert!(x11_tool_output(&session, "xdotool", &["key", "x"]).is_some());
        }
        wait_for_exit(&cap, label, &artifacts, &mut editor);
        read_json_file(&result_path)
    }

    let gnu = run_wni(
        &root,
        "7c-gnu",
        &oracle.executable_path(),
        &[],
        wni_form,
        true,
    );
    assert_eq!(gnu["main_inserted"], JsonValue::from("x"), "GNU: {gnu}");
    assert!(
        matches!(gnu["worker"].as_str(), Some("t" | "done")),
        "GNU worker must return t or done: {gnu}"
    );

    let neo = run_wni(
        &root,
        "7c-neo",
        &neomacs_binary(&root),
        &[("NEOVM_THREADS", "green")],
        wni_form,
        false,
    );
    assert_eq!(neo["main_inserted"], JsonValue::from("x"), "Neo: {neo}");
    assert!(
        matches!(neo["worker"].as_str(), Some("t" | "done")),
        "Neo worker must return t or done, never consuming the key: {neo}"
    );
}

/// CUT4C-PLAN §1 item 7(c) deterministic variant 1: while main is parked in
/// `(thread-join w)` so its command loop cannot consume input, a real X11 key
/// `'x'` arrives and the worker (without yielding/sleeping after the key) calls
/// `(input-pending-p)`. Both the attested GNU 31.1 oracle and hosted Green
/// Neomacs must return `t` on the worker (catching any worker blind to host
/// input) and still self-insert `"x"` on main once `thread-join` returns.
#[test]
fn s3b_lift_gate_7c_worker_input_pending_p_sees_host_key_without_consuming() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );

    let form = r#";; -*- lexical-binding: t; -*-
(progn
  (setq inhibit-startup-screen t)
  (switch-to-buffer "*scratch*")
  (defvar r7c-pending 'unset)
  (defvar r7c-pmax nil)
  (run-with-idle-timer
   0.2 nil
   (lambda ()
     (switch-to-buffer "*scratch*")
     (goto-char (point-max))
     (setq r7c-pmax (point-max))
     (let ((w (make-thread
               (lambda ()
                 (with-temp-file (getenv "R6_READY") (insert "ready"))
                 ;; Poll `(input-pending-p)` in a busy loop without sleeping or
                 ;; yielding: a worker blind to host input spins until the
                 ;; deadline and reports nil, while a live host-input reader
                 ;; observes t immediately without consuming the key.
                 (let ((deadline (+ (float-time) 5.0))
                       (seen nil))
                   (while (and (null seen) (< (float-time) deadline))
                     (setq seen (input-pending-p)))
                   (setq r7c-pending seen)))
               "pend-w")))
       (thread-join w))
     (run-at-time
      0.3 nil
      (lambda ()
        (with-temp-file (getenv "R5_RESULT")
          (insert
           (json-serialize
            `((pending . ,(if r7c-pending t :false))
              (main_inserted . ,(with-current-buffer "*scratch*"
                                  (buffer-substring-no-properties r7c-pmax (point-max))))))))
        (kill-emacs 0))))))
"#;

    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
    )]
    fn run_case(
        root: &Path,
        label: &str,
        binary: &Path,
        extra_env: &[(&str, &str)],
        form: &str,
    ) -> JsonValue {
        let artifacts = scenario_dir(root, label);
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start Xvfb");
        let ready_path = artifacts.join("ready");
        let result_path = artifacts.join("result.json");
        let script_path = artifacts.join("pending.el");
        fs::write(&script_path, form).unwrap();

        let mut env: Vec<(&str, &str)> = extra_env.to_vec();
        env.push(("R6_READY", ready_path.to_str().unwrap()));
        env.push(("R5_RESULT", result_path.to_str().unwrap()));

        let cap = HangCap::from_secs(45);
        let mut editor = spawn_x11_editor(binary, &script_path, &session, &artifacts, &env);
        let _wid = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
        wait_until(&cap, "7(c)-pending ready", &artifacts, || {
            ready_path.exists().then_some(())
        });
        let _ = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
        assert!(x11_tool_output(&session, "xdotool", &["key", "x"]).is_some());
        wait_for_exit(&cap, label, &artifacts, &mut editor);
        read_json_file(&result_path)
    }

    let gnu = run_case(
        &root,
        "7c-pending-gnu",
        &oracle.executable_path(),
        &[],
        form,
    );
    assert_eq!(gnu["pending"], JsonValue::Bool(true), "GNU: {gnu}");
    assert_eq!(gnu["main_inserted"], JsonValue::from("x"), "GNU: {gnu}");

    let neo = run_case(
        &root,
        "7c-pending-neo",
        &neomacs_binary(&root),
        &[("NEOVM_THREADS", "green")],
        form,
    );
    assert_eq!(
        neo["pending"],
        JsonValue::Bool(true),
        "Neo worker must see host input via (input-pending-p): {neo}"
    );
    assert_eq!(
        neo["main_inserted"],
        JsonValue::from("x"),
        "Neo main must still self-insert the key after worker (input-pending-p): {neo}"
    );
}

/// CUT4C-PLAN §1 item 7(c) deterministic variant 2: while main is parked in
/// `(thread-join w)` so its command loop cannot race on the key, a real X11
/// key `'x'` arrives during the worker's `(while-no-input (sleep-for 2) 'done)`.
/// Both the attested GNU 31.1 oracle and hosted Green Neomacs must abort
/// `while-no-input` promptly with `t` (never `done`) and still self-insert
/// `"x"` on main once `thread-join` returns.
#[test]
fn s3b_lift_gate_7c_worker_while_no_input_wakes_on_host_key_without_consuming() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );

    let form = r#";; -*- lexical-binding: t; -*-
(progn
  (setq inhibit-startup-screen t)
  (switch-to-buffer "*scratch*")
  (defvar r7c-wni 'unset)
  (defvar r7c-ms -1)
  (defvar r7c-pmax nil)
  (run-with-idle-timer
   0.2 nil
   (lambda ()
     (switch-to-buffer "*scratch*")
     (goto-char (point-max))
     (setq r7c-pmax (point-max))
     (let* ((t0 (float-time))
            (w (make-thread
                (lambda ()
                  (setq r7c-wni
                        (while-no-input
                          (with-temp-file (getenv "R6_READY") (insert "ready"))
                          (sleep-for 2)
                          'done)))
                "wni-det-w")))
       (thread-join w)
       (setq r7c-ms (round (* 1000.0 (- (float-time) t0)))))
     (run-at-time
      0.3 nil
      (lambda ()
        (with-temp-file (getenv "R5_RESULT")
          (insert
           (json-serialize
            `((worker . ,(format "%S" r7c-wni))
              (elapsed_ms . ,r7c-ms)
              (main_inserted . ,(with-current-buffer "*scratch*"
                                  (buffer-substring-no-properties r7c-pmax (point-max))))))))
        (kill-emacs 0))))))
"#;

    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
    )]
    fn run_case(
        root: &Path,
        label: &str,
        binary: &Path,
        extra_env: &[(&str, &str)],
        form: &str,
    ) -> JsonValue {
        let artifacts = scenario_dir(root, label);
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&artifacts.join("session"))
            .expect("start Xvfb");
        let ready_path = artifacts.join("ready");
        let result_path = artifacts.join("result.json");
        let script_path = artifacts.join("wni-det.el");
        fs::write(&script_path, form).unwrap();

        let mut env: Vec<(&str, &str)> = extra_env.to_vec();
        env.push(("R6_READY", ready_path.to_str().unwrap()));
        env.push(("R5_RESULT", result_path.to_str().unwrap()));

        let cap = HangCap::from_secs(45);
        let mut editor = spawn_x11_editor(binary, &script_path, &session, &artifacts, &env);
        let _wid = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
        wait_until(&cap, "7(c)-wni-det ready", &artifacts, || {
            ready_path.exists().then_some(())
        });
        let _ = wait_for_x11_focus(&cap, &session, &artifacts, &mut editor);
        assert!(x11_tool_output(&session, "xdotool", &["key", "x"]).is_some());
        wait_for_exit(&cap, label, &artifacts, &mut editor);
        read_json_file(&result_path)
    }

    let gnu = run_case(
        &root,
        "7c-wni-det-gnu",
        &oracle.executable_path(),
        &[],
        form,
    );
    assert_eq!(gnu["worker"], JsonValue::from("t"), "GNU: {gnu}");
    assert!(
        gnu["elapsed_ms"].as_i64().unwrap() < 1500,
        "GNU while-no-input must wake promptly on key: {gnu}"
    );
    assert_eq!(gnu["main_inserted"], JsonValue::from("x"), "GNU: {gnu}");

    let neo = run_case(
        &root,
        "7c-wni-det-neo",
        &neomacs_binary(&root),
        &[("NEOVM_THREADS", "green")],
        form,
    );
    assert_eq!(
        neo["worker"],
        JsonValue::from("t"),
        "Neo worker while-no-input must return t when key arrives during wait: {neo}"
    );
    assert!(
        neo["elapsed_ms"].as_i64().unwrap() < 1500,
        "Neo while-no-input must wake promptly on key: {neo}"
    );
    assert_eq!(
        neo["main_inserted"],
        JsonValue::from("x"),
        "Neo main must still self-insert the key after worker while-no-input: {neo}"
    );
}
