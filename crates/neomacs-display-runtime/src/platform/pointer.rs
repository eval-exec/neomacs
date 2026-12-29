//! Unified cross-platform live mouse absolute pixel position query and cursor warp.
//!
//! GNU Emacs 31.1 exposes the same logical contract across every graphical backend:
//! - macOS (`src/nsfns.m:3684-3743`): `[NSEvent mouseLocation]` / `CGWarpMouseCursorPosition`
//!   relative to the selected frame's `NSScreen`.
//! - Linux X11 (`src/xfns.c:7205-7268`): `x_query_pointer` / `XWarpPointer` on the
//!   display root window.
//! - Windows (`src/w32fns.c:9697-9740`): `GetCursorPos` / `SetCursorPos` (with
//!   `SPI_GETMOUSETRAILS` / `SPI_SETMOUSETRAILS` restoration around warps).
//! - Linux Wayland (`src/pgtkfns.c:3481-3523`): Wayland provides no global pointer
//!   query or cursor warp; returns `None` / [`PointerWarpOutcome::Unsupported`] so
//!   the Lisp layer falls back cleanly to the frame-local snapshot without ever
//!   accidentally querying XWayland.
//!
//! Each backend defines distinct coordinate newtypes so platform coordinate spaces
//! (Cocoa bottom-left points, CoreGraphics global points, X11 `i16` root pixels,
//! Win32 `i32` physical screen pixels, and Emacs top-left display pixels) cannot be
//! confused at compile time.

#[cfg(test)]
use raw_window_handle::RawDisplayHandle;
use winit::window::Window;

use crate::render_thread::lifecycle::PlatformMonitorTracker;

/// A point in Emacs display-global absolute pixel coordinates: origin `(0, 0)` at
/// the top-left corner of the selected frame's display, +Y downward, in the same
/// pixel units as `frame-edges` and `mouse-pixel-position` (logical points on
/// macOS/Windows HiDPI, physical pixels on X11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AbsolutePointerPoint {
    pub x: i64,
    pub y: i64,
}

/// Outcome of a native OS cursor warp request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerWarpOutcome {
    /// The native OS pointer was warped to the requested display coordinates.
    Warped,
    /// The active backend does not support global pointer warping (e.g. Wayland
    /// or headless).
    Unsupported,
    /// The requested coordinates exceed the native protocol's representable range.
    OutOfRange,
    /// The native OS call failed or the backend connection was unavailable.
    Failed,
}

impl PointerWarpOutcome {
    pub(crate) const fn succeeded(self) -> bool {
        matches!(self, Self::Warped)
    }
}

#[cfg(test)]
use super::classify_display_handle;
use super::{PlatformWindowBackend, backend_for_window};

/// Query the live OS pointer position in Emacs display-global coordinates.
///
/// Returns `None` when the active backend has no live global pointer query
/// (Wayland, headless, or unavailable display) so the caller falls back to the
/// frame-local snapshot.
pub(crate) fn query_mouse_absolute_pixel_position(
    window: Option<&dyn Window>,
    monitor_tracker: &mut PlatformMonitorTracker,
) -> Option<AbsolutePointerPoint> {
    #[cfg(not(target_os = "linux"))]
    let _ = monitor_tracker;
    let backend = backend_for_window(window);
    match backend {
        PlatformWindowBackend::MacOsAppKit => {
            #[cfg(target_os = "macos")]
            {
                super::macos::pointer::query_pointer(window)
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        }
        PlatformWindowBackend::LinuxX11 { screen } => {
            #[cfg(target_os = "linux")]
            {
                super::linux::x11_pointer::query_pointer(monitor_tracker, screen)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = screen;
                None
            }
        }
        PlatformWindowBackend::LinuxWayland => None,
        PlatformWindowBackend::WindowsWin32 => {
            #[cfg(target_os = "windows")]
            {
                super::windows::pointer::query_pointer(window)
            }
            #[cfg(not(target_os = "windows"))]
            {
                None
            }
        }
        PlatformWindowBackend::Unavailable => {
            #[cfg(target_os = "macos")]
            {
                // AppKit can still query `[NSEvent mouseLocation]` against
                // `NSScreen::mainScreen` when a frame window handle is not yet available.
                super::macos::pointer::query_pointer(window)
            }
            #[cfg(target_os = "linux")]
            {
                // Only reuse an already-established X11 tracker; never speculatively
                // connect to `$DISPLAY` when Wayland might be active.
                super::linux::x11_pointer::query_pointer_if_connected(monitor_tracker)
            }
            #[cfg(target_os = "windows")]
            {
                super::windows::pointer::query_pointer(window)
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
            {
                None
            }
        }
    }
}

/// Warp the live OS pointer to `pos` in Emacs display-global coordinates.
pub(crate) fn set_mouse_absolute_pixel_position(
    window: Option<&dyn Window>,
    pos: AbsolutePointerPoint,
    monitor_tracker: &mut PlatformMonitorTracker,
) -> PointerWarpOutcome {
    #[cfg(not(target_os = "linux"))]
    let _ = monitor_tracker;
    let backend = backend_for_window(window);
    match backend {
        PlatformWindowBackend::MacOsAppKit => {
            #[cfg(target_os = "macos")]
            {
                super::macos::pointer::warp_pointer(window, pos)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = pos;
                PointerWarpOutcome::Unsupported
            }
        }
        PlatformWindowBackend::LinuxX11 { screen } => {
            #[cfg(target_os = "linux")]
            {
                super::linux::x11_pointer::warp_pointer(monitor_tracker, screen, pos)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (screen, pos);
                PointerWarpOutcome::Unsupported
            }
        }
        PlatformWindowBackend::LinuxWayland => PointerWarpOutcome::Unsupported,
        PlatformWindowBackend::WindowsWin32 => {
            #[cfg(target_os = "windows")]
            {
                super::windows::pointer::warp_pointer(window, pos)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = pos;
                PointerWarpOutcome::Unsupported
            }
        }
        PlatformWindowBackend::Unavailable => {
            #[cfg(target_os = "macos")]
            {
                super::macos::pointer::warp_pointer(window, pos)
            }
            #[cfg(target_os = "linux")]
            {
                super::linux::x11_pointer::warp_pointer_if_connected(monitor_tracker, pos)
            }
            #[cfg(target_os = "windows")]
            {
                super::windows::pointer::warp_pointer(window, pos)
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
            {
                let _ = pos;
                PointerWarpOutcome::Unsupported
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{
        AppKitDisplayHandle, WaylandDisplayHandle, WindowsDisplayHandle, XcbDisplayHandle,
        XlibDisplayHandle,
    };
    use std::ptr::NonNull;

    #[test]
    fn classify_display_handle_distinguishes_all_gui_backends() {
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::AppKit(AppKitDisplayHandle::new()))),
            PlatformWindowBackend::MacOsAppKit
        );
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::Xlib(XlibDisplayHandle::new(
                None, 0
            )))),
            PlatformWindowBackend::LinuxX11 { screen: Some(0) }
        );
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::Xlib(XlibDisplayHandle::new(
                None, -1
            )))),
            PlatformWindowBackend::LinuxX11 { screen: None }
        );
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::Xcb(XcbDisplayHandle::new(None, 2)))),
            PlatformWindowBackend::LinuxX11 { screen: Some(2) }
        );
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                NonNull::dangling()
            )))),
            PlatformWindowBackend::LinuxWayland
        );
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))),
            PlatformWindowBackend::WindowsWin32
        );
        assert_eq!(
            classify_display_handle(None),
            PlatformWindowBackend::Unavailable
        );
    }

    #[test]
    fn pointer_warp_outcome_succeeded_matches_only_warped() {
        assert!(PointerWarpOutcome::Warped.succeeded());
        assert!(!PointerWarpOutcome::Unsupported.succeeded());
        assert!(!PointerWarpOutcome::OutOfRange.succeeded());
        assert!(!PointerWarpOutcome::Failed.succeeded());
    }
}
