//! Native window-id extraction for GUI frames.
//!
//! GNU Emacs exposes the X window ids of a frame as the `window-id` and
//! `outer-window-id` frame parameters, and X clients (EXWM in particular)
//! reparent and reference them directly.  winit owns the top-level window, so
//! read its raw handle here.  With no window manager having reparented the
//! winit top level yet, the frame's own window and its outer container are the
//! same XID.

use crate::thread_comm::{NativeWindowIds, SharedNativeWindowIds};
use winit::window::Window;

/// Store the X11 window ids of a freshly realized winit window under `frame_id`.
///
/// A backend with no X11 handle records nothing, which keeps `window-id` nil
/// there.
pub fn record_native_window_ids(ids: &SharedNativeWindowIds, frame_id: u64, window: &dyn Window) {
    let Some((window_id, outer_window_id)) = x11_window_ids(window) else {
        return;
    };
    if let Ok(mut map) = ids.lock() {
        map.insert(
            frame_id,
            NativeWindowIds {
                window_id,
                outer_window_id,
            },
        );
    }
}

/// Return the raw `(window-id, outer-window-id)` pair for a window winit
/// realized on X11.
///
/// winit exposes only the client XID, so both entries are that XID here.
/// Display-layer consumers resolve the live outer window (the window-manager
/// container after a reparent) from the X server before publishing
/// `outer-window-id` or translating the outer origin.
///
/// `None` on every other backend (Wayland, Cocoa, Windows) and when winit has
/// not yet created a native handle.
#[cfg(target_os = "linux")]
pub fn x11_window_ids(window: &dyn Window) -> Option<(u64, u64)> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(handle) => {
            let id = handle.window as u64;
            Some((id, id))
        }
        RawWindowHandle::Xcb(handle) => {
            let id = handle.window.get() as u64;
            Some((id, id))
        }
        _ => None,
    }
}

/// Non-Linux builds have no X11 window handle to report.
#[cfg(not(target_os = "linux"))]
pub fn x11_window_ids(_window: &dyn Window) -> Option<(u64, u64)> {
    None
}

/// The monitor the compositor shows WINDOW on, when this is a Wayland window.
/// Other window systems tell where the window is, and the position decides.
#[cfg(target_os = "linux")]
pub fn wayland_monitor(
    window: &dyn Window,
) -> Option<neomacs_display_protocol::monitor::MonitorId> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Wayland(_) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    let monitor = window.current_monitor()?;
    Some(neomacs_display_protocol::monitor::MonitorId::new(
        monitor.native_id(),
    ))
}

/// Non-Linux builds have no Wayland window.
#[cfg(not(target_os = "linux"))]
pub fn wayland_monitor(
    _window: &dyn Window,
) -> Option<neomacs_display_protocol::monitor::MonitorId> {
    None
}
