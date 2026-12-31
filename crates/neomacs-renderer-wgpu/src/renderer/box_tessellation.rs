//! Shared box-span tessellation for top-level and child-frame render paths.
//!
//! Layout owns box-run topology.  This module is the single renderer seam that
//! turns that topology into sharp/3D/rounded geometry, so child frames cannot
//! drift from the primary frame when a new edge policy is added.

use neomacs_display_protocol::face::{BoxType, BoxVerticalEdges, Face};
use neomacs_display_protocol::types::{Color, Rect};
use neomacs_display_protocol::{DeviceScale, GnuPixelUnit};

use super::super::vertex::{RectVertex, RoundedRectVertex};
use super::WgpuRenderer;
use super::frame_pass::{BoxPaintPolicy, BoxSpan};

fn offset_clip(clip: Option<Rect>, offset_x: f32, offset_y: f32) -> Option<Rect> {
    clip.map(|clip| Rect {
        x: clip.x + offset_x,
        y: clip.y + offset_y,
        width: clip.width,
        height: clip.height,
    })
}

fn sharp_edge_colors(face: &Face, box_color: Color) -> (Color, Color) {
    let light = Color {
        r: (box_color.r * 1.4).min(1.0),
        g: (box_color.g * 1.4).min(1.0),
        b: (box_color.b * 1.4).min(1.0),
        a: box_color.a,
    };
    let dark = Color {
        r: box_color.r * 0.6,
        g: box_color.g * 0.6,
        b: box_color.b * 0.6,
        a: box_color.a,
    };
    match face.box_type {
        BoxType::Raised3D => (light, dark),
        BoxType::Sunken3D => (dark, light),
        _ => (box_color, box_color),
    }
}

/// How far to the right of its cell the text of a glyph starts.
///
/// GNU `x_draw_glyph_string_foreground` and its counterparts: "If first glyph
/// of S has a left box line, start drawing the text of S to the right of that
/// box line." Layout made the cell wider by the same amount, so this reads the
/// face the glyph was laid out in, not a mouse face painted over it.
pub(super) fn boxed_text_inset(
    layout_face: Option<&Face>,
    edges: BoxVerticalEdges,
    device_scale: DeviceScale,
) -> f32 {
    layout_face
        .filter(|face| edges.owns_left() && face.box_type != BoxType::None)
        .map_or(0.0, |face| {
            face.box_line_width
                .logical_geometry(GnuPixelUnit::on_host(device_scale))
                .content_inset(edges)
        })
}

impl WgpuRenderer {
    pub(super) fn append_required_box_background_fill_geometry(
        &self,
        vertices: &mut Vec<RectVertex>,
        span: &BoxSpan,
        offset_x: f32,
        offset_y: f32,
    ) {
        if !span.requires_background_fill || span.policy != BoxPaintPolicy::Sharp {
            return;
        }
        let Some(background) = span.bg.as_ref() else {
            return;
        };
        let start = vertices.len();
        self.add_rect(
            vertices,
            span.x + offset_x,
            span.y + offset_y,
            span.width,
            span.height,
            background,
        );
        super::pointer_override::clip_new_rect_vertices(
            vertices,
            start,
            offset_clip(span.clip, offset_x, offset_y).as_ref(),
        );
    }

    pub(super) fn append_rounded_box_fill_geometry(
        &self,
        vertices: &mut Vec<RoundedRectVertex>,
        span: &BoxSpan,
        face: &Face,
        offset_x: f32,
        offset_y: f32,
    ) {
        let Some(background) = span.bg.as_ref() else {
            return;
        };
        if face.box_corner_radius <= 0 {
            return;
        }
        let start = vertices.len();
        let radius = (face.box_corner_radius as f32)
            .min(span.height * 0.45)
            .min(span.width * 0.45);
        self.add_rounded_rect_with_box_vertical_edges(
            vertices,
            span.x + offset_x,
            span.y + offset_y,
            span.width,
            span.height,
            span.height.max(span.width),
            radius,
            background,
            span.box_vertical_edges,
        );
        super::pointer_override::clip_new_rounded_vertices(
            vertices,
            start,
            offset_clip(span.clip, offset_x, offset_y).as_ref(),
        );
    }

    /// Append one span's border and report whether it is animated.
    pub(super) fn append_box_border_geometry(
        &self,
        sharp: &mut Vec<RectVertex>,
        rounded: &mut Vec<RoundedRectVertex>,
        span: &BoxSpan,
        face: &Face,
        device_scale: DeviceScale,
        offset_x: f32,
        offset_y: f32,
    ) -> bool {
        let box_color = *face.box_color.as_ref().unwrap_or(&face.foreground);
        let geometry = face
            .box_line_width
            .logical_geometry(GnuPixelUnit::on_host(device_scale));
        let horizontal_border = geometry.horizontal_paint_thickness().get();
        let vertical_border = geometry.vertical_paint_thickness().get();
        let clip = offset_clip(span.clip, offset_x, offset_y);
        let x = span.x + offset_x;
        let y = span.y + offset_y;

        if face.box_corner_radius > 0 {
            let start = rounded.len();
            let radius = (face.box_corner_radius as f32)
                .min(span.height * 0.45)
                .min(span.width * 0.45);
            let color2 = face.box_color2.as_ref().unwrap_or(&box_color);
            self.add_rounded_rect_styled_with_box_vertical_edges(
                rounded,
                x,
                y,
                span.width,
                span.height,
                horizontal_border.max(vertical_border),
                radius,
                &box_color,
                face.box_border_style.gnu_code(),
                face.box_border_speed,
                color2,
                span.box_vertical_edges,
            );
            super::pointer_override::clip_new_rounded_vertices(rounded, start, clip.as_ref());
            return face.box_border_style.is_fancy();
        }

        let start = sharp.len();
        let (top_left, bottom_right) = sharp_edge_colors(face, box_color);
        if horizontal_border > 0.0 {
            self.add_rect(sharp, x, y, span.width, horizontal_border, &top_left);
            self.add_rect(
                sharp,
                x,
                y + span.height - horizontal_border,
                span.width,
                horizontal_border,
                &bottom_right,
            );
        }
        if vertical_border > 0.0 {
            if span.box_vertical_edges.owns_left() {
                self.add_rect(sharp, x, y, vertical_border, span.height, &top_left);
            }
            if span.box_vertical_edges.owns_right() {
                self.add_rect(
                    sharp,
                    x + span.width - vertical_border,
                    y,
                    vertical_border,
                    span.height,
                    &bottom_right,
                );
            }
        }
        super::pointer_override::clip_new_rect_vertices(sharp, start, clip.as_ref());
        false
    }
}

#[cfg(test)]
#[path = "box_tessellation/tests/box_tessellation_test.rs"]
mod tests;
