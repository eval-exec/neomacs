use super::super::PhysicalMonitorSizes;
use crate::render_thread::RenderApp;
use crate::render_thread::wayland_monitors::WaylandMonitorTracker;
use crate::render_thread::x11_monitors::{X11MonitorMetadata, X11MonitorTracker, X11WorkareaState};
use crate::thread_comm::MonitorInfo;
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;

#[derive(Default)]
pub(in super::super) struct PlatformMonitorMetadata {
    /// Primary monitor native ID reported by XRandR (`XRRGetOutputPrimary`).
    primary_native_id: Option<u64>,
    /// Active X11 EWMH workarea state (`_GTK_WORKAREAS_D<n>` / `_NET_WORKAREA`).
    x11_workareas: Option<X11WorkareaState>,
}

fn physical_sizes_from_x11_meta(meta: X11MonitorMetadata) -> PhysicalMonitorSizes {
    PhysicalMonitorSizes {
        by_native_id: meta.by_native_id,
        screen_fallback: meta.screen_fallback,
        platform: PlatformMonitorMetadata {
            primary_native_id: meta.primary_crtc,
            x11_workareas: Some(meta.workareas),
        },
    }
}

/// Persistent Linux monitor metadata tracker: exactly one active backend
/// (Wayland or X11), or `Unavailable` if the display provides neither.
///
/// Encoding the four lifecycle states as an enum prevents re-opening
/// throwaway Wayland/X11 connections on every `about_to_wait` wakeup and
/// prevents repeatedly retrying an unavailable backend.
#[derive(Default)]
pub(crate) enum PlatformMonitorTracker {
    #[default]
    Uninitialized,
    Wayland(WaylandMonitorTracker),
    X11(Box<X11MonitorTracker>),
    Unavailable,
}

impl PlatformMonitorTracker {
    fn connect(event_loop: &dyn ActiveEventLoop) -> Self {
        use winit::platform::wayland::ActiveEventLoopExtWayland;

        if event_loop.is_wayland() {
            WaylandMonitorTracker::connect().map_or(Self::Unavailable, Self::Wayland)
        } else {
            X11MonitorTracker::connect(None).map_or(Self::Unavailable, |t| Self::X11(Box::new(t)))
        }
    }

    fn query_physical_sizes(&mut self, event_loop: &dyn ActiveEventLoop) -> PhysicalMonitorSizes {
        if matches!(self, Self::Uninitialized) {
            *self = Self::connect(event_loop);
        }
        match self {
            Self::Wayland(tracker) => PhysicalMonitorSizes {
                by_native_id: tracker.by_native_id(),
                ..Default::default()
            },
            Self::X11(tracker) => physical_sizes_from_x11_meta(tracker.metadata_snapshot()),
            Self::Uninitialized | Self::Unavailable => PhysicalMonitorSizes::default(),
        }
    }

    /// Return the persistent X11 tracker when the caller has verified that the
    /// live winit window is on X11 (never called for Wayland windows).
    pub(crate) fn x11_tracker_for_x11_window(&mut self) -> Option<&X11MonitorTracker> {
        if matches!(self, Self::Uninitialized) {
            *self = X11MonitorTracker::connect(None)
                .map_or(Self::Unavailable, |t| Self::X11(Box::new(t)));
        }
        match self {
            Self::X11(tracker) => Some(tracker),
            Self::Wayland(_) | Self::Uninitialized | Self::Unavailable => None,
        }
    }

    /// Return the persistent X11 tracker only if an X11 session is already active.
    pub(in crate::render_thread) fn existing_x11_tracker(&self) -> Option<&X11MonitorTracker> {
        match self {
            Self::X11(tracker) => Some(tracker),
            Self::Wayland(_) | Self::Uninitialized | Self::Unavailable => None,
        }
    }

    /// Ring the bell of the display server that shows `window`.
    pub(crate) fn ring_system_bell(&mut self, window: Option<&dyn winit::window::Window>) {
        use crate::platform::{PlatformWindowBackend, backend_for_window};

        match backend_for_window(window) {
            PlatformWindowBackend::LinuxX11 { .. } => {
                let window = window
                    .and_then(crate::native_window_id::x11_window_ids)
                    .and_then(|(window, _)| u32::try_from(window).ok());
                if let (Some(window), Some(x11)) = (window, self.x11_tracker_for_x11_window()) {
                    x11.ring_bell(window);
                }
            }
            PlatformWindowBackend::LinuxWayland => {
                if let Self::Wayland(tracker) = self {
                    tracker.ring_bell();
                }
            }
            PlatformWindowBackend::MacOsAppKit
            | PlatformWindowBackend::WindowsWin32
            | PlatformWindowBackend::Unavailable => {}
        }
    }

    #[cfg(test)]
    pub(in crate::render_thread) fn from_x11(tracker: X11MonitorTracker) -> Self {
        Self::X11(Box::new(tracker))
    }
}

pub(in super::super) fn collect_native_monitors() -> Option<Vec<MonitorInfo>> {
    None
}

pub(in super::super) fn query_physical_sizes(
    event_loop: &dyn ActiveEventLoop,
    tracker: &mut PlatformMonitorTracker,
) -> PhysicalMonitorSizes {
    tracker.query_physical_sizes(event_loop)
}

pub(in crate::render_thread) fn query_monitor_mm_by_native_id(
    _native_id: u64,
) -> Option<(i32, i32)> {
    None
}

pub(in super::super) fn preferred_primary_native_id(
    metadata: &PlatformMonitorMetadata,
) -> Option<u64> {
    metadata.primary_native_id
}

pub(in super::super) fn apply_monitor_workareas(
    monitors: &mut [MonitorInfo],
    metadata: &PlatformMonitorMetadata,
) {
    if let Some(ref workareas) = metadata.x11_workareas {
        for (idx, monitor) in monitors.iter_mut().enumerate() {
            let geom = [monitor.x, monitor.y, monitor.width, monitor.height];
            monitor.workarea = crate::render_thread::x11_monitors::resolve_x11_monitor_workarea(
                geom,
                idx == 0,
                workareas,
            );
        }
    }
}

pub(in super::super) fn monitor_topology_changed(
    previous: &[MonitorInfo],
    current: &[MonitorInfo],
) -> bool {
    crate::render_thread::x11_monitors::monitor_topology_changed(previous, current)
}

pub(in super::super) fn on_resumed(_app: &mut RenderApp, _event_loop: &dyn ActiveEventLoop) {}

pub(in super::super) fn on_clipboard_initialized(_app: &mut RenderApp) {}

pub(in super::super) fn on_about_to_wait_start(_app: &mut RenderApp) {}

pub(in super::super) fn service_test_controls(_app: &mut RenderApp) {}

pub(in super::super) fn next_platform_deadline(
    app: &RenderApp,
    _now: EventTime,
) -> Option<std::time::Instant> {
    app.wayland_selections.next_flush_deadline()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_thread::lifecycle::resolve_monitor_mm;

    fn query_x11_monitor_mm_on(display_name: Option<&std::ffi::CStr>) -> PhysicalMonitorSizes {
        let display_str = display_name.and_then(|name| name.to_str().ok());
        physical_sizes_from_x11_meta(
            crate::render_thread::x11_monitors::query_x11_monitor_metadata_once(display_str),
        )
    }

    #[test]
    fn x11_monitor_mm_query_reads_real_xvfb_physical_dimensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = neomacs_infra::display::start_xvfb_with_dpi(dir.path(), 1280, 800, 100)
            .expect("Xvfb must start cleanly to verify real X11 physical monitor mm dimensions");
        let Some((_, display_str)) = session.env().iter().find(|(k, _)| k == "DISPLAY") else {
            panic!("start_xvfb_with_dpi must populate DISPLAY");
        };
        let prev_xauth = std::env::var_os("XAUTHORITY");
        // SAFETY: nextest runs each unit test in an isolated process.
        unsafe {
            match session.env().iter().find(|(k, _)| k == "XAUTHORITY") {
                Some((_, xauth)) => std::env::set_var("XAUTHORITY", xauth),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
        let display_name = std::ffi::CString::new(display_str.as_str()).expect("DISPLAY cstring");
        let physical = query_x11_monitor_mm_on(Some(&display_name));
        // SAFETY: restore XAUTHORITY before returning.
        unsafe {
            match prev_xauth {
                Some(val) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
        assert_eq!(physical.screen_fallback, Some((325, 203)));
        let (w_mm, h_mm) = resolve_monitor_mm(&physical, 0, 1, 1280, 800, 1.0);
        // Xvfb 1280x800 @ 100 DPI reports 325 x 203 mm (same as GNU xfns.c),
        // distinct from a hardcoded 96 DPI calculation (338 x 211 mm).
        assert_eq!((w_mm, h_mm), (325, 203));
    }
}
