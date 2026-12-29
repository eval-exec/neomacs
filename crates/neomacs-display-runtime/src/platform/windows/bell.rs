//! The visible bell of Windows (GNU `w32_ring_bell`, `src/w32term.c:3092-3115`).

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{FLASHW_ALL, FLASHWINFO, FlashWindowEx};
use winit::window::Window;

/// Flash the title bar and the taskbar button five times.
///
/// GNU calls `FlashWindow` and sleeps for 10 ms, five times. The system counts
/// here, so that the thread that draws does not sleep.
pub(crate) fn flash(window: &dyn Window) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let info = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: handle.hwnd.get() as HWND,
        dwFlags: FLASHW_ALL,
        uCount: 5,
        dwTimeout: 10,
    };
    // SAFETY: `info` is complete and is only read during the call. The result
    // is whether the window was active, not a failure.
    unsafe { FlashWindowEx(&info) };
}
