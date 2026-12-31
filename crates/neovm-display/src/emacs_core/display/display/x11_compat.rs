//! Real X11 wire-protocol queries backing the GNU-compatible `x-*` subrs.
//!
//! Neomacs's GUI is winit-based and usually identifies as `neo`, but a frame
//! backed by a real X11 connection can present as an `x` window system (see
//! `docs/exwm/milestone-0-architecture.md`).  EXWM and other X clients then
//! need real X server facts — the screen count, vendor/version strings, and
//! atom names — that the monitor-derived synthetic values cannot supply.
//!
//! This module owns one lazily-opened, process-wide X connection per display
//! name.  `x11rb::rust_connection::RustConnection` is `Send + Sync`, so a
//! shared `Arc` cache works across evaluator carrier migrations without
//! leaking per-thread sockets or requiring carrier TLS.  The connection is
//! used for synchronous request/reply traffic only; it never selects events,
//! so it cannot steal the redirect or input masks that XELB and winit own on
//! their own connections.

use neovm_value::foreign_bytes::ForeignBytes;

/// A failure talking to an X server.
#[derive(Clone, Debug)]
pub(crate) enum X11Error {
    /// The display could not be opened.
    Connect(String),
    /// A request/reply failed after the connection was established.
    #[cfg(target_os = "linux")]
    Protocol(String),
}

impl X11Error {
    /// Human-readable message in the shape GNU uses for X failures.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Connect(detail) => format!("X connection to {detail} broken"),
            #[cfg(target_os = "linux")]
            Self::Protocol(detail) => format!("X protocol error: {detail}"),
        }
    }
}

/// Server-wide facts from the X connection setup reply.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct XServerInfo {
    pub screens: usize,
    pub vendor: ForeignBytes,
    /// `(protocol-major protocol-minor server-release)`.
    pub version: (u32, u32, u32),
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{ForeignBytes, X11Error, XServerInfo};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::errors::{ConnectionError, ReplyError};
    use x11rb::protocol::xproto::{Atom, ConnectionExt};
    use x11rb::rust_connection::RustConnection;

    /// Display name -> open connection and default screen index.
    /// `RustConnection` is `Send + Sync`, so a process-wide cache avoids
    /// duplicating sockets per carrier thread.
    static CONNECTIONS: OnceLock<Mutex<HashMap<String, (Arc<RustConnection>, usize)>>> =
        OnceLock::new();

    enum RequestError {
        /// Transport/socket failure — evict the cached connection so the next
        /// call reconnects cleanly.
        Transport(X11Error),
        /// Server-side X11 protocol error — the socket is still healthy and
        /// stays cached.
        Server(X11Error),
    }

    impl From<ConnectionError> for RequestError {
        fn from(error: ConnectionError) -> Self {
            Self::Transport(X11Error::Protocol(error.to_string()))
        }
    }

    impl From<ReplyError> for RequestError {
        fn from(error: ReplyError) -> Self {
            match error {
                ReplyError::ConnectionError(err) => Self::from(err),
                ReplyError::X11Error(_) => Self::Server(X11Error::Protocol(error.to_string())),
            }
        }
    }

    fn connection(display: &str) -> Result<(Arc<RustConnection>, usize), X11Error> {
        let cache = CONNECTIONS.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some((existing, screen)) = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(display)
        {
            return Ok((Arc::clone(existing), *screen));
        }
        let (conn, screen) = RustConnection::connect(Some(display))
            .map_err(|error| X11Error::Connect(format!("{display}: {error}")))?;
        let conn = Arc::new(conn);
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard
            .entry(display.to_owned())
            .or_insert_with(|| (Arc::clone(&conn), screen));
        Ok((Arc::clone(&entry.0), entry.1))
    }

    fn evict_connection_if_same(display: &str, dead: &Arc<RustConnection>) {
        let Some(cache) = CONNECTIONS.get() else {
            return;
        };
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .get(display)
            .is_some_and(|(cached, _)| Arc::ptr_eq(cached, dead))
        {
            guard.remove(display);
        }
    }

    fn drain_pending_events(display: &str, conn: &Arc<RustConnection>) {
        // This connection never selects events, but unsolicited server events
        // (such as MappingNotify) or async errors must still be drained so
        // x11rb's internal queue cannot grow over the process lifetime.
        loop {
            match conn.poll_for_event() {
                Ok(Some(_)) => continue,
                Ok(None) => break,
                Err(_) => {
                    evict_connection_if_same(display, conn);
                    break;
                }
            }
        }
    }

    fn with_connection<T>(
        display: &str,
        op: impl FnOnce(&RustConnection, usize) -> Result<T, RequestError>,
    ) -> Result<T, X11Error> {
        let (conn, screen) = connection(display)?;
        match op(&conn, screen) {
            Ok(value) => {
                drain_pending_events(display, &conn);
                Ok(value)
            }
            Err(RequestError::Transport(error)) => {
                evict_connection_if_same(display, &conn);
                Err(error)
            }
            Err(RequestError::Server(error)) => {
                drain_pending_events(display, &conn);
                Err(error)
            }
        }
    }

    pub(crate) fn server_info(display: &str) -> Result<XServerInfo, X11Error> {
        with_connection(display, |conn, _screen| {
            let setup = conn.setup();
            Ok(XServerInfo {
                screens: setup.roots.len(),
                vendor: ForeignBytes::from(setup.vendor.clone()),
                version: (
                    u32::from(setup.protocol_major_version),
                    u32::from(setup.protocol_minor_version),
                    setup.release_number,
                ),
            })
        })
    }

    pub(crate) fn atom_name(display: &str, atom: u32) -> Result<Option<ForeignBytes>, X11Error> {
        with_connection(display, |conn, _screen| {
            match conn.get_atom_name(atom as Atom)?.reply() {
                Ok(reply) => Ok(Some(ForeignBytes::from(reply.name))),
                // GNU's `x-get-atom-name' answers nil for an atom the server does
                // not know; a BadAtom reply is that case, not a hard failure.
                Err(ReplyError::X11Error(_)) => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
    }

    /// The selected screen's current root geometry, in device pixels.
    ///
    /// Query the root window on every call: the connection setup reply is
    /// cached and does not follow a RandR screen resize.
    pub(crate) fn screen_size(display: &str) -> Result<(i64, i64), X11Error> {
        with_connection(display, |conn, screen_index| {
            let Some(screen) = conn.setup().roots.get(screen_index) else {
                return Err(RequestError::Server(X11Error::Protocol(format!(
                    "X server reports no screen {screen_index}"
                ))));
            };
            let geometry = conn.get_geometry(screen.root)?.reply()?;
            Ok((i64::from(geometry.width), i64::from(geometry.height)))
        })
    }

    /// Move the X input focus to WINDOW, reverting to Parent on release.
    pub(crate) fn focus_window(display: &str, window: u32) -> Result<(), X11Error> {
        with_connection(display, |conn, _screen| {
            // Fire-and-forget like GNU: focusing an unmapped (BadMatch) window must
            // not turn into a Lisp error, but a broken connection still surfaces on
            // flush.
            conn.set_input_focus(
                x11rb::protocol::xproto::InputFocus::PARENT,
                window,
                // X's CurrentTime (`XCB_CURRENT_TIME`).
                0u32,
            )?
            .ignore_error();
            conn.flush()?;
            Ok(())
        })
    }

    /// Absolute root-relative position of WINDOW's origin, in device pixels.
    ///
    /// GNU reads a frame's native edges from state updated by the window
    /// manager's `ConfigureNotify`; Neomacs never selected `StructureNotify`
    /// on its own frame window, so an external move (EXWM's
    /// `ConfigureWindow`, or its reparent into a floating container) is not
    /// reflected in the Lisp `left`/`top` parameters.  `TranslateCoordinates`
    /// asks the server for the live position instead, walking the parent
    /// chain to the root, so `frame-edges` answers what the X server actually
    /// has.
    /// Whether the X server's keyboard map defines both BackSpace and Delete.
    ///
    /// GNU's `x-backspace-delete-keys-p` asks Xkb for the same fact; the core
    /// keyboard mapping carries the standard keysyms on every X server.
    pub(crate) fn has_backspace_and_delete_keys(display: &str) -> Result<bool, X11Error> {
        use x11rb::protocol::xkb::{self, ConnectionExt as _, NameDetail};
        use x11rb::protocol::xproto::ConnectionExt as _;
        with_connection(display, |conn, _screen| {
            let setup = conn.setup();
            let first = setup.min_keycode;
            let count = setup.max_keycode.saturating_sub(first).saturating_add(1);
            if count == 0 {
                return Ok(false);
            }
            let mapping = conn.get_keyboard_mapping(first, count)?.reply()?;
            let per_keycode = usize::from(mapping.keysyms_per_keycode);
            if per_keycode == 0 {
                return Ok(false);
            }
            let Some(_extension) = conn.extension_information(xkb::X11_EXTENSION_NAME)? else {
                return Ok(false);
            };
            let use_xkb = conn.xkb_use_extension(1, 0)?.reply()?;
            if !use_xkb.supported {
                return Ok(false);
            }
            let names_reply = conn
                .xkb_get_names(u16::from(xkb::ID::USE_CORE_KBD), NameDetail::KEY_NAMES)?
                .reply()?;
            let names = names_reply.value_list.key_names.as_deref().unwrap_or(&[]);
            if names.is_empty() {
                return Ok(false);
            }
            let mut backspace = false;
            let mut delete = false;
            for (index, key_name) in names.iter().enumerate() {
                let keycode = usize::from(names_reply.first_key) + index;
                let Some(offset) = keycode.checked_sub(usize::from(first)) else {
                    continue;
                };
                let Some(chunk) = mapping
                    .keysyms
                    .get(offset.saturating_mul(per_keycode)..)
                    .and_then(|rest| rest.get(..per_keycode))
                else {
                    continue;
                };
                // XKB physical key names BKSP and DELE must map to the expected
                // keysym; a swapped map (BKSP -> Delete, DELE -> BackSpace) is not
                // GNU's `x-backspace-delete-keys-p`.
                if key_name.name == *b"BKSP" && chunk.first() == Some(&0xff08) {
                    backspace = true;
                }
                if key_name.name == *b"DELE" && chunk.first() == Some(&0xffff) {
                    delete = true;
                }
            }
            Ok(backspace && delete)
        })
    }

    /// The window-manager container for WINDOW, i.e. the top-level child of
    /// the root that contains it.  Without a reparenting window manager this
    /// is WINDOW itself; after a WM reparents it, this is the container whose
    /// origin GNU reports as `outer-edges`/`frame-geometry` outer-position
    /// (never `outer-window-id`, which is the frame's own X window).
    pub(crate) fn outer_window_id(display: &str, window: u32) -> Result<u32, X11Error> {
        with_connection(display, |conn, _screen| {
            let mut child = window;
            for _ in 0..256 {
                let tree = conn.query_tree(child)?.reply()?;
                if tree.parent == 0 {
                    return Ok(window);
                }
                let parent_tree = conn.query_tree(tree.parent)?.reply()?;
                if parent_tree.parent == 0 {
                    return Ok(child);
                }
                child = tree.parent;
            }
            Err(RequestError::Server(X11Error::Protocol(format!(
                "window {window:#x} parent chain is too deep"
            ))))
        })
    }

    pub(crate) fn window_root_position(display: &str, window: u32) -> Result<(i64, i64), X11Error> {
        with_connection(display, |conn, _screen| {
            // XTranslateCoordinates requires the root of the screen containing
            // WINDOW. Ascending the parent chain finds that root on multi-screen
            // servers instead of assuming screen 0.
            let mut root = window;
            for _ in 0..256 {
                let tree = conn.query_tree(root)?.reply()?;
                if tree.parent == 0 {
                    break;
                }
                root = tree.parent;
            }
            let reply = conn.translate_coordinates(window, root, 0, 0)?.reply()?;
            Ok((i64::from(reply.dst_x), i64::from(reply.dst_y)))
        })
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{ForeignBytes, X11Error, XServerInfo};

    fn unsupported() -> X11Error {
        X11Error::Connect("this platform".to_owned())
    }

    pub(crate) fn server_info(_display: &str) -> Result<XServerInfo, X11Error> {
        Err(unsupported())
    }

    pub(crate) fn atom_name(_display: &str, _atom: u32) -> Result<Option<ForeignBytes>, X11Error> {
        Err(unsupported())
    }

    pub(crate) fn screen_size(_display: &str) -> Result<(i64, i64), X11Error> {
        Err(unsupported())
    }

    pub(crate) fn focus_window(_display: &str, _window: u32) -> Result<(), X11Error> {
        Err(unsupported())
    }

    pub(crate) fn has_backspace_and_delete_keys(_display: &str) -> Result<bool, X11Error> {
        Err(unsupported())
    }

    pub(crate) fn outer_window_id(_display: &str, _window: u32) -> Result<u32, X11Error> {
        Err(unsupported())
    }

    pub(crate) fn window_root_position(
        _display: &str,
        _window: u32,
    ) -> Result<(i64, i64), X11Error> {
        Err(unsupported())
    }
}

pub(crate) use imp::{
    atom_name, focus_window, has_backspace_and_delete_keys, outer_window_id, screen_size,
    server_info, window_root_position,
};
