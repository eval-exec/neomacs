//! Child-frame content rendering core.
//!
//! `render_frame_content()` renders ALL glyph types from a `FrameGlyphBuffer`
//! into an existing surface. Used by child frame rendering for full parity with
//! the main frame's glyph handling.
//!
//! Handles: Char (with overstrike, composed, decorations), Stretch (with stipple),
//! Background, Border, Cursor (all styles with animation), ScrollBar (with rounded
//! thumbs), Image, Video, WebKit.

use super::super::glyph_atlas::{
    AnyAtlasEntry, ComposedGlyphKey, GlyphKey, SubpixelRequest, WgpuGlyphAtlas,
};
use super::super::vertex::{CoverageGlyphVertex, GlyphVertex, RectVertex, RoundedRectVertex};
use super::GlyphRenderStats;
use super::WgpuRenderer;
use super::cursor_presentation::{
    CursorColorPolicy, CursorShape, FilledBoxPresentation, PresentedCursorPaint,
    ResolvedCursorPaint,
};
use super::frame_pass::{BoxSpan, collect_frame_box_spans};
use super::glyphs::{
    build_coverage_vertices, coverage_background_color, coverage_foreground_color,
};
#[cfg(all(feature = "webview", target_os = "linux"))]
use super::layer_media::inline_webview_quad;
use super::layer_media::{
    MediaQuad, clipped_media_rect, inline_image_rect, textured_quad_vertices_uv,
};
use cosmic_text::SubpixelBin;
use neomacs_display_protocol::DeviceScale;
use neomacs_display_protocol::face::{Face, FaceAttributes, UnderlineStyle};
use neomacs_display_protocol::frame_glyphs::{
    CursorStyle, FrameGlyph, FrameGlyphBuffer, MaterializedFaceData,
};
use neomacs_display_protocol::types::FaceId;
use neomacs_display_protocol::types::Rect;
use neomacs_display_protocol::types::{AnimatedCursor, Color};
use std::collections::HashSet;

/// Snap a glyph origin's physical-pixel position to the nearest whole pixel with
/// no subpixel bin, matching GNU Emacs's whole-pixel glyph placement.
///
/// The atlas cache key includes the subpixel bins (`GlyphKey::x_bin`/`y_bin`).
/// Deriving them from the fractional origin (via `SubpixelBin::new`) made the key
/// depend on subpixel position: a monospace grid has fractional advances, so the
/// bin varied per column, and every fractional scroll offset produced a fresh
/// vertical bin -- turning each glyph into up to 16 position variants and
/// re-rasterizing ~173 glyphs (with as many GPU texture uploads) *per frame*
/// during scrolling, at ~25% of total CPU. Forcing the bins to `Zero` collapses
/// the key to `(char, face, size, font)` so each glyph rasterizes once and later
/// frames are pure cache hits. The vertex is placed at the returned integer
/// origin, so bitmap and placement stay consistent.
pub(super) fn snap_glyph_origin(phys_x: f32, phys_y: f32) -> (i32, i32, SubpixelBin, SubpixelBin) {
    (
        phys_x.round() as i32,
        phys_y.round() as i32,
        SubpixelBin::Zero,
        SubpixelBin::Zero,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DecorationRect {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) color: Color,
}

pub(super) fn stretch_decoration_rects(
    face: &Face,
    x: f32,
    y: f32,
    width: f32,
) -> Vec<DecorationRect> {
    let mut rects = Vec::new();
    let fg = face.foreground;
    let baseline = y + face.font_ascent as f32;
    let underline = face.underline_placement.resolve(
        y,
        (face.font_ascent + face.font_descent).max(1) as f32,
        baseline,
        face.underline_thickness as f32,
    );
    let thickness = underline.thickness;
    let underline_color = face.underline_color.unwrap_or(fg);
    let mut push = |x, y, width, height, color| {
        rects.push(DecorationRect {
            x,
            y,
            width,
            height,
            color,
        });
    };
    if face.attributes.contains(FaceAttributes::UNDERLINE) {
        let underline_y = underline.top_y;
        match face.underline_style {
            UnderlineStyle::Line => push(x, underline_y, width, thickness, underline_color),
            UnderlineStyle::Double => {
                push(x, underline_y, width, thickness, underline_color);
                push(
                    x,
                    underline_y + thickness + 1.0,
                    width,
                    thickness,
                    underline_color,
                );
            }
            UnderlineStyle::Wave => {
                let mut cx = x;
                while cx < x + width {
                    let segment = 1.0_f32.min(x + width - cx);
                    let phase = (cx - x) * std::f32::consts::TAU / 8.0;
                    push(
                        cx,
                        underline_y + phase.sin() * 2.0,
                        segment,
                        thickness,
                        underline_color,
                    );
                    cx += 1.0;
                }
            }
            UnderlineStyle::Dotted => {
                let mut cx = x;
                while cx < x + width {
                    let segment = thickness.min(x + width - cx);
                    push(cx, underline_y, segment, thickness, underline_color);
                    cx += thickness + 2.0;
                }
            }
            UnderlineStyle::Dashed => {
                let mut cx = x;
                while cx < x + width {
                    let segment = 4.0_f32.min(x + width - cx);
                    push(cx, underline_y, segment, thickness, underline_color);
                    cx += 7.0;
                }
            }
            UnderlineStyle::None => {}
        }
    }
    if face.attributes.contains(FaceAttributes::OVERLINE) {
        push(x, y, width, thickness, face.overline_color.unwrap_or(fg));
    }
    if face.attributes.contains(FaceAttributes::STRIKE_THROUGH) {
        push(
            x,
            baseline - face.font_ascent as f32 / 3.0,
            width,
            thickness,
            face.strike_through_color.unwrap_or(fg),
        );
    }
    rects
}

impl WgpuRenderer {
    /// Render all glyphs from a `FrameGlyphBuffer` with coordinate offset.
    ///
    /// This is the child-frame content rendering core. It handles
    /// every glyph type with the same fidelity as the main frame renderer
    /// (minus visual effects which are main-frame-only).
    ///
    /// Uses `LoadOp::Load` to composite on top of existing content.
    /// Everything is rendered in a single encoder + single `queue.submit()`.
    pub fn render_frame_content(
        &mut self,
        view: &wgpu::TextureView,
        frame: &FrameGlyphBuffer,
        glyph_atlas: &mut WgpuGlyphAtlas,
        surface_width: u32,
        surface_height: u32,
        offset_x: f32,
        offset_y: f32,
        cursor_visible: bool,
        animated_cursor: Option<AnimatedCursor>,
        clip_corner_radius: f32,
        pointer_selection: Option<neomacs_display_protocol::PointerAppearanceSelection>,
        scissor: Option<(u32, u32, u32, u32)>,
        content_alpha: f32,
        content_scale: f32,
        content_pivot: [f32; 2],
    ) {
        let Ok(draw) = self.parameters_for(
            [
                surface_width as f32 / self.scale_factor,
                surface_height as f32 / self.scale_factor,
            ],
            0.0,
            content_alpha,
            content_scale,
            content_pivot,
        ) else {
            return;
        };
        self.arenas.glyph.begin_frame();
        self.arenas.coverage.begin_frame();

        tracing::debug!(
            "render_frame_content: frame={}x{} offset=({:.1},{:.1}) {} glyphs",
            frame.width,
            frame.height,
            offset_x,
            offset_y,
            frame.glyphs.len(),
        );
        let pointer_override =
            super::pointer_override::PointerOverrideResolver::new(frame, pointer_selection);

        let mut stats = GlyphRenderStats::new();
        stats.total_frame_glyphs = frame.glyphs.len();
        let mut seen_single_keys: HashSet<GlyphKey> = HashSet::new();
        let mut seen_composed_keys: HashSet<ComposedGlyphKey> = HashSet::new();
        let faces = &frame.faces;
        let device_scale = DeviceScale::new(self.scale_factor)
            .expect("renderer scale factor is validated by its native-surface adapter");

        // --- Box span merging (for proper border rendering) ---
        let box_spans = self.merge_box_spans(frame, &pointer_override);

        // --- Collect vertices by category for correct z-ordering ---
        //
        // Rendering order:
        //   1. Backgrounds (window bg, stretches, char bg)
        //   2. Box borders (sharp and rounded)
        //   3. Text (mask glyphs, color glyphs, composed)
        //   4. Decorations (underline, overline, strikethrough)
        //   5. Inline media (images, videos, webkit)
        //   6. Cursors, borders, scroll bars (on top)
        let mut bg_vertices: Vec<RectVertex> = Vec::new();
        let mut stipple_vertices: Vec<RectVertex> = Vec::new();
        let mut cursor_bg_vertices: Vec<RectVertex> = Vec::new();
        let mut cursor_vertices: Vec<RectVertex> = Vec::new();
        let mut cursor_inverse_video = None;
        let mut behind_text_backdrop = super::frame_pass::BehindTextBackdrop::default();
        let mut fringe_vertices: Vec<RectVertex> = Vec::new();
        let mut scroll_bar_thumbs: Vec<(f32, f32, f32, f32, f32, Color)> = Vec::new();

        // --- Step 1: Collect backgrounds ---
        for (glyph_index, glyph) in frame.glyphs.iter().enumerate() {
            match glyph {
                FrameGlyph::Background { bounds, color } => {
                    self.add_rect(
                        &mut bg_vertices,
                        bounds.x + offset_x,
                        bounds.y + offset_y,
                        bounds.width,
                        bounds.height,
                        color,
                    );
                }
                FrameGlyph::Stretch {
                    x,
                    y,
                    width,
                    height,
                    bg: _,
                    face_id,
                    row_role,
                    clip_rect,
                    ..
                } => {
                    for paint in pointer_override.face_paints(
                        glyph_index,
                        *face_id,
                        Rect::new(*x, *y, *width, *height),
                        clip_rect.as_ref(),
                    ) {
                        let face_id = paint.face_id();
                        let bg = frame.resolved_face(face_id).bg;
                        let effective_clip = paint.clip();
                        if Self::paint_has_rounded_box_span(
                            *x,
                            *y,
                            *width,
                            *height,
                            face_id,
                            effective_clip.as_ref(),
                            *row_role,
                            &box_spans,
                            faces,
                        ) {
                            continue;
                        }
                        self.add_face_paint_background(
                            &mut bg_vertices,
                            frame.faces.get(&face_id),
                            &bg,
                            paint,
                            offset_x,
                            offset_y,
                        );
                        // Draw the face's own `:stipple` over the stretch
                        // background (GNU `stippled_p`), mirroring the Char arm
                        // below. A run of stipple-faced whitespace (indent-bars /
                        // highlight-indent-guides) may be a Stretch. `face.stipple`
                        // is the single source of truth for stipples.
                        if let Some(pat) =
                            frame.faces.get(&face_id).and_then(|f| f.stipple.as_deref())
                        {
                            let fg = frame.resolved_face(face_id).fg;
                            self.add_stipple_paint(
                                &mut stipple_vertices,
                                &fg,
                                pat,
                                paint,
                                offset_x,
                                offset_y,
                            );
                        }
                    }
                }
                FrameGlyph::Char {
                    x,
                    y,
                    width,
                    height,
                    face_id,
                    row_role,
                    clip_rect,
                    ..
                } => {
                    // Per-glyph background was inlined as `Some(face.background)`;
                    // resolve it from the face table for the same value.
                    for paint in pointer_override.face_paints(
                        glyph_index,
                        *face_id,
                        Rect::new(*x, *y, *width, *height),
                        clip_rect.as_ref(),
                    ) {
                        let face_id = paint.face_id();
                        let bg_color = frame.resolved_face(face_id).bg;
                        let effective_clip = paint.clip();
                        if Self::paint_has_rounded_box_span(
                            *x,
                            *y,
                            *width,
                            *height,
                            face_id,
                            effective_clip.as_ref(),
                            *row_role,
                            &box_spans,
                            faces,
                        ) {
                            continue;
                        }
                        self.add_face_paint_background(
                            &mut bg_vertices,
                            frame.faces.get(&face_id),
                            &bg_color,
                            paint,
                            offset_x,
                            offset_y,
                        );
                        // Stipple pattern behind the glyph. GNU sets
                        // `s->stippled_p = face->stipple != 0` for text glyph
                        // strings (xterm.c) and fills the background rect with
                        // the tiled bitmap in the face foreground (0-bits leave
                        // the solid bg painted above). Key it off the face so a
                        // `:stipple` face (e.g. indent-bars) paints on ordinary
                        // buffer-text glyphs.
                        if let Some(pat) =
                            frame.faces.get(&face_id).and_then(|f| f.stipple.as_deref())
                        {
                            let fg = frame.resolved_face(face_id).fg;
                            self.add_stipple_paint(
                                &mut stipple_vertices,
                                &fg,
                                pat,
                                paint,
                                offset_x,
                                offset_y,
                            );
                        }
                    }
                }
                _ => {}
            }
        }

        // --- Collect fringe bitmaps (own step: own fringe column, no overlap
        // with text): a row's bitmap in its face's colours, overlay arrows as
        // set bits only. ---
        for glyph in &frame.glyphs {
            if let FrameGlyph::FringeBitmap {
                x,
                y,
                width,
                height,
                clip_rect,
                bitmap_index,
                face_id,
                side,
                kind,
                ..
            } = glyph
            {
                let Some(bitmap) = frame.fringe_bitmaps.get(bitmap_index) else {
                    continue;
                };
                let face = frame.resolved_face(*face_id);
                self.render_fringe_bitmap(
                    &mut fringe_vertices,
                    super::fringe_paint::fringe_place(
                        *x,
                        *y,
                        *width,
                        *height,
                        *clip_rect,
                        (offset_x, offset_y),
                        bitmap,
                        *side,
                        *kind,
                    ),
                    face.fg,
                    face.bg,
                );
            }
        }

        // --- Collect cursors, borders, scroll bars ---
        for glyph in &frame.glyphs {
            match glyph {
                FrameGlyph::Border {
                    x,
                    y,
                    width,
                    height,
                    color,
                    ..
                } => {
                    self.add_rect(
                        &mut cursor_vertices,
                        *x + offset_x,
                        *y + offset_y,
                        *width,
                        *height,
                        color,
                    );
                }
                FrameGlyph::ScrollBar {
                    window_id: _,
                    row_role: _,
                    clip_rect: _,
                    horizontal,
                    x,
                    y,
                    width,
                    height,
                    position: _,
                    portion: _,
                    whole: _,
                    thumb_start,
                    thumb_size,
                    track_color,
                    thumb_color,
                } => {
                    // The glyph rect keeps the full allocated band for layout
                    // and hit testing; GNU paints a narrower trough/slider
                    // centered inside it, so paint only the visible band.
                    let (band_offset, band_thickness) =
                        super::layer_chrome::scroll_bar_visible_band(
                            if *horizontal { *height } else { *width },
                            self.effects.scroll_bar.width,
                        );
                    let (track_x, track_y, track_w, track_h) = if *horizontal {
                        (
                            *x + offset_x,
                            *y + offset_y + band_offset,
                            *width,
                            band_thickness,
                        )
                    } else {
                        (
                            *x + offset_x + band_offset,
                            *y + offset_y,
                            band_thickness,
                            *height,
                        )
                    };
                    self.add_rect(
                        &mut cursor_vertices,
                        track_x,
                        track_y,
                        track_w,
                        track_h,
                        track_color,
                    );
                    // Thumb (rounded) inside the visible trough.
                    let (tx, ty, tw, th) = if *horizontal {
                        (*x + offset_x + *thumb_start, track_y, *thumb_size, track_h)
                    } else {
                        (track_x, *y + offset_y + *thumb_start, track_w, *thumb_size)
                    };
                    let radius = tw.min(th) * self.effects.scroll_bar.thumb_radius;
                    scroll_bar_thumbs.push((tx, ty, tw, th, radius, *thumb_color));
                }
                _ => {}
            }
        }

        let animated_cursor_with_offset = animated_cursor.map(|animated| AnimatedCursor {
            x: animated.x + offset_x,
            y: animated.y + offset_y,
            corners: animated
                .corners
                .map(|corners| corners.map(|(x, y)| (x + offset_x, y + offset_y))),
            ..animated
        });

        // One entry per window (selected window's entry is `active`); draw each.
        for cursor in &frame.window_cursors {
            if !cursor_visible && !cursor.style.is_hollow() {
                continue;
            }

            let (target_x, target_y, target_width, target_height) =
                frame.resolved_cursor_rect(cursor);
            let destination = Rect::new(
                target_x + offset_x,
                target_y + offset_y,
                target_width,
                target_height,
            );
            let (gx, gy, gw, gh) = if !cursor.style.is_hollow() {
                if let Some(ref ac) = animated_cursor_with_offset {
                    if ac.window_id == cursor.window_id {
                        (ac.x, ac.y, ac.width, ac.height)
                    } else {
                        (
                            destination.x,
                            destination.y,
                            destination.width,
                            destination.height,
                        )
                    }
                } else {
                    (
                        destination.x,
                        destination.y,
                        destination.width,
                        destination.height,
                    )
                }
            } else {
                (
                    destination.x,
                    destination.y,
                    destination.width,
                    destination.height,
                )
            };

            let clip_rect =
                Self::cursor_text_body_clip(frame, cursor.clip_window_id(), offset_x, offset_y);
            match cursor.style {
                CursorStyle::FilledBox => {
                    let paint = PresentedCursorPaint::resolve(
                        ResolvedCursorPaint::new(cursor.color, cursor.cursor_fg),
                        CursorColorPolicy::Inherit,
                        self.frame_sample.presentation_time(),
                    );
                    let presentation = FilledBoxPresentation::resolve(
                        cursor.window_id,
                        cursor.slot_id,
                        destination,
                        animated_cursor_with_offset.as_ref(),
                        paint,
                    );
                    match presentation {
                        FilledBoxPresentation::Settled { rect, .. } => self.add_rect_clipped(
                            &mut cursor_bg_vertices,
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                            clip_rect,
                            &paint.body_background,
                        ),
                        FilledBoxPresentation::InFlight { shape, .. } => match shape {
                            CursorShape::Rect(rect) => {
                                if let Some((cx, cy, cw, ch)) = Self::clip_rect_to_bounds(
                                    rect.x,
                                    rect.y,
                                    rect.width,
                                    rect.height,
                                    clip_rect,
                                ) {
                                    behind_text_backdrop.push_rect(Rect::new(cx, cy, cw, ch));
                                }
                                self.add_rect_clipped(
                                    &mut cursor_bg_vertices,
                                    rect.x,
                                    rect.y,
                                    rect.width,
                                    rect.height,
                                    clip_rect,
                                    &paint.body_background,
                                );
                            }
                            CursorShape::Quad(corners) => {
                                if let Some(clamped) =
                                    Self::clip_quad_to_bounds(&corners, clip_rect)
                                {
                                    behind_text_backdrop.push_quad(&clamped);
                                }
                                self.add_quad_clipped(
                                    &mut cursor_bg_vertices,
                                    &corners,
                                    clip_rect,
                                    &paint.body_background,
                                );
                            }
                        },
                    }
                    if cursor.active {
                        cursor_inverse_video = presentation.inverse_video();
                    }
                }
                CursorStyle::Bar(bar_w) => {
                    let bar_w = CursorStyle::bar_paint_width(bar_w, gw);
                    self.add_rect_clipped(
                        &mut cursor_vertices,
                        gx,
                        gy,
                        bar_w,
                        gh,
                        clip_rect,
                        &cursor.color,
                    );
                }
                CursorStyle::Hbar(hbar_h) => {
                    self.add_rect_clipped(
                        &mut cursor_vertices,
                        gx,
                        gy + gh - hbar_h,
                        CursorStyle::hbar_paint_width(gw),
                        hbar_h,
                        clip_rect,
                        &cursor.color,
                    );
                }
                CursorStyle::Hollow => {
                    self.add_rect_clipped(
                        &mut cursor_vertices,
                        gx,
                        gy,
                        gw,
                        1.0,
                        clip_rect,
                        &cursor.color,
                    );
                    self.add_rect_clipped(
                        &mut cursor_vertices,
                        gx,
                        gy + gh - 1.0,
                        gw,
                        1.0,
                        clip_rect,
                        &cursor.color,
                    );
                    self.add_rect_clipped(
                        &mut cursor_vertices,
                        gx,
                        gy,
                        1.0,
                        gh,
                        clip_rect,
                        &cursor.color,
                    );
                    self.add_rect_clipped(
                        &mut cursor_vertices,
                        gx + gw - 1.0,
                        gy,
                        1.0,
                        gh,
                        clip_rect,
                        &cursor.color,
                    );
                }
            }
        }

        // --- Step 2: Collect text glyphs (with overstrike and composed) ---
        let mut mask_data: Vec<(AnyAtlasEntry, [CoverageGlyphVertex; 6])> = Vec::new();
        let mut transparent_mask_data: Vec<(AnyAtlasEntry, [CoverageGlyphVertex; 6])> = Vec::new();
        let mut subpixel_data: Vec<(AnyAtlasEntry, [CoverageGlyphVertex; 6])> = Vec::new();
        let mut color_data: Vec<(AnyAtlasEntry, [GlyphVertex; 6])> = Vec::new();
        let enable_subpixel = glyph_atlas.subpixel_enabled() && frame.background_alpha == 1.0;

        let mut text_face_cache: Option<(FaceId, MaterializedFaceData)> = None;
        for (glyph_index, glyph) in frame.glyphs.iter().enumerate() {
            if let FrameGlyph::Char {
                char: ch,
                composed,
                x,
                y,
                baseline,
                width,
                height,
                ascent: _,
                face_id,
                clip_rect,
                box_vertical_edges,
                ..
            } = glyph
            {
                let text_x = *x
                    + super::box_tessellation::boxed_text_inset(
                        faces.get(face_id),
                        *box_vertical_edges,
                        device_scale,
                    );
                // Resolve the face-derived attributes (fg/bg/font_size/overstrike)
                // that used to be inlined on the glyph. A one-entry cache reuses
                // the resolve across runs of glyphs sharing a face.
                for paint in pointer_override.face_paints(
                    glyph_index,
                    *face_id,
                    Rect::new(*x, *y, *width, *height),
                    clip_rect.as_ref(),
                ) {
                    let face_id = paint.face_id();
                    let rf = match text_face_cache {
                        Some((id, ref data)) if id == face_id => *data,
                        _ => {
                            let data = frame.resolved_face(face_id);
                            text_face_cache = Some((face_id, data));
                            data
                        }
                    };
                    let fg = &rf.fg;
                    let bg: Option<Color> = (rf.bg.a > 0.0).then_some(rf.bg);
                    let font_size = rf.font_size;
                    let overstrike = rf.overstrike;

                    let face = faces.get(&face_id);

                    // Snap glyph origins to integer physical pixels (see
                    // `snap_glyph_origin`): the atlas cache key must be independent
                    // of subpixel position or each glyph re-rasterizes per column and
                    // per fractional scroll offset.
                    let sf = self.scale_factor;
                    let phys_x = (text_x + offset_x) * sf;
                    let baseline_y = *baseline + offset_y;
                    let phys_y = baseline_y * sf;
                    let (x_int, y_int, x_bin, y_bin) = snap_glyph_origin(phys_x, phys_y);
                    let font_identity = glyph_atlas.glyph_font_identity_for_char(face, *ch);

                    let is_cursor_inverse_video = cursor_visible
                        && cursor_inverse_video.is_some_and(|inverse| {
                            glyph.slot_id().is_some_and(|slot| slot == inverse.slot_id)
                        });
                    let over_behind_text_backdrop = !is_cursor_inverse_video
                        && behind_text_backdrop.intersects_glyph_cell(Rect::new(
                            *x + offset_x,
                            *y + offset_y,
                            *width,
                            *height,
                        ));

                    let subpixel_request = if enable_subpixel && !over_behind_text_backdrop {
                        SubpixelRequest::Enabled
                    } else {
                        SubpixelRequest::Disabled
                    };
                    let handles = if let Some(text) = composed {
                        stats.text_glyphs += 1;
                        stats.composed_glyphs += 1;
                        seen_composed_keys.insert(ComposedGlyphKey {
                            text: text.clone(),
                            face_id,
                            font_size_bits: font_size.to_bits(),
                            font_identity,
                            glyph_stream_identity: glyph_atlas
                                .glyph_stream_identity_for_composed(face, text),
                            x_bin,
                            y_bin,
                        });
                        glyph_atlas
                            .get_or_create_composed_atlas(
                                &self.device,
                                &self.queue,
                                text,
                                face_id,
                                font_size.to_bits(),
                                face,
                                x_bin,
                                y_bin,
                                subpixel_request,
                            )
                            .unwrap_or_default()
                    } else {
                        stats.text_glyphs += 1;
                        let key = GlyphKey {
                            charcode: *ch as u32,
                            face_id,
                            font_size_bits: font_size.to_bits(),
                            font_identity,
                            x_bin,
                            y_bin,
                        };
                        seen_single_keys.insert(key.clone());
                        glyph_atlas
                            .get_or_create_atlas(
                                &self.device,
                                &self.queue,
                                &key,
                                face,
                                subpixel_request,
                            )
                            .into_iter()
                            .collect()
                    };

                    for handle in handles {
                        let entry = handle.entry;
                        let metrics = entry.metrics();
                        let uv = entry.uv();
                        let content_rect = entry.rect();
                        let base_u_min = uv.min()[0];
                        let base_u_max = uv.max()[0];
                        let base_v_min = uv.min()[1];
                        let base_v_max = uv.max()[1];
                        let base_glyph_x = (x_int as f32 + metrics.bearing_x) / sf;
                        let base_glyph_y = (y_int as f32 - metrics.bearing_y) / sf;
                        let base_glyph_w = content_rect.width() as f32 / sf;
                        let base_glyph_h = content_rect.height() as f32 / sf;
                        let effective_clip = paint.clip().map(|clip| Rect {
                            x: clip.x + offset_x,
                            y: clip.y + offset_y,
                            width: clip.width,
                            height: clip.height,
                        });
                        let Some(clipped) = clipped_media_rect(
                            base_glyph_x,
                            base_glyph_y,
                            base_glyph_w,
                            base_glyph_h,
                            effective_clip.as_ref(),
                        ) else {
                            continue;
                        };
                        let glyph_x = clipped.draw_x;
                        let glyph_y = clipped.draw_y;
                        let glyph_w = clipped.draw_width;
                        let glyph_h = clipped.draw_height;
                        let tex_u_min = base_u_min + (base_u_max - base_u_min) * clipped.u_min;
                        let tex_u_max = base_u_min + (base_u_max - base_u_min) * clipped.u_max;
                        let tex_v_min = base_v_min + (base_v_max - base_v_min) * clipped.v_min;
                        let tex_v_max = base_v_min + (base_v_max - base_v_min) * clipped.v_max;

                        let mut effective_fg = *fg;
                        let mut effective_bg =
                            WgpuRenderer::sample_face_paint_background(face, bg, paint)
                                .filter(|color| color.a > 0.0)
                                .unwrap_or(frame.background);
                        if cursor_visible
                            && let Some(inverse) = cursor_inverse_video
                            && glyph.slot_id().is_some_and(|slot| slot == inverse.slot_id)
                        {
                            effective_fg = inverse.paint.glyph_foreground;
                            effective_bg = inverse.paint.body_background;
                        }

                        let is_color = matches!(entry, AnyAtlasEntry::Color(_));
                        let color = if is_color {
                            [1.0, 1.0, 1.0, 1.0]
                        } else {
                            [
                                effective_fg.r,
                                effective_fg.g,
                                effective_fg.b,
                                effective_fg.a,
                            ]
                        };
                        let subpixel_fg = coverage_foreground_color(effective_fg, effective_fg.a);
                        let subpixel_bg = coverage_background_color(effective_bg);

                        let vertices = [
                            GlyphVertex {
                                position: [glyph_x, glyph_y],
                                tex_coords: [tex_u_min, tex_v_min],
                                color,
                            },
                            GlyphVertex {
                                position: [glyph_x + glyph_w, glyph_y],
                                tex_coords: [tex_u_max, tex_v_min],
                                color,
                            },
                            GlyphVertex {
                                position: [glyph_x + glyph_w, glyph_y + glyph_h],
                                tex_coords: [tex_u_max, tex_v_max],
                                color,
                            },
                            GlyphVertex {
                                position: [glyph_x, glyph_y],
                                tex_coords: [tex_u_min, tex_v_min],
                                color,
                            },
                            GlyphVertex {
                                position: [glyph_x + glyph_w, glyph_y + glyph_h],
                                tex_coords: [tex_u_max, tex_v_max],
                                color,
                            },
                            GlyphVertex {
                                position: [glyph_x, glyph_y + glyph_h],
                                tex_coords: [tex_u_min, tex_v_max],
                                color,
                            },
                        ];

                        let overstrike_vertices = if overstrike {
                            let ox = 1.0 / sf;
                            super::pointer_override::clip_glyph_quad(
                                [
                                    GlyphVertex {
                                        position: [glyph_x + ox, glyph_y],
                                        tex_coords: [tex_u_min, tex_v_min],
                                        color,
                                    },
                                    GlyphVertex {
                                        position: [glyph_x + ox + glyph_w, glyph_y],
                                        tex_coords: [tex_u_max, tex_v_min],
                                        color,
                                    },
                                    GlyphVertex {
                                        position: [glyph_x + ox + glyph_w, glyph_y + glyph_h],
                                        tex_coords: [tex_u_max, tex_v_max],
                                        color,
                                    },
                                    GlyphVertex {
                                        position: [glyph_x + ox, glyph_y],
                                        tex_coords: [tex_u_min, tex_v_min],
                                        color,
                                    },
                                    GlyphVertex {
                                        position: [glyph_x + ox + glyph_w, glyph_y + glyph_h],
                                        tex_coords: [tex_u_max, tex_v_max],
                                        color,
                                    },
                                    GlyphVertex {
                                        position: [glyph_x + ox, glyph_y + glyph_h],
                                        tex_coords: [tex_u_min, tex_v_max],
                                        color,
                                    },
                                ],
                                effective_clip.as_ref(),
                            )
                        } else {
                            None
                        };

                        let blend_params = entry.blend().to_shader_params();
                        let Some(subpixel_vertices) = super::pointer_override::clip_subpixel_quad(
                            build_coverage_vertices(
                                glyph_x,
                                glyph_y,
                                glyph_w,
                                glyph_h,
                                tex_u_min,
                                tex_u_max,
                                tex_v_min,
                                tex_v_max,
                                subpixel_fg,
                                subpixel_bg,
                                blend_params,
                            ),
                            effective_clip.as_ref(),
                        ) else {
                            continue;
                        };

                        let overstrike_subpixel_vertices = if overstrike {
                            let ox = 1.0 / sf;
                            super::pointer_override::clip_subpixel_quad(
                                build_coverage_vertices(
                                    glyph_x + ox,
                                    glyph_y,
                                    glyph_w,
                                    glyph_h,
                                    tex_u_min,
                                    tex_u_max,
                                    tex_v_min,
                                    tex_v_max,
                                    subpixel_fg,
                                    subpixel_bg,
                                    blend_params,
                                ),
                                effective_clip.as_ref(),
                            )
                        } else {
                            None
                        };

                        if is_color {
                            color_data.push((entry, vertices));
                            if let Some(ov) = overstrike_vertices {
                                color_data.push((entry, ov));
                            }
                        } else if over_behind_text_backdrop {
                            transparent_mask_data.push((entry, subpixel_vertices));
                            if let Some(ov) = overstrike_subpixel_vertices {
                                transparent_mask_data.push((entry, ov));
                            }
                        } else if matches!(entry, AnyAtlasEntry::Subpixel(_)) {
                            subpixel_data.push((entry, subpixel_vertices));
                            if let Some(ov) = overstrike_subpixel_vertices {
                                subpixel_data.push((entry, ov));
                            }
                        } else {
                            mask_data.push((entry, subpixel_vertices));
                            if let Some(ov) = overstrike_subpixel_vertices {
                                mask_data.push((entry, ov));
                            }
                        }
                    }
                }
            }
        }

        // --- Step 3: Collect decorations (underline, overline, strikethrough) ---
        let mut decoration_vertices: Vec<RectVertex> = Vec::new();
        let mut deco_face_cache: Option<(FaceId, MaterializedFaceData)> = None;
        for (glyph_index, glyph) in frame.glyphs.iter().enumerate() {
            if let FrameGlyph::Char {
                x,
                y,
                baseline,
                width,
                height,
                ascent,
                face_id,
                clip_rect,
                ..
            } = glyph
            {
                for paint in pointer_override.face_paints(
                    glyph_index,
                    *face_id,
                    Rect::new(*x, *y, *width, *height),
                    clip_rect.as_ref(),
                ) {
                    let face_id = paint.face_id();
                    let effective_clip = paint.clip().map(|clip| Rect {
                        x: clip.x + offset_x,
                        y: clip.y + offset_y,
                        width: clip.width,
                        height: clip.height,
                    });
                    let decoration_start = decoration_vertices.len();
                    let rf = match deco_face_cache {
                        Some((id, ref data)) if id == face_id => *data,
                        _ => {
                            let data = frame.resolved_face(face_id);
                            deco_face_cache = Some((face_id, data));
                            data
                        }
                    };
                    let fg = &rf.fg;
                    let underline = &rf.underline;
                    let underline_color = &rf.underline_color;
                    let strike_through = &rf.strike_through;
                    let strike_through_color = &rf.strike_through_color;
                    let overline = &rf.overline;
                    let overline_color = &rf.overline_color;

                    let gx = *x + offset_x;
                    let gy = *y + offset_y;
                    let baseline_y = *baseline + offset_y;

                    // Per-face font metrics for underline positioning
                    let (ul_position, ul_thick) = frame
                        .faces
                        .get(&face_id)
                        .map(|f| (f.underline_placement, f.underline_thickness as f32))
                        .unwrap_or_default();

                    // Underline
                    if *underline != UnderlineStyle::None {
                        let ul_color = underline_color.as_ref().unwrap_or(fg);
                        let geometry = ul_position.resolve(gy, *height, baseline_y, ul_thick);
                        let ul_y = geometry.top_y;
                        let line_thickness = geometry.thickness;

                        match *underline {
                            UnderlineStyle::Line => {
                                // Single solid line
                                self.add_rect(
                                    &mut decoration_vertices,
                                    gx,
                                    ul_y,
                                    *width,
                                    line_thickness,
                                    ul_color,
                                );
                            }
                            UnderlineStyle::Wave => {
                                // Wave underline
                                let amplitude: f32 = 2.0;
                                let wavelength: f32 = 8.0;
                                let seg_w: f32 = 1.0;
                                let mut cx = gx;
                                while cx < gx + *width {
                                    let sw = seg_w.min(gx + *width - cx);
                                    let phase = (cx - gx) * std::f32::consts::TAU / wavelength;
                                    let wave_offset = phase.sin() * amplitude;
                                    self.add_rect(
                                        &mut decoration_vertices,
                                        cx,
                                        ul_y + wave_offset,
                                        sw,
                                        line_thickness,
                                        ul_color,
                                    );
                                    cx += seg_w;
                                }
                            }
                            UnderlineStyle::Double => {
                                // Double line
                                self.add_rect(
                                    &mut decoration_vertices,
                                    gx,
                                    ul_y,
                                    *width,
                                    line_thickness,
                                    ul_color,
                                );
                                self.add_rect(
                                    &mut decoration_vertices,
                                    gx,
                                    ul_y + line_thickness + 1.0,
                                    *width,
                                    line_thickness,
                                    ul_color,
                                );
                            }
                            UnderlineStyle::Dotted => {
                                // Dotted
                                let mut cx = gx;
                                while cx < gx + *width {
                                    let dw = line_thickness.min(gx + *width - cx);
                                    self.add_rect(
                                        &mut decoration_vertices,
                                        cx,
                                        ul_y,
                                        dw,
                                        line_thickness,
                                        ul_color,
                                    );
                                    cx += line_thickness + 2.0;
                                }
                            }
                            UnderlineStyle::Dashed => {
                                // Dashed
                                let mut cx = gx;
                                while cx < gx + *width {
                                    let dw = 4.0_f32.min(gx + *width - cx);
                                    self.add_rect(
                                        &mut decoration_vertices,
                                        cx,
                                        ul_y,
                                        dw,
                                        line_thickness,
                                        ul_color,
                                    );
                                    cx += 7.0;
                                }
                            }
                            // None reaches here only for an out-of-range code (the
                            // `*underline > 0` guard excludes a real None): fall back
                            // to a single solid line.
                            UnderlineStyle::None => {
                                self.add_rect(
                                    &mut decoration_vertices,
                                    gx,
                                    ul_y,
                                    *width,
                                    line_thickness,
                                    ul_color,
                                );
                            }
                        }
                    }

                    // Overline
                    if *overline {
                        let ol_color = overline_color.as_ref().unwrap_or(fg);
                        self.add_rect(
                            &mut decoration_vertices,
                            gx,
                            gy,
                            *width,
                            ul_thick.max(1.0),
                            ol_color,
                        );
                    }

                    // Strikethrough
                    if *strike_through {
                        let st_color = strike_through_color.as_ref().unwrap_or(fg);
                        let st_y = baseline_y - *ascent / 3.0;
                        self.add_rect(
                            &mut decoration_vertices,
                            gx,
                            st_y,
                            *width,
                            ul_thick.max(1.0),
                            st_color,
                        );
                    }
                    super::pointer_override::clip_new_rect_vertices(
                        &mut decoration_vertices,
                        decoration_start,
                        effective_clip.as_ref(),
                    );
                }
            }
        }
        for (glyph_index, glyph) in frame.glyphs.iter().enumerate() {
            let FrameGlyph::Stretch {
                x,
                y,
                width,
                height,
                face_id,
                clip_rect,
                ..
            } = glyph
            else {
                continue;
            };
            for paint in pointer_override.face_paints(
                glyph_index,
                *face_id,
                Rect::new(*x, *y, *width, *height),
                clip_rect.as_ref(),
            ) {
                let face_id = paint.face_id();
                let Some(face) = frame.faces.get(&face_id) else {
                    continue;
                };
                let effective_clip = paint.clip().map(|clip| Rect {
                    x: clip.x + offset_x,
                    y: clip.y + offset_y,
                    width: clip.width,
                    height: clip.height,
                });
                let decoration_start = decoration_vertices.len();
                for rect in stretch_decoration_rects(face, *x + offset_x, *y + offset_y, *width) {
                    self.add_rect(
                        &mut decoration_vertices,
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        &rect.color,
                    );
                }
                super::pointer_override::clip_new_rect_vertices(
                    &mut decoration_vertices,
                    decoration_start,
                    effective_clip.as_ref(),
                );
            }
        }

        // --- Step 4: Box borders (sharp and rounded, from merged spans) ---
        let mut sharp_border_vertices: Vec<RectVertex> = Vec::new();
        let mut rounded_border_vertices: Vec<RoundedRectVertex> = Vec::new();
        let mut rounded_fill_vertices: Vec<RoundedRectVertex> = Vec::new();
        // Whether any rounded border uses a style other than solid.
        let mut styled_borders = false;

        for span in box_spans {
            if let Some(face) = faces.get(&span.face_id) {
                self.append_required_box_background_fill_geometry(
                    &mut bg_vertices,
                    &span,
                    offset_x,
                    offset_y,
                );
                self.append_rounded_box_fill_geometry(
                    &mut rounded_fill_vertices,
                    &span,
                    face,
                    offset_x,
                    offset_y,
                );
                styled_borders |= self.append_box_border_geometry(
                    &mut sharp_border_vertices,
                    &mut rounded_border_vertices,
                    &span,
                    face,
                    device_scale,
                    offset_x,
                    offset_y,
                );
            }
        }

        #[cfg(feature = "video")]
        let mut submitted_video_ids = Vec::new();
        #[cfg(feature = "video")]
        let gpu_timing = self.begin_video_frame_content_pass(
            frame
                .glyphs
                .iter()
                .any(|glyph| matches!(glyph, FrameGlyph::Video { .. })),
        );
        #[cfg(feature = "video")]
        let timestamp_writes = gpu_timing.as_ref().map(|timing| timing.timestamp_writes());
        #[cfg(not(feature = "video"))]
        let timestamp_writes = None;

        // === GPU submission: single encoder, single submit ===
        // Select pipelines: stencil-aware variants when clipping to rounded corners
        let use_stencil = clip_corner_radius > 0.0;
        let border_clip = super::styled_borders::BorderClip::from_corner_stencil(use_stencil);
        self.prepare_box_border_batch(styled_borders);
        let rect_pl = if use_stencil {
            &self.pipelines.stencil_rect
        } else {
            &self.pipelines.rect
        };
        let rounded_rect_pl = if use_stencil {
            &self.pipelines.stencil_rounded_rect
        } else {
            &self.pipelines.rounded_rect
        };
        let background_pl = match (use_stencil, frame.background_alpha == 1.0) {
            (true, false) => &self.pipelines.stencil_background_rect,
            (false, false) => &self.pipelines.background_rect,
            _ => rect_pl,
        };
        let background_rounded_pl = match (use_stencil, frame.background_alpha == 1.0) {
            (true, false) => &self.pipelines.stencil_background_rounded_rect,
            (false, false) => &self.pipelines.background_rounded_rect,
            _ => rounded_rect_pl,
        };
        for vertex in &mut bg_vertices {
            for channel in &mut vertex.color[..3] {
                *channel *= frame.background_alpha;
            }
        }
        for vertex in &mut rounded_fill_vertices {
            for channel in &mut vertex.color[..3] {
                *channel *= frame.background_alpha;
            }
        }
        let transparent_glyph_pl = if use_stencil {
            &self.pipelines.stencil_transparent_glyph
        } else {
            &self.pipelines.transparent_glyph
        };
        let glyph_pl = if frame.background_alpha != 1.0 {
            transparent_glyph_pl
        } else if use_stencil {
            &self.pipelines.stencil_grayscale_glyph
        } else {
            &self.pipelines.grayscale_glyph
        };
        let subpixel_pl = if use_stencil {
            &self.pipelines.stencil_subpixel_glyph
        } else {
            &self.pipelines.subpixel_glyph
        };
        let image_pl = if use_stencil {
            &self.pipelines.stencil_image
        } else {
            &self.pipelines.image
        };
        #[cfg(feature = "video")]
        let bi_planar_video_pl = if use_stencil {
            &self.pipelines.video.stencil_bi_planar_video
        } else {
            &self.pipelines.video.bi_planar_video
        };
        let _opaque_image_pl = if use_stencil {
            &self.pipelines.stencil_opaque_image
        } else {
            &self.pipelines.opaque_image
        };

        let stencil_attachment = if use_stencil {
            Some(wgpu::RenderPassDepthStencilAttachment {
                view: self.stencil.texture.view(),
                depth_ops: None,
                stencil_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
            })
        } else {
            None
        };

        #[cfg(feature = "video")]
        let mut encoder = self.caches.video.create_command_encoder(
            &self.device,
            &wgpu::CommandEncoderDescriptor {
                label: Some("Frame Content Encoder"),
            },
        );
        #[cfg(not(feature = "video"))]
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Frame Content Encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Frame Content Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: stencil_attachment,
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some((x, y, width, height)) = scissor {
                pass.set_scissor_rect(x, y, width, height);
            }

            if use_stencil {
                pass.set_stencil_reference(1);
            }

            pass.set_blend_constant(wgpu::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: frame.background_alpha as f64,
            });
            // --- Draw backgrounds ---
            if let Some(upload) = self
                .arenas
                .rect
                .upload(&self.device, &self.queue, &bg_vertices)
            {
                pass.set_pipeline(background_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..bg_vertices.len() as u32, 0..1);
            }

            // Stipple 1-bits are foreground, with the same stencil and
            // pre-text draw order as root stipples, unaffected by background alpha.
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &stipple_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..stipple_vertices.len() as u32, 0..1);
            }

            // --- Draw fringe bitmaps (own column, above backgrounds, below
            // text — fringes never overlap the text area). ---
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &fringe_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..fringe_vertices.len() as u32, 0..1);
            }

            // Filled-box cursor backgrounds must be below text so the covered
            // glyph can be drawn with inverse foreground on top.
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &cursor_bg_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..cursor_bg_vertices.len() as u32, 0..1);
            }

            // --- Draw rounded box fills ---
            if let Some(upload) =
                self.arenas
                    .rounded
                    .upload(&self.device, &self.queue, &rounded_fill_vertices)
            {
                pass.set_pipeline(background_rounded_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..rounded_fill_vertices.len() as u32, 0..1);
            }

            // GNU draws character/composition box relief before the glyph so
            // thick inset borders cannot cover a narrow character cell.
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &sharp_border_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..sharp_border_vertices.len() as u32, 0..1);
            }
            if let Some(upload) =
                self.arenas
                    .rounded
                    .upload(&self.device, &self.queue, &rounded_border_vertices)
            {
                pass.set_pipeline(self.styled_borders.batch_pipeline(
                    rounded_rect_pl,
                    styled_borders,
                    border_clip,
                ));
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..rounded_border_vertices.len() as u32, 0..1);
            }

            // --- Draw mask text glyphs ---
            if !mask_data.is_empty() {
                let all_vertices: Vec<CoverageGlyphVertex> = mask_data
                    .iter()
                    .flat_map(|(_, verts)| verts.iter().copied())
                    .collect();

                let mask_upload =
                    self.arenas
                        .coverage
                        .upload(&self.device, &self.queue, &all_vertices);
                stats.glyph_vertex_buffer_creations += 1;

                pass.set_pipeline(glyph_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                if let Some(ref upload) = mask_upload {
                    pass.set_vertex_buffer(0, self.arenas.coverage.slice(upload));
                }

                let mut i = 0;
                while i < mask_data.len() {
                    let (entry, _) = &mask_data[i];
                    let page_id = entry.binding_id_value();
                    let batch_start = i;
                    i += 1;
                    while i < mask_data.len() && mask_data[i].0.binding_id_value() == page_id {
                        i += 1;
                    }
                    let bg = match glyph_atlas.atlas_bind_group(*entry) {
                        Ok(bg) => bg,
                        Err(err) => {
                            tracing::warn!(?err, "skipping stale content mask glyph batch");
                            continue;
                        }
                    };
                    let vert_start = (batch_start * 6) as u32;
                    let vert_end = (i * 6) as u32;
                    pass.set_bind_group(1, bg, &[]);
                    stats.glyph_bind_group_changes += 1;
                    pass.draw(vert_start..vert_end, 0..1);
                    stats.glyph_draw_calls += 1;
                }
            }

            // --- Draw subpixel LCD text glyphs ---
            if !subpixel_data.is_empty() {
                let all_vertices: Vec<CoverageGlyphVertex> = subpixel_data
                    .iter()
                    .flat_map(|(_, verts)| verts.iter().copied())
                    .collect();

                let subpixel_upload =
                    self.arenas
                        .coverage
                        .upload(&self.device, &self.queue, &all_vertices);
                stats.glyph_vertex_buffer_creations += 1;

                pass.set_pipeline(subpixel_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                if let Some(ref upload) = subpixel_upload {
                    pass.set_vertex_buffer(0, self.arenas.coverage.slice(upload));
                }

                let mut i = 0;
                while i < subpixel_data.len() {
                    let (entry, _) = &subpixel_data[i];
                    let page_id = entry.binding_id_value();
                    let batch_start = i;
                    i += 1;
                    while i < subpixel_data.len()
                        && subpixel_data[i].0.binding_id_value() == page_id
                    {
                        i += 1;
                    }
                    let bg = match glyph_atlas.atlas_bind_group(*entry) {
                        Ok(bg) => bg,
                        Err(err) => {
                            tracing::warn!(?err, "skipping stale content subpixel glyph batch");
                            continue;
                        }
                    };
                    let vert_start = (batch_start * 6) as u32;
                    let vert_end = (i * 6) as u32;
                    pass.set_bind_group(1, bg, &[]);
                    stats.glyph_bind_group_changes += 1;
                    pass.draw(vert_start..vert_end, 0..1);
                    stats.glyph_draw_calls += 1;
                }
            }

            // --- Draw alpha-blended mask glyphs overlapping behind-text cursors ---
            // Drawn after opaque coverage passes so adjacent opaque patches
            // never stamp over alpha-blended overhang pixels.
            if !transparent_mask_data.is_empty() {
                let all_vertices: Vec<CoverageGlyphVertex> = transparent_mask_data
                    .iter()
                    .flat_map(|(_, verts)| verts.iter().copied())
                    .collect();

                let transparent_upload =
                    self.arenas
                        .coverage
                        .upload(&self.device, &self.queue, &all_vertices);
                stats.glyph_vertex_buffer_creations += 1;

                pass.set_pipeline(transparent_glyph_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                if let Some(ref upload) = transparent_upload {
                    pass.set_vertex_buffer(0, self.arenas.coverage.slice(upload));
                }

                let mut i = 0;
                while i < transparent_mask_data.len() {
                    let (entry, _) = &transparent_mask_data[i];
                    let page_id = entry.binding_id_value();
                    let batch_start = i;
                    i += 1;
                    while i < transparent_mask_data.len()
                        && transparent_mask_data[i].0.binding_id_value() == page_id
                    {
                        i += 1;
                    }
                    let bg = match glyph_atlas.atlas_bind_group(*entry) {
                        Ok(bg) => bg,
                        Err(err) => {
                            tracing::warn!(
                                ?err,
                                "skipping stale content transparent mask glyph batch"
                            );
                            continue;
                        }
                    };
                    let vert_start = (batch_start * 6) as u32;
                    let vert_end = (i * 6) as u32;
                    pass.set_bind_group(1, bg, &[]);
                    stats.glyph_bind_group_changes += 1;
                    pass.draw(vert_start..vert_end, 0..1);
                    stats.glyph_draw_calls += 1;
                }
            }

            // --- Draw color text glyphs (emoji) ---
            if !color_data.is_empty() {
                let all_vertices: Vec<GlyphVertex> = color_data
                    .iter()
                    .flat_map(|(_, verts)| verts.iter().copied())
                    .collect();

                let color_upload =
                    self.arenas
                        .glyph
                        .upload(&self.device, &self.queue, &all_vertices);
                stats.glyph_vertex_buffer_creations += 1;

                pass.set_pipeline(image_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                if let Some(ref upload) = color_upload {
                    pass.set_vertex_buffer(0, self.arenas.glyph.slice(upload));
                }

                let mut i = 0;
                while i < color_data.len() {
                    let (entry, _) = &color_data[i];
                    let page_id = entry.binding_id_value();
                    let batch_start = i;
                    i += 1;
                    while i < color_data.len() && color_data[i].0.binding_id_value() == page_id {
                        i += 1;
                    }
                    let bg = match glyph_atlas.atlas_bind_group(*entry) {
                        Ok(bg) => bg,
                        Err(err) => {
                            tracing::warn!(?err, "skipping stale content color glyph batch");
                            continue;
                        }
                    };
                    let vert_start = (batch_start * 6) as u32;
                    let vert_end = (i * 6) as u32;
                    pass.set_bind_group(1, bg, &[]);
                    stats.glyph_bind_group_changes += 1;
                    pass.draw(vert_start..vert_end, 0..1);
                    stats.glyph_draw_calls += 1;
                }
            }

            // --- Draw text decorations ---
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &decoration_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..decoration_vertices.len() as u32, 0..1);
            }

            // --- Draw inline images ---
            pass.set_pipeline(image_pl);
            pass.set_bind_group(0, draw.binding(), &[]);

            let mut image_quads = Vec::new();
            let mut relief_vertices = Vec::new();
            for (glyph_index, glyph) in frame.glyphs.iter().enumerate() {
                if let FrameGlyph::Image {
                    image_id,
                    source_rect,
                    x,
                    y,
                    width,
                    height,
                    clip_rect,
                    face_id,
                    presentation,
                    ..
                } = glyph
                {
                    if matches!(
                        presentation,
                        neomacs_display_protocol::ImageGlyphPresentation::FailedPlaceholder
                    ) {
                        let rf = frame.resolved_face(*face_id);
                        let shifted_clip = clip_rect.map(|clip| Rect {
                            x: clip.x + offset_x,
                            y: clip.y + offset_y,
                            width: clip.width,
                            height: clip.height,
                        });
                        super::layer_media::append_clipped_hollow_box(
                            &mut relief_vertices,
                            *x + offset_x,
                            *y + offset_y,
                            *width,
                            *height,
                            rf.fg,
                            shifted_clip.as_ref(),
                        );
                        continue;
                    }
                    let Some(cached) = self.caches.image.get(*image_id) else {
                        continue;
                    };
                    let translated = Rect::new(*x + offset_x, *y + offset_y, *width, *height);
                    let draw = if content_scale == 1.0 {
                        inline_image_rect(
                            translated,
                            *source_rect,
                            cached.metadata.as_ref().map(|metadata| metadata.layout),
                            cached.raster,
                            device_scale,
                        )
                    } else {
                        translated
                    };
                    let clip = clip_rect.map(|clip| Rect {
                        x: clip.x + offset_x,
                        y: clip.y + offset_y,
                        ..clip
                    });
                    let Some(clipped) =
                        clipped_media_rect(draw.x, draw.y, draw.width, draw.height, clip.as_ref())
                    else {
                        continue;
                    };
                    let (u_min, v_min) = source_rect.map_uv(clipped.u_min, clipped.v_min);
                    let (u_max, v_max) = source_rect.map_uv(clipped.u_max, clipped.v_max);
                    // A decode that is still arriving has only part of its
                    // texture written; draw that part and no more.
                    let Some((v_max, draw_height)) =
                        cached.filled.clip_span(v_min, v_max, clipped.draw_height)
                    else {
                        continue;
                    };
                    tracing::debug!(
                        "render_frame_content: image {} at ({:.1},{:.1}) size {:.1}x{:.1}",
                        image_id,
                        clipped.draw_x,
                        clipped.draw_y,
                        clipped.draw_width,
                        draw_height,
                    );
                    image_quads.push(MediaQuad {
                        id: *image_id,
                        vertices: textured_quad_vertices_uv(
                            clipped.draw_x,
                            clipped.draw_y,
                            clipped.draw_width,
                            draw_height,
                            u_min,
                            u_max,
                            v_min,
                            v_max,
                        ),
                    });
                    if let Some(paint) = pointer_override.image_override(glyph_index)
                        && let neomacs_display_protocol::PointerDrawMode::ImageRelief(relief) =
                            paint.mode()
                    {
                        let relief_clip = pointer_override
                            .image_clip(glyph_index, clip_rect.as_ref())
                            .map(|clip| Rect {
                                x: clip.x + offset_x,
                                y: clip.y + offset_y,
                                width: clip.width,
                                height: clip.height,
                            });
                        super::pointer_override::append_clipped_relief(
                            &mut relief_vertices,
                            *x + offset_x,
                            *y + offset_y,
                            *width,
                            *height,
                            relief,
                            relief_clip.as_ref(),
                        );
                    }
                }
            }
            let image_vertices: Vec<GlyphVertex> = image_quads
                .iter()
                .flat_map(|quad| quad.vertices.iter().copied())
                .collect();
            if let Some(upload) =
                self.arenas
                    .image
                    .upload(&self.device, &self.queue, &image_vertices)
            {
                pass.set_vertex_buffer(0, upload.buffer_slice());
                for (i, quad) in image_quads.iter().enumerate() {
                    if let Some(cached) = self.caches.image.get(quad.id) {
                        pass.set_bind_group(1, &cached.bind_group, &[]);
                        pass.draw((i * 6) as u32..(i * 6 + 6) as u32, 0..1);
                    }
                }
            }
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &relief_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..relief_vertices.len() as u32, 0..1);
            }
            // Inline videos below inherit the image pipeline.
            pass.set_pipeline(image_pl);
            pass.set_bind_group(0, draw.binding(), &[]);

            // --- Draw inline videos (inherit the image pipeline set above) ---
            #[cfg(feature = "video")]
            {
                if let Some(prepared) = super::layer_media::prepare_inline_videos(
                    &self.caches.video,
                    &frame.glyphs,
                    offset_x,
                    offset_y,
                ) && !prepared.quads.is_empty()
                {
                    self.media_budget.touch(
                        crate::media_budget::MediaType::Video,
                        crate::video_cache::VIDEO_GPU_POOL_ACCOUNTING_ID,
                    );
                    if let Some(upload) =
                        prepared.upload(&mut self.arenas.image, &self.device, &self.queue)
                    {
                        submitted_video_ids.extend(prepared.quads.iter().map(|quad| quad.id));
                        prepared.draw(&mut pass, &upload, image_pl, bi_planar_video_pl);
                    }
                }
            }

            // --- Draw inline shader surfaces (inherit the image pipeline) ---
            {
                let mut surface_quads = Vec::new();
                for glyph in &frame.glyphs {
                    if let FrameGlyph::Surface {
                        surface_id,
                        x,
                        y,
                        width,
                        height,
                        ..
                    } = glyph
                        && self.caches.surface.get(surface_id.get()).is_some()
                    {
                        self.caches.surface.mark_drawn(surface_id.get());
                        surface_quads.push(MediaQuad {
                            id: surface_id.get(),
                            vertices: super::layer_media::textured_quad_vertices(
                                *x + offset_x,
                                *y + offset_y,
                                *width,
                                *height,
                                0.0,
                                1.0,
                            ),
                        });
                    }
                }
                let surface_vertices: Vec<GlyphVertex> = surface_quads
                    .iter()
                    .flat_map(|quad| quad.vertices.iter().copied())
                    .collect();
                if let Some(upload) =
                    self.arenas
                        .image
                        .upload(&self.device, &self.queue, &surface_vertices)
                {
                    pass.set_vertex_buffer(0, upload.buffer_slice());
                    for (i, quad) in surface_quads.iter().enumerate() {
                        if let Some(cached) = self.caches.surface.get(quad.id) {
                            pass.set_bind_group(1, &cached.composite_bind_group, &[]);
                            pass.draw((i * 6) as u32..(i * 6 + 6) as u32, 0..1);
                        }
                    }
                }
            }

            // --- Draw inline webkit views ---
            #[cfg(all(feature = "webview", target_os = "linux"))]
            {
                pass.set_pipeline(_opaque_image_pl);
                pass.set_bind_group(0, draw.binding(), &[]);

                let mut webkit_quads = Vec::new();
                for glyph in &frame.glyphs {
                    if let Some(quad) = inline_webview_quad(glyph, offset_x, offset_y)
                        && self.caches.webview.get(quad.id).is_some()
                    {
                        webkit_quads.push(quad);
                    }
                }
                let webkit_vertices: Vec<GlyphVertex> = webkit_quads
                    .iter()
                    .flat_map(|quad| quad.vertices.iter().copied())
                    .collect();
                if let Some(upload) =
                    self.arenas
                        .image
                        .upload(&self.device, &self.queue, &webkit_vertices)
                {
                    pass.set_vertex_buffer(0, upload.buffer_slice());
                    for (i, quad) in webkit_quads.iter().enumerate() {
                        if let Some(cached) = self.caches.webview.get(quad.id) {
                            pass.set_bind_group(1, &cached.bind_group, &[]);
                            pass.draw((i * 6) as u32..(i * 6 + 6) as u32, 0..1);
                        }
                    }
                }
            }

            // --- Draw cursors and borders (on top of everything) ---
            if let Some(upload) =
                self.arenas
                    .rect
                    .upload(&self.device, &self.queue, &cursor_vertices)
            {
                pass.set_pipeline(rect_pl);
                pass.set_bind_group(0, draw.binding(), &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                pass.draw(0..cursor_vertices.len() as u32, 0..1);
            }

            // --- Draw scroll bar thumbs (rounded) ---
            if !scroll_bar_thumbs.is_empty() {
                let mut rounded_verts: Vec<RoundedRectVertex> = Vec::new();
                for (tx, ty, tw, th, radius, color) in &scroll_bar_thumbs {
                    self.add_rounded_rect(
                        &mut rounded_verts,
                        *tx,
                        *ty,
                        *tw,
                        *th,
                        0.0,
                        *radius,
                        color,
                    );
                }
                if let Some(upload) =
                    self.arenas
                        .rounded
                        .upload(&self.device, &self.queue, &rounded_verts)
                {
                    pass.set_pipeline(rounded_rect_pl);
                    pass.set_bind_group(0, draw.binding(), &[]);
                    pass.set_vertex_buffer(0, upload.buffer_slice());
                    pass.draw(0..rounded_verts.len() as u32, 0..1);
                }
            }
        }

        stats.unique_single_glyph_keys = seen_single_keys.len();
        stats.unique_composed_glyph_keys = seen_composed_keys.len();
        stats.cache_hits = glyph_atlas.cache_hits_this_frame;
        stats.cache_misses = glyph_atlas.cache_misses_this_frame;
        stats.glyph_texture_uploads = glyph_atlas.cache_misses_this_frame;
        stats.log_if_enabled();

        #[cfg(feature = "video")]
        self.submit_video_frame_content_pass(encoder, gpu_timing, submitted_video_ids);
        #[cfg(not(feature = "video"))]
        self.queue.submit([encoder.finish()]);
        tracing::debug!("render_frame_content: submitted (1 encoder, 1 pass)");
    }

    /// Merge adjacent boxed glyphs into spans for proper border rendering.
    ///
    /// All box faces get span-merged. Rounded boxes (corner_radius > 0) get SDF
    /// treatment; standard boxes (corner_radius = 0) get rect borders.
    fn merge_box_spans(
        &self,
        frame: &FrameGlyphBuffer,
        pointer_override: &super::pointer_override::PointerOverrideResolver,
    ) -> Vec<BoxSpan> {
        collect_frame_box_spans(frame, &frame.faces, pointer_override)
    }
}

#[cfg(test)]
#[path = "content/tests/content_test.rs"]
mod tests;
