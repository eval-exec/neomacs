//! Cross-platform monitor refresh gating for `about_to_wait`.
//!
//! Platform monitor queries have very different costs:
//! - **Linux (Wayland & X11):** `WaylandMonitorTracker` and `X11MonitorTracker`
//!   keep persistent event-driven connections and `winit` caches output lists,
//!   so steady-state checks are O(1) non-blocking reads (`AlwaysCached`).
//! - **macOS:** `[NSScreen screens]` + `CGDisplayScreenSize` allocate Objective-C
//!   objects and query CoreGraphics; `NSApplicationDidChangeScreenParametersNotification`
//!   flips a shared atomic dirty flag (`DirtyFlag`) so steady-state wakes do
//!   zero AppKit/CoreGraphics work.
//! - **Windows:** `winit-win32` calls `EnumDisplayMonitors`, `GetMonitorInfoW`,
//!   `EnumDisplaySettingsExW`, and `GetDpiForMonitor` uncached on every query;
//!   `EventOrCooldown` refreshes immediately on display/window events
//!   (`ScaleFactorChanged`, `Moved`, `SurfaceResized`, device-loss recovery)
//!   and caps passive `about_to_wait` hotplug checks to
//!   [`PASSIVE_REFRESH_COOLDOWN`].

use neomacs_display_protocol::frame_time::EventTime;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Passive hotplug check floor when the platform has no push notification for
/// monitor topology changes (Windows, or macOS fallback if observer install
/// fails off the main thread).
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(super) const PASSIVE_REFRESH_COOLDOWN: Duration = Duration::from_millis(500);

/// Explicit cross-platform state machine controlling when `about_to_wait`
/// re-enumerates OS monitors.
#[derive(Debug)]
pub(super) enum MonitorRefreshGate {
    /// Platform tracker and winit handle list are both event-driven and cached
    /// in memory; every `about_to_wait` drain is O(1) non-blocking.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    AlwaysCached,
    /// Re-enumerate only when `dirty` is set (macOS AppKit notification).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    DirtyFlag(Arc<AtomicBool>),
    /// Re-enumerate immediately when `dirty` is set by a display/window event,
    /// or after `cooldown` has elapsed since `last_refresh`.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    EventOrCooldown {
        dirty: bool,
        last_refresh: Option<EventTime>,
        cooldown: Duration,
    },
}

impl MonitorRefreshGate {
    pub(super) fn for_platform() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::AlwaysCached
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::event_or_cooldown(PASSIVE_REFRESH_COOLDOWN)
        }
    }

    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(super) fn event_or_cooldown(cooldown: Duration) -> Self {
        Self::EventOrCooldown {
            dirty: true,
            last_refresh: None,
            cooldown,
        }
    }

    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(super) fn dirty_flag(flag: Arc<AtomicBool>) -> Self {
        Self::DirtyFlag(flag)
    }

    /// Consume a due refresh **before** enumerating OS monitors.
    ///
    /// Clearing the dirty state prior to enumeration guarantees that a
    /// concurrent OS notification arriving while enumeration runs re-arms the
    /// flag rather than being lost.
    pub(super) fn take_due_refresh(&mut self, now: EventTime) -> bool {
        match self {
            Self::AlwaysCached => true,
            Self::DirtyFlag(flag) => flag.swap(false, Ordering::AcqRel),
            Self::EventOrCooldown {
                dirty,
                last_refresh,
                cooldown,
            } => {
                let due = *dirty
                    || last_refresh.is_none_or(|last| now.saturating_since(last) >= *cooldown);
                if due {
                    *dirty = false;
                    *last_refresh = Some(now);
                }
                due
            }
        }
    }

    /// Force the next `about_to_wait` pass to re-enumerate monitors immediately.
    pub(super) fn mark_dirty(&mut self) {
        match self {
            Self::AlwaysCached => {}
            Self::DirtyFlag(flag) => flag.store(true, Ordering::Release),
            Self::EventOrCooldown { dirty, .. } => *dirty = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomacs_display_protocol::frame_time::observe_platform_now;

    #[test]
    fn dirty_flag_fires_once_and_preserves_concurrent_rearm() {
        let flag = Arc::new(AtomicBool::new(true));
        let mut gate = MonitorRefreshGate::dirty_flag(Arc::clone(&flag));
        let t0 = observe_platform_now();

        assert!(gate.take_due_refresh(t0));
        // Steady-state wakeups do zero AppKit/CoreGraphics work.
        assert!(!gate.take_due_refresh(t0.plus(Duration::from_secs(10))));

        // AppKit notification flips the shared flag.
        flag.store(true, Ordering::Release);
        assert!(gate.take_due_refresh(t0.plus(Duration::from_secs(11))));
        // Simulate a concurrent notification arriving during enumeration:
        // because `take_due_refresh` cleared the flag before enumeration, a
        // concurrent store is preserved for the next pass.
        flag.store(true, Ordering::Release);
        assert!(gate.take_due_refresh(t0.plus(Duration::from_secs(12))));
        assert!(!gate.take_due_refresh(t0.plus(Duration::from_secs(13))));
    }

    #[test]
    fn event_or_cooldown_bounds_burst_wakeups_while_honoring_immediate_events() {
        let cooldown = Duration::from_millis(500);
        let mut gate = MonitorRefreshGate::event_or_cooldown(cooldown);
        let t0 = observe_platform_now();

        // Initial enumeration runs immediately.
        assert!(gate.take_due_refresh(t0));

        // 1,500 rapid wakeups inside the cooldown window perform zero queries.
        for i in 1..=1_500u64 {
            let t = t0.plus(Duration::from_micros(i * 300));
            assert!(!gate.take_due_refresh(t));
        }

        // An explicit window/display event bypasses the cooldown immediately.
        gate.mark_dirty();
        let t_ev = t0.plus(Duration::from_millis(460));
        assert!(gate.take_due_refresh(t_ev));
        assert!(!gate.take_due_refresh(t_ev.plus(Duration::from_millis(499))));

        // Once the full cooldown elapses, passive hotplug check runs once.
        let t_next = t_ev.plus(cooldown);
        assert!(gate.take_due_refresh(t_next));
        assert!(!gate.take_due_refresh(t_next.plus(Duration::from_millis(10))));
    }

    #[test]
    fn always_cached_permits_every_non_blocking_drain() {
        let mut gate = MonitorRefreshGate::AlwaysCached;
        let t0 = observe_platform_now();
        assert!(gate.take_due_refresh(t0));
        assert!(gate.take_due_refresh(t0));
        gate.mark_dirty();
        assert!(gate.take_due_refresh(t0));
    }
}
