//! Cross-platform top-level frame Z-order query and restacking queue.
//!
//! GNU Emacs 31.1 contracts:
//! - macOS (`src/nsfns.m:1626-1690`): AppKit `orderedWindows` +
//!   `orderWindow:relativeTo:`.
//! - Linux X11 (`src/xfns.c:7040-7202`): EWMH `_NET_CLIENT_LIST_STACKING` /
//!   `XQueryTree` + `ConfigureWindow` (with ICCCM `ConfigureRequest` fallback).
//! - Linux Wayland (`src/pgtkfns.c:1759-1791`, `lisp/frame.el:2546-2549`):
//!   top-level Z-order is unsupported (`None` -> `nil`), top-level restack is
//!   a no-op, and child frames are ordered by `FrameManager`.
//! - Windows (`src/w32fns.c:9575-9695`): `GetTopWindow`/`GetNextWindow` +
//!   two-step `SetWindowPos`.

use super::{
    PlatformWindowBackend, RestackOutcome, RestackPlacement, StackEnd, StackingOrderQueryResult,
    backend_for_window,
};
use crate::render_thread::frame_windows::GuiFrameWindowManager;
use crate::render_thread::lifecycle::PlatformMonitorTracker;
use crate::thread_comm::FrameStackingRequest;

/// Requests that wait for the windows created by earlier commands.
///
/// GNU creates a frame's window inside `x-create-frame`. Here the window
/// exists only after `process_creates`, so a request sent directly after
/// `make-frame` has to run behind it. It has to run before `process_destroys`,
/// because a later `delete-frame` may remove the sibling of a restack.
#[derive(Default)]
pub(crate) struct FrameStackingQueue(Vec<FrameStackingRequest>);

impl FrameStackingQueue {
    pub(crate) fn push(&mut self, request: FrameStackingRequest) {
        self.0.push(request);
    }

    /// True if any queued restack targets `frame_id` as either the moved frame
    /// or its sibling.
    pub(crate) fn references_frame(&self, frame_id: u64) -> bool {
        self.0.iter().any(|request| match request {
            FrameStackingRequest::Query { .. } => false,
            FrameStackingRequest::Restack { frame, sibling, .. } => {
                frame.raw_id() == frame_id || sibling.raw_id() == frame_id
            }
            FrameStackingRequest::Raise { frame, .. } | FrameStackingRequest::Lower { frame } => {
                frame.raw_id() == frame_id
            }
        })
    }

    pub(crate) fn drain(
        &mut self,
        windows: &GuiFrameWindowManager,
        monitor_tracker: &mut PlatformMonitorTracker,
    ) {
        if self.0.is_empty() {
            return;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = monitor_tracker;
        let backend = active_stacking_backend(windows);
        for request in self.0.drain(..) {
            match request {
                FrameStackingRequest::Query { reply } => {
                    let result = query_stacking_order(backend, windows, monitor_tracker);
                    let _ = reply.send(result.into_option());
                }
                FrameStackingRequest::Restack {
                    frame,
                    sibling,
                    above,
                } => {
                    let placement = RestackPlacement::from_above(above);
                    let outcome = restack_windows(
                        backend,
                        windows,
                        monitor_tracker,
                        frame.raw_id(),
                        sibling.raw_id(),
                        placement,
                    );
                    if outcome == RestackOutcome::MissingWindow {
                        tracing::warn!(
                            frame = frame.raw_id(),
                            sibling = sibling.raw_id(),
                            "cannot restack a frame without a live native window"
                        );
                    }
                }
                FrameStackingRequest::Raise { frame, focus } => {
                    let end = StackEnd::Front { focus };
                    move_window_to_end(backend, windows, frame.raw_id(), end);
                }
                FrameStackingRequest::Lower { frame } => {
                    move_window_to_end(backend, windows, frame.raw_id(), StackEnd::Back);
                }
            }
        }
    }
}

/// `raise-frame` and `lower-frame` for a top-level window. Only AppKit is
/// implemented. The other backends leave the window where it is.
fn move_window_to_end(
    backend: PlatformWindowBackend,
    windows: &GuiFrameWindowManager,
    frame: u64,
    end: StackEnd,
) {
    #[cfg(target_os = "macos")]
    if backend == PlatformWindowBackend::MacOsAppKit
        && super::macos::frame_stacking::move_to_end(windows, frame, end)
            == RestackOutcome::MissingWindow
    {
        tracing::warn!(
            frame,
            ?end,
            "cannot raise or lower a frame without a live native window"
        );
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (backend, windows, frame, end);
}

fn active_stacking_backend(windows: &GuiFrameWindowManager) -> PlatformWindowBackend {
    let mut detected = PlatformWindowBackend::Unavailable;
    windows.for_each_top_level_window(|state| {
        if detected != PlatformWindowBackend::Unavailable
            || windows.destroy_pending(state.render.emacs_frame_id)
        {
            return;
        }
        if let Some(window) = state.window() {
            detected = backend_for_window(Some(window.as_ref()));
        }
    });
    detected
}

fn query_stacking_order(
    backend: PlatformWindowBackend,
    windows: &GuiFrameWindowManager,
    monitor_tracker: &mut PlatformMonitorTracker,
) -> StackingOrderQueryResult {
    #[cfg(not(target_os = "linux"))]
    let _ = monitor_tracker;
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = windows;

    match backend {
        PlatformWindowBackend::MacOsAppKit => {
            #[cfg(target_os = "macos")]
            {
                super::macos::frame_stacking::stacking_order(windows)
            }
            #[cfg(not(target_os = "macos"))]
            {
                StackingOrderQueryResult::Unsupported
            }
        }
        PlatformWindowBackend::LinuxX11 { screen } => {
            #[cfg(target_os = "linux")]
            {
                super::linux::x11_stacking::stacking_order(windows, monitor_tracker, screen)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = screen;
                StackingOrderQueryResult::Unsupported
            }
        }
        PlatformWindowBackend::LinuxWayland => StackingOrderQueryResult::Unsupported,
        PlatformWindowBackend::WindowsWin32 => {
            #[cfg(target_os = "windows")]
            {
                super::windows::frame_stacking::stacking_order(windows)
            }
            #[cfg(not(target_os = "windows"))]
            {
                StackingOrderQueryResult::Unsupported
            }
        }
        PlatformWindowBackend::Unavailable => StackingOrderQueryResult::Supported(Vec::new()),
    }
}

fn restack_windows(
    backend: PlatformWindowBackend,
    windows: &GuiFrameWindowManager,
    monitor_tracker: &mut PlatformMonitorTracker,
    frame: u64,
    sibling: u64,
    placement: RestackPlacement,
) -> RestackOutcome {
    #[cfg(not(target_os = "linux"))]
    let _ = monitor_tracker;
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = (windows, frame, sibling, placement);

    if frame == sibling {
        return RestackOutcome::Restacked;
    }

    match backend {
        PlatformWindowBackend::MacOsAppKit => {
            #[cfg(target_os = "macos")]
            {
                super::macos::frame_stacking::restack(windows, frame, sibling, placement)
            }
            #[cfg(not(target_os = "macos"))]
            {
                RestackOutcome::Unsupported
            }
        }
        PlatformWindowBackend::LinuxX11 { screen } => {
            #[cfg(target_os = "linux")]
            {
                super::linux::x11_stacking::restack(
                    windows,
                    monitor_tracker,
                    screen,
                    frame,
                    sibling,
                    placement,
                )
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = screen;
                RestackOutcome::Unsupported
            }
        }
        PlatformWindowBackend::LinuxWayland => RestackOutcome::Unsupported,
        PlatformWindowBackend::WindowsWin32 => {
            #[cfg(target_os = "windows")]
            {
                super::windows::frame_stacking::restack(windows, frame, sibling, placement)
            }
            #[cfg(not(target_os = "windows"))]
            {
                RestackOutcome::Unsupported
            }
        }
        PlatformWindowBackend::Unavailable => RestackOutcome::MissingWindow,
    }
}
