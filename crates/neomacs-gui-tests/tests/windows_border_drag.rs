//! A native border drag must keep the toolbar and mode-line bands at their
//! laid-out heights without stretching.
//!
//! Win32 enters a modal sizing loop on the border and does not return to
//! `about_to_wait`. Two mechanisms cooperate to eliminate stretching:
//! 1. DX12 HWND swapchains use `DXGI_SCALING_NONE` (with `SetBackgroundColor`
//!    matching the frame background), so DWM never stretches an older front
//!    buffer across a resized client rect even during fast continuous drags.
//! 2. `native_size_move` drives modal-loop paints while a resize is withheld
//!    so the matching relaid frame is presented while the button is still down.
//!
//! Both stepped recovery (`native_border_drag_keeps_the_mode_line_height`) and
//! continuous 16 ms motion (`native_continuous_border_drag_never_stretches_chrome_bands`)
//! blit the screen (a window DC does not show flip-model contents). One blit,
//! then memory reads: `GetPixel` on the screen DC takes long enough that a
//! single sample burns the hang cap. The mode-line text punches one-row holes
//! in an otherwise gray band, so runs separated by at most two rows are one
//! band.
//!
//! `SendInput` reaches the interactive session only. A session-0 run fails
//! the client-growth check instead of skipping.

use neomacs_gui_tests::timing::HangCap;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
    },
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
    let child = ChildGuard(child);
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
    // SAFETY: hwnd is the frame window of this test's child. This is what
    // attaches the interactive desktop's foreground before SendInput.
    let focused = unsafe { SetForegroundWindow(hwnd) };
    assert_ne!(
        focused,
        0,
        "SetForegroundWindow: {}",
        std::io::Error::last_os_error()
    );

    let mut baseline_mode = 0u32;
    let mut baseline_toolbar = 0u32;
    let mut previous_mode = 0u32;
    let mut stable = 0u32;
    let mut last_mode = 0u32;
    let mut last_toolbar = 0u32;
    while stable < 2 {
        cap.assert_not_expired(format!(
            "settled rows before the drag, last mode {last_mode}px toolbar {last_toolbar}px (accepted {baseline_mode}x{baseline_toolbar})"
        ));
        let bands = frame_bands(hwnd).unwrap_or(FrameBands {
            toolbar: 0,
            mode_line: 0,
        });
        last_mode = bands.mode_line;
        last_toolbar = bands.toolbar;
        if (8..=24).contains(&bands.mode_line)
            && (24..=48).contains(&bands.toolbar)
            && previous_mode != 0
            && bands.mode_line.abs_diff(previous_mode) <= 2
        {
            stable += 1;
            baseline_mode = bands.mode_line;
            baseline_toolbar = bands.toolbar;
        } else {
            stable = 0;
        }
        previous_mode = bands.mode_line;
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
    let mut during_mode = 0u32;
    let mut during_toolbar = 0u32;
    let mut matched_during_motion = 0u32;
    while step < 16 {
        cap.assert_not_expired("native border drag");
        step += 1;
        // SAFETY: the cursor stays on this interactive desktop. The y offset
        // is the next border sample while the button is still held.
        assert_ne!(
            unsafe { SetCursorPos(x, border_y + step * 36) },
            0,
            "SetCursorPos during the drag"
        );
        std::thread::sleep(Duration::from_millis(40));
        // Recover before the next move. A stretch that survives the motion
        // fails this wait; the sample is taken while the button is down.
        during_mode = 0;
        during_toolbar = 0;
        while during_mode.abs_diff(baseline_mode) > MODE_LINE_TOLERANCE_PX
            || during_toolbar.abs_diff(baseline_toolbar) > MODE_LINE_TOLERANCE_PX
        {
            cap.assert_not_expired(format!(
                "rows during motion step {step} while the border button is down: mode {baseline_mode}->{during_mode} toolbar {baseline_toolbar}->{during_toolbar}"
            ));
            let bands = frame_bands(hwnd).unwrap_or(FrameBands {
                toolbar: 0,
                mode_line: 0,
            });
            during_mode = bands.mode_line;
            during_toolbar = bands.toolbar;
            std::thread::sleep(Duration::from_millis(50));
        }
        matched_during_motion += 1;
    }
    assert_eq!(
        matched_during_motion, 16,
        "every drag step must recover the bands before the next move"
    );
    let dragged_client = client_height(hwnd).expect("client height during the drag");
    assert!(
        dragged_client > start_client.saturating_mul(2),
        "the border drag did not enter the sizing loop: client {start_client}px -> {dragged_client}px"
    );

    drop(_button);
    let mut after_mode = 0u32;
    let mut after_toolbar = 0u32;
    while after_mode.abs_diff(baseline_mode) > MODE_LINE_TOLERANCE_PX
        || after_toolbar.abs_diff(baseline_toolbar) > MODE_LINE_TOLERANCE_PX
    {
        cap.assert_not_expired(format!(
            "rows after button release: mode {baseline_mode}->{after_mode} toolbar {baseline_toolbar}->{after_toolbar}"
        ));
        let bands = frame_bands(hwnd).unwrap_or(FrameBands {
            toolbar: 0,
            mode_line: 0,
        });
        after_mode = bands.mode_line;
        after_toolbar = bands.toolbar;
        std::thread::sleep(Duration::from_millis(50));
    }
    println!(
        "mode-line baseline={baseline_mode} during={during_mode} after={after_mode} toolbar={baseline_toolbar}/{during_toolbar}/{after_toolbar} client={start_client}->{dragged_client} matched_during_motion={matched_during_motion}"
    );
    drop(child);
}

#[test]
fn native_continuous_border_drag_never_stretches_chrome_bands() {
    // SAFETY: called once, before this process creates a window, so later
    // screen coordinates are physical pixels on a per-monitor-aware desktop.
    unsafe { SetProcessDPIAware() };
    let root = neomacs_infra::workspace_root();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs.exe"));
    assert!(binary.is_file(), "missing GUI binary {}", binary.display());
    let scratch = neomacs_test_env::TestScratchDir::new("gui-windows-continuous-border-drag")
        .expect("create owned GUI scratch");
    let stderr = std::fs::File::create(scratch.join("stderr.txt")).expect("stderr log");
    let title = "NEOMACS-972-CONTINUOUS";
    let child = Command::new(&binary)
        .current_dir(&root)
        .arg("-Q")
        .arg("--title")
        .arg(title)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .expect("spawn neomacs");
    let child = ChildGuard(child);
    let pid = child.0.id();
    let cap = HangCap::from_secs(60);

    let mut hwnd = None;
    while hwnd.is_none() {
        cap.assert_not_expired("waiting for the titled frame window");
        hwnd = find_frame_window(pid, title).expect("enumerate windows");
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
    // SAFETY: hwnd is the frame window of this test's child.
    let focused = unsafe { SetForegroundWindow(hwnd) };
    assert_ne!(
        focused,
        0,
        "SetForegroundWindow: {}",
        std::io::Error::last_os_error()
    );

    let mut baseline_mode = 0u32;
    let mut baseline_toolbar = 0u32;
    let mut previous_mode = 0u32;
    let mut stable = 0u32;
    while stable < 2 {
        cap.assert_not_expired("settled rows before continuous drag");
        let bands = solid_chrome_bands(hwnd, 64).unwrap_or(FrameBands {
            toolbar: 0,
            mode_line: 0,
        });
        if (10..=28).contains(&bands.mode_line)
            && (24..=48).contains(&bands.toolbar)
            && previous_mode != 0
            && bands.mode_line.abs_diff(previous_mode) <= 2
        {
            stable += 1;
            baseline_mode = bands.mode_line;
            baseline_toolbar = bands.toolbar;
        } else {
            stable = 0;
        }
        previous_mode = bands.mode_line;
        std::thread::sleep(Duration::from_millis(50));
    }
    let start_client = client_height(hwnd).expect("client height before continuous drag");
    let mode_min_start = (baseline_toolbar as usize).saturating_add(32);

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

    let mut worst_toolbar_delta = 0u32;
    let mut worst_mode_delta = 0u32;
    let mut samples = Vec::new();
    for step in 1..=16i32 {
        cap.assert_not_expired("continuous native border drag");
        // SAFETY: continuous 16ms drag steps without pausing for recovery.
        assert_ne!(
            unsafe { SetCursorPos(x, border_y + step * 36) },
            0,
            "SetCursorPos during continuous drag"
        );
        std::thread::sleep(Duration::from_millis(16));
        let bands =
            solid_chrome_bands(hwnd, mode_min_start).expect("capture bands during continuous drag");
        let toolbar_delta = bands.toolbar.abs_diff(baseline_toolbar);
        let mode_delta = bands.mode_line.abs_diff(baseline_mode);
        worst_toolbar_delta = worst_toolbar_delta.max(toolbar_delta);
        worst_mode_delta = worst_mode_delta.max(mode_delta);
        samples.push((step, bands.toolbar, bands.mode_line));
    }

    let dragged_client = client_height(hwnd).expect("client height during continuous drag");
    drop(_button);

    let mut after_mode = 0u32;
    let mut after_toolbar = 0u32;
    while after_mode.abs_diff(baseline_mode) > MODE_LINE_TOLERANCE_PX
        || after_toolbar.abs_diff(baseline_toolbar) > MODE_LINE_TOLERANCE_PX
    {
        cap.assert_not_expired(format!(
            "rows after continuous drag release: mode {baseline_mode}->{after_mode} toolbar {baseline_toolbar}->{after_toolbar}"
        ));
        let bands = solid_chrome_bands(hwnd, mode_min_start).unwrap_or(FrameBands {
            toolbar: 0,
            mode_line: 0,
        });
        after_mode = bands.mode_line;
        after_toolbar = bands.toolbar;
        std::thread::sleep(Duration::from_millis(50));
    }

    assert!(
        dragged_client > start_client.saturating_mul(2),
        "continuous drag did not enter sizing loop: client {start_client}px -> {dragged_client}px"
    );
    assert!(
        worst_toolbar_delta <= MODE_LINE_TOLERANCE_PX && worst_mode_delta <= MODE_LINE_TOLERANCE_PX,
        "chrome bands stretched during continuous border drag (baseline toolbar={baseline_toolbar}px mode={baseline_mode}px, worst deltas toolbar={worst_toolbar_delta}px mode={worst_mode_delta}px, samples={samples:?})"
    );
    println!(
        "continuous-drag baseline=({baseline_toolbar},{baseline_mode}) worst_delta=({worst_toolbar_delta},{worst_mode_delta}) after=({after_toolbar},{after_mode}) client={start_client}->{dragged_client}"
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

struct FrameBands {
    toolbar: u32,
    mode_line: u32,
}

fn frame_bands(hwnd: HWND) -> Result<FrameBands, String> {
    let (width, height, pixels) = capture_client(hwnd)?;
    if width < 32 || height < 32 {
        return Err(format!("client {width}x{height} is too small to sample"));
    }
    let x0 = width / 4;
    let span = (width / 2).max(1);
    let mut gray = Vec::with_capacity(height as usize);
    let mut row = 0i32;
    while row < height {
        gray.push(row_is_gray(&pixels, width, row, x0, span));
        row += 1;
    }
    Ok(FrameBands {
        toolbar: first_run(&gray, 8).unwrap_or(0),
        mode_line: lowest_bridged_run(&gray, gray.len() / 2, 2, 8).unwrap_or(0),
    })
}

/// Measure the toolbar band and the solid `-Q` mode-line (`grey75`, `#bfbfbf`)
/// band directly. Sampling the right-hand mode-line span (`70%..95%` width)
/// avoids both mode-line text holes and any transient Windows 11 drop-shadow
/// gradient captured by `BitBlt` below a newly enlarged HWND rect.
fn solid_chrome_bands(hwnd: HWND, mode_min_start: usize) -> Result<FrameBands, String> {
    let (width, height, pixels) = capture_client(hwnd)?;
    if width < 32 || height < 32 {
        return Err(format!("client {width}x{height} is too small to sample"));
    }
    let tb_x0 = width / 4;
    let tb_span = (width / 2).max(1);
    let ml_x0 = (width * 7) / 10;
    let ml_span = (width / 4).max(1);
    let mut toolbar_gray = Vec::with_capacity(height as usize);
    let mut mode_gray = Vec::with_capacity(height as usize);
    let mut row = 0i32;
    while row < height {
        toolbar_gray.push(row_is_gray(&pixels, width, row, tb_x0, tb_span));
        mode_gray.push(row_is_solid_mode_line(&pixels, width, row, ml_x0, ml_span));
        row += 1;
    }
    Ok(FrameBands {
        toolbar: first_run(&toolbar_gray, 8).unwrap_or(0),
        mode_line: lowest_bridged_run(&mode_gray, mode_min_start, 2, 10).unwrap_or(0),
    })
}

fn row_is_solid_mode_line(pixels: &[u8], width: i32, y: i32, x0: i32, span: i32) -> bool {
    let mut count = 0u32;
    let mut sample = 0i32;
    while sample < 8 {
        let x = x0 + sample * span / 8;
        if x >= 0 && x < width && y >= 0 {
            let index = ((y as usize) * (width as usize) + (x as usize)) * 4;
            if index + 2 < pixels.len() {
                let blue = pixels[index];
                let green = pixels[index + 1];
                let red = pixels[index + 2];
                // Default `-Q` mode-line background is `grey75` (#bfbfbf = 191).
                if red.abs_diff(191) > 10 || green.abs_diff(191) > 10 || blue.abs_diff(191) > 10 {
                    return false;
                }
                count += 1;
            }
        }
        sample += 1;
    }
    count == 8
}

/// Copy the client area from the screen into a top-down 32-bit buffer.
fn capture_client(hwnd: HWND) -> Result<(i32, i32, Vec<u8>), String> {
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
    if width < 1 || height < 1 || width > 4000 || height > 4000 {
        return Err(format!("client {width}x{height} is not a frame"));
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        ..BITMAPINFOHEADER::default()
    };
    // SAFETY: the screen DC shows DXGI flip contents. The compatible DC, the
    // DIB, and the screen DC are released before this function returns.
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return Err("GetDC(screen) failed".to_string());
        }
        let memory = CreateCompatibleDC(screen);
        if memory.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen);
            return Err("CreateCompatibleDC failed".to_string());
        }
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(
            screen,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if dib.is_null() || bits.is_null() {
            DeleteDC(memory);
            ReleaseDC(std::ptr::null_mut(), screen);
            return Err("CreateDIBSection failed".to_string());
        }
        let previous = SelectObject(memory, dib);
        let blitted = BitBlt(
            memory, 0, 0, width, height, screen, origin.x, origin.y, SRCCOPY,
        );
        let pixels = if blitted != 0 {
            let bytes = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4);
            Some(std::slice::from_raw_parts(bits as *const u8, bytes).to_vec())
        } else {
            None
        };
        if !previous.is_null() {
            SelectObject(memory, previous);
        }
        DeleteObject(dib);
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
        pixels
            .map(|pixels| (width, height, pixels))
            .ok_or_else(|| "BitBlt of the client area failed".to_string())
    }
}

fn row_is_gray(pixels: &[u8], width: i32, y: i32, x0: i32, span: i32) -> bool {
    let mut sum = 0u32;
    let mut count = 0u32;
    let mut sample = 0i32;
    while sample < 8 {
        let x = x0 + sample * span / 8;
        if x >= 0 && x < width && y >= 0 {
            let index = ((y as usize) * (width as usize) + (x as usize)) * 4;
            if index + 2 < pixels.len() {
                let blue = u32::from(pixels[index]);
                let green = u32::from(pixels[index + 1]);
                let red = u32::from(pixels[index + 2]);
                sum += (red + green + blue) / 3;
                count += 1;
            }
        }
        sample += 1;
    }
    count > 0 && (120..=235).contains(&(sum / count))
}

fn first_run(gray: &[bool], min_len: usize) -> Option<u32> {
    let mut index = 0usize;
    while index < gray.len() {
        if gray[index] {
            let start = index;
            while index < gray.len() && gray[index] {
                index += 1;
            }
            let len = index - start;
            if len >= min_len {
                return Some(len as u32);
            }
        } else {
            index += 1;
        }
    }
    None
}

/// Lowest gray span in `gray[min_start..]` that stays one span across holes
/// of at most `max_gap` rows.
fn lowest_bridged_run(
    gray: &[bool],
    min_start: usize,
    max_gap: usize,
    min_len: usize,
) -> Option<u32> {
    let mut best: Option<u32> = None;
    let mut index = 0usize;
    while index < gray.len() {
        if !gray[index] {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index;
        while index < gray.len() && gray[index] {
            index += 1;
            end = index;
        }
        loop {
            let gap_at = index;
            while index < gray.len() && !gray[index] && index - gap_at < max_gap {
                index += 1;
            }
            if index < gray.len() && gray[index] {
                while index < gray.len() && gray[index] {
                    index += 1;
                    end = index;
                }
                continue;
            }
            break;
        }
        index = end;
        let len = end - start;
        if len >= min_len && start >= min_start {
            best = Some(len as u32);
        }
    }
    best
}
