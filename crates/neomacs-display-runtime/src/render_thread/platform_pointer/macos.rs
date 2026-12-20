//! macOS live mouse absolute pixel position query and cursor warp.
//!
//! Reference: GNU Emacs 31.1 `src/nsfns.m`:
//! - `Fns_mouse_absolute_pixel_position` (`src/nsfns.m:3726-3743`)
//! - `Fns_set_mouse_absolute_pixel_position` (`src/nsfns.m:3684-3724`)

use super::AbsolutePointerPoint;

/// A point in AppKit/Cocoa global screen coordinates (`[NSEvent mouseLocation]`):
/// origin `(0, 0)` at the bottom-left corner of the primary display, +Y upward,
/// measured in logical macOS points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CocoaScreenPoint {
    pub x: f64,
    pub y: f64,
}

/// A display rectangle in AppKit/Cocoa global screen coordinates (`[NSScreen frame]`):
/// `(origin_x, origin_y)` is the bottom-left corner of the display in logical
/// macOS points, +Y upward.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CocoaScreenRect {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

/// A point in Quartz/CoreGraphics global display coordinates
/// (`CGWarpMouseCursorPosition`): origin `(0, 0)` at the top-left corner of
/// the primary display, +Y downward, measured in logical macOS points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CoreGraphicsGlobalPoint {
    pub x: f64,
    pub y: f64,
}

/// Convert an AppKit `[NSEvent mouseLocation]` point into GNU Emacs NS absolute
/// pixel coordinates relative to `target_screen` (`src/nsfns.m:3740-3742`):
///
/// ```objc
/// Fcons(make_fixnum(pt.x - screen.frame.origin.x),
///       make_fixnum(screen.frame.size.height - (pt.y - screen.frame.origin.y)));
/// ```
///
/// Uses Rust `as i64` truncation to match GNU's C `(EMACS_INT)` truncation in
/// `make_fixnum`.
pub(crate) fn emacs_position_from_cocoa_pointer(
    pointer: CocoaScreenPoint,
    target_screen: CocoaScreenRect,
) -> Option<AbsolutePointerPoint> {
    if !pointer.x.is_finite()
        || !pointer.y.is_finite()
        || !target_screen.origin_x.is_finite()
        || !target_screen.origin_y.is_finite()
        || !target_screen.height.is_finite()
    {
        return None;
    }
    let x = pointer.x - target_screen.origin_x;
    let y = target_screen.height - (pointer.y - target_screen.origin_y);
    Some(AbsolutePointerPoint {
        x: x as i64,
        y: y as i64,
    })
}

/// Convert GNU Emacs NS absolute pixel coordinates relative to `target_screen`
/// into CoreGraphics global display coordinates for `CGWarpMouseCursorPosition`
/// (`src/nsfns.m:3711-3720`):
///
/// ```objc
/// mouse_x = screen_frame.origin.x + xval;
/// mouse_y = (primary_screen_height - screen_frame.size.height
///            - screen_frame.origin.y) + yval;
/// ```
///
/// On the primary screen (`origin_y == 0`, `height == primary_screen_height`),
/// `(primary_screen_height - height - origin_y)` reduces to `0`, matching GNU's
/// `screen == primary_screen` branch identically.
pub(crate) fn cg_point_from_emacs_position(
    pos: AbsolutePointerPoint,
    target_screen: CocoaScreenRect,
    primary_screen_height: f64,
) -> Option<CoreGraphicsGlobalPoint> {
    if !target_screen.origin_x.is_finite()
        || !target_screen.origin_y.is_finite()
        || !target_screen.height.is_finite()
        || !primary_screen_height.is_finite()
    {
        return None;
    }
    let x = target_screen.origin_x + pos.x as f64;
    let y = (primary_screen_height - target_screen.height - target_screen.origin_y) + pos.y as f64;
    Some(CoreGraphicsGlobalPoint { x, y })
}

#[cfg(target_os = "macos")]
mod native {
    use super::super::{AbsolutePointerPoint, PointerWarpOutcome};
    use super::{
        CocoaScreenPoint, CocoaScreenRect, cg_point_from_emacs_position,
        emacs_position_from_cocoa_pointer,
    };
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSEvent, NSScreen, NSView, NSWindow};
    use objc2_core_foundation::CGPoint;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> i32;
    }

    fn ns_window_from_winit(
        window: &dyn Window,
        _mtm: MainThreadMarker,
    ) -> Option<Retained<NSWindow>> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed winit window handle guarantees a live `NSView`
        // owned on the AppKit main thread.
        let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
        view.window()
    }

    fn screen_rect(screen: &NSScreen) -> CocoaScreenRect {
        let fr = screen.frame();
        CocoaScreenRect {
            origin_x: fr.origin.x,
            origin_y: fr.origin.y,
            width: fr.size.width,
            height: fr.size.height,
        }
    }

    fn target_screen_for_window(
        window: Option<&dyn Window>,
        mtm: MainThreadMarker,
    ) -> Option<Retained<NSScreen>> {
        window
            .and_then(|win| ns_window_from_winit(win, mtm))
            .and_then(|ns_window| ns_window.screen())
            .or_else(|| NSScreen::mainScreen(mtm))
            .or_else(|| NSScreen::screens(mtm).firstObject())
    }

    /// Query the live macOS pointer position on the AppKit main thread,
    /// mirroring GNU `Fns_mouse_absolute_pixel_position` (`src/nsfns.m:3726-3743`).
    pub(in super::super) fn query_pointer(
        window: Option<&dyn Window>,
    ) -> Option<AbsolutePointerPoint> {
        let mtm = MainThreadMarker::new()?;
        objc2::rc::autoreleasepool(|_| {
            let screen = target_screen_for_window(window, mtm)?;
            let pt = NSEvent::mouseLocation();
            emacs_position_from_cocoa_pointer(
                CocoaScreenPoint { x: pt.x, y: pt.y },
                screen_rect(&screen),
            )
        })
    }

    /// Warp the live macOS pointer on the AppKit main thread, mirroring GNU
    /// `Fns_set_mouse_absolute_pixel_position` (`src/nsfns.m:3684-3724`).
    pub(in super::super) fn warp_pointer(
        window: Option<&dyn Window>,
        pos: AbsolutePointerPoint,
    ) -> PointerWarpOutcome {
        let Some(mtm) = MainThreadMarker::new() else {
            return PointerWarpOutcome::Failed;
        };
        objc2::rc::autoreleasepool(|_| {
            let Some(screen) = target_screen_for_window(window, mtm) else {
                return PointerWarpOutcome::Failed;
            };
            let Some(primary_screen) = NSScreen::screens(mtm).firstObject() else {
                return PointerWarpOutcome::Failed;
            };
            let Some(cg) = cg_point_from_emacs_position(
                pos,
                screen_rect(&screen),
                primary_screen.frame().size.height,
            ) else {
                return PointerWarpOutcome::OutOfRange;
            };
            // SAFETY: `CGWarpMouseCursorPosition` is a CoreGraphics C API taking
            // a by-value `CGPoint` in global display coordinates and returning
            // `kCGErrorSuccess` (0) on success.
            let status = unsafe { CGWarpMouseCursorPosition(CGPoint::new(cg.x, cg.y)) };
            if status == 0 {
                PointerWarpOutcome::Warped
            } else {
                PointerWarpOutcome::Failed
            }
        })
    }
}

#[cfg(target_os = "macos")]
pub(super) use native::{query_pointer, warp_pointer};

#[cfg(test)]
mod tests {
    use super::*;

    fn primary_1080p() -> CocoaScreenRect {
        CocoaScreenRect {
            origin_x: 0.0,
            origin_y: 0.0,
            width: 1920.0,
            height: 1080.0,
        }
    }

    #[test]
    fn primary_screen_flips_y_and_roundtrips_through_core_graphics() {
        let primary = primary_1080p();
        // Cocoa bottom-left (753.6, 555.9) on 1920x1080 -> Emacs top-left (753, 524)
        // (`1080 - 555.9 = 524.1` -> truncated to 524, matching GNU `make_fixnum`).
        let emacs =
            emacs_position_from_cocoa_pointer(CocoaScreenPoint { x: 753.6, y: 555.9 }, primary)
                .expect("finite primary conversion");
        assert_eq!(emacs, AbsolutePointerPoint { x: 753, y: 524 });

        // Top-left corner of primary display: Cocoa (0, 1080) -> Emacs (0, 0) -> CG (0, 0).
        let top_left =
            emacs_position_from_cocoa_pointer(CocoaScreenPoint { x: 0.0, y: 1080.0 }, primary)
                .unwrap();
        assert_eq!(top_left, AbsolutePointerPoint { x: 0, y: 0 });
        assert_eq!(
            cg_point_from_emacs_position(top_left, primary, primary.height),
            Some(CoreGraphicsGlobalPoint { x: 0.0, y: 0.0 })
        );

        // Round-trip Emacs (753, 524) -> CG (753, 524) -> Cocoa (753, 556) -> Emacs (753, 524).
        let cg = cg_point_from_emacs_position(emacs, primary, primary.height).unwrap();
        assert_eq!(cg, CoreGraphicsGlobalPoint { x: 753.0, y: 524.0 });
        let back_cocoa = CocoaScreenPoint {
            x: cg.x,
            y: primary.height - cg.y,
        };
        assert_eq!(
            emacs_position_from_cocoa_pointer(back_cocoa, primary),
            Some(emacs)
        );
    }

    #[test]
    fn secondary_monitor_offset_matches_gnu_nsfns_formula() {
        let primary_height = 1080.0;
        // Secondary 2560x1440 display positioned to the right of primary, with its
        // bottom edge 200 points below primary's bottom edge (`origin_y = -200`).
        // In Cocoa global coords, its top-left is at (1920, 1240).
        // In CG global coords, its top-left is at (1920, 1080 - 1440 - (-200)) = (1920, -160).
        let secondary = CocoaScreenRect {
            origin_x: 1920.0,
            origin_y: -200.0,
            width: 2560.0,
            height: 1440.0,
        };

        let top_left = emacs_position_from_cocoa_pointer(
            CocoaScreenPoint {
                x: 1920.0,
                y: 1240.0,
            },
            secondary,
        )
        .unwrap();
        assert_eq!(top_left, AbsolutePointerPoint { x: 0, y: 0 });
        assert_eq!(
            cg_point_from_emacs_position(top_left, secondary, primary_height),
            Some(CoreGraphicsGlobalPoint {
                x: 1920.0,
                y: -160.0
            })
        );

        // Pointer 300 right, 450 down from secondary's top-left:
        // Cocoa = (2220, 1240 - 450 = 790), CG = (2220, -160 + 450 = 290).
        let emacs = emacs_position_from_cocoa_pointer(
            CocoaScreenPoint {
                x: 2220.0,
                y: 790.0,
            },
            secondary,
        )
        .unwrap();
        assert_eq!(emacs, AbsolutePointerPoint { x: 300, y: 450 });
        assert_eq!(
            cg_point_from_emacs_position(emacs, secondary, primary_height),
            Some(CoreGraphicsGlobalPoint {
                x: 2220.0,
                y: 290.0
            })
        );

        // Pointer on primary display while selected frame is on secondary:
        // negative X relative to secondary's origin, matching GNU `nsfns.m:3740`.
        let on_primary = emacs_position_from_cocoa_pointer(
            CocoaScreenPoint {
                x: 100.0,
                y: 1000.0,
            },
            secondary,
        )
        .unwrap();
        assert_eq!(on_primary, AbsolutePointerPoint { x: -1820, y: 240 });
    }

    #[test]
    fn non_finite_inputs_return_none() {
        let primary = primary_1080p();
        assert_eq!(
            emacs_position_from_cocoa_pointer(
                CocoaScreenPoint {
                    x: f64::NAN,
                    y: 0.0
                },
                primary
            ),
            None
        );
        assert_eq!(
            cg_point_from_emacs_position(AbsolutePointerPoint { x: 10, y: 20 }, primary, f64::NAN),
            None
        );
    }
}
