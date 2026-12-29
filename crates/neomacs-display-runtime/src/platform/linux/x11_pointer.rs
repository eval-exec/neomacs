//! Linux X11 live mouse absolute pixel position query and cursor warp.
//!
//! Reference: GNU Emacs 31.1 `src/xfns.c`:
//! - `Fx_mouse_absolute_pixel_position` (`src/xfns.c:7205-7228`)
//! - `Fx_set_mouse_absolute_pixel_position` (`src/xfns.c:7230-7268`)
//!
//! Reuses the render thread's persistent [`X11MonitorTracker`] `x11rb::RustConnection`
//! (zero `unsafe`, zero per-call `XOpenDisplay`/`XCloseDisplay`). Wayland windows
//! never reach this module because [`crate::platform::classify_display_handle`] routes
//! `RawDisplayHandle::Wayland` to [`crate::platform::PlatformWindowBackend::LinuxWayland`].

use crate::platform::pointer::AbsolutePointerPoint;

/// A point in X11 core protocol root-window pixel coordinates (`QueryPointer` /
/// `WarpPointer`), where the wire format uses signed 16-bit integers (`INT16`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct X11RootPoint {
    pub x: i16,
    pub y: i16,
}

impl X11RootPoint {
    /// Convert Emacs display coordinates into X11 wire coordinates, rejecting
    /// values outside `i16::MIN..=i16::MAX` instead of wrapping.
    pub(crate) fn from_emacs(pos: AbsolutePointerPoint) -> Option<Self> {
        Some(Self {
            x: i16::try_from(pos.x).ok()?,
            y: i16::try_from(pos.y).ok()?,
        })
    }

    /// Convert X11 root-window coordinates into Emacs display coordinates.
    pub(crate) const fn to_emacs(self) -> AbsolutePointerPoint {
        AbsolutePointerPoint {
            x: self.x as i64,
            y: self.y as i64,
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::X11RootPoint;
    use crate::platform::pointer::{AbsolutePointerPoint, PointerWarpOutcome};
    use crate::render_thread::lifecycle::PlatformMonitorTracker;

    pub(crate) fn query_pointer(
        tracker: &mut PlatformMonitorTracker,
        screen: Option<usize>,
    ) -> Option<AbsolutePointerPoint> {
        let x11 = tracker.x11_tracker_for_x11_window()?;
        let (x, y) = x11.query_root_pointer(screen)?;
        Some(X11RootPoint { x, y }.to_emacs())
    }

    pub(crate) fn query_pointer_if_connected(
        tracker: &PlatformMonitorTracker,
    ) -> Option<AbsolutePointerPoint> {
        let x11 = tracker.existing_x11_tracker()?;
        let (x, y) = x11.query_root_pointer(None)?;
        Some(X11RootPoint { x, y }.to_emacs())
    }

    pub(crate) fn warp_pointer(
        tracker: &mut PlatformMonitorTracker,
        screen: Option<usize>,
        pos: AbsolutePointerPoint,
    ) -> PointerWarpOutcome {
        let Some(point) = X11RootPoint::from_emacs(pos) else {
            return PointerWarpOutcome::OutOfRange;
        };
        let Some(x11) = tracker.x11_tracker_for_x11_window() else {
            return PointerWarpOutcome::Failed;
        };
        if x11.warp_root_pointer(screen, point.x, point.y) {
            PointerWarpOutcome::Warped
        } else {
            PointerWarpOutcome::Failed
        }
    }

    pub(crate) fn warp_pointer_if_connected(
        tracker: &PlatformMonitorTracker,
        pos: AbsolutePointerPoint,
    ) -> PointerWarpOutcome {
        let Some(point) = X11RootPoint::from_emacs(pos) else {
            return PointerWarpOutcome::OutOfRange;
        };
        let Some(x11) = tracker.existing_x11_tracker() else {
            return PointerWarpOutcome::Unsupported;
        };
        if x11.warp_root_pointer(None, point.x, point.y) {
            PointerWarpOutcome::Warped
        } else {
            PointerWarpOutcome::Failed
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use native::{
    query_pointer, query_pointer_if_connected, warp_pointer, warp_pointer_if_connected,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_root_point_roundtrips_within_i16_and_rejects_overflow() {
        let pt = X11RootPoint::from_emacs(AbsolutePointerPoint { x: 401, y: 301 })
            .expect("valid X11 coordinates");
        assert_eq!(pt, X11RootPoint { x: 401, y: 301 });
        assert_eq!(pt.to_emacs(), AbsolutePointerPoint { x: 401, y: 301 });

        let bounds = [
            AbsolutePointerPoint {
                x: i64::from(i16::MIN),
                y: i64::from(i16::MAX),
            },
            AbsolutePointerPoint { x: 0, y: 0 },
        ];
        for pos in bounds {
            assert_eq!(X11RootPoint::from_emacs(pos).unwrap().to_emacs(), pos);
        }

        assert_eq!(
            X11RootPoint::from_emacs(AbsolutePointerPoint {
                x: i64::from(i16::MAX) + 1,
                y: 0,
            }),
            None
        );
        assert_eq!(
            X11RootPoint::from_emacs(AbsolutePointerPoint {
                x: 0,
                y: i64::from(i16::MIN) - 1,
            }),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_x11_warp_and_query_roundtrip_on_xvfb() {
        use crate::render_thread::X11MonitorTracker;
        use crate::render_thread::lifecycle::PlatformMonitorTracker;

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

        let x11 = X11MonitorTracker::connect(Some(display_str)).expect("X11MonitorTracker");
        let mut tracker = PlatformMonitorTracker::from_x11(x11);

        let target = AbsolutePointerPoint { x: 17, y: 23 };
        assert_eq!(
            warp_pointer(&mut tracker, Some(0), target),
            crate::platform::pointer::PointerWarpOutcome::Warped
        );
        assert_eq!(query_pointer(&mut tracker, Some(0)), Some(target));

        let target2 = AbsolutePointerPoint { x: 401, y: 301 };
        assert_eq!(
            warp_pointer(&mut tracker, None, target2),
            crate::platform::pointer::PointerWarpOutcome::Warped
        );
        assert_eq!(query_pointer(&mut tracker, None), Some(target2));

        // Out-of-range X11 wire coordinate is rejected without moving the pointer.
        assert_eq!(
            warp_pointer(
                &mut tracker,
                Some(0),
                AbsolutePointerPoint {
                    x: i64::from(i16::MAX) + 10,
                    y: 50,
                }
            ),
            crate::platform::pointer::PointerWarpOutcome::OutOfRange
        );
        assert_eq!(query_pointer(&mut tracker, Some(0)), Some(target2));

        // SAFETY: restore previous XAUTHORITY value.
        unsafe {
            match prev_xauth {
                Some(val) => std::env::set_var("XAUTHORITY", val),
                None => std::env::remove_var("XAUTHORITY"),
            }
        }
    }
}
