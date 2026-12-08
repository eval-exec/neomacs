//! The logical display protocol's boundary to WebView2/DirectComposition pixels.
//!
//! `USE_RAW_PIXELS` makes controller bounds physical screen pixels; changing
//! `RasterizationScale` does not scale those bounds. DirectComposition offsets,
//! clips, and forwarded Win32 mouse points use that same physical space.
//!
//! Native contracts: [WebView2 bounds/rasterization scale] and
//! [DirectComposition coordinate space].
//! [WebView2 bounds/rasterization scale]: https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2controller3
//! [DirectComposition coordinate space]: https://learn.microsoft.com/en-us/windows/win32/directcomp/transforms

use neomacs_display_protocol::DeviceScale;

use crate::{ResolvedWebViewPlacement, WebContentPoint, WebContentSize};

/// The scale of the last native presentation, retained for resize and input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RawPixelScale(f32);

impl Default for RawPixelScale {
    fn default() -> Self {
        Self(1.0)
    }
}

impl From<DeviceScale> for RawPixelScale {
    fn from(scale: DeviceScale) -> Self {
        Self(scale.get())
    }
}

impl RawPixelScale {
    pub(super) fn get(self) -> f64 {
        f64::from(self.0)
    }

    fn coordinate(self, logical: f64) -> f64 {
        logical * self.get()
    }

    pub(super) fn model_size(self, size: WebContentSize) -> (i32, i32) {
        (
            raw_i32(self.coordinate(f64::from(size.width()))),
            raw_i32(self.coordinate(f64::from(size.height()))),
        )
    }

    pub(super) fn point(self, point: WebContentPoint) -> (i32, i32) {
        (
            raw_i32(self.coordinate(f64::from(point.x()))),
            raw_i32(self.coordinate(f64::from(point.y()))),
        )
    }
}

/// Already converted values for the native controller, visual, and clip.
pub(super) struct RawPixelPlacement {
    pub(super) scale: RawPixelScale,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) origin_x: f32,
    pub(super) origin_y: f32,
    pub(super) clip_left: f32,
    pub(super) clip_top: f32,
    pub(super) clip_right: f32,
    pub(super) clip_bottom: f32,
}

impl RawPixelPlacement {
    pub(super) fn new(placement: &ResolvedWebViewPlacement) -> Self {
        let scale = RawPixelScale::from(placement.device_scale());
        let content = placement.content_rect();
        let visible = placement.visible_rect();
        let offset = placement.content_offset();
        Self {
            scale,
            width: raw_i32(scale.coordinate(f64::from(content.width()))),
            height: raw_i32(scale.coordinate(f64::from(content.height()))),
            origin_x: scale.coordinate(f64::from(content.x())) as f32,
            origin_y: scale.coordinate(f64::from(content.y())) as f32,
            clip_left: scale.coordinate(f64::from(offset.x())) as f32,
            clip_top: scale.coordinate(f64::from(offset.y())) as f32,
            clip_right: scale.coordinate(f64::from(offset.x() + visible.width())) as f32,
            clip_bottom: scale.coordinate(f64::from(offset.y() + visible.height())) as f32,
        }
    }
}

fn raw_i32(value: f64) -> i32 {
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use neomacs_display_protocol::{DisplayWindowId, RootSurfaceRect, WebViewId};

    use super::*;
    use crate::WebViewOccurrenceId;

    fn placement(scale: f32) -> ResolvedWebViewPlacement {
        ResolvedWebViewPlacement::new(
            WebViewId::new(950),
            WebViewOccurrenceId::new(1),
            DisplayWindowId::new(7),
            RootSurfaceRect::new(343.0, 358.0, 297.0, 280.0).unwrap(),
            RootSurfaceRect::new(350.0, 369.0, 280.0, 250.0).unwrap(),
            DeviceScale::new(scale).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn windows_raw_pixel_placement_scales_bounds_origin_clip_resize_and_input_once() {
        // Microsoft documents Logical size * RasterizationScale = Raw Pixel size.
        // The expected physical geometry is independent of the implementation.
        let geometry = RawPixelPlacement::new(&placement(2.0));
        assert_eq!((geometry.width, geometry.height), (594, 560));
        assert_eq!((geometry.origin_x, geometry.origin_y), (686.0, 716.0));
        assert_eq!(
            (
                geometry.clip_left,
                geometry.clip_top,
                geometry.clip_right,
                geometry.clip_bottom,
            ),
            (14.0, 22.0, 574.0, 522.0)
        );
        assert_eq!(geometry.scale.get(), 2.0);
        assert_eq!(
            geometry
                .scale
                .model_size(WebContentSize::new(315, 287).unwrap()),
            (630, 574)
        );
        assert_eq!(
            geometry.scale.point(WebContentPoint::new(12.5, 8.0)),
            (25, 16)
        );
    }

    #[test]
    fn windows_raw_pixel_geometry_recomputes_fractional_and_returned_scales() {
        // Odd logical widths round only after conversion. Repeated/returned
        // scales start from the logical model, never prior physical bounds.
        for (scale, size, origin, clip, resized, point) in [
            (
                1.0,
                (297, 280),
                (343.0, 358.0),
                (7.0, 11.0, 287.0, 261.0),
                (315, 287),
                (13, 8),
            ),
            (
                1.5,
                (446, 420),
                (514.5, 537.0),
                (10.5, 16.5, 430.5, 391.5),
                (473, 431),
                (19, 12),
            ),
            (
                2.0,
                (594, 560),
                (686.0, 716.0),
                (14.0, 22.0, 574.0, 522.0),
                (630, 574),
                (25, 16),
            ),
            (
                2.0,
                (594, 560),
                (686.0, 716.0),
                (14.0, 22.0, 574.0, 522.0),
                (630, 574),
                (25, 16),
            ),
            (
                1.0,
                (297, 280),
                (343.0, 358.0),
                (7.0, 11.0, 287.0, 261.0),
                (315, 287),
                (13, 8),
            ),
        ] {
            let geometry = RawPixelPlacement::new(&placement(scale));
            assert_eq!((geometry.width, geometry.height), size);
            assert_eq!((geometry.origin_x, geometry.origin_y), origin);
            assert_eq!(
                (
                    geometry.clip_left,
                    geometry.clip_top,
                    geometry.clip_right,
                    geometry.clip_bottom,
                ),
                clip
            );
            assert_eq!(
                geometry
                    .scale
                    .model_size(WebContentSize::new(315, 287).unwrap()),
                resized
            );
            assert_eq!(geometry.scale.point(WebContentPoint::new(12.5, 8.0)), point);
        }
    }
}
