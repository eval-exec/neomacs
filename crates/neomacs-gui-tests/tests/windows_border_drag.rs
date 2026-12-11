//! A native border drag must keep the mode-line band at its laid-out height.
//!
//! Win32 enters a modal sizing loop on the border. That loop delivers
//! `WM_SIZE` and the evaluator wake without returning to `about_to_wait`.
//! The DXGI flip swapchain is created with `DXGI_SCALING_STRETCH`, so a
//! resized surface that has not been presented shows the previous buffer
//! stretched until the button is released. This row drags the bottom border
//! and samples the screen DC (a window DC does not show flip-model contents).
//!
//! `SendInput` reaches the interactive session only. A session-0 run fails
//! the client-growth check instead of skipping.

use neomacs_gui_tests::timing::HangCap;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, GetDC, GetPixel, ReleaseDC},
    UI::{
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
            SendInput,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClientRect, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
            IsWindowVisible, SWP_SHOWWINDOW, SetCursorPos, SetForegroundWindow, SetProcessDPIAware,
            SetWindowPos,
        },
    },
};

const FRAME_TITLE: &str = "NEOMACS-972-RESIZE";
const MODE_LINE_TOLERANCE_PX: u32 = 6;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct ButtonGuard;

impl Drop for ButtonGuard {
    fn drop(&mut self) {
        let _ = mouse_button(false);
    }
}

#[test]
fn native_border_drag_keeps_the_mode_line_height() {
    // SAFETY: called once, before this process creates a window, so later
    // screen coordinates are physical pixels on a per-monitor-aware desktop.
    unsafe { SetProcessDPIAware() };
    let root = neomacs_infra::workspace_root();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs.exe"));
    assert!(binary.is_file(), "missing GUI binary {}", binary.display());
    let scratch = neomacs_test_env::TestScratchDir::new("gui-windows-border-drag")
        .expect("create owned GUI scratch");
    let stderr = std::fs::File::create(scratch.join("stderr.txt")).expect("stderr log");
    let child = Command::new(&binary)
        .current_dir(&root)
        .arg("-Q")
        .arg("--title")
        .arg(FRAME_TITLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .expect("spawn neomacs");
    let mut child = ChildGuard(child);
    let pid = child.0.id();
    let cap = HangCap::from_secs(60);

    let mut hwnd = None;
    while hwnd.is_none() {
        cap.assert_not_expired("waiting for the titled frame window");
        hwnd = find_frame_window(pid, FRAME_TITLE).expect("enumerate windows");
        std::thread::sleep(Duration::from_millis(50));
    }
    let hwnd = hwnd.expect("frame window");
    // SAFETY: hwnd belongs to this test's child process.
    let placed =
        unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), 40, 20, 720, 280, SWP_SHOWWINDOW) };
    assert_ne!(
        placed,
        0,
        "SetWindowPos: {}",
        std::io::Error::last_os_error()
    );
    let focused = unsafe { SetForegroundWindow(hwnd) };
    assert_ne!(
        focused,
        0,
        "SetForegroundWindow: {}",
        std::io::Error::last_os_error()
    );

    let mut baseline = 0u32;
    while !(8..=24).contains(&baseline) {
        cap.assert_not_expired(format!(
            "settled mode line before the drag, last band {baseline}px"
        ));
        baseline = mode_line_band_height(hwnd).unwrap_or(0);
        std::thread::sleep(Duration::from_millis(50));
    }
    let start_client = client_height(hwnd).expect("client height before the drag");

    let outer = window_rect(hwnd).expect("outer rect");
    let x = (outer.left + outer.right) / 2;
    let border_y = outer.bottom - 3;
    // SAFETY: the cursor is moved on this interactive desktop for the drag.
    assert_ne!(
        unsafe { SetCursorPos(x, border_y) },
        0,
        "SetCursorPos on the bottom border"
    );
    mouse_button(true).expect("button down");
    let _button = ButtonGuard;

    let mut step = 0i32;
    while step < 16 {
        cap.assert_not_expired("native border drag");
        step += 1;
        assert_ne!(
            unsafe { SetCursorPos(x, border_y + step * 36) },
            0,
            "SetCursorPos during the drag"
        );
        std::thread::sleep(Duration::from_millis(40));
    }

    let mut during = 0u32;
    while during.abs_diff(baseline) > MODE_LINE_TOLERANCE_PX {
        cap.assert_not_expired(format!(
            "mode line while the border button is down: baseline {baseline}px last {during}px"
        ));
        during = mode_line_band_height(hwnd).unwrap_or(0);
        std::thread::sleep(Duration::from_millis(50));
    }
    let dragged_client = client_height(hwnd).expect("client height during the drag");
    assert!(
        dragged_client > start_client.saturating_mul(2),
        "the border drag did not enter the sizing loop: client {start_client}px -> {dragged_client}px"
    );

    drop(_button);
    let mut after = 0u32;
    while after.abs_diff(baseline) > MODE_LINE_TOLERANCE_PX {
        cap.assert_not_expired(format!(
            "mode line after button release: baseline {baseline}px last {after}px"
        ));
        after = mode_line_band_height(hwnd).unwrap_or(0);
        std::thread::sleep(Duration::from_millis(50));
    }
    println!(
        "mode-line baseline={baseline} during={during} after={after} client={start_client}->{dragged_client}"
    );
    drop(child);
}

fn mouse_button(down: bool) -> Result<(), String> {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: if down {
                    MOUSEEVENTF_LEFTDOWN
                } else {
                    MOUSEEVENTF_LEFTUP
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: one mouse button event for this test's drag. The struct is
    // fully initialized and lives for the call.
    let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    if sent == 1 {
        Ok(())
    } else {
        Err(format!(
            "SendInput inserted {sent}: {}",
            std::io::Error::last_os_error()
        ))
    }
}

fn find_frame_window(pid: u32, title: &str) -> Result<Option<HWND>, String> {
    struct Search {
        pid: u32,
        title: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        // SAFETY: EnumWindows calls this synchronously with the stack Search.
        let search = unsafe { &mut *(data as *mut Search) };
        let mut owner = 0u32;
        // SAFETY: hwnd came from EnumWindows. owner is a live local.
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        if owner == search.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
            let title = window_title(hwnd);
            if title.contains(&search.title) {
                search.found = Some(hwnd);
            }
        }
        1
    }
    let mut search = Search {
        pid,
        title: title.to_string(),
        found: None,
    };
    // SAFETY: visit and search stay valid until EnumWindows returns.
    if unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) } == 0 {
        return Err(format!("EnumWindows: {}", std::io::Error::last_os_error()));
    }
    Ok(search.found)
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: hwnd came from EnumWindows. buf is a writable UTF-16 buffer.
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn window_rect(hwnd: HWND) -> Result<RECT, String> {
    let mut rect = RECT::default();
    // SAFETY: hwnd belongs to this test's child. rect is a live out-parameter.
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Err(format!(
            "GetWindowRect: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(rect)
}

fn client_height(hwnd: HWND) -> Result<i32, String> {
    let mut rect = RECT::default();
    // SAFETY: hwnd belongs to this test's child. rect is a live out-parameter.
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return Err(format!(
            "GetClientRect: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(rect.bottom - rect.top)
}

fn mode_line_band_height(hwnd: HWND) -> Result<u32, String> {
    let mut client = RECT::default();
    // SAFETY: hwnd belongs to this test's child.
    if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
        return Err(format!(
            "GetClientRect: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut origin = POINT::default();
    // SAFETY: origin is a live point. ClientToScreen writes screen coordinates.
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
        return Err(format!(
            "ClientToScreen: {}",
            std::io::Error::last_os_error()
        ));
    }
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    if width < 32 || height < 32 {
        return Err(format!("client {width}x{height} is too small to sample"));
    }
    // SAFETY: a null window asks for the screen DC, which shows DXGI flip contents.
    // The DC is released before this function returns.
    let hdc = unsafe { GetDC(std::ptr::null_mut()) };
    if hdc.is_null() {
        return Err("GetDC(screen) failed".to_string());
    }
    let mut gray = Vec::with_capacity(height as usize);
    let mut row = 0i32;
    while row < height {
        gray.push(row_is_gray(hdc, origin.x, origin.y + row, width));
        row += 1;
    }
    // SAFETY: hdc is the screen DC from the GetDC above.
    unsafe { ReleaseDC(std::ptr::null_mut(), hdc) };
    let half = gray.len() / 2;
    let mut best: Option<(usize, usize)> = None;
    let mut index = 0usize;
    while index < gray.len() {
        if gray[index] {
            let start = index;
            while index < gray.len() && gray[index] {
                index += 1;
            }
            let len = index - start;
            if len >= 8 && start >= half && best.map_or(true, |(prev, _)| start >= prev) {
                best = Some((start, len));
            }
        } else {
            index += 1;
        }
    }
    best.map(|(_, len)| len as u32)
        .ok_or_else(|| format!("no mode-line gray band in the lower half of {width}x{height}"))
}

fn row_is_gray(
    hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    origin_x: i32,
    y: i32,
    width: i32,
) -> bool {
    let x0 = origin_x + width / 4;
    let span = (width / 2).max(1);
    let mut sum = 0u32;
    let mut count = 0u32;
    let mut sample = 0i32;
    while sample < 8 {
        let x = x0 + sample * span / 8;
        // SAFETY: hdc is the live screen DC owned by the caller.
        let color: COLORREF = unsafe { GetPixel(hdc, x, y) };
        if color != 0xFFFF_FFFF {
            let red = color & 0xff;
            let green = (color >> 8) & 0xff;
            let blue = (color >> 16) & 0xff;
            sum += (red + green + blue) / 3;
            count += 1;
        }
        sample += 1;
    }
    if count == 0 {
        return false;
    }
    (120..=235).contains(&(sum / count))
}
