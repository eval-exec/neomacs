//! Stacking order of the top-level frame windows, for `ns-frame-list-z-order`
//! and `ns-frame-restack` (GNU `src/nsfns.m:1626-1690`).

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSWindow, NSWindowOrderingMode};

use super::frame_windows::GuiFrameWindowManager;
use crate::thread_comm::FrameStackingRequest;

/// Requests that wait for the windows created by earlier commands.
///
/// GNU creates a frame's window inside `x-create-frame`. Here the window
/// exists only after `process_creates`, so a request sent directly after
/// `make-frame` has to run behind it. It has to run before `process_destroys`,
/// because a later `delete-frame` may remove the sibling of a restack.
#[derive(Default)]
pub(super) struct FrameStackingQueue(Vec<FrameStackingRequest>);

impl FrameStackingQueue {
    pub(super) fn push(&mut self, request: FrameStackingRequest) {
        self.0.push(request);
    }

    /// True if any queued restack targets `frame_id` as either the moved frame
    /// or its sibling.
    pub(super) fn references_frame(&self, frame_id: u64) -> bool {
        self.0.iter().any(|request| match request {
            FrameStackingRequest::Query { .. } => false,
            FrameStackingRequest::Restack { frame, sibling, .. } => {
                frame.raw_id() == frame_id || sibling.raw_id() == frame_id
            }
        })
    }

    pub(super) fn drain(&mut self, windows: &GuiFrameWindowManager) {
        if self.0.is_empty() {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("Frame stacking request was not on the AppKit main thread");
            self.0.clear();
            return;
        };
        for request in self.0.drain(..) {
            match request {
                FrameStackingRequest::Query { reply } => {
                    let _ = reply.send(stacking_order(windows, mtm));
                }
                FrameStackingRequest::Restack {
                    frame,
                    sibling,
                    above,
                } => restack(windows, frame.raw_id(), sibling.raw_id(), above, mtm),
            }
        }
    }
}

/// Ids of the top-level frames, topmost first.
fn stacking_order(windows: &GuiFrameWindowManager, mtm: MainThreadMarker) -> Vec<u64> {
    let mut frames: Vec<(Retained<NSWindow>, u64)> = Vec::new();
    windows.for_each_top_level_window(|state| {
        if windows.destroy_pending(state.render.emacs_frame_id) {
            return;
        }
        if let Some(window) = state
            .window()
            .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
        {
            frames.push((window, state.render.emacs_frame_id));
        }
    });
    let ordered = NSApplication::sharedApplication(mtm).orderedWindows();
    ordered
        .iter()
        .filter_map(|window| {
            frames
                .iter()
                .find(|(frame_window, _)| *frame_window == window)
                .map(|(_, frame)| *frame)
        })
        .collect()
}

fn restack(
    windows: &GuiFrameWindowManager,
    frame: u64,
    sibling: u64,
    above: bool,
    mtm: MainThreadMarker,
) {
    let Some(frame_state) = windows.get(frame) else {
        tracing::warn!(frame, sibling, "cannot restack a frame without a window");
        return;
    };
    // `-[NSWindow orderWindow:relativeTo:]` orders a hidden or miniaturized
    // window back onto the screen. If a later visibility command in the same
    // batch (or initial hidden creation) marked the frame non-visible, keep it
    // hidden so AppKit does not diverge from `NativeWindowVisibility`.
    if frame_state.visibility != super::native_visibility::NativeWindowVisibility::Visible {
        return;
    }
    let Some(window) = frame_state
        .window()
        .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
    else {
        tracing::warn!(frame, sibling, "cannot restack a frame without a window");
        return;
    };
    let Some(sibling_window) = windows
        .get(sibling)
        .and_then(|state| state.window())
        .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
    else {
        tracing::warn!(frame, sibling, "cannot restack a frame without a window");
        return;
    };
    let place = if above {
        NSWindowOrderingMode::Above
    } else {
        NSWindowOrderingMode::Below
    };
    window.orderWindow_relativeTo(place, sibling_window.windowNumber());
}
