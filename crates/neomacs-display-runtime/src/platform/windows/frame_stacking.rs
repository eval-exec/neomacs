//! Windows Win32 top-level window stacking order (`w32-frame-list-z-order` and
//! `w32-frame-restack`, GNU `src/w32fns.c:9575-9695`).

use std::collections::HashSet;

use crate::platform::{RestackPlacement, StackEnd};

/// Win32 action for `raise-frame` / `lower-frame` (`src/w32term.c:7392-7462`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Win32StackEndPlan {
    /// `SetForegroundWindow(hwnd)` + `BringWindowToTop(hwnd)` (with temporary
    /// foreground-thread input attachment per GNU `src/w32fns.c:5821-5845`) —
    /// raise and activate (`focus == true`).
    BringToTop,
    /// `SetWindowPos(hwnd, HWND_TOP, ..., SWP_NOACTIVATE)` — raise without
    /// grabbing focus (`no-accept-focus`).
    RaiseNoActivate,
    /// `SetWindowPos(hwnd, HWND_BOTTOM, ..., SWP_NOACTIVATE)` — lower to back.
    LowerToBottom,
}

pub(crate) const fn compute_win32_stack_end_plan(end: StackEnd) -> Win32StackEndPlan {
    match end {
        StackEnd::Front { focus: true } => Win32StackEndPlan::BringToTop,
        StackEnd::Front { focus: false } => Win32StackEndPlan::RaiseNoActivate,
        StackEnd::Back => Win32StackEndPlan::LowerToBottom,
    }
}

/// Win32 `SetWindowPos` plan preserving GNU `w32_frame_restack`'s invariant
/// (`src/w32fns.c:9632-9662`): `hwnd2` keeps its Z-position relative to every
/// window other than `hwnd1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Win32RestackPlan {
    /// Already in the requested relative Z position.
    NoOp,
    /// `SetWindowPos(hwnd1, hwnd2, ...)` — place `hwnd1` directly below `hwnd2`.
    PlaceFrameBelowSibling,
    /// `SetWindowPos(hwnd2, hwnd1, ...)` — `hwnd1` is already directly below
    /// `hwnd2`; swap them so `hwnd1` sits directly above `hwnd2`.
    PlaceSiblingBelowFrame,
    /// `SetWindowPos(hwnd1, hwnd2, ...)` followed by `SetWindowPos(hwnd2, hwnd1, ...)` —
    /// move `hwnd1` next to `hwnd2`, then swap so `hwnd1` sits directly above
    /// `hwnd2` without altering `hwnd2`'s position relative to other windows.
    PlaceFrameBelowThenSwap,
}

/// Compute the exact `SetWindowPos` steps from `GetNextWindow(_, GW_HWNDNEXT)`
/// probes (`src/w32fns.c:9638-9661`).
pub(crate) const fn compute_win32_restack_plan(
    placement: RestackPlacement,
    frame_directly_above_sibling: bool,
    sibling_directly_above_frame: bool,
) -> Win32RestackPlan {
    match placement {
        RestackPlacement::Above => {
            if frame_directly_above_sibling {
                Win32RestackPlan::NoOp
            } else if sibling_directly_above_frame {
                Win32RestackPlan::PlaceSiblingBelowFrame
            } else {
                Win32RestackPlan::PlaceFrameBelowThenSwap
            }
        }
        RestackPlacement::Below => {
            if sibling_directly_above_frame {
                Win32RestackPlan::NoOp
            } else {
                Win32RestackPlan::PlaceFrameBelowSibling
            }
        }
    }
}

/// Filter a topmost-to-bottommost `HWND` walk into matching Emacs frame ids,
/// preserving topmost-first order (`src/w32fns.c:9575-9595`).
pub(crate) fn match_top_to_bottom_hwnds(
    top_to_bottom: &[isize],
    frame_hwnds: &[(isize, u64)],
) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for &hwnd in top_to_bottom {
        for &(candidate_hwnd, frame_id) in frame_hwnds {
            if candidate_hwnd == hwnd && seen.insert(frame_id) {
                result.push(frame_id);
            }
        }
    }
    result
}

#[cfg(target_os = "windows")]
mod native {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GW_HWNDNEXT, GetForegroundWindow, GetTopWindow, GetWindow,
        GetWindowThreadProcessId, HWND_BOTTOM, HWND_TOP, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow, SetWindowPos,
    };

    use super::{
        Win32RestackPlan, Win32StackEndPlan, compute_win32_restack_plan,
        compute_win32_stack_end_plan, match_top_to_bottom_hwnds,
    };
    use crate::platform::{RestackOutcome, RestackPlacement, StackEnd, StackingOrderQueryResult};
    use crate::render_thread::frame_windows::GuiFrameWindowManager;
    use crate::render_thread::native_visibility::NativeWindowVisibility;

    fn win32_hwnd(window: &dyn winit::window::Window) -> Option<isize> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
            _ => None,
        }
    }

    fn next_hwnd(hwnd: HWND) -> HWND {
        // SAFETY: `GetWindow(..., GW_HWNDNEXT)` is the Win32 expansion of
        // `GetNextWindow` (`winuser.h`), safe for any window handle (returns
        // null at the end of the Z-order chain or if the window was destroyed).
        unsafe { GetWindow(hwnd, GW_HWNDNEXT) }
    }

    /// Ids of the live Win32 top-level frames, topmost first
    /// (`src/w32fns.c:9575-9621`).
    pub(crate) fn stacking_order(windows: &GuiFrameWindowManager) -> StackingOrderQueryResult {
        let mut frame_hwnds: Vec<(isize, u64)> = Vec::new();
        windows.for_each_top_level_window(|state| {
            if windows.destroy_pending(state.render.emacs_frame_id) {
                return;
            }
            if let Some(hwnd) = state.window().and_then(|win| win32_hwnd(win.as_ref())) {
                frame_hwnds.push((hwnd, state.render.emacs_frame_id));
            }
        });
        if frame_hwnds.is_empty() {
            return StackingOrderQueryResult::Supported(Vec::new());
        }

        let mut walked = Vec::new();
        // SAFETY: `GetTopWindow(NULL)` returns the top-most window in desktop
        // Z-order; we cap iterations to guard against concurrent Z-order
        // mutations creating a walk cycle.
        let mut current = unsafe { GetTopWindow(std::ptr::null_mut()) };
        for _ in 0..16_384 {
            if current.is_null() {
                break;
            }
            walked.push(current as isize);
            current = next_hwnd(current);
        }
        StackingOrderQueryResult::Supported(match_top_to_bottom_hwnds(&walked, &frame_hwnds))
    }

    /// Restack `frame` above or below `sibling` via Win32 `SetWindowPos`
    /// (`src/w32fns.c:9632-9662`).
    pub(crate) fn restack(
        windows: &GuiFrameWindowManager,
        frame: u64,
        sibling: u64,
        placement: RestackPlacement,
    ) -> RestackOutcome {
        let Some(hwnd1_raw) = windows
            .get(frame)
            .and_then(|state| state.window())
            .and_then(|win| win32_hwnd(win.as_ref()))
        else {
            return RestackOutcome::MissingWindow;
        };
        let Some(hwnd2_raw) = windows
            .get(sibling)
            .and_then(|state| state.window())
            .and_then(|win| win32_hwnd(win.as_ref()))
        else {
            return RestackOutcome::MissingWindow;
        };
        let hwnd1 = hwnd1_raw as HWND;
        let hwnd2 = hwnd2_raw as HWND;
        let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        let plan = compute_win32_restack_plan(
            placement,
            next_hwnd(hwnd1) == hwnd2,
            next_hwnd(hwnd2) == hwnd1,
        );
        // SAFETY: `hwnd1` and `hwnd2` are live HWNDs owned by active top-level
        // winit windows on the render thread; `SWP_NOSIZE | SWP_NOMOVE` ensures
        // geometry is untouched and only Z-order changes.
        unsafe {
            match plan {
                Win32RestackPlan::NoOp => {}
                Win32RestackPlan::PlaceFrameBelowSibling => {
                    SetWindowPos(hwnd1, hwnd2, 0, 0, 0, 0, flags);
                }
                Win32RestackPlan::PlaceSiblingBelowFrame => {
                    SetWindowPos(hwnd2, hwnd1, 0, 0, 0, 0, flags);
                }
                Win32RestackPlan::PlaceFrameBelowThenSwap => {
                    SetWindowPos(hwnd1, hwnd2, 0, 0, 0, 0, flags);
                    SetWindowPos(hwnd2, hwnd1, 0, 0, 0, 0, flags);
                }
            }
        }
        RestackOutcome::Restacked
    }

    /// RAII guard for temporarily attaching this thread's input state to the
    /// current foreground window's thread (`src/w32fns.c:5827-5845`) so
    /// `SetForegroundWindow` can claim activation from another application and
    /// is guaranteed to detach on drop.
    struct ForegroundThreadInputGuard {
        current_thread: u32,
        foreground_thread: u32,
    }

    impl ForegroundThreadInputGuard {
        fn attach_to_foreground() -> Option<Self> {
            // SAFETY: Win32 thread/foreground queries take no borrowed buffers
            // and return 0 / null if there is no foreground window.
            unsafe {
                let foreground_window = GetForegroundWindow();
                if foreground_window.is_null() {
                    return None;
                }
                let current_thread = GetCurrentThreadId();
                let foreground_thread =
                    GetWindowThreadProcessId(foreground_window, std::ptr::null_mut());
                if foreground_thread == 0 || foreground_thread == current_thread {
                    return None;
                }
                if AttachThreadInput(current_thread, foreground_thread, 1) == 0 {
                    return None;
                }
                Some(Self {
                    current_thread,
                    foreground_thread,
                })
            }
        }
    }

    impl Drop for ForegroundThreadInputGuard {
        fn drop(&mut self) {
            // SAFETY: `attach_to_foreground` succeeded for this exact thread pair.
            unsafe {
                AttachThreadInput(self.current_thread, self.foreground_thread, 0);
            }
        }
    }

    /// Raise or lower a top-level Win32 frame window (`src/w32term.c:7392-7462`).
    pub(crate) fn move_to_end(
        windows: &GuiFrameWindowManager,
        frame: u64,
        end: StackEnd,
    ) -> RestackOutcome {
        let Some(state) = windows.get(frame) else {
            return RestackOutcome::MissingWindow;
        };
        if state.visibility != NativeWindowVisibility::Visible {
            return RestackOutcome::SkippedNotVisible;
        }
        let Some(hwnd_raw) = state.window().and_then(|win| win32_hwnd(win.as_ref())) else {
            return RestackOutcome::MissingWindow;
        };
        let hwnd = hwnd_raw as HWND;
        let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE;
        // SAFETY: `hwnd` is a live HWND owned by an active top-level winit
        // window on the render thread; `SWP_NOSIZE | SWP_NOMOVE` leaves
        // geometry untouched and only updates Z-order/activation.
        match compute_win32_stack_end_plan(end) {
            Win32StackEndPlan::BringToTop => {
                let _attach_guard = ForegroundThreadInputGuard::attach_to_foreground();
                unsafe {
                    SetForegroundWindow(hwnd);
                    BringWindowToTop(hwnd);
                }
            }
            Win32StackEndPlan::RaiseNoActivate => unsafe {
                SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, flags);
            },
            Win32StackEndPlan::LowerToBottom => unsafe {
                SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, flags);
            },
        }
        RestackOutcome::Restacked
    }
}

#[cfg(target_os = "windows")]
pub(crate) use native::{move_to_end, restack, stacking_order};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_win32_restack_plan_matches_gnu_two_step_invariant() {
        assert_eq!(
            compute_win32_restack_plan(RestackPlacement::Above, true, false),
            Win32RestackPlan::NoOp
        );
        assert_eq!(
            compute_win32_restack_plan(RestackPlacement::Above, false, true),
            Win32RestackPlan::PlaceSiblingBelowFrame
        );
        assert_eq!(
            compute_win32_restack_plan(RestackPlacement::Above, false, false),
            Win32RestackPlan::PlaceFrameBelowThenSwap
        );
        assert_eq!(
            compute_win32_restack_plan(RestackPlacement::Below, false, true),
            Win32RestackPlan::NoOp
        );
        assert_eq!(
            compute_win32_restack_plan(RestackPlacement::Below, true, false),
            Win32RestackPlan::PlaceFrameBelowSibling
        );
        assert_eq!(
            compute_win32_restack_plan(RestackPlacement::Below, false, false),
            Win32RestackPlan::PlaceFrameBelowSibling
        );
    }

    #[test]
    fn match_top_to_bottom_hwnds_preserves_order_and_skips_foreign_windows() {
        let walk = [900, 100, 800, 200, 300, 100];
        let frames = [(100, 1), (200, 2), (300, 3), (400, 4)];
        assert_eq!(match_top_to_bottom_hwnds(&walk, &frames), vec![1, 2, 3]);
    }

    #[test]
    fn compute_win32_stack_end_plan_matches_gnu_raise_lower_rules() {
        assert_eq!(
            compute_win32_stack_end_plan(StackEnd::Front { focus: true }),
            Win32StackEndPlan::BringToTop
        );
        assert_eq!(
            compute_win32_stack_end_plan(StackEnd::Front { focus: false }),
            Win32StackEndPlan::RaiseNoActivate
        );
        assert_eq!(
            compute_win32_stack_end_plan(StackEnd::Back),
            Win32StackEndPlan::LowerToBottom
        );
    }
}
