//! Display-wide extents from the frontend's physical monitor snapshot.
//!
//! GNU NS exposes NSScreen coordinates (points); X exposes device pixels.
//! Keep that choice explicit, and never substitute terminal cell dimensions
//! when the graphical monitor snapshot is unavailable.

use neovm_eval::emacs_core::builtins::NeomacsMonitorInfo;

#[derive(Clone, Copy)]
enum DisplayPixelConvention {
    DevicePixels,
    MacPoints,
}

impl DisplayPixelConvention {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacPoints
        } else {
            Self::DevicePixels
        }
    }

    fn divisor(self, monitor: &NeomacsMonitorInfo) -> Result<f64, DesktopUnavailable> {
        match self {
            Self::DevicePixels => Ok(1.0),
            Self::MacPoints if monitor.scale.is_finite() && monitor.scale > 0.0 => {
                Ok(monitor.scale)
            }
            Self::MacPoints => Err(DesktopUnavailable),
        }
    }

    fn rect(
        self,
        monitor: &NeomacsMonitorInfo,
    ) -> Result<(f64, f64, f64, f64), DesktopUnavailable> {
        let divisor = self.divisor(monitor)?;
        Ok((
            f64::from(monitor.x) / divisor,
            f64::from(monitor.y) / divisor,
            f64::from(monitor.width) / divisor,
            f64::from(monitor.height) / divisor,
        ))
    }
}

/// One monitor's `(x y width height)` in the same units as frame pixel
/// sizes: points on macOS, device pixels elsewhere.  `None` when a macOS
/// monitor has no usable scale factor.
#[doc(hidden)]
pub fn monitor_rect_in_display_pixels(monitor: &NeomacsMonitorInfo) -> Option<[i64; 4]> {
    let (x, y, w, h) = DisplayPixelConvention::current().rect(monitor).ok()?;
    Some([x, y, w, h].map(|v| v.round() as i64))
}

pub(super) struct DesktopExtent {
    pub width: i64,
    pub height: i64,
}

#[derive(Debug)]
pub(super) struct DesktopUnavailable;

impl DesktopExtent {
    pub(crate) fn from_monitors(
        monitors: &[NeomacsMonitorInfo],
    ) -> Result<Self, DesktopUnavailable> {
        let convention = DisplayPixelConvention::current();
        let mut bounds: Option<(f64, f64, f64, f64)> = None;
        for monitor in monitors {
            if monitor.width <= 0 || monitor.height <= 0 {
                return Err(DesktopUnavailable);
            }
            let (left, top, width, height) = convention.rect(monitor)?;
            let (right, bottom) = (left + width, top + height);
            bounds = Some(match bounds {
                None => (left, top, right, bottom),
                Some((l, t, r, b)) => (l.min(left), t.min(top), r.max(right), b.max(bottom)),
            });
        }
        let (left, top, right, bottom) = bounds.ok_or(DesktopUnavailable)?;
        Ok(Self {
            width: (right - left).round() as i64,
            height: (bottom - top).round() as i64,
        })
    }
}

/// Display-wide physical dimensions in millimeters aggregated across monitors.
///
/// Mirrors GNU `pgtkfns.c:2040-2105` / `xfns.c:5849-5887`:
/// - `width`: widest monitor at the leftmost origin plus widths of monitors at
///   other `x` positions.
/// - `height`: tallest monitor at the topmost origin plus heights of monitors
///   at other `y` positions.
///
/// Never invents a DPI when physical monitor dimensions are unavailable (`<= 0`).
pub(super) struct DesktopMmExtent {
    pub width: Option<i64>,
    pub height: Option<i64>,
}

impl DesktopMmExtent {
    /// The physical size of the desktop by the platform's GNU rule.
    pub(crate) fn current(monitors: &[NeomacsMonitorInfo]) -> Option<Self> {
        if cfg!(target_os = "macos") {
            Self::from_main_monitor(monitors)
        } else {
            Self::from_monitors(monitors)
        }
    }

    /// GNU NS (`src/nsfns.m:1994-2033`): the desktop's size in points times
    /// the main display's millimeters per point, truncated.  The snapshot
    /// lists the main display first and holds whole millimeters, so a desktop
    /// of several monitors can differ from GNU by the rounding.
    fn from_main_monitor(monitors: &[NeomacsMonitorInfo]) -> Option<Self> {
        let desktop = DesktopExtent::from_monitors(monitors).ok()?;
        let main = monitors.first()?;
        let (_, _, width, height) = DisplayPixelConvention::current().rect(main).ok()?;
        let scaled = |points: i64, main_mm: i32, main_points: f64| {
            (main_mm > 0).then(|| (points as f64 * f64::from(main_mm) / main_points) as i64)
        };
        Some(Self {
            width: scaled(desktop.width, main.width_mm, width),
            height: scaled(desktop.height, main.height_mm, height),
        })
    }

    pub(crate) fn from_monitors(monitors: &[NeomacsMonitorInfo]) -> Option<Self> {
        let min_x = monitors.iter().map(|monitor| monitor.x).min()?;
        let min_y = monitors.iter().map(|monitor| monitor.y).min()?;

        let mut width_at_origin: i64 = 0;
        let mut width_at_other: i64 = 0;
        let mut height_at_origin: i64 = 0;
        let mut height_at_other: i64 = 0;

        for monitor in monitors {
            if monitor.width_mm > 0 {
                let width_mm = i64::from(monitor.width_mm);
                if monitor.x == min_x {
                    width_at_origin = width_at_origin.max(width_mm);
                } else {
                    width_at_other += width_mm;
                }
            }
            if monitor.height_mm > 0 {
                let height_mm = i64::from(monitor.height_mm);
                if monitor.y == min_y {
                    height_at_origin = height_at_origin.max(height_mm);
                } else {
                    height_at_other += height_mm;
                }
            }
        }

        let width = width_at_origin + width_at_other;
        let height = height_at_origin + height_at_other;
        Some(Self {
            width: (width > 0).then_some(width),
            height: (height > 0).then_some(height),
        })
    }
}
