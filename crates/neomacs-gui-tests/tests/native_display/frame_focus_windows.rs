//! #395: observed Windows focus must select the frame receiving real keys.
//!
//! Focus transitions (`WM_KILLFOCUS` / `WM_NCACTIVATE` / `WM_SETFOCUS`) and
//! keystrokes (`WM_KEYDOWN` / `WM_KEYUP`) are posted directly to each child
//! `HWND` so the test exercises `winit-win32`'s `has_active_focus` transition,
//! `PeekMessageW`/`TranslateMessage` loop, and Neomacs's internal focus-to-frame
//! routing safely under parallel execution. Because this avoids global desktop
//! `SetForegroundWindow`/`SendInput`, this test no longer covers the Windows OS
//! foreground-activation grant itself.

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    ptr::NonNull,
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW, VK_F9},
        WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId,
            IsWindowVisible, PostMessageW, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_NCACTIVATE,
            WM_SETFOCUS,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditorWindow(NonNull<c_void>);

#[derive(Clone, Copy, Debug)]
enum FrameRole {
    Primary,
    Secondary,
}

impl FrameRole {
    fn title(self) -> &'static str {
        match self {
            Self::Primary => "NEOMACS-FOCUS-PRIMARY",
            Self::Secondary => "NEOMACS-FOCUS-SECONDARY",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FocusTarget {
    window: EditorWindow,
    role: FrameRole,
}

#[test]
fn native_windows_focus_routes_typing_to_the_focused_frame() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-frame-focus-windows")
        .expect("create owned GUI scratch");
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs.exe"));
    let plan = GuiTestPlan::new(
        GuiBackend::Windows,
        &root,
        &artifacts,
        GuiScenario::new(
            "native-display-frame-focus",
            root.join("crates/neomacs-gui-tests/fixtures/native-frame-focus.el"),
        ),
    )
    .with_program(binary)
    .with_env("NEOMACS_GUI_FOCUS_CONTROL", artifacts.to_string_lossy())
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
    .with_env(
        "RUST_LOG",
        "neomacs_display_runtime::render_thread::window_events=debug",
    );
    // The existing runner owns the child and kills/waits on timeout, including
    // when the input observation fails before the Lisp fixture can finish.
    let (run, observation) = thread::scope(|scope| {
        let run = scope.spawn(|| {
            plan.run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(60)),
            )
        });
        let observation = exercise(&artifacts, &|| run.is_finished());
        fs::write(artifacts.join("stop"), "stop").expect("stop Windows focus fixture");
        (run.join().expect("GUI runner thread"), observation)
    });
    let run = run.expect("Windows focus GUI artifacts");
    assert!(
        observation.is_ok(),
        "{observation:?}; artifacts: {artifacts:?}\n{}",
        format_run_diagnostics(&run)
    );
    assert!(!run.timed_out, "{run:#?}");
    assert_eq!(run.exit_code, Some(0), "{run:#?}");
    assert!(
        run.png_bytes.unwrap_or_default() > 0,
        "missing GUI readback"
    );
    assert!(run.frame_snapshot_json_bytes.unwrap_or_default() > 0);
}

fn format_run_diagnostics(run: &neomacs_gui_tests::GuiRunResult) -> String {
    let tail = |path: &Path| -> String {
        match fs::read_to_string(path) {
            Ok(text) => {
                let lines: Vec<&str> = text.lines().collect();
                let start = lines.len().saturating_sub(40);
                lines[start..].join("\n")
            }
            Err(err) => format!("<unreadable {}: {err}>", path.display()),
        }
    };
    format!(
        "run: exit_code={:?} timed_out={} status={:?}\n--- stderr tail ---\n{}\n--- stdout tail ---\n{}",
        run.exit_code,
        run.timed_out,
        run.status,
        tail(&run.artifacts.stderr),
        tail(&run.artifacts.stdout),
    )
}

fn exercise(artifacts: &Path, finished: &dyn Fn() -> bool) -> Result<(), String> {
    let observation = Observation {
        artifacts,
        deadline: neomacs_gui_tests::HangCap::from_secs(45),
        finished,
    };
    let state = observation.state("fixture readiness", 0)?;
    let pid = state["pid"].as_u64().ok_or("fixture PID missing")? as u32;
    let primary = observation.window(pid, FrameRole::Primary, None)?;
    focus_window(primary, None, &observation)?;
    type_text(primary, "p", "initial", 0, &observation)?;
    observation.buffers("initial", primary, "p", "")?;

    // Drive native frame creation through primary's own HWND without global
    // modifier state (PostMessageW does not mutate GetKeyboardState). Wait for
    // the new HWND before posting WM_KEYUP so WM_KEYUP never races ahead.
    let (f9_down, f9_up) = key_lparams(VK_F9);
    post_message(primary, WM_KEYDOWN, usize::from(VK_F9), f9_down)?;
    let secondary = observation.window(pid, FrameRole::Secondary, Some(primary.window))?;
    post_message(primary, WM_KEYUP, usize::from(VK_F9), f9_up)?;
    // Deliver native focus directly to secondary's HWND rather than relying on
    // global desktop foreground activation, which parallel GUI processes contend on.
    focus_window(secondary, Some(primary), &observation)?;
    type_text(secondary, "n", "new-frame", 1, &observation)?;
    observation.buffers("new-frame", secondary, "p", "n")?;
    focus_window(primary, Some(secondary), &observation)?;
    type_text(primary, "aa", "focus-primary", 2, &observation)?;
    observation.buffers("focus-primary", primary, "paa", "n")?;
    focus_window(secondary, Some(primary), &observation)?;
    type_text(secondary, "bb", "focus-secondary", 4, &observation)?;
    observation.buffers("focus-secondary", secondary, "paa", "nbb")
}

struct Observation<'a> {
    artifacts: &'a Path,
    deadline: neomacs_gui_tests::HangCap,
    finished: &'a dyn Fn() -> bool,
}

impl Observation<'_> {
    fn poll<T>(
        &self,
        stage: &str,
        mut read: impl FnMut() -> Result<Option<T>, String>,
    ) -> Result<T, String> {
        let stage_cap = neomacs_gui_tests::HangCap::from_secs(12);
        loop {
            if let Some(value) = read()? {
                return Ok(value);
            }
            if (self.finished)() || self.deadline.is_expired() || stage_cap.is_expired() {
                let last_state = fs::read_to_string(self.artifacts.join("state.json"))
                    .unwrap_or_else(|_| "<missing>".to_owned());
                return Err(format!(
                    "{stage}: observation timed out; last_state={last_state}"
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn read_state(&self) -> Option<Value> {
        fs::read(self.artifacts.join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    }

    fn state(&self, stage: &str, text_bytes: usize) -> Result<Value, String> {
        self.poll(stage, || {
            Ok(self.read_state().filter(|state| {
                state["primary"].as_str().map(str::len).unwrap_or(0)
                    + state["secondary"].as_str().map(str::len).unwrap_or(0)
                    >= text_bytes
            }))
        })
    }

    fn selected(&self, target: FocusTarget) -> Result<(), String> {
        self.poll(&format!("native focus on {target:?}"), || {
            Ok(self
                .read_state()
                .filter(|state| state["selected"] == target.role.title())
                .map(|_| ()))
        })?;
        eprintln!("Observed native Windows keyboard focus: {target:?}");
        Ok(())
    }

    fn window(
        &self,
        pid: u32,
        role: FrameRole,
        exclude: Option<EditorWindow>,
    ) -> Result<FocusTarget, String> {
        self.poll(&format!("{role:?} native window for PID {pid}"), || {
            // Match both PID and title so auxiliary/hidden Win32 windows
            // created by Windows/DX12/winit before `make-frame-command`
            // completes can never be mistaken for the primary or secondary
            // Emacs frame HWND. `GuiFrameWindowManager::set_title` preserves
            // title updates queued while the native window is still in
            // `pending_creates`.
            Ok(windows_for_pid(pid)?
                .into_iter()
                .find(|(window, title)| Some(*window) != exclude && title == role.title())
                .map(|(window, _)| FocusTarget { window, role }))
        })
        .map_err(|err| {
            let observed = windows_for_pid(pid).unwrap_or_default();
            format!("{err}; windows={observed:?}")
        })
    }

    fn buffers(
        &self,
        stage: &str,
        target: FocusTarget,
        primary: &str,
        secondary: &str,
    ) -> Result<(), String> {
        let state = self.state(stage, primary.len() + secondary.len())?;
        fs::write(
            self.artifacts.join(format!("{stage}.json")),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .map_err(|error| error.to_string())?;
        if state["primary"] != primary
            || state["secondary"] != secondary
            || state["selected"] != target.role.title()
        {
            return Err(format!(
                "{stage}: incorrect editing target; expected {target:?}, primary={primary:?}, secondary={secondary:?}; observed {state}"
            ));
        }
        Ok(())
    }
}

#[allow(unsafe_code)]
fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: hwnd came from EnumWindows; buf is a valid writable UTF-16 buffer.
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

#[allow(unsafe_code)]
fn windows_for_pid(pid: u32) -> Result<Vec<(EditorWindow, String)>, String> {
    struct Windows {
        pid: u32,
        windows: Vec<(EditorWindow, String)>,
    }
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: EnumWindows calls synchronously with our live stack object.
        let windows = unsafe { &mut *(data as *mut Windows) };
        let mut owner = 0;
        // SAFETY: HWND came from EnumWindows; owner is writable for this call.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == windows.pid
                && IsWindowVisible(hwnd) != 0
                && GetWindow(hwnd, GW_OWNER).is_null()
                && let Some(non_null) = NonNull::new(hwnd)
            {
                windows
                    .windows
                    .push((EditorWindow(non_null), window_title(hwnd)));
            }
        }
        1
    }
    let mut windows = Windows {
        pid,
        windows: Vec::new(),
    };
    // SAFETY: the callback and its pointer remain valid until enumeration ends.
    if unsafe { EnumWindows(Some(collect), &mut windows as *mut Windows as LPARAM) } == 0 {
        return Err(format!("EnumWindows: {}", std::io::Error::last_os_error()));
    }
    Ok(windows.windows)
}

#[allow(unsafe_code)]
fn post_message(
    target: FocusTarget,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Result<(), String> {
    // SAFETY: target.window is an HWND enumerated for this test's own child process.
    if unsafe { PostMessageW(target.window.0.as_ptr(), msg, wparam, lparam) } == 0 {
        return Err(format!(
            "PostMessageW({target:?}, 0x{msg:x}): {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn focus_window(
    target: FocusTarget,
    previous: Option<FocusTarget>,
    observation: &Observation<'_>,
) -> Result<(), String> {
    if let Some(prev) = previous {
        post_message(prev, WM_KILLFOCUS, 0, 0)?;
        post_message(prev, WM_NCACTIVATE, 0, 0)?;
    }
    // winit-win32 gates WindowEvent::Focused(true) on `is_active && is_focused`
    // (`WindowState::has_active_focus`). Cycling WM_KILLFOCUS -> WM_NCACTIVATE(1)
    // -> WM_SETFOCUS guarantees a false -> true focus transition regardless of
    // which OS window currently holds desktop foreground focus.
    post_message(target, WM_KILLFOCUS, 0, 0)?;
    post_message(target, WM_NCACTIVATE, 1, 0)?;
    post_message(target, WM_SETFOCUS, 0, 0)?;
    observation.selected(target)
}

#[allow(unsafe_code)]
fn key_lparams(vk: u16) -> (LPARAM, LPARAM) {
    // SAFETY: MapVirtualKeyW is a pure table lookup with no pointers.
    let scancode = (unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } & 0xff) as usize;
    let down = (1_usize | (scancode << 16)) as LPARAM;
    let up = (1_usize | (scancode << 16) | (1_usize << 30) | (1_usize << 31)) as LPARAM;
    (down, up)
}

fn type_text(
    target: FocusTarget,
    text: &str,
    stage: &str,
    initial_total: usize,
    observation: &Observation<'_>,
) -> Result<(), String> {
    let mut expected_total = initial_total;
    for byte in text.bytes() {
        let vk = u16::from(byte.to_ascii_uppercase());
        let (down_lparam, up_lparam) = key_lparams(vk);
        // Wait for each keystroke to commit before posting WM_KEYUP so under
        // parallel CI load WM_KEYUP cannot enter the queue ahead of
        // TranslateMessage's WM_CHAR (which would make winit-win32's
        // next_kbd_msg finalize WM_KEYDOWN as Key::Unidentified).
        post_message(target, WM_KEYDOWN, usize::from(vk), down_lparam)?;
        expected_total += 1;
        observation.state(stage, expected_total)?;
        post_message(target, WM_KEYUP, usize::from(vk), up_lparam)?;
    }
    Ok(())
}
