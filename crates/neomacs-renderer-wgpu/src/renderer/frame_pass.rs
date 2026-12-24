//! Shared context types for the `render_frame_glyphs` phase pipeline.
//!
//! A frame renders in two stages:
//! 1. CPU collection phases build per-layer vertex sets (`layer_backgrounds`,
//!    `layer_chrome`) from the frame glyph buffer.
//! 2. A single render pass draws the layers in the documented z-order
//!    (backgrounds -> text -> decorations -> borders -> media -> cursors);
//!    the pass-side phases live in `layer_text`, `layer_media`, and
//!    `layer_chrome`.
//!
//! [`FrameParams`] carries the immutable per-frame inputs through both
//! stages; [`FramePassCtx`] bundles the active render pass with those
//! params for the draw phases.

use neomacs_display_protocol::FrameFaceMap;
use neomacs_display_protocol::types::FaceId;
use std::collections::HashMap;

use neomacs_display_protocol::DeviceScale;
use neomacs_display_protocol::PresentedPrimitiveKind;
use neomacs_display_protocol::face::{BoxType, BoxVerticalEdges};
use neomacs_display_protocol::frame_glyphs::{
    FrameGlyph, FrameGlyphBuffer, GlyphRowRole, ScrollBarIdentity,
};
use neomacs_display_protocol::types::{AnimatedCursor, Color, Rect};

use super::super::vertex::RectVertex;
use super::cursor_presentation::InverseVideoCell;
use super::pointer_override::PointerOverrideResolver;

/// Controls whether `GlyphRowRole::ModeLine` overlay chrome (background fills,
/// box borders, labels, inline media, decorations) is painted inline during
/// the root glyph pass or deferred until after the GPU Dual Kawase backdrop
/// blur pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModeLineChromePass {
    #[default]
    Inline,
    DeferredToBackdropBlur,
}

impl ModeLineChromePass {
    #[inline]
    pub(super) fn includes_overlay_role(self, role: GlyphRowRole) -> bool {
        match self {
            Self::Inline => role.is_chrome(),
            Self::DeferredToBackdropBlur => {
                role.is_chrome() && !matches!(role, GlyphRowRole::ModeLine)
            }
        }
    }

    #[inline]
    pub(super) fn matches_role(self, role: GlyphRowRole, want_overlay: bool) -> bool {
        if want_overlay {
            self.includes_overlay_role(role)
        } else {
            !role.is_chrome()
        }
    }

    #[inline]
    pub(super) fn matches_glyph(self, glyph: &FrameGlyph, want_overlay: bool) -> bool {
        if !want_overlay {
            return !glyph.is_overlay();
        }
        match glyph.row_role() {
            Some(role) => self.includes_overlay_role(role),
            None => glyph.is_overlay(),
        }
    }
}

/// Immutable per-frame inputs shared by every render phase.
pub(super) struct FrameParams<'a> {
    pub(super) frame_glyphs: &'a FrameGlyphBuffer,
    pub(super) pointer_override: PointerOverrideResolver,
    pub(super) faces: &'a FrameFaceMap,
    pub(super) cursor_visible: bool,
    pub(super) animated_cursor: &'a Option<AnimatedCursor>,
    /// Present-time inverse-video contract for the active filled-box cursor.
    /// `None` while its visual box is in flight, so text cannot be recolored
    /// at a destination the box has not reached.
    pub(super) cursor_inverse_video: Option<InverseVideoCell>,
    /// Which scroll bar the pointer is over, resolved by the compositor.
    ///
    /// An identity rather than a position: the pointer's position is on the
    /// root surface and every rect in this buffer is in the presentation being
    /// drawn, and while a pane is in motion those name different pixels. A
    /// draw phase has no way to tell them apart, so it is given the answer.
    pub(super) hovered_scroll_bar: Option<ScrollBarIdentity>,
    // RGB-pair gradient endpoints; a dedicated type alias would add little here.
    #[allow(clippy::type_complexity)]
    pub(super) background_gradient: Option<((f32, f32, f32), (f32, f32, f32))>,
    /// Logical frame size from `prepare_frame_uniforms`.
    pub(super) logical_w: f32,
    pub(super) logical_h: f32,
    /// Native pixels per logical pixel for device-defined decoration widths.
    pub(super) device_scale: DeviceScale,
    pub(super) face_debug_call_id: u64,
    /// Whether line/scroll-spacing animations are active this frame
    /// (glyph Y positions then go through `line_y_offset`).
    pub(super) has_line_anims: bool,
    /// Layout row damage for this frame (built by display-runtime from the
    /// same FrameDisplayState the glyph buffer was materialized from).
    pub(super) row_damage: Option<&'a super::row_reuse::FrameRowDamage>,
    /// Whether mode-line overlay chrome is drawn inline or deferred until after
    /// the GPU Dual Kawase backdrop blur pass.
    pub(super) mode_line_chrome: ModeLineChromePass,
}

/// Active frame render pass that records into a `VideoRenderPass` when native
/// video is initialized, or a plain `wgpu::RenderPass` otherwise.
///
/// The inner pass is kept private so video draws can only bind into a
/// `VideoRenderPass` whose owning `VideoCommandEncoder` holds the retirement
/// token until submission.
pub(crate) enum FrameRenderPass<'a> {
    Plain(wgpu::RenderPass<'a>),
    #[cfg(feature = "video")]
    Video(neomacs_video::VideoRenderPass<'a>),
}

impl<'a> FrameRenderPass<'a> {
    pub(crate) fn set_pipeline(&mut self, pipeline: &wgpu::RenderPipeline) {
        match self {
            Self::Plain(pass) => pass.set_pipeline(pipeline),
            #[cfg(feature = "video")]
            Self::Video(pass) => pass.set_pipeline(pipeline),
        }
    }

    pub(crate) fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b wgpu::BindGroup>>,
        offsets: &[wgpu::DynamicOffset],
    ) {
        match self {
            Self::Plain(pass) => pass.set_bind_group(index, bind_group.into(), offsets),
            #[cfg(feature = "video")]
            Self::Video(pass) => pass.set_bind_group(index, bind_group, offsets),
        }
    }

    pub(crate) fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: wgpu::BufferSlice<'_>) {
        match self {
            Self::Plain(pass) => pass.set_vertex_buffer(slot, buffer_slice),
            #[cfg(feature = "video")]
            Self::Video(pass) => pass.set_vertex_buffer(slot, buffer_slice),
        }
    }

    pub(crate) fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        match self {
            Self::Plain(pass) => pass.set_scissor_rect(x, y, width, height),
            #[cfg(feature = "video")]
            Self::Video(pass) => pass.set_scissor_rect(x, y, width, height),
        }
    }

    pub(crate) fn set_blend_constant(&mut self, color: wgpu::Color) {
        match self {
            Self::Plain(pass) => pass.set_blend_constant(color),
            #[cfg(feature = "video")]
            Self::Video(pass) => pass.set_blend_constant(color),
        }
    }

    /// Only the `video` feature's stencil-masked paths (content.rs, child_frames.rs) call this.
    #[cfg(feature = "video")]
    pub(crate) fn set_stencil_reference(&mut self, reference: u32) {
        match self {
            Self::Plain(pass) => pass.set_stencil_reference(reference),
            Self::Video(pass) => pass.set_stencil_reference(reference),
        }
    }

    pub(crate) fn draw(&mut self, vertices: std::ops::Range<u32>, instances: std::ops::Range<u32>) {
        match self {
            Self::Plain(pass) => pass.draw(vertices, instances),
            #[cfg(feature = "video")]
            Self::Video(pass) => pass.draw(vertices, instances),
        }
    }

    #[cfg(feature = "video")]
    pub(crate) fn as_video_pass_mut(&mut self) -> Option<&mut neomacs_video::VideoRenderPass<'a>> {
        match self {
            Self::Plain(_) => None,
            Self::Video(pass) => Some(pass),
        }
    }
}

/// The active render pass plus the per-frame params, handed to each draw
/// phase in z-order.
pub(super) struct FramePassCtx<'e, 'a> {
    pub(super) pass: FrameRenderPass<'e>,
    pub(super) params: &'e FrameParams<'a>,
}

/// A merged span of adjacent boxed glyphs on the same row.
pub(super) struct BoxSpan {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) face_id: FaceId,
    pub(super) row_role: GlyphRowRole,
    pub(super) bg: Option<Color>,
    pub(super) clip: Option<Rect>,
    pub(super) policy: BoxPaintPolicy,
    /// Image textures do not cover their margin/row-sized box slot, so the
    /// shared box pass must paint that face background first.
    pub(super) requires_background_fill: bool,
    /// Vertical terminal sides owned by the first and last glyph in the span.
    pub(super) box_vertical_edges: BoxVerticalEdges,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum BoxPaintPolicy {
    Rounded,
    Sharp,
}

/// A transient face paint starts a box run of its own.  Reusing the base
/// glyph's edge ownership would make a hover/pressed box inherit an unrelated
/// open side; GNU adds terminal sides at mouse-face transitions instead.
pub(super) const fn box_edges_for_face_paint(
    base_face: FaceId,
    painted_face: FaceId,
    base_edges: BoxVerticalEdges,
    continues_left: bool,
    continues_right: bool,
) -> BoxVerticalEdges {
    if base_face.get() == painted_face.get() {
        base_edges
    } else {
        BoxVerticalEdges::from_ownership(!continues_left, !continues_right)
    }
}

fn transient_face_continues(
    frame_glyphs: &FrameGlyphBuffer,
    pointer_override: &PointerOverrideResolver,
    neighbor_index: Option<usize>,
    current_rect: Rect,
    current_role: GlyphRowRole,
    painted_face: FaceId,
    neighbor_on_left: bool,
) -> bool {
    let Some(neighbor_index) = neighbor_index else {
        return false;
    };
    let Some(neighbor) = frame_glyphs.glyphs.get(neighbor_index) else {
        return false;
    };
    if pointer_override.transient_face(box_pointer_kind(neighbor), neighbor_index)
        != Some(painted_face)
    {
        return false;
    }
    let Some(neighbor_rect) = neighbor.box_rect() else {
        return false;
    };
    if neighbor.row_role() != Some(current_role)
        || (neighbor_rect.y - current_rect.y).abs() >= 1.0
        || (neighbor_rect.height - current_rect.height).abs() >= 1.0
    {
        return false;
    }
    if neighbor_on_left {
        ((neighbor_rect.x + neighbor_rect.width) - current_rect.x).abs() < 1.0
    } else {
        ((current_rect.x + current_rect.width) - neighbor_rect.x).abs() < 1.0
    }
}

const fn box_pointer_kind(glyph: &FrameGlyph) -> PresentedPrimitiveKind {
    if matches!(glyph, FrameGlyph::Image { .. }) {
        PresentedPrimitiveKind::Image
    } else {
        PresentedPrimitiveKind::Glyph
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct BoxGroupKey {
    row_role: GlyphRowRole,
    y: u32,
    height: u32,
    clip: Option<(u32, u32, u32, u32)>,
    policy: BoxPaintPolicy,
    face: FaceId,
    requires_background_fill: bool,
}

impl BoxGroupKey {
    fn new(span: &BoxSpan) -> Self {
        let clip = span.clip.map(|clip| {
            (
                clip.x.to_bits(),
                clip.y.to_bits(),
                clip.width.to_bits(),
                clip.height.to_bits(),
            )
        });
        Self {
            row_role: span.row_role,
            y: span.y.to_bits(),
            height: span.height.to_bits(),
            clip,
            policy: span.policy,
            face: span.face_id,
            requires_background_fill: span.requires_background_fill,
        }
    }
}

/// O(1)-average semantic grouping while retaining first-contribution output
/// order. Face identity remains part of the paint key: edge ownership can
/// suppress an internal cap, but it must never merge distinct GNU face
/// materials and paint the second span with the first span's color/style.
#[derive(Default)]
pub(super) struct BoxSpanAccumulator {
    spans: Vec<BoxSpan>,
    open_group: HashMap<BoxGroupKey, usize>,
}

impl BoxSpanAccumulator {
    pub(super) fn push(&mut self, candidate: BoxSpan) {
        let key = BoxGroupKey::new(&candidate);
        if let Some(&index) = self.open_group.get(&key) {
            let existing = &mut self.spans[index];
            // Explicit terminals are affine run boundaries, even when the
            // adjoining runs happen to use the same realized face.  GNU
            // includes left/right box flags in glyph-string equality; merging
            // across a Right|Left seam would erase both valid caps.
            let boundary_is_open = !existing.box_vertical_edges.owns_right()
                && !candidate.box_vertical_edges.owns_left();
            if boundary_is_open && ((existing.x + existing.width) - candidate.x).abs() < 1.0 {
                existing.box_vertical_edges = existing
                    .box_vertical_edges
                    .merged_with(candidate.box_vertical_edges);
                existing.width = candidate.x + candidate.width - existing.x;
                return;
            }
        }
        let index = self.spans.len();
        self.spans.push(candidate);
        self.open_group.insert(key, index);
    }

    pub(super) fn finish(self) -> Vec<BoxSpan> {
        self.spans
    }

    #[cfg(test)]
    pub(super) fn group_count(&self) -> usize {
        self.open_group.len()
    }
}

/// Collect GNU box runs from every inline face-bearing primitive.
///
/// Main and child-frame rendering deliberately share this semantic pass.  The
/// only difference between those paths is the later coordinate offset; box
/// membership, pointer-face substitution, material identity, and terminal
/// ownership must not drift.
pub(super) fn collect_frame_box_spans(
    frame_glyphs: &FrameGlyphBuffer,
    faces: &FrameFaceMap,
    pointer_override: &PointerOverrideResolver,
) -> Vec<BoxSpan> {
    let mut box_spans = BoxSpanAccumulator::default();
    for (glyph_index, glyph) in frame_glyphs.glyphs.iter().enumerate() {
        let Some(rect) = glyph.box_rect() else {
            continue;
        };
        let (gx, gy, gw, gh) = (rect.x, rect.y, rect.width, rect.height);
        let Some(base_face_id) = glyph.face_id() else {
            continue;
        };
        let Some(row_role) = glyph.row_role() else {
            continue;
        };
        let glyph_rect = Rect::new(gx, gy, gw, gh);
        for paint in pointer_override.face_paints_for(
            box_pointer_kind(glyph),
            glyph_index,
            base_face_id,
            glyph_rect,
            glyph.clip_rect().as_ref(),
        ) {
            let face_id = paint.face_id();
            let Some(face) = faces.get(&face_id) else {
                continue;
            };
            if matches!(face.box_type, BoxType::None) || !face.box_line_width.is_visible() {
                continue;
            }
            let policy = if face.box_corner_radius > 0 {
                BoxPaintPolicy::Rounded
            } else {
                BoxPaintPolicy::Sharp
            };
            box_spans.push(BoxSpan {
                x: gx,
                y: gy,
                width: gw,
                height: gh,
                face_id,
                row_role,
                bg: Some(face.background),
                clip: paint.clip(),
                policy,
                requires_background_fill: glyph.box_requires_background_fill(),
                box_vertical_edges: box_edges_for_face_paint(
                    base_face_id,
                    face_id,
                    glyph.box_vertical_edges().unwrap_or_default(),
                    transient_face_continues(
                        frame_glyphs,
                        pointer_override,
                        glyph_index.checked_sub(1),
                        glyph_rect,
                        row_role,
                        face_id,
                        true,
                    ),
                    transient_face_continues(
                        frame_glyphs,
                        pointer_override,
                        glyph_index.checked_add(1),
                        glyph_rect,
                        row_role,
                        face_id,
                        false,
                    ),
                ),
            });
        }
    }
    box_spans.finish()
}

/// All merged box spans of a frame.
pub(super) struct BoxSpanSet {
    pub(super) spans: Vec<BoxSpan>,
}

/// Axis-aligned regions where pre-text cursor geometry (an in-flight animated
/// filled-box cursor quad/rect, or a wake-scaled cursor extending beyond its
/// settled cell) paints a color different from `face.bg` behind text.
///
/// Glyphs overlapping these regions cannot use opaque baked-background
/// coverage patches (`fs_grayscale` / `fs_subpixel`), because anti-aliased
/// edge pixels with `0 < coverage < 1` would mix against stale `face.bg` and
/// stamp a halo over the underlying cursor shape. Routing those glyphs through
/// grayscale source-over alpha blending (`fs_transparent`) eliminates the halo
/// while keeping static non-overlapping text on full LCD subpixel / gamma
/// coverage.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct BehindTextBackdrop {
    rects: Vec<Rect>,
}

impl BehindTextBackdrop {
    /// Generous overhang margin (logical px) so italic / wide-bearing glyphs
    /// whose rasterized pixels spill outside their nominal cell box still
    /// switch to alpha-blended coverage when adjacent to an in-flight cursor.
    const OVERHANG_MARGIN_PX: f32 = 4.0;

    pub(super) fn extend_from_rect_vertices(&mut self, vertices: &[RectVertex]) {
        for quad in vertices.chunks_exact(6) {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for v in quad {
                min_x = min_x.min(v.position[0]);
                min_y = min_y.min(v.position[1]);
                max_x = max_x.max(v.position[0]);
                max_y = max_y.max(v.position[1]);
            }
            if max_x > min_x && max_y > min_y {
                self.rects
                    .push(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y));
            }
        }
    }

    pub(super) fn push_rect(&mut self, rect: Rect) {
        if rect.width > 0.0 && rect.height > 0.0 {
            self.rects.push(rect);
        }
    }

    pub(super) fn push_quad(&mut self, corners: &[(f32, f32); 4]) {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(x, y) in corners {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        if max_x > min_x && max_y > min_y {
            self.rects
                .push(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y));
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub(super) fn intersects_glyph_cell(&self, cell: Rect) -> bool {
        let m = Self::OVERHANG_MARGIN_PX;
        let x0 = cell.x - m;
        let y0 = cell.y - m;
        let x1 = cell.x + cell.width + m;
        let y1 = cell.y + cell.height + m;
        self.rects
            .iter()
            .any(|b| x0 < b.x + b.width && x1 > b.x && y0 < b.y + b.height && y1 > b.y)
    }

    pub(super) fn intersects_vertical_band(&self, y_min: f32, y_max: f32) -> bool {
        let m = Self::OVERHANG_MARGIN_PX;
        self.rects
            .iter()
            .any(|b| y_min - m < b.y + b.height && y_max + m > b.y)
    }
}

/// Cursor and window-border vertex sets collected before the render pass.
/// `cursor_bg` and `behind_text_cursor` draw before text (inverse-video filled
/// box cursor); `cursors` draws after text and also carries the scroll bar
/// track + thumb rects, which all go through the rect pipeline.
pub(super) struct ChromeLayerVertices {
    pub(super) cursor_bg: Vec<RectVertex>,
    pub(super) behind_text_cursor: Vec<RectVertex>,
    pub(super) cursors: Vec<RectVertex>,
    pub(super) behind_text_backdrop: BehindTextBackdrop,
}
