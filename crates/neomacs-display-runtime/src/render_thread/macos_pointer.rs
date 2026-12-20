//! macOS live mouse absolute pixel position query and cursor warp.
//!
//! Reference: GNU Emacs 31.1 `src/nsfns.m`:
//! - `Fns_mouse_absolute_pixel_position` (`src/nsfns.m:3726-3743`)
//! - `Fns_set_mouse_absolute_pixel_position` (`src/nsfns.m:3684-3724`)
//!
//! Coordinate systems are represented by distinct newtypes so AppKit's
//! bottom-left Cocoa screen points, Emacs's screen-relative top-left pixel
//! coordinates, and CoreGraphics's primary-screen top-left global points
//! cannot be confused at compile time.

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

/// A point in GNU Emacs NS absolute pixel coordinates relative to the selected
/// frame's screen (`ns-mouse-absolute-pixel-position` /
/// `ns-set-mouse-absolute-pixel-position`): origin `(0, 0)` at the top-left
/// corner of that screen, +Y downward, measured in logical macOS points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EmacsScreenPixelPoint {
    pub x: i64,
    pub y: i64,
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
) -> Option<EmacsScreenPixelPoint> {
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
    Some(EmacsScreenPixelPoint {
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
    pos: EmacsScreenPixelPoint,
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
    use super::{
        CocoaScreenPoint, CocoaScreenRect, EmacsScreenPixelPoint, cg_point_from_emacs_position,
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
    pub(in crate::render_thread) fn query_macos_mouse_absolute_pixel_position(
        window: Option<&dyn Window>,
    ) -> Option<EmacsScreenPixelPoint> {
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
    pub(in crate::render_thread) fn set_macos_mouse_absolute_pixel_position(
        window: Option<&dyn Window>,
        pos: EmacsScreenPixelPoint,
    ) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        objc2::rc::autoreleasepool(|_| {
            let Some(screen) = target_screen_for_window(window, mtm) else {
                return false;
            };
            let Some(primary_screen) = NSScreen::screens(mtm).firstObject() else {
                return false;
            };
            let Some(cg) = cg_point_from_emacs_position(
                pos,
                screen_rect(&screen),
                primary_screen.frame().size.height,
            ) else {
                return false;
            };
            // SAFETY: `CGWarpMouseCursorPosition` is a CoreGraphics C API taking
            // a by-value `CGPoint` in global display coordinates and returning
            // `kCGErrorSuccess` (0) on success.
            let status = unsafe { CGWarpMouseCursorPosition(CGPoint::new(cg.x, cg.y)) };
            status == 0
        })
    }
}

#[cfg(target_os = "macos")]
pub(super) use native::{
    query_macos_mouse_absolute_pixel_position, set_macos_mouse_absolute_pixel_position,
};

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
        assert_eq!(emacs, EmacsScreenPixelPoint { x: 753, y: 524 });

        // Top-left corner of primary display: Cocoa (0, 1080) -> Emacs (0, 0) -> CG (0, 0).
        let top_left =
            emacs_position_from_cocoa_pointer(CocoaScreenPoint { x: 0.0, y: 1080.0 }, primary)
                .unwrap();
        assert_eq!(top_left, EmacsScreenPixelPoint { x: 0, y: 0 });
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
    fn secondary_screens_roundtrip_for_left_right_and_above_layouts() {
        let primary = primary_1080p();
        let layouts = [
            // Right monitor, top-aligned with primary (h=900 -> Cocoa origin_y = 180)
            CocoaScreenRect {
                origin_x: 1920.0,
                origin_y: 180.0,
                width: 1440.0,
                height: 900.0,
            },
            // Left monitor, bottom-aligned with primary (negative origin_x)
            CocoaScreenRect {
                origin_x: -1440.0,
                origin_y: 0.0,
                width: 1440.0,
                height: 900.0,
            },
            // Monitor stacked directly above primary (CG Y is negative)
            CocoaScreenRect {
                origin_x: 0.0,
                origin_y: 1080.0,
                width: 2560.0,
                height: 1440.0,
            },
        ];

        for screen in layouts {
            for pos in [
                EmacsScreenPixelPoint { x: 0, y: 0 },
                EmacsScreenPixelPoint { x: 420, y: 310 },
                // Pointer outside the frame's own screen (e.g. dragged onto another screen)
                EmacsScreenPixelPoint { x: -50, y: 1200 },
            ] {
                let cg = cg_point_from_emacs_position(pos, screen, primary.height)
                    .expect("finite CG point");
                // Quartz CG global point <-> AppKit Cocoa point: y_cocoa = primary_h - y_cg
                let cocoa = CocoaScreenPoint {
                    x: cg.x,
                    y: primary.height - cg.y,
                };
                assert_eq!(
                    emacs_position_from_cocoa_pointer(cocoa, screen),
                    Some(pos),
                    "roundtrip failed for screen={screen:?} pos={pos:?} cg={cg:?}"
                );
            }
        }
    }

    #[test]
    fn non_finite_inputs_are_rejected_without_panicking() {
        let primary = primary_1080p();
        assert_eq!(
            emacs_position_from_cocoa_pointer(
                CocoaScreenPoint {
                    x: f64::NAN,
                    y: 100.0,
                },
                primary,
            ),
            None
        );
        assert_eq!(
            cg_point_from_emacs_position(
                EmacsScreenPixelPoint { x: 10, y: 20 },
                primary,
                f64::INFINITY,
            ),
            None
        );
    }
}
