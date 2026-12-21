//! Windows live mouse absolute pixel position query and cursor warp.
//!
//! Reference: GNU Emacs 31.1 `src/w32fns.c`:
//! - `Fw32_mouse_absolute_pixel_position` (`src/w32fns.c:9697-9712`)
//! - `Fw32_set_mouse_absolute_pixel_position` (`src/w32fns.c:9714-9740`)
//!
//! Win32 `GetCursorPos` / `SetCursorPos` operate in physical screen pixels on
//! DPI-aware processes, whereas Neomacs reports Windows frame positions and
//! `mouse-pixel-position` in winit logical pixels (`physical / scale_factor`,
//! see `render_thread/state.rs::emacs_pixels_from_window_position`). Converting
//! through `scale_factor` keeps `mouse-absolute-pixel-position` consistent with
//! `frame-edges` and `mouse-pixel-position` at every DPI scale while remaining
//! exact identity at 100% DPI (`scale_factor == 1.0`).

use super::AbsolutePointerPoint;

/// A point in Win32 physical screen pixel coordinates (`POINT` returned by
/// `GetCursorPos` and consumed by `SetCursorPos`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Win32PhysicalPoint {
    pub x: i32,
    pub y: i32,
}

/// Convert Win32 physical screen coordinates into Emacs display coordinates
/// matching `render_thread/state.rs::emacs_pixels_from_window_position`.
pub(crate) fn emacs_position_from_win32_physical(
    pt: Win32PhysicalPoint,
    scale_factor: f64,
) -> Option<AbsolutePointerPoint> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return None;
    }
    if scale_factor == 1.0 {
        return Some(AbsolutePointerPoint {
            x: i64::from(pt.x),
            y: i64::from(pt.y),
        });
    }
    let x = (f64::from(pt.x) / scale_factor).round();
    let y = (f64::from(pt.y) / scale_factor).round();
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some(AbsolutePointerPoint {
        x: x as i64,
        y: y as i64,
    })
}

/// Convert Emacs display coordinates into Win32 physical screen coordinates for
/// `SetCursorPos`, enforcing `i32::MIN..=i32::MAX` bounds (matching GNU
/// `check_integer_range (x, INT_MIN, INT_MAX)` in `src/w32fns.c:9724-9725`).
pub(crate) fn win32_physical_from_emacs_position(
    pos: AbsolutePointerPoint,
    scale_factor: f64,
) -> Option<Win32PhysicalPoint> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return None;
    }
    if scale_factor == 1.0 {
        return Some(Win32PhysicalPoint {
            x: i32::try_from(pos.x).ok()?,
            y: i32::try_from(pos.y).ok()?,
        });
    }
    let scaled_x = (pos.x as f64 * scale_factor).round();
    let scaled_y = (pos.y as f64 * scale_factor).round();
    if !scaled_x.is_finite()
        || !scaled_y.is_finite()
        || scaled_x < f64::from(i32::MIN)
        || scaled_x > f64::from(i32::MAX)
        || scaled_y < f64::from(i32::MIN)
        || scaled_y > f64::from(i32::MAX)
    {
        return None;
    }
    Some(Win32PhysicalPoint {
        x: scaled_x as i32,
        y: scaled_y as i32,
    })
}

#[cfg(target_os = "windows")]
mod native {
    use super::super::{AbsolutePointerPoint, PointerWarpOutcome};
    use super::{
        Win32PhysicalPoint, emacs_position_from_win32_physical, win32_physical_from_emacs_position,
    };
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SPI_GETMOUSETRAILS, SPI_SETMOUSETRAILS, SetCursorPos, SystemParametersInfoW,
    };
    use winit::window::Window;

    /// RAII guard mirroring GNU `Fw32_set_mouse_absolute_pixel_position`
    /// (`src/w32fns.c:9728-9736`): captures the active `SPI_GETMOUSETRAILS`
    /// count before `SetCursorPos` and re-applies it on scope exit so Windows
    /// mouse trails do not leave a ghost pointer behind.
    struct MouseTrailsRestoreGuard {
        saved_trails: Option<u32>,
    }

    impl MouseTrailsRestoreGuard {
        fn capture() -> Self {
            let mut trail_num: u32 = 0;
            // SAFETY: `SPI_GETMOUSETRAILS` writes a `UINT` (`u32`) to `pvparam`.
            let ok = unsafe {
                SystemParametersInfoW(
                    SPI_GETMOUSETRAILS,
                    0,
                    (&raw mut trail_num).cast::<core::ffi::c_void>(),
                    0,
                )
            };
            Self {
                saved_trails: (ok != 0).then_some(trail_num),
            }
        }
    }

    impl Drop for MouseTrailsRestoreGuard {
        fn drop(&mut self) {
            if let Some(trail_num) = self.saved_trails.take() {
                // SAFETY: `SPI_SETMOUSETRAILS` accepts the saved `UINT` count in
                // `uiparam` with a null `pvparam` (GNU `src/w32fns.c:9735-9736`).
                unsafe {
                    let _ = SystemParametersInfoW(
                        SPI_SETMOUSETRAILS,
                        trail_num,
                        core::ptr::null_mut(),
                        0,
                    );
                }
            }
        }
    }

    fn effective_scale(window: Option<&dyn Window>) -> f64 {
        window.map_or(1.0, |win| {
            crate::render_thread::state::effective_window_scale_factor(
                crate::render_thread::surface_resize::observe_live_window_scale(win).raw_scale,
            )
        })
    }

    /// Query the live Win32 cursor position, mirroring GNU
    /// `Fw32_mouse_absolute_pixel_position` (`src/w32fns.c:9697-9712`).
    pub(in super::super) fn query_pointer(
        window: Option<&dyn Window>,
    ) -> Option<AbsolutePointerPoint> {
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: `GetCursorPos` writes to a valid stack `POINT` pointer.
        let ok = unsafe { GetCursorPos(&raw mut pt) };
        if ok == 0 {
            return None;
        }
        emacs_position_from_win32_physical(
            Win32PhysicalPoint { x: pt.x, y: pt.y },
            effective_scale(window),
        )
    }

    /// Warp the live Win32 cursor position, mirroring GNU
    /// `Fw32_set_mouse_absolute_pixel_position` (`src/w32fns.c:9714-9740`).
    pub(in super::super) fn warp_pointer(
        window: Option<&dyn Window>,
        pos: AbsolutePointerPoint,
    ) -> PointerWarpOutcome {
        let Some(pt) = win32_physical_from_emacs_position(pos, effective_scale(window)) else {
            return PointerWarpOutcome::OutOfRange;
        };
        let _trails_guard = MouseTrailsRestoreGuard::capture();
        // SAFETY: `SetCursorPos` takes signed 32-bit screen coordinates and
        // returns non-zero on success.
        let ok = unsafe { SetCursorPos(pt.x, pt.y) };
        if ok != 0 {
            PointerWarpOutcome::Warped
        } else {
            PointerWarpOutcome::Failed
        }
    }
}

#[cfg(target_os = "windows")]
pub(super) use native::{query_pointer, warp_pointer};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_scale_is_exact_identity_including_negative_multimonitor_coords() {
        for (x, y) in [(0, 0), (401, 301), (-1920, -240), (i32::MIN, i32::MAX)] {
            let physical = Win32PhysicalPoint { x, y };
            let emacs = emacs_position_from_win32_physical(physical, 1.0).unwrap();
            assert_eq!(
                emacs,
                AbsolutePointerPoint {
                    x: i64::from(x),
                    y: i64::from(y),
                }
            );
            assert_eq!(
                win32_physical_from_emacs_position(emacs, 1.0),
                Some(physical)
            );
        }
    }

    #[test]
    fn hidpi_scale_roundtrips_matching_window_position_scaling() {
        let physical = Win32PhysicalPoint { x: 600, y: 450 };
        let emacs = emacs_position_from_win32_physical(physical, 1.5).unwrap();
        assert_eq!(emacs, AbsolutePointerPoint { x: 400, y: 300 });
        assert_eq!(
            win32_physical_from_emacs_position(emacs, 1.5),
            Some(physical)
        );

        let negative = Win32PhysicalPoint { x: -2880, y: 240 };
        let emacs_neg = emacs_position_from_win32_physical(negative, 2.0).unwrap();
        assert_eq!(emacs_neg, AbsolutePointerPoint { x: -1440, y: 120 });
        assert_eq!(
            win32_physical_from_emacs_position(emacs_neg, 2.0),
            Some(negative)
        );
    }

    #[test]
    fn rejects_invalid_scale_and_i32_overflow() {
        for bad_scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                emacs_position_from_win32_physical(Win32PhysicalPoint { x: 10, y: 20 }, bad_scale),
                None
            );
            assert_eq!(
                win32_physical_from_emacs_position(
                    AbsolutePointerPoint { x: 10, y: 20 },
                    bad_scale
                ),
                None
            );
        }

        assert_eq!(
            win32_physical_from_emacs_position(
                AbsolutePointerPoint {
                    x: i64::from(i32::MAX) + 1,
                    y: 0,
                },
                1.0
            ),
            None
        );
        assert_eq!(
            win32_physical_from_emacs_position(
                AbsolutePointerPoint {
                    x: i64::from(i32::MAX),
                    y: 0,
                },
                2.0
            ),
            None
        );
    }
}
