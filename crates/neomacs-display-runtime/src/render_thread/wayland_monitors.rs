//! Persistent Linux Wayland `wl_output` physical-dimension tracker.
//!
//! Parallel to [`super::x11_monitors::X11MonitorTracker`]:
//! - Opens **one** persistent `wayland_client::Connection` for the lifetime of
//!   the display session (zero per-`about_to_wait` reconnects, zero `unsafe`).
//! - Deliberately uses its own connection rather than binding `wl_output` on
//!   Winit's `wl_display`: binding a second `wl_output` on Winit's `wl_display`
//!   causes compositors to emit `wl_surface.enter` for our `wl_output` proxy,
//!   which lacks `sctk::output::OutputData` and panics Winit's `MonitorHandle`.
//! - Subscribes once to `wl_registry` (`global` / `global_remove`) and every
//!   `wl_output` (`geometry` / `done`), handling monitor hotplug and unplug
//!   atomically per the Wayland `wl_output` protocol.
//! - Steady-state queries perform a non-blocking fd readiness check +
//!   `dispatch_pending` and return the cached physical millimeter map (zero
//!   socket connects, zero protocol traffic, zero roundtrips).

use std::collections::HashMap;

/// Strictly positive physical output dimensions in millimeters.
///
/// Virtual headless compositors (e.g. Weston/Sway headless without EDID) often
/// report `0x0` mm; making non-positive dimensions unrepresentable keeps
/// invalid EDID values from entering the committed output map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalSizeMm {
    width_mm: i32,
    height_mm: i32,
}

impl PhysicalSizeMm {
    pub(crate) const fn new(width_mm: i32, height_mm: i32) -> Option<Self> {
        if width_mm > 0 && height_mm > 0 {
            Some(Self {
                width_mm,
                height_mm,
            })
        } else {
            None
        }
    }

    pub(crate) const fn as_tuple(self) -> (i32, i32) {
        (self.width_mm, self.height_mm)
    }
}

/// Wayland `wl_registry` global name for one `wl_output` object.
///
/// Matches `winit-wayland`'s `MonitorHandle::native_id()` (`u64::from(name)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OutputGlobalName(pub(crate) u32);

impl OutputGlobalName {
    pub(crate) const fn as_native_id(self) -> u64 {
        self.0 as u64
    }
}

/// Protocol commit semantics for one bound `wl_output`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputCommitMode {
    /// `wl_output` v1 has no `done` event; `geometry` commits immediately.
    ImmediateV1,
    /// `wl_output` v2+ batches `geometry`/`mode`/`scale` until `done`.
    AtomicUntilDone,
}

impl OutputCommitMode {
    const fn for_version(version: u32) -> Self {
        if version >= 2 {
            Self::AtomicUntilDone
        } else {
            Self::ImmediateV1
        }
    }
}

/// Lifecycle phase of one `wl_output`'s physical millimeter observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputGeometryPhase {
    /// No `done` has been observed yet (or `wl_output` v1): expose the latest
    /// geometry directly so even a non-compliant v2 compositor without `done`
    /// still surfaces physical dimensions.
    Initial(Option<PhysicalSizeMm>),
    /// At least one `done` has committed `current`; subsequent `geometry`
    /// events stage in `pending` until the matching `done` commits them.
    Committed {
        current: Option<PhysicalSizeMm>,
        pending: Option<Option<PhysicalSizeMm>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OutputSlot {
    mode: OutputCommitMode,
    phase: OutputGeometryPhase,
}

impl OutputSlot {
    const fn new(version: u32) -> Self {
        Self {
            mode: OutputCommitMode::for_version(version),
            phase: OutputGeometryPhase::Initial(None),
        }
    }

    const fn effective_size(&self) -> Option<PhysicalSizeMm> {
        match self.phase {
            OutputGeometryPhase::Initial(size) => size,
            OutputGeometryPhase::Committed { current, .. } => current,
        }
    }

    fn observe_geometry(&mut self, size: Option<PhysicalSizeMm>) -> bool {
        match (&mut self.phase, self.mode) {
            (OutputGeometryPhase::Initial(slot), _) => {
                let changed = *slot != size;
                *slot = size;
                changed
            }
            (
                OutputGeometryPhase::Committed { current, pending },
                OutputCommitMode::ImmediateV1,
            ) => {
                let changed = *current != size;
                *current = size;
                *pending = None;
                changed
            }
            (OutputGeometryPhase::Committed { pending, .. }, OutputCommitMode::AtomicUntilDone) => {
                *pending = Some(size);
                false
            }
        }
    }

    fn observe_done(&mut self) -> bool {
        match self.phase {
            OutputGeometryPhase::Initial(size) => {
                self.phase = OutputGeometryPhase::Committed {
                    current: size,
                    pending: None,
                };
                false
            }
            OutputGeometryPhase::Committed {
                current,
                pending: Some(next),
            } => {
                let changed = current != next;
                self.phase = OutputGeometryPhase::Committed {
                    current: next,
                    pending: None,
                };
                changed
            }
            OutputGeometryPhase::Committed { pending: None, .. } => false,
        }
    }
}

/// Pure, display-server-independent state machine for Wayland `wl_output`
/// physical dimensions across hotplug, unplug, and atomic `done` updates.
#[derive(Debug, Default)]
pub(crate) struct WaylandOutputGeometryState {
    outputs: HashMap<OutputGlobalName, OutputSlot>,
    revision: u64,
}

impl WaylandOutputGeometryState {
    pub(crate) fn register_output(&mut self, name: OutputGlobalName, version: u32) {
        self.outputs.insert(name, OutputSlot::new(version));
    }

    pub(crate) fn observe_geometry(
        &mut self,
        name: OutputGlobalName,
        width_mm: i32,
        height_mm: i32,
    ) {
        let Some(slot) = self.outputs.get_mut(&name) else {
            return;
        };
        if slot.observe_geometry(PhysicalSizeMm::new(width_mm, height_mm)) {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn observe_done(&mut self, name: OutputGlobalName) {
        let Some(slot) = self.outputs.get_mut(&name) else {
            return;
        };
        if slot.observe_done() {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn remove_output(&mut self, name: OutputGlobalName) {
        if let Some(removed) = self.outputs.remove(&name)
            && removed.effective_size().is_some()
        {
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn by_native_id(&self) -> HashMap<u64, (i32, i32)> {
        self.outputs
            .iter()
            .filter_map(|(&name, slot)| {
                slot.effective_size()
                    .map(|size| (name.as_native_id(), size.as_tuple()))
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) const fn revision(&self) -> u64 {
        self.revision
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::{OutputGlobalName, WaylandOutputGeometryState};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::collections::HashMap;
    use wayland_client::protocol::{wl_output, wl_registry};
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1;

    const ZERO_TIMEOUT: Timespec = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };

    #[derive(Default)]
    struct TrackerDispatch {
        geometry: WaylandOutputGeometryState,
        bound_outputs: HashMap<OutputGlobalName, wl_output::WlOutput>,
        /// The compositor's bell and its registry name, if it has one.
        bell: Option<(u32, XdgSystemBellV1)>,
        needs_flush: bool,
    }

    delegate_noop!(TrackerDispatch: XdgSystemBellV1);

    impl Dispatch<wl_registry::WlRegistry, ()> for TrackerDispatch {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            match event {
                wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } if interface == "wl_output" => {
                    let global = OutputGlobalName(name);
                    let bound_version = version.min(4);
                    let output: wl_output::WlOutput =
                        registry.bind(name, bound_version, qh, global);
                    state.geometry.register_output(global, bound_version);
                    if let Some(previous) = state.bound_outputs.insert(global, output)
                        && previous.version() >= 3
                    {
                        previous.release();
                    }
                    state.needs_flush = true;
                }
                wl_registry::Event::Global {
                    name, interface, ..
                } if interface == XdgSystemBellV1::interface().name => {
                    state.bell = Some((name, registry.bind(name, 1, qh, ())));
                    state.needs_flush = true;
                }
                wl_registry::Event::GlobalRemove { name } => {
                    if let Some((_, bell)) = state.bell.take_if(|(bound, _)| *bound == name) {
                        bell.destroy();
                        state.needs_flush = true;
                    }
                    let global = OutputGlobalName(name);
                    if let Some(output) = state.bound_outputs.remove(&global) {
                        if output.version() >= 3 {
                            output.release();
                        }
                        state.needs_flush = true;
                    }
                    state.geometry.remove_output(global);
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_output::WlOutput, OutputGlobalName> for TrackerDispatch {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            &global: &OutputGlobalName,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_output::Event::Geometry {
                    physical_width,
                    physical_height,
                    ..
                } => {
                    state
                        .geometry
                        .observe_geometry(global, physical_width, physical_height);
                }
                wl_output::Event::Done => {
                    state.geometry.observe_done(global);
                }
                _ => {}
            }
        }
    }

    /// Persistent Wayland `wl_output` physical-millimeter tracker over a single
    /// dedicated `wayland_client::Connection`.
    pub(crate) struct WaylandMonitorTracker {
        dispatch: TrackerDispatch,
        _registry: wl_registry::WlRegistry,
        queue: EventQueue<TrackerDispatch>,
        connection: Connection,
    }

    impl Drop for WaylandMonitorTracker {
        fn drop(&mut self) {
            let _ = self.queue.dispatch_pending(&mut self.dispatch);
            for (_, output) in self.dispatch.bound_outputs.drain() {
                if output.version() >= 3 {
                    output.release();
                }
            }
            if let Some((_, bell)) = self.dispatch.bell.take() {
                bell.destroy();
            }
            let _ = self.connection.flush();
        }
    }

    impl WaylandMonitorTracker {
        /// Open one persistent Wayland connection from the environment, bind
        /// every current `wl_output` once, and retain the registry so hotplug
        /// and unplug updates arrive without ever reconnecting.
        pub(crate) fn connect() -> Option<Self> {
            let connection = Connection::connect_to_env().ok()?;
            Self::connect_with_connection(connection)
        }

        pub(crate) fn connect_with_connection(connection: Connection) -> Option<Self> {
            let mut queue = connection.new_event_queue::<TrackerDispatch>();
            let qh = queue.handle();
            let registry = connection.display().get_registry(&qh, ());
            let mut dispatch = TrackerDispatch::default();

            // Roundtrip 1: receive initial `wl_registry.global` announcements
            // and bind each `wl_output`.
            queue.roundtrip(&mut dispatch).ok()?;
            // Roundtrip 2 (only when outputs exist): receive initial
            // `wl_output.geometry` + `wl_output.done` events before returning.
            if !dispatch.bound_outputs.is_empty() {
                let _ = queue.roundtrip(&mut dispatch);
            }
            dispatch.needs_flush = false;

            Some(Self {
                dispatch,
                _registry: registry,
                queue,
                connection,
            })
        }

        /// Drain any readable `wl_registry` / `wl_output` events without
        /// blocking and return the cached `native_id -> (w_mm, h_mm)` map.
        pub(crate) fn by_native_id(&mut self) -> HashMap<u64, (i32, i32)> {
            let _ = self.queue.dispatch_pending(&mut self.dispatch);
            if let Some(guard) = self.queue.prepare_read() {
                let readable = {
                    let fd = guard.connection_fd();
                    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                    poll(&mut fds, Some(&ZERO_TIMEOUT)).is_ok()
                        && fds[0].revents().contains(PollFlags::IN)
                };
                if readable {
                    let _ = guard.read();
                    let _ = self.queue.dispatch_pending(&mut self.dispatch);
                }
            }
            if self.dispatch.needs_flush {
                self.dispatch.needs_flush = false;
                let _ = self.connection.flush();
            }
            self.dispatch.geometry.by_native_id()
        }

        /// Ring the compositor's bell. No surface is named, because the
        /// windows belong to winit's connection.
        pub(crate) fn ring_bell(&self) {
            let Some((_, bell)) = &self.dispatch.bell else {
                tracing::debug!("the compositor has no xdg-system-bell protocol");
                return;
            };
            bell.ring(None);
            let _ = self.connection.flush();
        }

        #[cfg(test)]
        pub(crate) fn bound_output_count(&self) -> usize {
            self.dispatch.bound_outputs.len()
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use native::WaylandMonitorTracker;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_size_mm_rejects_non_positive_dimensions() {
        assert_eq!(PhysicalSizeMm::new(0, 0), None);
        assert_eq!(PhysicalSizeMm::new(0, 300), None);
        assert_eq!(PhysicalSizeMm::new(500, 0), None);
        assert_eq!(PhysicalSizeMm::new(-10, 300), None);
        assert_eq!(
            PhysicalSizeMm::new(527, 296).map(PhysicalSizeMm::as_tuple),
            Some((527, 296))
        );
    }

    #[test]
    fn v1_output_commits_geometry_immediately() {
        let mut state = WaylandOutputGeometryState::default();
        let out = OutputGlobalName(7);
        state.register_output(out, 1);
        assert!(state.by_native_id().is_empty());

        state.observe_geometry(out, 527, 296);
        assert_eq!(state.by_native_id().get(&7), Some(&(527, 296)));
        let rev1 = state.revision();

        state.observe_geometry(out, 600, 340);
        assert_eq!(state.by_native_id().get(&7), Some(&(600, 340)));
        assert_ne!(state.revision(), rev1);
    }

    #[test]
    fn v2_output_stages_updates_atomically_until_done() {
        let mut state = WaylandOutputGeometryState::default();
        let out = OutputGlobalName(12);
        state.register_output(out, 4);

        // Initial geometry before first done is visible and locked in on done.
        state.observe_geometry(out, 527, 296);
        state.observe_done(out);
        assert_eq!(state.by_native_id().get(&12), Some(&(527, 296)));
        let rev_after_first = state.revision();

        // Subsequent geometry update stays staged until `done`.
        state.observe_geometry(out, 697, 392);
        assert_eq!(state.by_native_id().get(&12), Some(&(527, 296)));
        assert_eq!(state.revision(), rev_after_first);

        // `done` commits the staged dimensions atomically.
        state.observe_done(out);
        assert_eq!(state.by_native_id().get(&12), Some(&(697, 392)));
        assert_ne!(state.revision(), rev_after_first);

        // Non-positive geometry on update clears the cached size on `done`.
        state.observe_geometry(out, 0, 0);
        assert_eq!(state.by_native_id().get(&12), Some(&(697, 392)));
        state.observe_done(out);
        assert!(!state.by_native_id().contains_key(&12));
    }

    #[test]
    fn output_hotplug_and_unplug_track_multiple_outputs_independently() {
        let mut state = WaylandOutputGeometryState::default();
        let left = OutputGlobalName(10);
        let right = OutputGlobalName(20);

        state.register_output(left, 4);
        state.observe_geometry(left, 527, 296);
        state.observe_done(left);

        state.register_output(right, 4);
        state.observe_geometry(right, 344, 194);
        state.observe_done(right);

        assert_eq!(
            state.by_native_id(),
            HashMap::from([(10, (527, 296)), (20, (344, 194))])
        );

        let rev_before_unplug = state.revision();
        state.remove_output(left);
        assert_ne!(state.revision(), rev_before_unplug);
        assert_eq!(state.by_native_id(), HashMap::from([(20, (344, 194))]));

        // Late events for an unplugged output are ignored cleanly.
        state.observe_geometry(left, 999, 999);
        state.observe_done(left);
        assert_eq!(state.by_native_id(), HashMap::from([(20, (344, 194))]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persistent_tracker_binds_headless_weston_once_and_reuses_cached_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = neomacs_infra::display::start_weston_headless(
            dir.path(),
            neomacs_infra::display::WaylandOutput::Standard,
        )
        .expect("headless Weston should start cleanly");
        let runtime_dir = session
            .env()
            .iter()
            .find(|(k, _)| k == "XDG_RUNTIME_DIR")
            .map(|(_, v)| v.as_str())
            .expect("XDG_RUNTIME_DIR");
        let wayland_display = session
            .env()
            .iter()
            .find(|(k, _)| k == "WAYLAND_DISPLAY")
            .map(|(_, v)| v.as_str())
            .expect("WAYLAND_DISPLAY");
        let socket_path = std::path::Path::new(runtime_dir).join(wayland_display);
        let stream = std::os::unix::net::UnixStream::connect(&socket_path)
            .expect("connect to private headless Weston socket");
        let connection =
            wayland_client::Connection::from_socket(stream).expect("Wayland connection");

        let mut tracker = WaylandMonitorTracker::connect_with_connection(connection)
            .expect("tracker must initialize against headless Weston");
        assert!(
            tracker.bound_output_count() >= 1,
            "headless Weston must advertise at least one wl_output"
        );
        // Repeated steady-state polls never reconnect or fail.
        for _ in 0..1_000 {
            let _ = tracker.by_native_id();
        }
    }
}
