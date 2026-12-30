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
use crate::render_thread::frame_windows::{GuiFrameWindowManager, IntraWindowFocusTransition};
use crate::render_thread::lifecycle::PlatformMonitorTracker;
use crate::thread_comm::{FrameStackingRequest, WindowFocusActivation, WindowFocusTarget};

/// Requests that wait for the windows created by earlier commands.
///
/// GNU creates a frame's window inside `x-create-frame`. Here the window
/// exists only after `process_creates`, so a request sent directly after
/// `make-frame` has to run behind it. It has to run before `process_destroys`,
/// because a later `delete-frame` may remove the sibling of a restack.
#[derive(Default)]
pub(crate) struct FrameStackingQueue(Vec<QueuedRequest>);

enum QueuedRequest {
    Stacking(FrameStackingRequest),
    /// A focus request that Lisp sent after a queued raise. Both choose the key
    /// window, so the later one has to run last.
    Focus {
        target: WindowFocusTarget,
        activation: WindowFocusActivation,
    },
}

impl FrameStackingQueue {
    pub(crate) fn push(&mut self, request: FrameStackingRequest) {
        self.0.push(QueuedRequest::Stacking(request));
    }

    /// Queue a focus request behind the raises Lisp sent before it. False if
    /// there is none, and the caller focuses the frame itself.
    #[must_use]
    pub(crate) fn defer_focus(
        &mut self,
        target: WindowFocusTarget,
        activation: WindowFocusActivation,
    ) -> bool {
        let follows_raise = self.0.iter().any(|request| {
            matches!(
                request,
                QueuedRequest::Stacking(FrameStackingRequest::Raise { .. })
            )
        });
        if follows_raise {
            self.0.push(QueuedRequest::Focus { target, activation });
        }
        follows_raise
    }

    /// Drop deferred focus requests targeting any frame in `removed_ids`.
    ///
    /// Called when `RemoveChildFrame` removes a child subtree while an earlier
    /// `Raise` in the same batch deferred a `FocusWindow` for one of those
    /// children; otherwise `drain()` would later re-focus the removed child.
    pub(crate) fn cancel_focus_for_frames(&mut self, removed_ids: &std::collections::HashSet<u64>) {
        if removed_ids.is_empty() {
            return;
        }
        self.0.retain(|request| match request {
            QueuedRequest::Focus { target, .. } => !removed_ids.contains(&target.frame_id()),
            QueuedRequest::Stacking(_) => true,
        });
    }

    /// True if any queued request names `frame_id`, as the sibling of a restack
    /// too.
    pub(crate) fn references_frame(&self, frame_id: u64) -> bool {
        self.0.iter().any(|request| match request {
            QueuedRequest::Stacking(FrameStackingRequest::Query { .. }) => false,
            QueuedRequest::Stacking(FrameStackingRequest::Restack { frame, sibling, .. }) => {
                frame.raw_id() == frame_id || sibling.raw_id() == frame_id
            }
            QueuedRequest::Stacking(
                FrameStackingRequest::Raise { frame, .. } | FrameStackingRequest::Lower { frame },
            ) => frame.raw_id() == frame_id,
            QueuedRequest::Focus { target, .. } => {
                target.frame_id() == frame_id || target.root_frame_id() == frame_id
            }
        })
    }

    /// Run the queued requests. Returns the keyboard focus changes between
    /// frames of one native window, which AppKit does not report.
    #[must_use]
    pub(crate) fn drain(
        &mut self,
        windows: &mut GuiFrameWindowManager,
        monitor_tracker: &mut PlatformMonitorTracker,
    ) -> Vec<IntraWindowFocusTransition> {
        let mut transitions = Vec::new();
        if self.0.is_empty() {
            return transitions;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = monitor_tracker;
        let backend = active_stacking_backend(windows);
        for request in self.0.drain(..) {
            let request = match request {
                QueuedRequest::Stacking(request) => request,
                QueuedRequest::Focus { target, activation } => {
                    transitions.extend(windows.focus_or_warn(target, activation));
                    continue;
                }
            };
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
                    move_window_to_end(backend, windows, monitor_tracker, frame.raw_id(), end);
                    // The window may be key/foreground already, with the
                    // keyboard in one of its child frames.
                    if focus
                        && matches!(
                            backend,
                            PlatformWindowBackend::MacOsAppKit
                                | PlatformWindowBackend::WindowsWin32
                        )
                    {
                        transitions.extend(windows.focus_or_warn(
                            WindowFocusTarget::TopLevel { frame },
                            WindowFocusActivation::LogicalOnly,
                        ));
                    }
                }
                FrameStackingRequest::Lower { frame } => {
                    move_window_to_end(
                        backend,
                        windows,
                        monitor_tracker,
                        frame.raw_id(),
                        StackEnd::Back,
                    );
                }
            }
        }
        transitions
    }
}

/// `raise-frame` and `lower-frame` for a top-level window across AppKit, X11,
/// and Win32. Wayland leaves top-level stacking to the compositor.
fn move_window_to_end(
    backend: PlatformWindowBackend,
    windows: &GuiFrameWindowManager,
    monitor_tracker: &mut PlatformMonitorTracker,
    frame: u64,
    end: StackEnd,
) {
    #[cfg(not(target_os = "linux"))]
    let _ = monitor_tracker;
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = (windows, frame, end);

    let outcome = match backend {
        PlatformWindowBackend::MacOsAppKit => {
            #[cfg(target_os = "macos")]
            {
                super::macos::frame_stacking::move_to_end(windows, frame, end)
            }
            #[cfg(not(target_os = "macos"))]
            {
                RestackOutcome::Unsupported
            }
        }
        PlatformWindowBackend::LinuxX11 { screen } => {
            #[cfg(target_os = "linux")]
            {
                super::linux::x11_stacking::move_to_end(
                    windows,
                    monitor_tracker,
                    screen,
                    frame,
                    end,
                )
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = screen;
                RestackOutcome::Unsupported
            }
        }
        PlatformWindowBackend::WindowsWin32 => {
            #[cfg(target_os = "windows")]
            {
                super::windows::frame_stacking::move_to_end(windows, frame, end)
            }
            #[cfg(not(target_os = "windows"))]
            {
                RestackOutcome::Unsupported
            }
        }
        PlatformWindowBackend::LinuxWayland => RestackOutcome::Unsupported,
        PlatformWindowBackend::Unavailable => RestackOutcome::MissingWindow,
    };

    if outcome == RestackOutcome::MissingWindow {
        tracing::warn!(
            frame,
            ?end,
            "cannot raise or lower a frame without a live native window"
        );
    }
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
