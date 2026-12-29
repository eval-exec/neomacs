//! Cross-platform OS window-system abstraction layer.
//!
//! Centralizes platform classification (`RawDisplayHandle` ->
//! [`PlatformWindowBackend`]) and OS-specific capabilities (native top-level
//! window Z-order / restacking, live absolute pointer query / warp, and
//! platform host integrations) under one strongly-typed compile-time and
//! runtime seam so the render loop and evaluator protocol stay free of per-OS
//! `#[cfg]` branches.

pub(crate) mod bell;
pub(crate) mod frame_stacking;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod linux;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos;
pub(crate) mod pointer;
#[cfg(any(target_os = "windows", test))]
pub(crate) mod windows;

use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::window::Window;

/// Active native windowing backend classified from a window's
/// `RawDisplayHandle`.
///
/// Encoding Wayland separately from X11 guarantees a Wayland window running in
/// an environment with `$DISPLAY` set (XWayland) never touches X11.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlatformWindowBackend {
    MacOsAppKit,
    LinuxX11 { screen: Option<usize> },
    LinuxWayland,
    WindowsWin32,
    Unavailable,
}

/// Classify a winit `RawDisplayHandle` into its native windowing backend.
pub(crate) fn classify_display_handle(handle: Option<RawDisplayHandle>) -> PlatformWindowBackend {
    match handle {
        Some(RawDisplayHandle::AppKit(_)) => PlatformWindowBackend::MacOsAppKit,
        Some(RawDisplayHandle::Xlib(xlib)) => PlatformWindowBackend::LinuxX11 {
            screen: usize::try_from(xlib.screen).ok(),
        },
        Some(RawDisplayHandle::Xcb(xcb)) => PlatformWindowBackend::LinuxX11 {
            screen: usize::try_from(xcb.screen).ok(),
        },
        Some(RawDisplayHandle::Wayland(_)) => PlatformWindowBackend::LinuxWayland,
        Some(RawDisplayHandle::Windows(_)) => PlatformWindowBackend::WindowsWin32,
        _ => PlatformWindowBackend::Unavailable,
    }
}

/// Classify the active native windowing backend for a live `winit::window::Window`.
pub(crate) fn backend_for_window(window: Option<&dyn Window>) -> PlatformWindowBackend {
    let raw = window
        .and_then(|win| win.display_handle().ok())
        .map(|handle| handle.as_raw());
    classify_display_handle(raw)
}

/// Relative stacking direction for `frame-restack` (`ABOVE` non-nil vs nil).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestackPlacement {
    Above,
    Below,
}

impl RestackPlacement {
    pub(crate) const fn from_above(above: bool) -> Self {
        if above { Self::Above } else { Self::Below }
    }
}

/// Where `raise-frame` and `lower-frame` put a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) enum StackEnd {
    /// `focus` also makes the window the key window.
    Front {
        focus: bool,
    },
    Back,
}

/// Outcome of querying native top-level frame Z-order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StackingOrderQueryResult {
    /// Native backend returned top-level frame ids, topmost first.
    Supported(Vec<u64>),
    /// Active windowing protocol does not expose global top-level Z-order
    /// (e.g. Wayland, matching GNU PGTK `lisp/frame.el:2546-2549`).
    Unsupported,
}

impl StackingOrderQueryResult {
    pub(crate) fn into_option(self) -> Option<Vec<u64>> {
        match self {
            Self::Supported(order) => Some(order),
            Self::Unsupported => None,
        }
    }
}

/// Outcome of a native top-level window restack request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestackOutcome {
    /// The native windowing system accepted the restack request.
    Restacked,
    /// The active windowing protocol does not support top-level restacking
    /// (e.g. Wayland).
    Unsupported,
    /// Skipped because the moved frame is hidden or miniaturized on AppKit,
    /// avoiding `-[NSWindow orderWindow:relativeTo:]` popping a hidden window
    /// back onto the screen.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SkippedNotVisible,
    /// Either the frame or its sibling has no live native window handle.
    MissingWindow,
}

#[cfg(test)]
mod tests {
    use super::*;
    use raw_window_handle::{AppKitDisplayHandle, WaylandDisplayHandle, WindowsDisplayHandle};

    #[test]
    fn classify_display_handle_distinguishes_all_native_backends() {
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::AppKit(AppKitDisplayHandle::new()))),
            PlatformWindowBackend::MacOsAppKit
        );
        assert_eq!(
            classify_display_handle(Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                std::ptr::NonNull::dangling()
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
    fn stacking_order_query_result_preserves_unsupported_distinct_from_empty() {
        assert_eq!(
            StackingOrderQueryResult::Supported(Vec::new()).into_option(),
            Some(Vec::new())
        );
        assert_eq!(StackingOrderQueryResult::Unsupported.into_option(), None);
    }
}
