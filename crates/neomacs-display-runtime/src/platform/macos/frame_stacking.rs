//! macOS AppKit top-level window stacking order (`ns-frame-list-z-order` and
//! `ns-frame-restack`, GNU `src/nsfns.m:1626-1690`).

#[cfg(target_os = "macos")]
mod native {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSWindow, NSWindowOrderingMode};

    use crate::platform::{RestackOutcome, RestackPlacement, StackEnd, StackingOrderQueryResult};
    use crate::render_thread::frame_windows::GuiFrameWindowManager;
    use crate::render_thread::native_visibility::NativeWindowVisibility;

    /// Ids of the top-level frames, topmost first.
    pub(crate) fn stacking_order(windows: &GuiFrameWindowManager) -> StackingOrderQueryResult {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("Frame stacking query was not on the AppKit main thread");
            return StackingOrderQueryResult::Supported(Vec::new());
        };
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
        let ids = ordered
            .iter()
            .filter_map(|window| {
                frames
                    .iter()
                    .find(|(frame_window, _)| *frame_window == window)
                    .map(|(_, frame)| *frame)
            })
            .collect();
        StackingOrderQueryResult::Supported(ids)
    }

    pub(crate) fn restack(
        windows: &GuiFrameWindowManager,
        frame: u64,
        sibling: u64,
        placement: RestackPlacement,
    ) -> RestackOutcome {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("Frame restack request was not on the AppKit main thread");
            return RestackOutcome::MissingWindow;
        };
        let Some(frame_state) = windows.get(frame) else {
            return RestackOutcome::MissingWindow;
        };
        // `-[NSWindow orderWindow:relativeTo:]` orders a hidden or miniaturized
        // window back onto the screen. If a later visibility command in the same
        // batch (or initial hidden creation) marked the frame non-visible, keep
        // it hidden so AppKit does not diverge from `NativeWindowVisibility`.
        if frame_state.visibility != NativeWindowVisibility::Visible {
            return RestackOutcome::SkippedNotVisible;
        }
        let Some(window) = frame_state
            .window()
            .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
        else {
            return RestackOutcome::MissingWindow;
        };
        let Some(sibling_window) = windows
            .get(sibling)
            .and_then(|state| state.window())
            .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
        else {
            return RestackOutcome::MissingWindow;
        };
        let place = match placement {
            RestackPlacement::Above => NSWindowOrderingMode::Above,
            RestackPlacement::Below => NSWindowOrderingMode::Below,
        };
        window.orderWindow_relativeTo(place, sibling_window.windowNumber());
        RestackOutcome::Restacked
    }

    /// GNU `ns_raise_frame` and `ns_lower_frame` (`src/nsterm.m:1528-1562`).
    pub(crate) fn move_to_end(
        windows: &GuiFrameWindowManager,
        frame: u64,
        end: StackEnd,
    ) -> RestackOutcome {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("Frame raise or lower request was not on the AppKit main thread");
            return RestackOutcome::MissingWindow;
        };
        let Some(state) = windows.get(frame) else {
            return RestackOutcome::MissingWindow;
        };
        // Ordering a hidden window puts it on the screen, as in `restack`.
        if state.visibility != NativeWindowVisibility::Visible {
            return RestackOutcome::SkippedNotVisible;
        }
        let Some(window) = state
            .window()
            .and_then(|window| crate::window_icon::macos_ns_window(window.as_ref(), mtm))
        else {
            return RestackOutcome::MissingWindow;
        };
        match end {
            StackEnd::Front { focus: true } => window.makeKeyAndOrderFront(None),
            StackEnd::Front { focus: false } => window.orderFront(None),
            StackEnd::Back => window.orderBack(None),
        }
        RestackOutcome::Restacked
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::{move_to_end, restack, stacking_order};
