//! Linux X11 monitor metadata and EWMH workarea tracking over a persistent
//! `x11rb::RustConnection`.
//!
//! GNU Emacs 31.1 (`src/xfns.c:5998-6746`, `src/frame.c:7134-7185`):
//! - Queries physical dimensions via XRandR (`XRRGetOutputInfo`) with a
//!   whole-screen `width_in_millimeters`/`height_in_millimeters` fallback.
//! - Under GTK3 (`linux-gtk3`, `gdk_monitor_get_workarea`):
//!   - Requires an active EWMH window manager (`_NET_SUPPORTING_WM_CHECK` on
//!     the root window pointing to a live window whose own
//!     `_NET_SUPPORTING_WM_CHECK` equals itself, and `_NET_SUPPORTED` listing
//!     the advertised hint).
//!   - Prefers `_GTK_WORKAREAS_D<current_desktop>` (per-monitor workarea
//!     rectangles intersecting each monitor's geometry) when `_GTK_WORKAREAS`
//!     is advertised in `_NET_SUPPORTED`.
//!   - Otherwise reads `_NET_WORKAREA` at `4 * current_desktop` (defaulting to
//!     desktop 0 when `_NET_CURRENT_DESKTOP` is unset) when `_NET_WORKAREA` is
//!     advertised, and intersects it with the primary monitor's geometry
//!     (leaving non-primary monitors at full geometry, and falling back to full
//!     geometry when the intersection is empty).
//! - Live updates to `_NET_WORKAREA`, `_NET_CURRENT_DESKTOP`, and
//!   `_GTK_WORKAREAS_D<n>` are visible immediately on subsequent
//!   `frame-monitor-workarea` / `display-monitor-attributes-list` calls without
//!   firing `display-monitors-changed-functions`.
//!
//! Architecture:
//! - Uses a single persistent `x11rb::rust_connection::RustConnection` owned
//!   by [`X11MonitorTracker`] (zero per-call `XOpenDisplay`/`XCloseDisplay`,
//!   zero `unsafe`, zero process-global `XSetErrorHandler`).
//! - Uses checked X11 protocol replies (`cookie.reply()`) so a stale/destroyed
//!   `_NET_SUPPORTING_WM_CHECK` window returns `Err(ReplyError::X11Error(_))`
//!   locally on this connection without interfering with winit's X11 thread.
//! - Subscribes to root `PropertyNotify`, XRandR screen/output/CRTC notify,
//!   and `StructureNotify` on the active WM check window; steady-state calls
//!   only drain non-blocking `poll_for_event()` and return the cached snapshot.

use crate::thread_comm::MonitorInfo;
use neovm_core::emacs_core::builtins::NeomacsMonitorInfo;

/// Parsed X11 EWMH workarea state from root window properties.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct X11WorkareaState {
    /// Per-monitor workarea rectangles from `_GTK_WORKAREAS_D<desktop>`.
    pub gtk_workareas: Vec<[i32; 4]>,
    /// Global workarea `[x, y, width, height]` from `_NET_WORKAREA` for the
    /// active desktop.
    pub net_workarea: Option<[i32; 4]>,
}

/// Intersect two `[x, y, width, height]` rectangles using `i64` arithmetic so
/// large coordinates or dimensions cannot overflow `i32`.
///
/// Returns `None` if either rectangle is non-positive or the intersection is
/// empty.
pub(crate) fn intersect_rect(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let [ax, ay, aw, ah] = a.map(i64::from);
    let [bx, by, bw, bh] = b.map(i64::from);
    if aw <= 0 || ah <= 0 || bw <= 0 || bh <= 0 {
        return None;
    }
    let left = ax.max(bx);
    let top = ay.max(by);
    let right = (ax + aw).min(bx + bw);
    let bottom = (ay + ah).min(by + bh);
    let width = right - left;
    let height = bottom - top;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some([
        i32::try_from(left).ok()?,
        i32::try_from(top).ok()?,
        i32::try_from(width).ok()?,
        i32::try_from(height).ok()?,
    ])
}

/// Resolve one X11 monitor's usable workarea `[x, y, width, height]`, or `None`
/// when it should fall back to the monitor's full geometry.
pub(crate) fn resolve_x11_monitor_workarea(
    geom: [i32; 4],
    is_primary: bool,
    state: &X11WorkareaState,
) -> Option<[i32; 4]> {
    if !state.gtk_workareas.is_empty() {
        return state
            .gtk_workareas
            .iter()
            .find_map(|&rect| intersect_rect(geom, rect));
    }
    if is_primary {
        return state
            .net_workarea
            .and_then(|rect| intersect_rect(geom, rect));
    }
    None
}

/// Update each monitor's `workarea` field from `state`.
///
/// Monitor `0` is treated as the primary monitor (matching GNU Emacs
/// `make_monitor_attribute_list`, `src/frame.c:7176-7183`, and maintained by
/// `collect_monitor_snapshot`).
pub(crate) fn apply_x11_workareas_to_monitors(
    monitors: &mut [NeomacsMonitorInfo],
    state: &X11WorkareaState,
) {
    for (idx, monitor) in monitors.iter_mut().enumerate() {
        let geom = [monitor.x, monitor.y, monitor.width, monitor.height];
        monitor.workarea = resolve_x11_monitor_workarea(geom, idx == 0, state);
    }
}

/// Return whether monitor topology or physical attributes changed, ignoring
/// `workarea`-only changes.
///
/// On X11, GNU Emacs (`linux-gtk3`) updates `(frame-monitor-workarea)` when
/// `_NET_WORKAREA` changes without firing `display-monitors-changed-functions`.
pub(crate) fn monitor_topology_changed(previous: &[MonitorInfo], current: &[MonitorInfo]) -> bool {
    if previous.len() != current.len() {
        return true;
    }
    previous.iter().zip(current.iter()).any(|(a, b)| {
        a.x != b.x
            || a.y != b.y
            || a.width != b.width
            || a.height != b.height
            || a.scale.to_bits() != b.scale.to_bits()
            || a.width_mm != b.width_mm
            || a.height_mm != b.height_mm
            || a.name != b.name
    })
}

#[cfg(target_os = "linux")]
mod native {
    use super::{X11WorkareaState, apply_x11_workareas_to_monitors};
    use neovm_core::emacs_core::builtins::NeomacsMonitorInfo;
    use std::collections::HashMap;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::randr::{self, ConnectionExt as RandrConnectionExt};
    use x11rb::protocol::xkb::{self, ConnectionExt as XkbConnectionExt};
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as XprotoConnectionExt, EventMask,
        Window,
    };
    use x11rb::rust_connection::RustConnection;

    /// Snapshot of X11 monitor metadata cached by [`X11MonitorTracker`].
    #[derive(Clone, Default)]
    pub(crate) struct X11MonitorMetadata {
        /// Map from XRandR CRTC ID (winit `monitor.native_id()`) to `(width_mm, height_mm)`.
        pub by_native_id: HashMap<u64, (i32, i32)>,
        /// Whole-screen `(width_mm, height_mm)` fallback from the X11 screen setup.
        pub screen_fallback: Option<(i32, i32)>,
        /// XRandR CRTC ID of the primary output, if reported by `XRRGetOutputPrimary`.
        pub primary_crtc: Option<u64>,
        /// Active EWMH workarea state from root window properties.
        pub workareas: X11WorkareaState,
    }

    struct EwmhAtoms {
        wm_check: Atom,
        supported: Atom,
        current_desktop: Atom,
        net_workarea: Atom,
        gtk_workareas: Atom,
    }

    /// Persistent X11 connection tracking EWMH workarea properties and XRandR
    /// physical monitor metadata with event-driven invalidation.
    pub struct X11MonitorTracker {
        conn: RustConnection,
        root: Window,
        atoms: EwmhAtoms,
        has_randr: bool,
        screen_fallback: Option<(i32, i32)>,
        watched_wm_win: Option<Window>,
        gtk_desktop_atom: Option<(usize, Atom)>,
        cached_by_native_id: HashMap<u64, (i32, i32)>,
        cached_primary_crtc: Option<u64>,
        cached_workareas: X11WorkareaState,
        randr_dirty: bool,
        workareas_dirty: bool,
        /// Whether the server speaks XKB, asked at the first bell.
        has_xkb: std::cell::OnceCell<bool>,
        #[cfg(test)]
        workarea_refreshes: usize,
    }

    impl X11MonitorTracker {
        /// Connect to `display_name` (or `$DISPLAY` when `None`), intern static
        /// EWMH atoms once, and subscribe to root `PropertyNotify` and XRandR
        /// notify events.
        pub fn connect(display_name: Option<&str>) -> Option<Self> {
            let (conn, screen_num) = RustConnection::connect(display_name).ok()?;
            let screen = conn.setup().roots.get(screen_num)?;
            let root = screen.root;
            let screen_w_mm = i32::from(screen.width_in_millimeters);
            let screen_h_mm = i32::from(screen.height_in_millimeters);
            let screen_fallback = if screen_w_mm > 0 && screen_h_mm > 0 {
                Some((screen_w_mm, screen_h_mm))
            } else {
                None
            };

            // Pipeline all 5 static atom interns into one X11 roundtrip.
            let c_wm_check = conn.intern_atom(false, b"_NET_SUPPORTING_WM_CHECK").ok()?;
            let c_supported = conn.intern_atom(false, b"_NET_SUPPORTED").ok()?;
            let c_desktop = conn.intern_atom(false, b"_NET_CURRENT_DESKTOP").ok()?;
            let c_workarea = conn.intern_atom(false, b"_NET_WORKAREA").ok()?;
            let c_gtk_workareas = conn.intern_atom(false, b"_GTK_WORKAREAS").ok()?;

            let atoms = EwmhAtoms {
                wm_check: c_wm_check.reply().ok()?.atom,
                supported: c_supported.reply().ok()?.atom,
                current_desktop: c_desktop.reply().ok()?.atom,
                net_workarea: c_workarea.reply().ok()?.atom,
                gtk_workareas: c_gtk_workareas.reply().ok()?.atom,
            };

            let _ = conn.change_window_attributes(
                root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            );

            let has_randr = conn
                .randr_query_version(1, 3)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some();
            if has_randr {
                let _ = conn.randr_select_input(
                    root,
                    randr::NotifyMask::SCREEN_CHANGE
                        | randr::NotifyMask::OUTPUT_CHANGE
                        | randr::NotifyMask::CRTC_CHANGE,
                );
            }
            let _ = conn.flush();

            Some(Self {
                conn,
                root,
                atoms,
                has_randr,
                screen_fallback,
                watched_wm_win: None,
                gtk_desktop_atom: None,
                cached_by_native_id: HashMap::new(),
                cached_primary_crtc: None,
                cached_workareas: X11WorkareaState::default(),
                randr_dirty: true,
                workareas_dirty: true,
                has_xkb: std::cell::OnceCell::new(),
                #[cfg(test)]
                workarea_refreshes: 0,
            })
        }

        fn poll_events(&mut self) {
            loop {
                match self.conn.poll_for_event() {
                    Ok(Some(event)) => self.handle_event(&event),
                    Ok(None) | Err(_) => break,
                }
            }
        }

        fn handle_event(&mut self, event: &Event) {
            match event {
                Event::PropertyNotify(ev) if ev.window == self.root => {
                    let atom = ev.atom;
                    if atom == self.atoms.wm_check
                        || atom == self.atoms.supported
                        || atom == self.atoms.current_desktop
                        || atom == self.atoms.net_workarea
                        || self
                            .gtk_desktop_atom
                            .is_some_and(|(_, gtk_atom)| atom == gtk_atom)
                    {
                        self.workareas_dirty = true;
                    }
                }
                Event::DestroyNotify(ev)
                    if self.watched_wm_win.is_some_and(|win| ev.window == win) =>
                {
                    self.watched_wm_win = None;
                    self.workareas_dirty = true;
                }
                Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => {
                    self.randr_dirty = true;
                }
                _ => {}
            }
        }

        fn get_property_u32(
            &self,
            window: Window,
            property: Atom,
            expected_type: AtomEnum,
            long_offset: u32,
            long_length: u32,
        ) -> Option<Vec<u32>> {
            if property == 0 {
                return None;
            }
            let reply = self
                .conn
                .get_property(
                    false,
                    window,
                    property,
                    expected_type,
                    long_offset,
                    long_length,
                )
                .ok()?
                .reply()
                .ok()?;
            if reply.type_ != Atom::from(expected_type) || reply.format != 32 {
                return None;
            }
            let values: Vec<u32> = reply.value32()?.collect();
            if values.is_empty() {
                None
            } else {
                Some(values)
            }
        }

        fn parse_cardinal_rect(words: &[u32]) -> Option<[i32; 4]> {
            if words.len() < 4 {
                return None;
            }
            let x = words[0] as i32;
            let y = words[1] as i32;
            let w = words[2] as i32;
            let h = words[3] as i32;
            if w <= 0 || h <= 0 {
                return None;
            }
            Some([x, y, w, h])
        }

        /// Verify that `_NET_SUPPORTING_WM_CHECK` on root points to a live
        /// window whose own `_NET_SUPPORTING_WM_CHECK` equals itself.
        ///
        /// Uses checked X11 replies on our dedicated connection so a stale or
        /// destroyed window produces `Err(ReplyError::X11Error(_))` without
        /// touching any process-global error handler.
        fn ewmh_wm_check_active(&mut self) -> bool {
            let Some(root_vals) =
                self.get_property_u32(self.root, self.atoms.wm_check, AtomEnum::WINDOW, 0, 1)
            else {
                self.watched_wm_win = None;
                return false;
            };
            let wm_win: Window = root_vals[0];
            if wm_win == 0 {
                self.watched_wm_win = None;
                return false;
            }

            let Some(child_vals) =
                self.get_property_u32(wm_win, self.atoms.wm_check, AtomEnum::WINDOW, 0, 1)
            else {
                self.watched_wm_win = None;
                return false;
            };
            if child_vals[0] != wm_win {
                self.watched_wm_win = None;
                return false;
            }

            // Watch DestroyNotify on wm_win so if the WM exits/crashes without
            // clearing root's _NET_SUPPORTING_WM_CHECK, our cache invalidates.
            if self.watched_wm_win != Some(wm_win) {
                let _ = self.conn.change_window_attributes(
                    wm_win,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
                );
                let _ = self.conn.flush();
                self.watched_wm_win = Some(wm_win);
            }
            true
        }

        fn ensure_gtk_desktop_atom(&mut self, desktop: usize) -> Option<Atom> {
            if let Some((cached_desktop, atom)) = self.gtk_desktop_atom
                && cached_desktop == desktop
            {
                return Some(atom);
            }
            let prop_name = format!("_GTK_WORKAREAS_D{desktop}");
            // Intern with only_if_exists = false so future PropertyNotify
            // events for `_GTK_WORKAREAS_D<desktop>` match immediately even
            // when the property is created later at runtime.
            let atom = self
                .conn
                .intern_atom(false, prop_name.as_bytes())
                .ok()?
                .reply()
                .ok()?
                .atom;
            if atom == 0 {
                return None;
            }
            self.gtk_desktop_atom = Some((desktop, atom));
            Some(atom)
        }

        fn refresh_workareas_now(&mut self) {
            self.workareas_dirty = false;
            #[cfg(test)]
            {
                self.workarea_refreshes += 1;
            }

            if !self.ewmh_wm_check_active() {
                self.cached_workareas = X11WorkareaState::default();
                return;
            }

            let Some(supported) =
                self.get_property_u32(self.root, self.atoms.supported, AtomEnum::ATOM, 0, 16_384)
            else {
                self.cached_workareas = X11WorkareaState::default();
                return;
            };

            let supports_gtk_workareas = supported.contains(&self.atoms.gtk_workareas);
            let supports_net_workarea = supported.contains(&self.atoms.net_workarea);
            if !supports_gtk_workareas && !supports_net_workarea {
                self.cached_workareas = X11WorkareaState::default();
                return;
            }

            let current_desktop: usize = self
                .get_property_u32(
                    self.root,
                    self.atoms.current_desktop,
                    AtomEnum::CARDINAL,
                    0,
                    1,
                )
                .and_then(|vals| usize::try_from(vals[0]).ok())
                .unwrap_or(0);

            let mut state = X11WorkareaState::default();

            if supports_gtk_workareas
                && let Some(a_gtk_desktop) = self.ensure_gtk_desktop_atom(current_desktop)
                && let Some(words) =
                    self.get_property_u32(self.root, a_gtk_desktop, AtomEnum::CARDINAL, 0, 4_096)
            {
                for chunk in words.chunks_exact(4) {
                    if let Some(rect) = Self::parse_cardinal_rect(chunk) {
                        state.gtk_workareas.push(rect);
                    }
                }
            }

            if supports_net_workarea
                && let Some(offset) = current_desktop
                    .checked_mul(4)
                    .and_then(|n| u32::try_from(n).ok())
                && let Some(words) = self.get_property_u32(
                    self.root,
                    self.atoms.net_workarea,
                    AtomEnum::CARDINAL,
                    offset,
                    4,
                )
            {
                state.net_workarea = Self::parse_cardinal_rect(&words);
            }

            self.cached_workareas = state;
        }

        fn refresh_randr_now(&mut self) {
            self.randr_dirty = false;
            self.cached_by_native_id.clear();
            self.cached_primary_crtc = None;
            if !self.has_randr {
                return;
            }
            let Ok(primary_cookie) = self.conn.randr_get_output_primary(self.root) else {
                return;
            };
            let Ok(res_cookie) = self.conn.randr_get_screen_resources_current(self.root) else {
                return;
            };
            let primary_output = primary_cookie.reply().ok().map_or(0, |reply| reply.output);
            let Ok(res) = res_cookie.reply() else {
                return;
            };
            let timestamp = res.config_timestamp;

            // Pipeline all output-info requests into one X11 roundtrip.
            let output_cookies: Vec<_> = res
                .outputs
                .iter()
                .filter_map(|&output| {
                    self.conn
                        .randr_get_output_info(output, timestamp)
                        .ok()
                        .map(|cookie| (output, cookie))
                })
                .collect();

            for (output, cookie) in output_cookies {
                let Ok(info) = cookie.reply() else {
                    continue;
                };
                let crtc = info.crtc;
                if crtc != 0 {
                    if primary_output != 0 && output == primary_output {
                        self.cached_primary_crtc = Some(u64::from(crtc));
                    }
                    let w_mm = info.mm_width as i32;
                    let h_mm = info.mm_height as i32;
                    if w_mm > 0 && h_mm > 0 {
                        self.cached_by_native_id
                            .entry(u64::from(crtc))
                            .or_insert((w_mm, h_mm));
                    }
                }
            }
        }

        /// Drain pending X11 events, re-querying only if a relevant
        /// `PropertyNotify` / `DestroyNotify` arrived, and apply the active
        /// EWMH workareas to `monitors`.
        pub fn refresh_monitor_workareas(&mut self, monitors: &mut [NeomacsMonitorInfo]) {
            if monitors.is_empty() {
                return;
            }
            self.poll_events();
            if self.workareas_dirty {
                self.refresh_workareas_now();
            }
            apply_x11_workareas_to_monitors(monitors, &self.cached_workareas);
        }

        /// Drain pending X11 events, re-querying XRandR and/or workarea state
        /// only when invalidated, and return the current metadata snapshot.
        pub(crate) fn metadata_snapshot(&mut self) -> X11MonitorMetadata {
            self.poll_events();
            if self.randr_dirty {
                self.refresh_randr_now();
            }
            if self.workareas_dirty {
                self.refresh_workareas_now();
            }
            X11MonitorMetadata {
                by_native_id: self.cached_by_native_id.clone(),
                screen_fallback: self.screen_fallback,
                primary_crtc: self.cached_primary_crtc,
                workareas: self.cached_workareas.clone(),
            }
        }

        pub(crate) fn x11_connection(&self) -> &RustConnection {
            &self.conn
        }

        pub(crate) fn root_window(&self, screen: Option<usize>) -> Window {
            self.root_for_screen(screen)
        }

        fn root_for_screen(&self, screen: Option<usize>) -> Window {
            screen
                .and_then(|idx| self.conn.setup().roots.get(idx))
                .map_or(self.root, |s| s.root)
        }

        /// Query the live X11 pointer position in root-window coordinates,
        /// mirroring GNU `Fx_mouse_absolute_pixel_position`
        /// (`src/xfns.c:7205-7228`).
        pub(crate) fn query_root_pointer(&self, screen: Option<usize>) -> Option<(i16, i16)> {
            let root = self.root_for_screen(screen);
            let reply = self.conn.query_pointer(root).ok()?.reply().ok()?;
            Some((reply.root_x, reply.root_y))
        }

        /// Warp the live X11 pointer to `(x, y)` on `root`, mirroring GNU
        /// `Fx_set_mouse_absolute_pixel_position` (`src/xfns.c:7230-7268`).
        ///
        /// Uses `VoidCookie::check()` so the X server processes the warp
        /// before returning (preventing races with immediate follow-up
        /// `query_pointer` calls on any X11 connection).
        pub(crate) fn warp_root_pointer(&self, screen: Option<usize>, x: i16, y: i16) -> bool {
            let root = self.root_for_screen(screen);
            self.conn
                .warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, x, y)
                .ok()
                .and_then(|cookie| cookie.check().ok())
                .is_some()
        }

        fn has_xkb(&self) -> bool {
            *self.has_xkb.get_or_init(|| {
                self.conn
                    .xkb_use_extension(1, 0)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .is_some_and(|reply| reply.supported)
            })
        }

        /// GNU `XTring_bell` (`src/xterm.c:11660-11690`): `XkbBell`, which is
        /// the core bell on a server without XKB. GNU ignores the errors of
        /// this request.
        pub(crate) fn ring_bell(&self, window: Window) {
            let sent = if self.has_xkb() {
                self.conn.xkb_bell(
                    xkb::ID::USE_CORE_KBD.into(),
                    xkb::ID::DFLT_XI_CLASS.into(),
                    xkb::ID::DFLT_XI_ID.into(),
                    0,
                    false,
                    false,
                    0,
                    0,
                    x11rb::NONE,
                    window,
                )
            } else {
                self.conn.bell(0)
            };
            let sent = sent.map(|cookie| cookie.ignore_error());
            if sent.and_then(|()| self.conn.flush()).is_err() {
                tracing::debug!("the X server did not take the bell");
            }
        }

        #[cfg(test)]
        pub(super) fn workarea_refresh_count(&self) -> usize {
            self.workarea_refreshes
        }
    }

    /// One-shot metadata query used in tests.
    #[cfg(test)]
    pub(crate) fn query_x11_monitor_metadata_once(
        display_name: Option<&str>,
    ) -> X11MonitorMetadata {
        X11MonitorTracker::connect(display_name)
            .map(|mut tracker| tracker.metadata_snapshot())
            .unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
pub(crate) use native::X11MonitorMetadata;
#[cfg(target_os = "linux")]
pub use native::X11MonitorTracker;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use native::query_x11_monitor_metadata_once;

#[cfg(test)]
mod tests {
    use super::*;

    fn make_monitor(x: i32, y: i32, w: i32, h: i32, name: &str) -> NeomacsMonitorInfo {
        NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x,
            y,
            width: w,
            height: h,
            workarea: None,
            scale: 1.0,
            width_mm: 300,
            height_mm: 200,
            name: Some(name.to_owned()),
        }
    }

    #[test]
    fn net_workarea_clips_primary_only_and_falls_back_when_disjoint() {
        let state = X11WorkareaState {
            gtk_workareas: Vec::new(),
            net_workarea: Some([0, 30, 2560, 1000]),
        };
        let mut monitors = vec![
            make_monitor(0, 0, 1280, 1080, "PRIMARY"),
            make_monitor(1280, 0, 1280, 1080, "SECONDARY"),
        ];
        apply_x11_workareas_to_monitors(&mut monitors, &state);
        assert_eq!(monitors[0].workarea, Some([0, 30, 1280, 1000]));
        assert_eq!(monitors[1].workarea, None);

        let disjoint = X11WorkareaState {
            gtk_workareas: Vec::new(),
            net_workarea: Some([4000, 4000, 400, 300]),
        };
        apply_x11_workareas_to_monitors(&mut monitors, &disjoint);
        assert_eq!(monitors[0].workarea, None);
        assert_eq!(monitors[1].workarea, None);
    }

    #[test]
    fn gtk_workareas_apply_per_monitor_and_take_precedence_over_net_workarea() {
        let state = X11WorkareaState {
            gtk_workareas: vec![[1280, 0, 1280, 1040], [0, 30, 1280, 1000]],
            net_workarea: Some([0, 10, 2560, 1060]),
        };
        let mut monitors = vec![
            make_monitor(0, 0, 1280, 1080, "LEFT"),
            make_monitor(1280, 0, 1280, 1080, "RIGHT"),
        ];
        apply_x11_workareas_to_monitors(&mut monitors, &state);
        assert_eq!(monitors[0].workarea, Some([0, 30, 1280, 1000]));
        assert_eq!(monitors[1].workarea, Some([1280, 0, 1280, 1040]));
    }

    #[test]
    fn intersect_rect_clamps_oversized_and_rejects_degenerate() {
        assert_eq!(
            intersect_rect([0, 0, 1280, 720], [10, 20, 2000, 680]),
            Some([10, 20, 1270, 680])
        );
        assert_eq!(intersect_rect([0, 0, 1280, 720], [1280, 0, 100, 100]), None);
        assert_eq!(intersect_rect([0, 0, 1280, 720], [0, 0, 0, 100]), None);
        assert_eq!(intersect_rect([0, 0, 1280, 720], [0, 0, -5, 100]), None);
    }

    #[test]
    fn monitor_topology_changed_ignores_workarea_only_updates() {
        let base = vec![MonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::default(),
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            workarea: Some([0, 28, 1280, 644]),
            scale: 1.0,
            width_mm: 325,
            height_mm: 203,
            name: Some("screen".to_owned()),
        }];
        let mut workarea_only = base.clone();
        workarea_only[0].workarea = Some([0, 64, 1280, 600]);
        assert!(!monitor_topology_changed(&base, &workarea_only));

        let mut resized = base.clone();
        resized[0].height = 800;
        assert!(monitor_topology_changed(&base, &resized));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_workarea_tracker_caches_invalidates_on_property_notify_and_survives_stale_wm_window() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            AtomEnum, ConnectionExt as XprotoConnectionExt, CreateWindowAux, PropMode, WindowClass,
        };
        use x11rb::rust_connection::RustConnection;
        use x11rb::wrapper::ConnectionExt as WrapperConnectionExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let session = neomacs_infra::display::start_xvfb_with_dpi(dir.path(), 1280, 800, 100)
            .expect("Xvfb must start cleanly");
        let display_str = session
            .env()
            .iter()
            .find(|(k, _)| k == "DISPLAY")
            .map(|(_, v)| v.as_str())
            .expect("DISPLAY");
        let prev_xauth = std::env::var_os("XAUTHORITY");
        // SAFETY: nextest runs each unit test in an isolated process; restored below.
        unsafe {
            match session.env().iter().find(|(k, _)| k == "XAUTHORITY") {
                Some((_, val)) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }

        let (writer, screen_num) =
            RustConnection::connect(Some(display_str)).expect("writer X11 connection");
        let root = writer.setup().roots[screen_num].root;
        let intern = |name: &[u8]| {
            writer
                .intern_atom(false, name)
                .unwrap()
                .reply()
                .unwrap()
                .atom
        };
        let a_check = intern(b"_NET_SUPPORTING_WM_CHECK");
        let a_supported = intern(b"_NET_SUPPORTED");
        let a_desktop = intern(b"_NET_CURRENT_DESKTOP");
        let a_workarea = intern(b"_NET_WORKAREA");
        let a_gtk = intern(b"_GTK_WORKAREAS");
        let a_gtk_d1 = intern(b"_GTK_WORKAREAS_D1");

        // Open ONE persistent tracker for the entire test lifecycle.
        let mut tracker =
            X11MonitorTracker::connect(Some(display_str)).expect("persistent X11MonitorTracker");
        let mut monitors = vec![make_monitor(0, 0, 1280, 800, "screen")];

        // 1. Without _NET_SUPPORTING_WM_CHECK, _NET_WORKAREA is ignored.
        writer
            .change_property32(
                PropMode::REPLACE,
                root,
                a_workarea,
                AtomEnum::CARDINAL,
                &[0, 28, 1280, 740, 0, 40, 1280, 700],
            )
            .unwrap();
        writer.sync().unwrap();

        tracker.refresh_monitor_workareas(&mut monitors);
        assert_eq!(monitors[0].workarea, None);
        let refreshes_after_1 = tracker.workarea_refresh_count();
        assert_eq!(refreshes_after_1, 1);

        // Steady-state calls hit the cache with zero server re-queries.
        for _ in 0..1000 {
            tracker.refresh_monitor_workareas(&mut monitors);
        }
        assert_eq!(monitors[0].workarea, None);
        assert_eq!(tracker.workarea_refresh_count(), refreshes_after_1);

        // 2. With live EWMH WM check + _NET_SUPPORTED + desktop 1, PropertyNotify
        // invalidates the cache and picks desktop 1 workarea.
        let wm_win = writer.generate_id().unwrap();
        writer
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                wm_win,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )
            .unwrap();
        writer
            .change_property32(
                PropMode::REPLACE,
                root,
                a_check,
                AtomEnum::WINDOW,
                &[wm_win],
            )
            .unwrap();
        writer
            .change_property32(
                PropMode::REPLACE,
                wm_win,
                a_check,
                AtomEnum::WINDOW,
                &[wm_win],
            )
            .unwrap();
        writer
            .change_property32(
                PropMode::REPLACE,
                root,
                a_supported,
                AtomEnum::ATOM,
                &[a_desktop, a_workarea, a_gtk],
            )
            .unwrap();
        writer
            .change_property32(PropMode::REPLACE, root, a_desktop, AtomEnum::CARDINAL, &[1])
            .unwrap();
        writer.sync().unwrap();

        tracker.refresh_monitor_workareas(&mut monitors);
        assert_eq!(monitors[0].workarea, Some([0, 40, 1280, 700]));
        let refreshes_after_2 = tracker.workarea_refresh_count();
        assert_eq!(refreshes_after_2, 2);

        // 3. Adding _GTK_WORKAREAS_D1 invalidates via PropertyNotify and takes precedence.
        writer
            .change_property32(
                PropMode::REPLACE,
                root,
                a_gtk_d1,
                AtomEnum::CARDINAL,
                &[0, 56, 1280, 680],
            )
            .unwrap();
        writer.sync().unwrap();

        tracker.refresh_monitor_workareas(&mut monitors);
        assert_eq!(monitors[0].workarea, Some([0, 56, 1280, 680]));
        let refreshes_after_3 = tracker.workarea_refresh_count();
        assert_eq!(refreshes_after_3, 3);

        // 1000 steady-state calls after update perform zero extra X11 queries.
        for _ in 0..1000 {
            tracker.refresh_monitor_workareas(&mut monitors);
        }
        assert_eq!(monitors[0].workarea, Some([0, 56, 1280, 680]));
        assert_eq!(tracker.workarea_refresh_count(), refreshes_after_3);

        // 4. Destroying wm_win leaves a stale _NET_SUPPORTING_WM_CHECK on root:
        // DestroyNotify invalidates the cache, and the checked X11 reply
        // handles BadWindow cleanly without touching any global error handler.
        writer.destroy_window(wm_win).unwrap();
        writer.sync().unwrap();

        tracker.refresh_monitor_workareas(&mut monitors);
        assert_eq!(monitors[0].workarea, None);
        assert_eq!(tracker.workarea_refresh_count(), refreshes_after_3 + 1);

        // Also check one-shot startup metadata query against the stale WM window.
        let meta_stale = query_x11_monitor_metadata_once(Some(display_str));
        assert_eq!(meta_stale.workareas, X11WorkareaState::default());

        // SAFETY: restore XAUTHORITY before returning.
        unsafe {
            match prev_xauth {
                Some(val) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
    }
}
