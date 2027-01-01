#[cfg(feature = "video")]
use neomacs_video::{VideoGeometry, VideoRotation};

#[cfg(feature = "video")]
use super::video_quad_vertices;

#[cfg(all(feature = "webview", target_os = "linux"))]
#[test]
fn inline_webview_preserves_content_crop_and_child_frame_offset() {
    use neomacs_display_protocol::{
        FrameSpace, GeometryPoint, LogicalPixels, Px, Rect, XwidgetLayoutAdvance,
        XwidgetPresentationGeometry,
    };

    let mut glyphs = neomacs_display_protocol::FrameGlyphBuffer::new();
    glyphs.set_draw_context(
        neomacs_display_protocol::DisplayWindowId::new(1),
        neomacs_display_protocol::GlyphRowRole::Text,
        Some(Rect::new(0.0, 0.0, 312.0, 120.0)),
    );
    let content = neomacs_display_protocol::XwidgetContentExtent::new(600.0, 40.0)
        .expect("valid xwidget content extent");
    let presentation = XwidgetPresentationGeometry::new(
        GeometryPoint::<FrameSpace, LogicalPixels>::from_px(8.0, 16.0).expect("valid origin"),
        content,
        XwidgetLayoutAdvance::new(Px(304.0)).expect("valid cropped advance"),
        None,
    );
    glyphs.add_xwidget(
        neomacs_display_protocol::XwidgetId::new(7),
        neomacs_display_protocol::WebViewId::new(91),
        presentation,
    );

    let quad = super::inline_webview_quad(&glyphs.glyphs[0], 100.0, 50.0)
        .expect("the visible xwidget produces a quad");

    assert_eq!(quad.id, neomacs_display_protocol::WebViewId::new(91));
    assert_eq!(
        quad.vertices.map(|vertex| vertex.position),
        [
            [108.0, 66.0],
            [412.0, 66.0],
            [412.0, 106.0],
            [108.0, 66.0],
            [412.0, 106.0],
            [108.0, 106.0],
        ]
    );
    assert_eq!(
        quad.vertices.map(|vertex| vertex.tex_coords),
        [
            [0.0, 0.0],
            [304.0 / 600.0, 0.0],
            [304.0 / 600.0, 1.0],
            [0.0, 0.0],
            [304.0 / 600.0, 1.0],
            [0.0, 1.0],
        ]
    );
}

#[test]
#[cfg(feature = "video")]
fn video_quad_uses_the_native_sampling_transform_instead_of_full_uvs() {
    let mut geometry = VideoGeometry::packed(4, 2);
    geometry.rotation = VideoRotation::Clockwise90;
    let vertices = video_quad_vertices(
        3.0,
        5.0,
        20.0,
        10.0,
        geometry
            .sampling_transform()
            .coordinates_for_destination_rect(0.0, 1.0, 0.25, 0.75),
        0.5,
    );

    assert_eq!(
        vertices.map(|vertex| vertex.tex_coords),
        [
            [0.25, 1.0],
            [0.25, 0.0],
            [0.75, 0.0],
            [0.25, 1.0],
            [0.75, 0.0],
            [0.75, 1.0],
        ]
    );
    assert!(vertices.iter().all(|vertex| vertex.color[3] == 0.5));
}

#[test]
fn native_inline_image_draw_uses_one_device_pixel_per_texel() {
    use neomacs_display_protocol::{
        DeviceScale, ImageLayoutExtent, ImageRasterExtent, ImageSourceRect, Rect,
    };

    let rect = Rect::new(21.0, 33.0, 58.0, 19.0);
    let layout = Some(ImageLayoutExtent::new(58, 19));
    let raster = ImageRasterExtent::new(87, 29);
    let scale = DeviceScale::new(1.5).unwrap();
    let draw = super::inline_image_rect(rect, ImageSourceRect::FULL, layout, raster, scale);
    assert_eq!(
        [draw.x, draw.y, draw.width, draw.height].map(|value| value * scale.get()),
        [32.0, 50.0, 87.0, 29.0],
    );

    let cropped = ImageSourceRect::new(0.0, 0.0, 0.5, 1.0).unwrap();
    let scaled = Rect::new(21.0, 33.0, 116.0, 38.0);
    for (rect, source, layout, raster) in [
        (rect, cropped, layout, raster),
        (scaled, ImageSourceRect::FULL, layout, raster),
        (rect, ImageSourceRect::FULL, None, raster),
        (
            rect,
            ImageSourceRect::FULL,
            layout,
            ImageRasterExtent::new(58, 19),
        ),
    ] {
        assert_eq!(
            super::inline_image_rect(rect, source, layout, raster, scale),
            rect
        );
    }
}

#[test]
fn bordered_fractional_image_replay_snaps_to_device_texels_across_scales() {
    use neomacs_display_protocol::{
        DeviceScale, ImageLayoutExtent, ImageMargins, ImageRealization, ImageSourceRect, Rect,
    };

    for scale_f in [1.0_f32, 1.25, 1.5, 2.0, 2.5] {
        let scale = DeviceScale::new(scale_f).unwrap();
        let per_edge = 1.0 / scale_f;
        let margins = ImageMargins::asymmetric(per_edge, per_edge, per_edge, per_edge);
        // Include power-of-2 16x16 where ((16.0 + per_edge) + per_edge) - per_edge - per_edge
        // drifts by 1 ULP in f32 at 1.25x and 1.5x scales.
        for (w, h) in [(67u32, 19u32), (16, 16)] {
            let layout = ImageLayoutExtent::new(w, h);
            let raster = ImageRealization::new(1.0, scale_f).raster_extent(layout);
            let slot_w = (w as f32 + per_edge) + per_edge;
            let slot_h = (h as f32 + per_edge) + per_edge;
            let replayed = Rect::new(
                10.0 + margins.left(),
                12.0 + margins.top(),
                slot_w - margins.left() - margins.right(),
                slot_h - margins.top() - margins.bottom(),
            );
            let draw = super::inline_image_rect(
                replayed,
                ImageSourceRect::FULL,
                Some(layout),
                raster,
                scale,
            );
            assert!(
                (draw.width * scale_f - raster.width() as f32).abs() < 1.0e-4,
                "scale={scale_f} size={w}x{h} draw={draw:?} raster={raster:?}"
            );
            assert!(
                (draw.height * scale_f - raster.height() as f32).abs() < 1.0e-4,
                "scale={scale_f} size={w}x{h} draw={draw:?} raster={raster:?}"
            );
        }
    }
}

#[test]
#[cfg(feature = "video")]
fn fitted_video_centers_the_display_aspect_ratio_in_each_window() {
    use neomacs_display_protocol::Rect;
    let video = VideoGeometry::packed(1440, 900);
    assert_eq!(
        super::fit_video_rect(Rect::new(10.0, 20.0, 640.0, 600.0), video),
        Rect::new(10.0, 120.0, 640.0, 400.0)
    );
    assert_eq!(
        super::fit_video_rect(Rect::new(10.0, 20.0, 960.0, 400.0), video),
        Rect::new(170.0, 20.0, 640.0, 400.0)
    );
}
