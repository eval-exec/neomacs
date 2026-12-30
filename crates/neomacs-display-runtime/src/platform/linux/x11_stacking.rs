//! Linux X11 top-level window stacking order (`x-frame-list-z-order` and
//! `x-frame-restack`, GNU `src/xfns.c:7040-7202`).
//!
//! Reuses the render thread's persistent [`X11MonitorTracker`]
//! `x11rb::RustConnection` (zero `unsafe`, zero per-call `XOpenDisplay`).
//! Wayland windows never reach this module because
//! [`crate::platform::PlatformWindowBackend::LinuxWayland`] short-circuits in
//! [`crate::platform::frame_stacking`].

use std::collections::HashSet;

use crate::platform::StackEnd;

/// Target X11 `ConfigureWindow` stack mode for `raise-frame` / `lower-frame`
/// (`src/xterm.c:28697-28764`: `XRaiseWindow` / `XLowerWindow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X11StackEndMode {
    Above,
    Below,
}

pub(crate) const fn x11_stack_end_mode(end: StackEnd) -> X11StackEndMode {
    match end {
        StackEnd::Front { .. } => X11StackEndMode::Above,
        StackEnd::Back => X11StackEndMode::Below,
    }
}

/// Map an X11 bottom-to-top window list (from EWMH `_NET_CLIENT_LIST_STACKING`
/// or `XQueryTree`) into topmost-first Emacs frame ids, matching GNU
/// `x_frame_list_z_order` (`src/xfns.c:7078-7110`).
pub(crate) fn match_bottom_to_top_windows(
    x11_bottom_to_top: &[u32],
    frame_windows: &[(u32, u64)],
) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut topmost_first = Vec::new();
    for &xid in x11_bottom_to_top.iter().rev() {
        for &(candidate_xid, frame_id) in frame_windows {
            if candidate_xid == xid && seen.insert(frame_id) {
                topmost_first.push(frame_id);
            }
        }
    }
    topmost_first
}

#[cfg(target_os = "linux")]
mod native {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConfigWindow, ConfigureRequestEvent, ConfigureWindowAux, ConnectionExt,
        EventMask, StackMode, Window as X11Window,
    };
    use x11rb::rust_connection::{ReplyError, RustConnection};
    use x11rb::wrapper::ConnectionExt as _;

    use super::{X11StackEndMode, match_bottom_to_top_windows, x11_stack_end_mode};
    use crate::platform::{RestackOutcome, RestackPlacement, StackEnd, StackingOrderQueryResult};
    use crate::render_thread::frame_windows::GuiFrameWindowManager;
    use crate::render_thread::lifecycle::PlatformMonitorTracker;
    use crate::render_thread::native_visibility::NativeWindowVisibility;

    fn x11_window_id(window: &dyn winit::window::Window) -> Option<X11Window> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
            RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
            _ => None,
        }
    }

    fn intern_atom(conn: &RustConnection, name: &[u8]) -> Option<Atom> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|reply| reply.atom)
            .filter(|&atom| atom != 0)
    }

    /// Verify `_NET_SUPPORTING_WM_CHECK` on `root` points to a live window
    /// whose own `_NET_SUPPORTING_WM_CHECK` equals itself (GNU
    /// `src/xterm.c:27783-27807`), so stale root properties left behind after a
    /// window manager crash fall back to `QueryTree`.
    fn ewmh_supporting_wm_active(conn: &RustConnection, root: X11Window) -> bool {
        let Some(wm_check) = intern_atom(conn, b"_NET_SUPPORTING_WM_CHECK") else {
            return false;
        };
        let Ok(root_reply) = conn
            .get_property(false, root, wm_check, AtomEnum::WINDOW, 0, 1)
            .map_err(ReplyError::from)
            .and_then(|cookie| cookie.reply())
        else {
            return false;
        };
        if root_reply.format != 32 || root_reply.type_ != Atom::from(AtomEnum::WINDOW) {
            return false;
        }
        let Some(wm_win) = root_reply.value32().and_then(|mut it| it.next()) else {
            return false;
        };
        if wm_win == 0 {
            return false;
        }
        let Ok(child_reply) = conn
            .get_property(false, wm_win, wm_check, AtomEnum::WINDOW, 0, 1)
            .map_err(ReplyError::from)
            .and_then(|cookie| cookie.reply())
        else {
            return false;
        };
        child_reply.format == 32
            && child_reply.type_ == Atom::from(AtomEnum::WINDOW)
            && child_reply.value32().and_then(|mut it| it.next()) == Some(wm_win)
    }

    /// Check whether a live EWMH WM advertises `hint` in `_NET_SUPPORTED`
    /// on `root` (GNU `x_wm_supports_1`, `src/xfns.c:7059-7060`,
    /// `src/xterm.c:27783-27807`).
    fn wm_supports_atom(conn: &RustConnection, root: X11Window, hint: Atom) -> bool {
        if !ewmh_supporting_wm_active(conn, root) {
            return false;
        }
        let Some(net_supported) = intern_atom(conn, b"_NET_SUPPORTED") else {
            return false;
        };
        let Ok(cookie) = conn.get_property(false, root, net_supported, AtomEnum::ATOM, 0, u32::MAX)
        else {
            return false;
        };
        let Ok(reply) = cookie.reply() else {
            return false;
        };
        if reply.format != 32 || reply.type_ != Atom::from(AtomEnum::ATOM) {
            return false;
        }
        reply
            .value32()
            .is_some_and(|mut atoms| atoms.any(|atom| atom == hint))
    }

    /// Read EWMH `_NET_CLIENT_LIST_STACKING` (bottom-to-top client windows) if
    /// advertised and populated by the window manager (`src/xfns.c:7058-7091`).
    fn ewmh_client_list_stacking(conn: &RustConnection, root: X11Window) -> Option<Vec<u32>> {
        let atom = intern_atom(conn, b"_NET_CLIENT_LIST_STACKING")?;
        if !wm_supports_atom(conn, root, atom) {
            return None;
        }
        let reply = conn
            .get_property(false, root, atom, AtomEnum::WINDOW, 0, u32::MAX)
            .ok()?
            .reply()
            .ok()?;
        if reply.format != 32 || reply.type_ != Atom::from(AtomEnum::WINDOW) {
            return None;
        }
        let windows: Vec<u32> = reply.value32()?.collect();
        (!windows.is_empty()).then_some(windows)
    }

    /// Walk up `QueryTree` parents from `client` to find the direct child of
    /// `root` (matching a reparenting WM's outer frame, GNU `src/xfns.c:7102-7108`).
    fn outer_ancestor_under_root(
        conn: &RustConnection,
        root: X11Window,
        client: X11Window,
    ) -> X11Window {
        let mut current = client;
        for _ in 0..16 {
            let Ok(cookie) = conn.query_tree(current) else {
                break;
            };
            let Ok(reply) = cookie.reply() else {
                break;
            };
            if reply.parent == 0 || reply.parent == root || reply.parent == current {
                break;
            }
            current = reply.parent;
        }
        current
    }

    /// Ids of the live X11 top-level frames, topmost first.
    pub(crate) fn stacking_order(
        windows: &GuiFrameWindowManager,
        monitor_tracker: &mut PlatformMonitorTracker,
        screen: Option<usize>,
    ) -> StackingOrderQueryResult {
        let Some(tracker) = monitor_tracker.x11_tracker_for_x11_window() else {
            return StackingOrderQueryResult::Supported(Vec::new());
        };
        let conn = tracker.x11_connection();
        let root = tracker.root_window(screen);

        let mut frame_windows: Vec<(X11Window, u64)> = Vec::new();
        windows.for_each_top_level_window(|state| {
            if windows.destroy_pending(state.render.emacs_frame_id) {
                return;
            }
            if let Some(xid) = state.window().and_then(|win| x11_window_id(win.as_ref())) {
                frame_windows.push((xid, state.render.emacs_frame_id));
            }
        });
        if frame_windows.is_empty() {
            return StackingOrderQueryResult::Supported(Vec::new());
        }

        if let Some(ewmh_windows) = ewmh_client_list_stacking(conn, root) {
            return StackingOrderQueryResult::Supported(match_bottom_to_top_windows(
                &ewmh_windows,
                &frame_windows,
            ));
        }

        let Ok(tree) = conn
            .query_tree(root)
            .map_err(ReplyError::from)
            .and_then(|cookie| cookie.reply())
        else {
            return StackingOrderQueryResult::Supported(Vec::new());
        };
        let resolved: Vec<(X11Window, u64)> = frame_windows
            .iter()
            .map(|&(client, frame_id)| (outer_ancestor_under_root(conn, root, client), frame_id))
            .collect();
        StackingOrderQueryResult::Supported(match_bottom_to_top_windows(&tree.children, &resolved))
    }

    /// Restack `frame` above or below `sibling` on X11, mirroring GNU
    /// `x_frame_restack` (`src/xfns.c:7154-7174`) / `XReconfigureWMWindow`.
    pub(crate) fn restack(
        windows: &GuiFrameWindowManager,
        monitor_tracker: &mut PlatformMonitorTracker,
        screen: Option<usize>,
        frame: u64,
        sibling: u64,
        placement: RestackPlacement,
    ) -> RestackOutcome {
        let Some(win1) = windows
            .get(frame)
            .and_then(|state| state.window())
            .and_then(|win| x11_window_id(win.as_ref()))
        else {
            return RestackOutcome::MissingWindow;
        };
        let Some(win2) = windows
            .get(sibling)
            .and_then(|state| state.window())
            .and_then(|win| x11_window_id(win.as_ref()))
        else {
            return RestackOutcome::MissingWindow;
        };
        let Some(tracker) = monitor_tracker.x11_tracker_for_x11_window() else {
            return RestackOutcome::MissingWindow;
        };
        let conn = tracker.x11_connection();
        let root = tracker.root_window(screen);
        let stack_mode = match placement {
            RestackPlacement::Above => StackMode::ABOVE,
            RestackPlacement::Below => StackMode::BELOW,
        };
        let aux = ConfigureWindowAux::new()
            .sibling(win2)
            .stack_mode(stack_mode);
        match conn
            .configure_window(win1, &aux)
            .map_err(ReplyError::from)
            .and_then(|cookie| cookie.check())
        {
            Ok(()) => {}
            Err(ReplyError::X11Error(err))
                if err.error_kind == x11rb::protocol::ErrorKind::Match =>
            {
                // Reparenting WM: `win1` and `win2` do not share an immediate X
                // parent, so send a synthetic ICCCM `ConfigureRequest` to `root`
                // matching `XReconfigureWMWindow` (`libX11/src/ReconfWin.c`).
                let event = ConfigureRequestEvent {
                    response_type: x11rb::protocol::xproto::CONFIGURE_REQUEST_EVENT,
                    stack_mode,
                    sequence: 0,
                    parent: root,
                    window: win1,
                    sibling: win2,
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                    border_width: 0,
                    value_mask: ConfigWindow::SIBLING | ConfigWindow::STACK_MODE,
                };
                let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
                let _ = conn.send_event(false, root, mask, event);
            }
            Err(err) => {
                tracing::debug!(frame, sibling, ?err, "X11 ConfigureWindow restack failed");
            }
        }
        let _ = conn.flush();
        let _ = conn.sync();
        RestackOutcome::Restacked
    }

    /// Raise or lower a top-level X11 frame window (`src/xterm.c:28697-28764`:
    /// `XRaiseWindow` / `XLowerWindow`).
    pub(crate) fn move_to_end(
        windows: &GuiFrameWindowManager,
        monitor_tracker: &mut PlatformMonitorTracker,
        screen: Option<usize>,
        frame: u64,
        end: StackEnd,
    ) -> RestackOutcome {
        let Some(state) = windows.get(frame) else {
            return RestackOutcome::MissingWindow;
        };
        if matches!(end, StackEnd::Front { .. })
            && state.visibility != NativeWindowVisibility::Visible
        {
            return RestackOutcome::SkippedNotVisible;
        }
        let Some(win) = state.window().and_then(|win| x11_window_id(win.as_ref())) else {
            return RestackOutcome::MissingWindow;
        };
        let Some(tracker) = monitor_tracker.x11_tracker_for_x11_window() else {
            return RestackOutcome::MissingWindow;
        };
        let conn = tracker.x11_connection();
        let root = tracker.root_window(screen);
        let stack_mode = match x11_stack_end_mode(end) {
            X11StackEndMode::Above => StackMode::ABOVE,
            X11StackEndMode::Below => StackMode::BELOW,
        };
        let aux = ConfigureWindowAux::new().stack_mode(stack_mode);
        match conn
            .configure_window(win, &aux)
            .map_err(ReplyError::from)
            .and_then(|cookie| cookie.check())
        {
            Ok(()) => {}
            Err(ReplyError::X11Error(err))
                if err.error_kind == x11rb::protocol::ErrorKind::Match =>
            {
                let event = ConfigureRequestEvent {
                    response_type: x11rb::protocol::xproto::CONFIGURE_REQUEST_EVENT,
                    stack_mode,
                    sequence: 0,
                    parent: root,
                    window: win,
                    sibling: 0,
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                    border_width: 0,
                    value_mask: ConfigWindow::STACK_MODE,
                };
                let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
                let _ = conn.send_event(false, root, mask, event);
            }
            Err(err) => {
                tracing::debug!(frame, ?end, ?err, "X11 ConfigureWindow raise/lower failed");
            }
        }
        let _ = conn.flush();
        let _ = conn.sync();
        RestackOutcome::Restacked
    }
}

#[cfg(target_os = "linux")]
pub(crate) use native::{move_to_end, restack, stacking_order};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_bottom_to_top_windows_reverses_and_filters_foreign_windows() {
        // X11 bottom-to-top: foreign(10), frame-A(20), foreign(30), frame-B(40), frame-C(50)
        let x11_order = [10, 20, 30, 40, 50];
        let frames = [(20, 100), (40, 200), (50, 300), (99, 400)];
        assert_eq!(
            match_bottom_to_top_windows(&x11_order, &frames),
            vec![300, 200, 100]
        );
    }

    #[test]
    fn match_bottom_to_top_windows_deduplicates_duplicate_entries() {
        let x11_order = [20, 40, 20];
        let frames = [(20, 100), (40, 200)];
        assert_eq!(
            match_bottom_to_top_windows(&x11_order, &frames),
            vec![100, 200]
        );
    }

    #[test]
    fn x11_stack_end_mode_maps_front_and_back() {
        assert_eq!(
            x11_stack_end_mode(StackEnd::Front { focus: true }),
            X11StackEndMode::Above
        );
        assert_eq!(
            x11_stack_end_mode(StackEnd::Front { focus: false }),
            X11StackEndMode::Above
        );
        assert_eq!(x11_stack_end_mode(StackEnd::Back), X11StackEndMode::Below);
    }
}
