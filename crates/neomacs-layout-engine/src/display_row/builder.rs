use crate::buffer_source::producer::vocabulary::{
    ProducedGlyphProvenance, natural_text_glyph, source_mapped_text_glyph,
};
use crate::composition::base_width_cols;
use crate::display_face_ref::render_face_ref_id;
use crate::display_item::{
    DisplayGlyphless, DisplayItem, DisplayItemKind, DisplayItemLayout, DisplayLength,
    DisplayMediaReplacement, DisplayMediaReplacementKind, DisplaySourcePosition, DisplayStretch,
    DisplayStretchWidth, DisplayTextComposition, GlyphlessMethod, RenderFaceRef, SourceSpan,
    control_char_caret_char,
};
use crate::display_pixel_calc::{PixelCalcContext, calc_pixel_width_or_height};
use crate::display_row::append_context::{
    DisplayRowLineWrap, DisplayRowTextCharState, DisplayRowTextNaturalAdvanceKind,
    DisplayRowTextNaturalAdvancePolicy, DisplayRowTextNaturalAdvanceRequest,
};
use crate::display_row::geometry::DisplayRowTextAreaOrigin;
#[cfg(test)]
use crate::display_source::{DisplayItemSource, DisplaySourceContext};
use crate::display_source_overflow::{
    DisplayImageOverflowAction, DisplayStretchOverflowAction, DisplayXwidgetOverflowAction,
    WindowLocalRowExtent,
};
use crate::glyph_row_writer;
#[cfg(test)]
use crate::output::builder::DisplayOutputBuilder;
#[cfg(test)]
use crate::row_layout::{ResolvedMappedTextInput, ResolvedTextInput};
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, GlyphStringSource, GlyphType, TerminalComposition,
    TextRowExtent, TextRowExtentState,
};
use neomacs_display_protocol::types::FaceId;

use crate::display_text_run_measurement::DisplayTextRunMeasurement;

/// A retained owner is supplied only after the ordinary whole-row memo misses.
/// Natural source requests retain the canonical append path.
#[derive(Default)]
pub(crate) enum ChromePrimitiveReuse {
    #[default]
    Canonical,
    Retained(crate::incremental_layout::chrome_memo::ChromeGlyphReservoir),
}

/// Stamp one source item's affine GNU box-run terminals onto the concrete
/// glyph slice it produced. Padding never owns an edge; clipping can suppress
/// the source end until the item is completed on a later row.
pub(super) fn apply_box_run_topology_to_glyphs(
    glyphs: &mut [Glyph],
    membership: neomacs_display_protocol::face::BoxRunMembership,
    source_edges: neomacs_display_protocol::face::BoxVerticalEdges,
    source_item_complete: bool,
) {
    for glyph in glyphs.iter_mut() {
        glyph.box_vertical_edges =
            neomacs_display_protocol::face::BoxVerticalEdges::Neither.with_membership(membership);
    }
    if !membership.is_boxed() {
        return;
    }
    let Some(first) = glyphs.iter().position(|glyph| !glyph.padding) else {
        return;
    };
    let last = glyphs
        .iter()
        .rposition(|glyph| !glyph.padding)
        .expect("a first non-padding glyph has a last glyph");
    glyphs[first].box_vertical_edges =
        neomacs_display_protocol::face::BoxVerticalEdges::from_ownership(
            source_edges.owns_left(),
            source_item_complete && first == last && source_edges.owns_right(),
        );
    if last != first {
        glyphs[last].box_vertical_edges =
            neomacs_display_protocol::face::BoxVerticalEdges::from_ownership(
                false,
                source_item_complete && source_edges.owns_right(),
            );
    }
}

/// The width that the vertical lines of a face box add to one text item.
///
/// GNU `IT_APPLY_FACE_BOX` (src/xdisp.c:33565-33588) widens the glyph that
/// starts a boxed run and the glyph that ends it. The addition is part of the
/// glyph's advance, so it takes part in the decision whether the glyph still
/// fits on the row.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BoxRunAdvance {
    per_edge_px: f32,
    /// Character of the item whose glyph has the left line.
    left_char: Option<usize>,
    /// Character of the item whose glyph has the right line.
    right_char: Option<usize>,
}

impl BoxRunAdvance {
    const NONE: Self = Self {
        per_edge_px: 0.0,
        left_char: None,
        right_char: None,
    };

    fn for_text(
        text: &str,
        clustering: DisplayTextClustering,
        box_run: BoxRunTopology,
        per_edge_px: f32,
    ) -> Self {
        if !box_run.membership.is_boxed() || per_edge_px <= 0.0 || text.is_empty() {
            return Self::NONE;
        }
        Self {
            per_edge_px,
            left_char: box_run.edges.owns_left().then_some(0),
            right_char: box_run
                .edges
                .owns_right()
                .then(|| Self::last_cluster_start(text, clustering)),
        }
    }

    /// A combining character is drawn in the glyph of the character before it,
    /// so it never has the right line itself.
    fn last_cluster_start(text: &str, clustering: DisplayTextClustering) -> usize {
        let chars = || text.chars().enumerate();
        match clustering {
            DisplayTextClustering::Independent => chars().last(),
            DisplayTextClustering::UnicodeFallback if text.is_ascii() => chars().last(),
            DisplayTextClustering::UnicodeFallback => {
                let mut tail: Option<(char, bool)> = None;
                chars()
                    .filter(|&(_, ch)| {
                        let continues = crate::composition::continues_cluster(ch, tail);
                        let lone_indicator =
                            !continues && crate::unicode::is_regional_indicator(ch as u32);
                        tail = Some((ch, lone_indicator));
                        !continues
                    })
                    .last()
            }
        }
        .map_or(0, |(char_offset, _)| char_offset)
    }

    const fn is_none(self) -> bool {
        self.left_char.is_none() && self.right_char.is_none()
    }

    /// What the lines add to the glyph of the character at `char_offset`.
    fn for_char(self, char_offset: usize, kind: DisplayRowTextNaturalAdvanceKind) -> f32 {
        match kind {
            // GNU gives a tab, a newline and a character without a glyph of
            // its own no width for the lines.
            DisplayRowTextNaturalAdvanceKind::Tab
            | DisplayRowTextNaturalAdvanceKind::ClusterContinuation
            | DisplayRowTextNaturalAdvanceKind::StandaloneZeroWidth => 0.0,
            DisplayRowTextNaturalAdvanceKind::ComplexRunMember
            | DisplayRowTextNaturalAdvanceKind::FaceColumns { .. } => {
                let edges = u8::from(self.left_char == Some(char_offset))
                    + u8::from(self.right_char == Some(char_offset));
                f32::from(edges) * self.per_edge_px
            }
        }
    }
}

/// Where one display item lies in a run of boxed faces.
#[derive(Clone, Copy, Debug)]
struct BoxRunTopology {
    membership: neomacs_display_protocol::face::BoxRunMembership,
    edges: neomacs_display_protocol::face::BoxVerticalEdges,
}

impl BoxRunTopology {
    fn of(item: &DisplayItem) -> Self {
        // GNU shows a control character through a display vector of its own,
        // and `next_element_from_display_vector` (src/xdisp.c:9270-9337) puts
        // neither line on the caret nor on the letter: the run of the text
        // around them just goes through.
        let edges = match item.kind {
            DisplayItemKind::ControlChar { .. } => {
                neomacs_display_protocol::face::BoxVerticalEdges::Neither
                    .with_membership(item.box_run_membership)
            }
            _ => item.box_vertical_edges,
        };
        Self {
            membership: item.box_run_membership,
            edges,
        }
    }

    /// What the lines add to an item that is one glyph.
    fn whole_item_advance_px(self, per_edge_px: f32) -> f32 {
        if !self.membership.is_boxed() {
            return 0.0;
        }
        let edges = u8::from(self.edges.owns_left()) + u8::from(self.edges.owns_right());
        f32::from(edges) * per_edge_px
    }
}

/// Which axis a `(space …)` length measures — GNU's `width_p` argument to
/// `calc_pixel_width_or_height`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PixelCalcAxis {
    Horizontal,
    Vertical,
}

impl PixelCalcAxis {
    const fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayRowLayout {
    pub(crate) role: GlyphRowRole,
    pub(crate) y_px: f32,
    pub(crate) height_px: f32,
    pub(crate) ascent_px: f32,
    pub(crate) char_width_px: f32,
    pub(crate) tab_policy: DisplayTabPolicy,
    /// Width of the line-number field whose glyphs precede the content in
    /// this row (0 without `display-line-numbers`).  GNU produces those
    /// glyphs into the same row and takes them back out of the pen before
    /// measuring a stretch (`x -= it->lnum_pixel_width`, xdisp.c:32846-32848).
    pub(crate) line_number_width_px: f32,
    pub(crate) base_face: RenderFaceRef,
    /// Window/face/frame pixel state for the single GNU-faithful
    /// `(space :width/:align-to …)` evaluator. Mode-line, header-line and
    /// tab-line rows resolve region symbols (`text`, `right`, fringes, …)
    /// through this context, the same authority the buffer text path uses.
    pub(crate) pixel_calc: PixelCalcContext,
    /// Window inputs needed to resolve `(image …)` operands appearing inside a
    /// `(space :width/:align-to …)` expression on this row. `None` for rows
    /// built without window context (tests, terminal frames), which matches
    /// GNU's `FRAME_WINDOW_P` guard: the operand fails and `:align-to` is not
    /// applied.
    pub(crate) space_image_params: Option<crate::display_pixel_calc::PixelCalcImageInputs>,
    /// GNU `it->line_wrap` for the row this layout produces.  The writer reads
    /// it where GNU's `produce_image_glyph` reads it -- to decide whether an
    /// overflowing image glyph is cropped or left whole; see
    /// [`DisplayRowLineWrap`].
    pub(crate) line_wrap: DisplayRowLineWrap,
}

impl DisplayRowLayout {
    /// The pixel-calc context for evaluating `spec`, with any `(image …)`
    /// operands it contains resolved to real pixel sizes.
    fn pixel_calc_for_space_spec(
        &self,
        spec: &neovm_core::emacs_core::Value,
        font: &neomacs_display_protocol::ImageFaceFont,
    ) -> PixelCalcContext {
        let Some(inputs) = self.space_image_params.as_ref() else {
            // Non-window rows have no image catalog and require no image lookup.
            return self.pixel_calc.clone();
        };
        let sizes = crate::display_pixel_calc::PixelCalcImageSizes::resolve_for_space_spec(
            spec, inputs, font,
        );
        let mut pixel_calc = self.pixel_calc.clone();
        pixel_calc.image_sizes = sizes;
        pixel_calc
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowVerticalMetrics {
    height_px: f32,
    ascent_px: f32,
}

impl DisplayRowVerticalMetrics {
    pub(crate) fn new(height_px: f32, ascent_px: f32) -> Self {
        Self {
            height_px,
            ascent_px,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_row(row: &GlyphRow) -> Self {
        Self::new(row.height_px, row.ascent_px)
    }

    pub(crate) fn height_px(self) -> f32 {
        self.height_px
    }

    pub(crate) fn ascent_px(self) -> f32 {
        self.ascent_px
    }

    fn from_glyph(glyph: &Glyph) -> Option<Self> {
        (glyph.pixel_height > 0.0).then(|| Self::new(glyph.pixel_height, glyph.pixel_ascent))
    }

    fn with_vertical_offset(self, offset_px: f32) -> Self {
        let ascent = self.ascent_px.max(0.0).min(self.height_px.max(0.0));
        let descent = (self.height_px - ascent).max(0.0);
        // GNU `take_vertical_position_into_account` (`src/xdisp.c:32363-32376`)
        // enlarges only the displaced side and retains the opposite extent,
        // matching `display_row_visible_content_metrics_opt` and
        // `OmittedVisibleExtents::record_metrics`.
        let shifted_ascent = ascent - offset_px.min(0.0);
        let shifted_descent = descent + offset_px.max(0.0);
        Self::new(shifted_ascent + shifted_descent, shifted_ascent)
    }

    pub(crate) fn include_in_row(self, row: &mut GlyphRow) {
        if self.height_px <= 0.0 {
            return;
        }
        let row_descent = (row.height_px - row.ascent_px).max(0.0);
        let glyph_ascent = self.ascent_px.max(0.0);
        let glyph_descent = (self.height_px - glyph_ascent).max(0.0);
        row.ascent_px = row.ascent_px.max(glyph_ascent);
        row.height_px = (row.ascent_px + row_descent.max(glyph_descent)).max(1.0);
    }

    /// Install this glyph as the whole text-row extent.
    ///
    /// GNU resets `it->max_ascent` and `it->max_descent` for each display line
    /// in `move_it_to` (`src/xdisp.c:11206`, `src/xdisp.c:11229`) and
    /// `display_line` (`src/xdisp.c:24117`), then takes the max of each
    /// produced glyph (`src/xdisp.c:34356-34357`). `src/xdisp.c:3936` is the
    /// `start_display` reset, not the per-line one. `window_text_pixel_size`
    /// reports that sum (`src/xdisp.c:12005`). The frame default is the
    /// height of an empty line, not a floor under a shorter glyph font.
    /// Later glyphs still go through [`Self::include_in_row`].
    pub(crate) fn replace_text_row_seed(self, row: &mut GlyphRow) {
        if self.height_px <= 0.0 {
            return;
        }
        row.height_px = self.height_px.max(1.0);
        row.ascent_px = self.ascent_px.max(0.0);
        row.text_row_extent.mark_produced();
    }
}

/// A text row still showing the frame seed. The next positive glyph replaces
/// that seed. The state lives on the row, so a later writer sees it.
fn text_row_extent_is_frame_seed(row: &GlyphRow) -> bool {
    row.role == GlyphRowRole::Text && row.text_row_extent.is_frame_seed()
}

fn display_row_glyph_count(row: &GlyphRow) -> usize {
    row.glyphs.iter().map(Vec::len).sum()
}

fn display_row_has_glyphs(row: &GlyphRow) -> bool {
    display_row_glyph_count(row) > 0 || row.omitted_visible_extents.has_any()
}

impl DisplayRowLayout {
    fn natural_text_advance_policy(&self) -> DisplayRowTextNaturalAdvancePolicy {
        DisplayRowTextNaturalAdvancePolicy::new(self.tab_policy.clone())
    }

    fn row_height_px(&self) -> f32 {
        self.height_px.max(1.0)
    }

    fn row_ascent_px(&self) -> f32 {
        self.ascent_px.max(0.0).min(self.row_height_px())
    }

    fn apply_to_row(&self, row: &mut GlyphRow) {
        row.enabled = true;
        row.role = self.role;
        row.mode_line = matches!(self.role, GlyphRowRole::ModeLine);
        row.pixel_y = self.y_px;
        if self.height_px <= 0.0 {
            if !display_row_has_glyphs(row) {
                row.height_px = 0.0;
                row.ascent_px = 0.0;
            }
            return;
        }
        // A produced text row already replaced the frame seed. A later writer
        // must not max that seed back in (`DisplayRowLayout::apply_to_row` runs
        // for every new writer). `text_row_extent_is_frame_seed` is false for
        // every non-text row, so the role test stays: chrome still takes the
        // frame floor.
        if !text_row_extent_is_frame_seed(row) && row.role == GlyphRowRole::Text {
            return;
        }
        let layout_metrics =
            DisplayRowVerticalMetrics::new(self.row_height_px(), self.row_ascent_px());
        if !display_row_has_glyphs(row) {
            row.height_px = self.row_height_px();
            row.ascent_px = self.row_ascent_px();
        } else {
            layout_metrics.include_in_row(row);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayTabPolicy {
    pub(crate) origin_x_px: f32,
    pub(crate) width_cols: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayTabAdvance {
    pub(crate) pixel_width: f32,
    pub(crate) width_cols: usize,
}

#[derive(Clone, Copy, Debug)]
struct DisplayRowTextCharAdvanceRequest<'a> {
    char_state: DisplayRowTextCharState,
    face_id: FaceId,
    position: DisplayRowPosition,
    char_offset: usize,
    byte_offset: usize,
    measurement: &'a DisplayTextRunMeasurement,
}

/// Stack-local admission result paired with its character request. It is
/// consumed by the same writer, never retained across a source callback.
#[derive(Debug)]
struct DisplayRowResolvedTextCharAdvance<'a> {
    request: DisplayRowTextCharAdvanceRequest<'a>,
    natural_advance_px: f32,
}

impl<'a> DisplayRowTextCharAdvanceRequest<'a> {
    fn new(
        char_state: DisplayRowTextCharState,
        face_id: FaceId,
        position: DisplayRowPosition,
        char_offset: usize,
        byte_offset: usize,
        measurement: &'a DisplayTextRunMeasurement,
    ) -> Self {
        Self {
            char_state,
            face_id,
            position,
            char_offset,
            byte_offset,
            measurement,
        }
    }

    fn per_char(
        char_state: DisplayRowTextCharState,
        face_id: FaceId,
        position: DisplayRowPosition,
        measurement: &'a DisplayTextRunMeasurement,
    ) -> Self {
        Self::new(char_state, face_id, position, 0, 0, measurement)
    }

    fn ch(self) -> char {
        self.char_state.ch()
    }

    fn kind(self) -> DisplayRowTextNaturalAdvanceKind {
        self.char_state.kind()
    }

    fn natural_advance_request(self) -> DisplayRowTextNaturalAdvanceRequest {
        self.char_state
            .natural_advance_request(self.position, self.face_id)
    }

    fn measured_advance(self) -> Option<f32> {
        self.measurement
            .advance_for(self.char_offset, self.byte_offset)
    }

    fn resolve_advance_px(
        self,
        policy: &DisplayRowTextNaturalAdvancePolicy,
        glyph_advance_px: impl FnMut(char, FaceId, usize) -> f32,
    ) -> f32 {
        let measured = match self.kind() {
            DisplayRowTextNaturalAdvanceKind::Tab
            | DisplayRowTextNaturalAdvanceKind::ClusterContinuation
            | DisplayRowTextNaturalAdvanceKind::StandaloneZeroWidth => None,
            DisplayRowTextNaturalAdvanceKind::ComplexRunMember
            | DisplayRowTextNaturalAdvanceKind::FaceColumns { .. } => self.measured_advance(),
        };
        measured.unwrap_or_else(|| {
            policy.resolve_with(self.natural_advance_request(), glyph_advance_px)
        })
    }

    fn resolve_advance_px_with_writer(self, writer: &mut DisplayRowWriter<'_, '_, '_>) -> f32 {
        let policy = writer.layout.natural_text_advance_policy();
        self.resolve_advance_px(&policy, |ch, face_id, columns| {
            writer.glyph_advance_px(ch, face_id, columns)
        })
    }

    fn resolve_for_admission(
        self,
        writer: &mut DisplayRowWriter<'_, '_, '_>,
        fixed_terminal_advances: Option<FixedTerminalCellAdvances>,
    ) -> DisplayRowResolvedTextCharAdvance<'a> {
        // TAB, contextual members, continuations and standalone zero-width
        // characters preserve the existing policy and callback path.
        let fixed = match self.kind() {
            DisplayRowTextNaturalAdvanceKind::FaceColumns { columns } => {
                fixed_terminal_advances.and_then(|advances| advances.advance_for_columns(columns))
            }
            DisplayRowTextNaturalAdvanceKind::Tab
            | DisplayRowTextNaturalAdvanceKind::ClusterContinuation
            | DisplayRowTextNaturalAdvanceKind::ComplexRunMember
            | DisplayRowTextNaturalAdvanceKind::StandaloneZeroWidth => None,
        };
        DisplayRowResolvedTextCharAdvance {
            request: self,
            natural_advance_px: fixed
                .unwrap_or_else(|| self.resolve_advance_px_with_writer(writer)),
        }
    }
}

impl DisplayTabPolicy {
    pub(crate) fn every(width_cols: u16) -> Self {
        Self {
            origin_x_px: 0.0,
            width_cols: width_cols.max(1),
        }
    }

    pub(crate) fn from_origin_and_tab_width(origin_x_px: f32, tab_width: i32) -> Self {
        Self {
            origin_x_px,
            width_cols: tab_width.max(1).min(i32::from(u16::MAX)) as u16,
        }
    }

    pub(crate) fn advance_from(
        &self,
        position: DisplayRowPosition,
        char_width_px: f32,
    ) -> DisplayTabAdvance {
        let char_width = TabGridPixel::from_renderer_px(char_width_px.max(1.0));
        let tab_width = char_width * i64::from(self.width_cols.max(1));
        let relative_x = position.x_px - self.origin_x_px;
        let row_x = TabGridPixel::from_renderer_px(if position.is_hscrolled_source() {
            relative_x
        } else {
            relative_x.max(0.0)
        });
        let tab_x = row_x + position.tab_coordinates.offset();
        let next_tab_x = if tab_width > TabGridPixel::ZERO {
            tab_width * (tab_x.raw() / tab_width.raw() + 1)
        } else {
            tab_x + char_width
        };
        // GNU's minimum-one-space guard (gui_produce_glyphs: a tab landing
        // exactly on a stop advances a full stop) works in integer pixels.
        // `TabGridPixel' makes that domain distinct from both renderer f32
        // coordinates and the protocol's subpixel `LayoutUnit'.
        let next_tab_x = if next_tab_x - tab_x < char_width {
            next_tab_x + tab_width
        } else {
            next_tab_x
        };
        // `next_tab_x` is in the physical-line coordinate. Translate its
        // target back to this screen row before subtracting the renderer's
        // unrounded f32 pen. This preserves GNU's integer tab grid without
        // introducing subpixel drift (12.15px still lands at pixel 24), and
        // it keeps the logical column target local to the current row.
        let screen_target_x = next_tab_x - position.tab_coordinates.offset();
        let target_x_px = self.origin_x_px + screen_target_x.to_renderer_px();
        let pixel_width = (target_x_px - position.x_px).max(0.0);
        // A hscrolled working row retains hidden source columns until output
        // projection. Continuation rows keep their existing row-local grid.
        let column_target_x = screen_target_x + position.tab_coordinates.hscroll_offset();
        let next_col =
            usize::try_from((column_target_x.raw() + char_width.raw() / 2) / char_width.raw())
                .unwrap_or(usize::MAX)
                .max(position.col.saturating_add(1));
        let to_stop = DisplayTabAdvance {
            pixel_width,
            width_cols: next_col.saturating_sub(position.col).max(1),
        };
        match position.tab_end {
            DisplayTabEnd::TabStop => to_stop,
            DisplayTabEnd::RowEdge { right_edge_px } => {
                to_stop.cut_to(right_edge_px - position.x_px, char_width_px.max(1.0))
            }
        }
    }
}

impl DisplayTabAdvance {
    /// The part of this tab in the next `room_px` pixels.
    fn cut_to(self, room_px: f32, char_width_px: f32) -> Self {
        let pixel_width = self.pixel_width.min(room_px.max(0.0));
        Self {
            pixel_width,
            width_cols: self
                .width_cols
                .min((pixel_width / char_width_px).ceil() as usize)
                .max(1),
        }
    }
}

/// What a row does with a tab that crosses its right edge.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DisplayTabOverflow {
    /// Nothing of it is drawn, as with any other character.
    #[default]
    Reject,
    /// The row is truncated: it gets the whole tab, and the edge hides the
    /// end.
    KeepWhole,
    /// The row is continued: it gets the part before the edge, and the next
    /// row starts with the same tab.
    Split,
}

/// How one character stands to the right edge of its row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EdgeAdmission {
    Fits,
    /// It is a tab, and the row ends inside it.
    CutTab,
    Crosses,
}

impl EdgeAdmission {
    /// Where to draw the character that was admitted at `position`.
    fn draw_position(self, position: DisplayRowPosition, right_edge_px: f32) -> DisplayRowPosition {
        match self {
            Self::CutTab => position.with_tab_cut_at(right_edge_px),
            Self::Fits | Self::Crosses => position,
        }
    }
}

/// How much of a tab a glyph slot stands for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayRowSlotTab {
    Whole,
    /// The next row shows the same tab again.
    CutAtRowEdge,
}

/// Where a tab ends that is about to be drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum DisplayTabEnd {
    #[default]
    TabStop,
    /// The tab does not fit. This row gets the part before the edge, and the
    /// next row starts with the rest (GNU `display_line`, "A TAB that extends
    /// past the right edge of the window").
    RowEdge { right_edge_px: f32 },
}

/// An integer pixel in GNU Emacs's tab-stop coordinate system.
///
/// Glyph shaping and GPU placement remain subpixel, but GNU xdisp computes
/// TAB stops with integer `current_x' and integer `font->space_width'.  Keeping
/// this as a separate type prevents a deterministic fixed-point coordinate
/// from being mistaken for GNU's integer-pixel domain.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct TabGridPixel(i64);

impl TabGridPixel {
    const ZERO: Self = Self(0);

    #[inline]
    fn from_renderer_px(px: f32) -> Self {
        if px.is_finite() && px.abs() < 8_388_608.0 {
            let rounded = if px >= 0.0 {
                crate::glyph_advance::round_non_negative_px(px)
            } else {
                -crate::glyph_advance::round_non_negative_px(-px)
            };
            return Self(rounded as i64);
        }
        Self(px.round() as i64)
    }

    const fn raw(self) -> i64 {
        self.0
    }

    fn to_renderer_px(self) -> f32 {
        self.0 as f32
    }
}

/// Which horizontal coordinate system a TAB uses.
///
/// GNU measures ordinary continuation-row tabs in the physical line, but
/// measures tabs inside a wrap-prefix string from the current screen row.
/// Making the choice explicit prevents a row-local x coordinate from silently
/// standing in for `continuation_lines_width`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DisplayTabCoordinates {
    #[default]
    ScreenLine,
    ContinuedPhysicalLine {
        /// GNU `continuation_lines_width`: the rows before this one.
        continued: TabGridPixel,
        /// GNU `wrap_prefix_width`: a tab does not count the prefix.
        wrap_prefix: TabGridPixel,
    },
    HscrolledPhysicalLine {
        offset: TabGridPixel,
        hscroll_offset: TabGridPixel,
    },
}

impl DisplayTabCoordinates {
    fn offset(self) -> TabGridPixel {
        match self {
            Self::ScreenLine => TabGridPixel::ZERO,
            Self::ContinuedPhysicalLine {
                continued,
                wrap_prefix,
            } => continued - wrap_prefix,
            Self::HscrolledPhysicalLine { offset, .. } => offset,
        }
    }

    /// What `(space :align-to COLUMN)` adds to the pen. Unlike a tab it counts
    /// the wrap prefix (`produce_stretch_glyph`, src/xdisp.c:32876).
    pub(crate) fn continued_px(self) -> f32 {
        match self {
            Self::ScreenLine | Self::HscrolledPhysicalLine { .. } => 0.0,
            Self::ContinuedPhysicalLine { continued, .. } => continued.to_renderer_px(),
        }
    }

    const fn hscroll_offset(self) -> TabGridPixel {
        match self {
            Self::HscrolledPhysicalLine { hscroll_offset, .. } => hscroll_offset,
            Self::ScreenLine | Self::ContinuedPhysicalLine { .. } => TabGridPixel::ZERO,
        }
    }
}

/// Walk-scoped GNU `continuation_lines_width` / `wrap_prefix_width` state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DisplayPhysicalLineTabState {
    continuation_width: TabGridPixel,
    wrap_prefix_width: TabGridPixel,
    hscroll_offset: TabGridPixel,
    /// Set for the whole window, not for one line.
    line_number_width: TabGridPixel,
}

impl DisplayPhysicalLineTabState {
    /// GNU's `current_x` includes the line number, so each continued row adds
    /// that width to `continuation_lines_width`. The tab itself subtracts it
    /// only once, for its own row.
    pub(crate) fn beside_line_numbers(width_px: f32) -> Self {
        Self {
            line_number_width: TabGridPixel::from_renderer_px(width_px.max(0.0)),
            ..Self::default()
        }
    }

    pub(crate) fn coordinates(self) -> DisplayTabCoordinates {
        if self.hscroll_offset != TabGridPixel::ZERO {
            DisplayTabCoordinates::HscrolledPhysicalLine {
                offset: self.continuation_width - self.wrap_prefix_width + self.hscroll_offset,
                hscroll_offset: self.hscroll_offset,
            }
        } else if self.continuation_width != TabGridPixel::ZERO {
            DisplayTabCoordinates::ContinuedPhysicalLine {
                continued: self.continuation_width,
                wrap_prefix: self.wrap_prefix_width,
            }
        } else {
            DisplayTabCoordinates::ScreenLine
        }
    }

    pub(crate) fn continue_after_visual_row(&mut self, width_px: f32) {
        self.continuation_width = self.continuation_width
            + self.line_number_width
            + TabGridPixel::from_renderer_px(width_px.max(0.0));
        self.wrap_prefix_width = TabGridPixel::ZERO;
    }

    pub(crate) fn record_wrap_prefix(&mut self, width_px: f32) {
        self.wrap_prefix_width = TabGridPixel::from_renderer_px(width_px.max(0.0));
    }

    /// Keep TAB stops in logical source coordinates while the screen pen
    /// starts to the left of the viewport for canonical hscroll production.
    pub(crate) fn set_hscroll_offset(&mut self, offset_px: f32) {
        self.hscroll_offset = TabGridPixel::from_renderer_px(offset_px.max(0.0));
    }

    pub(crate) fn reset_for_physical_line(&mut self) {
        *self = Self {
            line_number_width: self.line_number_width,
            ..Self::default()
        };
    }
}

impl std::ops::Add for TabGridPixel {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }
}

impl std::ops::Sub for TabGridPixel {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

impl std::ops::Mul<i64> for TabGridPixel {
    type Output = Self;

    fn mul(self, factor: i64) -> Self {
        Self(self.0.saturating_mul(factor))
    }
}

/// Pure per-item proof from a concrete no-font terminal measurer. Values are
/// resolved independently per column count, retaining fractional quantization.
/// This owns no face/font/Lisp state and is never retained across an append.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FixedTerminalCellAdvances {
    one_column_px: f32,
    two_columns_px: f32,
}

impl FixedTerminalCellAdvances {
    pub(crate) fn new(one_column_px: f32, two_columns_px: f32) -> Option<Self> {
        (one_column_px.is_finite()
            && one_column_px >= 0.0
            && two_columns_px.is_finite()
            && two_columns_px >= 0.0)
            .then_some(Self {
                one_column_px,
                two_columns_px,
            })
    }

    fn advance_for_columns(self, columns: usize) -> Option<f32> {
        match columns {
            1 => Some(self.one_column_px),
            2 => Some(self.two_columns_px),
            _ => None,
        }
    }
}

/// What a face contributes to a row independent of the characters in it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FaceCaptureMetrics {
    pub(crate) space_width_px: Option<f32>,
    /// Vertical metrics of the primary font alone.
    pub(crate) vertical: Option<DisplayRowVerticalMetrics>,
    /// The same with `:box` and `overline-margin`, for a stretched space.
    pub(crate) space_width_vertical: Option<DisplayRowVerticalMetrics>,
    pub(crate) box_line_advance_px: f32,
}

pub(crate) trait DisplayGlyphMeasurer {
    /// Opened font of the current display iterator face for image operands.
    fn face_image_font_context(
        &mut self,
        _face_id: FaceId,
    ) -> Result<neomacs_display_protocol::ImageFaceFont, crate::font::metrics::ImageFontUnavailable>
    {
        // Fontless test/terminal measurers cannot certify an editor image font.
        Err(crate::font::metrics::ImageFontUnavailable::MissingService)
    }

    fn glyph_advance_px(
        &mut self,
        ch: char,
        face_id: FaceId,
        columns: u8,
        fallback_advance_px: f32,
    ) -> Option<f32>;

    /// Certifies the exact `glyph_advance_px` results for every ordinary
    /// one-/two-column character of this face for the complete append, using
    /// the supplied writer fallback per column and this measurer's current
    /// width/quantization policy. The pair must remain valid without further
    /// lookups, mutation, or required per-character callbacks. Obtaining and
    /// using it must preserve every required callback and its ordering.
    ///
    /// The scalar constructor checks finiteness, not this semantic promise.
    /// A backend tag alone grants no proof. Custom/prepared measurers retain
    /// their original character callbacks through the conservative None.
    fn fixed_terminal_cell_advances(
        &self,
        _face_id: FaceId,
        _fallback_char_width_px: f32,
    ) -> Option<FixedTerminalCellAdvances> {
        None
    }

    fn glyph_vertical_metrics_px(
        &mut self,
        _ch: char,
        _face_id: FaceId,
    ) -> Option<DisplayRowVerticalMetrics> {
        None
    }

    /// Realized face fallback vertical metrics `(height, ascent)` matching
    /// `FrameFaceAttempt::face_vertical_metrics`, used when an omitted glyph
    /// has `pixel_height == 0.0` in geometry-only mode.
    fn face_fallback_vertical_metrics_px(&self, _face_id: FaceId) -> Option<(f32, f32)> {
        None
    }

    /// Global metrics of the face's primary font, independent of which font
    /// would cover a concrete character.
    fn face_vertical_metrics_px(&mut self, _face_id: FaceId) -> Option<DisplayRowVerticalMetrics> {
        None
    }

    /// What each vertical line of this face's box adds to the advance of the
    /// glyph that has it. Terminal faces have no box lines.
    fn box_line_advance_px(&self, _face_id: FaceId) -> f32 {
        0.0
    }

    /// Decorated vertical metrics of the face's primary font for a stretched
    /// `(space-width FACTOR)` space glyph, including `:box` and `overline-margin`
    /// (GNU `gui_produce_glyphs`, `src/xdisp.c:33711-33739`).
    fn space_width_vertical_metrics_px(
        &mut self,
        face_id: FaceId,
    ) -> Option<DisplayRowVerticalMetrics> {
        self.face_vertical_metrics_px(face_id)
    }

    /// The metrics of a face that `RowProgram` captures, in one font lookup.
    fn face_capture_metrics_px(&mut self, face_id: FaceId) -> FaceCaptureMetrics {
        FaceCaptureMetrics {
            space_width_px: self.face_space_width_px(face_id),
            vertical: self.face_vertical_metrics_px(face_id),
            space_width_vertical: self.space_width_vertical_metrics_px(face_id),
            box_line_advance_px: self.box_line_advance_px(face_id),
        }
    }

    /// The face primary font's space advance.  This deliberately differs
    /// from `glyph_advance_px(' ', ...)`, which may select an ASCII fallback
    /// when the requested face is a symbol-only font.
    fn face_space_width_px(&mut self, _face_id: FaceId) -> Option<f32> {
        None
    }

    /// The coordinate domain GNU uses for display geometry.  This controls
    /// both which modifiers are meaningful and where integer truncation
    /// happens; callers must exhaustively choose pixels or terminal cells.
    fn display_geometry_backend(&self) -> DisplayGeometryBackend {
        DisplayGeometryBackend::WindowSystemPixels
    }

    /// Whether printable-ASCII (`0x20..0x7f`) independent runs resolve every
    /// character identically via [`Self::glyph_advance_px`] without calling
    /// [`Self::text_run_advances_px`].
    ///
    /// Returns `false` by default so mock measurers returning custom measured
    /// run plans preserve their test overrides; [`DisplayRowGlyphMeasurer`]
    /// returns `true` because `for_mixed_text` always classifies printable
    /// ASCII as `OrdinaryChar` and calls `glyph_advance_for_face`.
    fn printable_ascii_uses_per_char_advances(&self) -> bool {
        false
    }

    /// Pre-resolved horizontal advances and vertical metrics for a printable
    /// ASCII (`0x20..=0x7E`) run in `face_id`, queried once per run instead of
    /// once per character.
    fn printable_ascii_face_metrics(
        &mut self,
        _face_id: FaceId,
        _fallback_char_width_px: f32,
    ) -> Option<PrintableAsciiFaceMetrics> {
        None
    }

    fn text_run_advances_px(
        &mut self,
        _text: &str,
        _face_id: FaceId,
        _fallback_char_width_px: f32,
    ) -> DisplayTextRunMeasurement {
        DisplayTextRunMeasurement::PerChar
    }
}

/// First printable ASCII byte (`' '`).
pub(crate) const PRINTABLE_ASCII_START: u8 = 0x20;
/// Last printable ASCII byte (`'~'`).
pub(crate) const PRINTABLE_ASCII_END: u8 = 0x7E;
/// Number of printable ASCII bytes (`0x20..=0x7E`).
pub(crate) const PRINTABLE_ASCII_COUNT: usize =
    (PRINTABLE_ASCII_END - PRINTABLE_ASCII_START) as usize + 1;

/// A validated printable-ASCII byte in `0x20..=0x7E`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PrintableAsciiByte(u8);

impl PrintableAsciiByte {
    #[inline]
    pub(crate) const fn index(self) -> usize {
        (self.0 - PRINTABLE_ASCII_START) as usize
    }

    #[inline]
    pub(crate) const fn as_char(self) -> char {
        self.0 as char
    }
}

/// A validated string slice whose every byte is printable ASCII (`0x20..=0x7E`).
#[derive(Clone, Copy, Debug)]
struct PrintableAsciiStr<'a>(&'a str);

impl<'a> PrintableAsciiStr<'a> {
    #[inline]
    fn try_new(text: &'a str) -> Option<Self> {
        text.as_bytes()
            .iter()
            .all(|&b| (PRINTABLE_ASCII_START..=PRINTABLE_ASCII_END).contains(&b))
            .then_some(Self(text))
    }

    #[inline]
    fn bytes(self) -> impl Iterator<Item = PrintableAsciiByte> + 'a {
        self.0.as_bytes().iter().copied().map(PrintableAsciiByte)
    }
}

/// Pre-resolved horizontal advances for printable ASCII (`0x20..=0x7E`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum PrintableAsciiAdvances {
    /// Monospace or terminal-cell face: every printable ASCII byte shares the
    /// exact same resolved advance in pixels.
    Uniform(f32),
    /// Proportional face: resolved quantized advance for byte `b` at
    /// `b - PRINTABLE_ASCII_START`.
    PerByte([f32; PRINTABLE_ASCII_COUNT]),
}

impl PrintableAsciiAdvances {
    #[inline]
    pub(crate) fn advance_for_byte(&self, byte: PrintableAsciiByte) -> f32 {
        match self {
            Self::Uniform(w) => *w,
            Self::PerByte(table) => table[byte.index()],
        }
    }
}

/// Per-face pre-resolved printable-ASCII advances and vertical metrics.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrintableAsciiFaceMetrics {
    pub(crate) advances: PrintableAsciiAdvances,
    pub(crate) vertical: Option<DisplayRowVerticalMetrics>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayGeometryBackend {
    WindowSystemPixels,
    TerminalCells,
}

pub(crate) enum DisplayRowItemMeasurement {
    Default,
    TextRun(DisplayTextRunMeasurement),
}

#[cfg(test)]
pub(crate) struct FixedGlyphAdvance {
    ch: char,
    face_id: FaceId,
    advance_px: f32,
}

#[cfg(test)]
impl FixedGlyphAdvance {
    pub(crate) fn new(ch: char, face_id: FaceId, advance_px: f32) -> Self {
        Self {
            ch,
            face_id,
            advance_px,
        }
    }
}

#[cfg(test)]
impl DisplayGlyphMeasurer for FixedGlyphAdvance {
    fn glyph_advance_px(
        &mut self,
        ch: char,
        face_id: FaceId,
        _columns: u8,
        _fallback_advance_px: f32,
    ) -> Option<f32> {
        (self.ch == ch && self.face_id == face_id).then_some(self.advance_px)
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct FixedGlyphAdvances {
    advances: std::collections::HashMap<(char, FaceId), f32>,
}

#[cfg(test)]
impl FixedGlyphAdvances {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn insert(&mut self, ch: char, face_id: FaceId, advance_px: f32) {
        self.advances.insert((ch, face_id), advance_px);
    }
}

#[cfg(test)]
impl DisplayGlyphMeasurer for FixedGlyphAdvances {
    fn glyph_advance_px(
        &mut self,
        ch: char,
        face_id: FaceId,
        _columns: u8,
        _fallback_advance_px: f32,
    ) -> Option<f32> {
        self.advances.get(&(ch, face_id)).copied()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DisplayRowWriteMetrics {
    width_px: f32,
    width_cols: usize,
}

fn glyph_column_width(glyph: &Glyph, char_width_px: f32) -> usize {
    // A complex-run member's padding cell carries its own grapheme (a
    // non-blank Char or Composite) plus a POSITIVE `pixel_width` so the
    // GUI advances x and the TTY can decompose the run one cell each.
    // But the run's base `Composite` already accounts for the whole
    // run's width via `composed_cluster_cols` (= GNU's `cmp->width`,
    // set once in `produce_composite_glyph`, src/term.c:1859; the
    // caller advances `it->current_x` by it a single time, :1762).
    // Counting these padding cells again would double-count the run
    // (the etc/HELLO Arabic/Indic left-shift): so they contribute 0
    // cols and 0 px, just like the old zero-width padding shape did.
    if glyph_row_writer::is_run_member_padding(glyph) {
        return 0;
    }
    match &glyph.glyph_type {
        GlyphType::Stretch { width_cols } => usize::from((*width_cols).max(1)),
        GlyphType::AutomaticComposite { terminal, .. } => usize::from(terminal.width_cols),
        GlyphType::Image { width_cols, .. }
        | GlyphType::Video { width_cols, .. }
        | GlyphType::Xwidget { width_cols, .. } => usize::from((*width_cols).max(1)),
        GlyphType::Glyphless { .. } if glyph.pixel_width > 0.0 => {
            (glyph.pixel_width / char_width_px.max(1.0)).ceil().max(1.0) as usize
        }
        // A composed grapheme cluster advances the column by GNU's
        // `cmp->width` (= `string-width` of the cluster), not a single
        // cell — combining marks within it contribute 0.
        GlyphType::Composite { text } => crate::composition::composed_cluster_cols(text),
        GlyphType::Char { ch } if base_width_cols(*ch) == 0 => 0,
        _ if glyph.padding && glyph.pixel_width <= 0.0 => 0,
        _ if glyph.wide => 2,
        _ => 1,
    }
}

impl DisplayRowWriteMetrics {
    pub(crate) const fn new(width_px: f32, width_cols: usize) -> Self {
        Self {
            width_px,
            width_cols,
        }
    }

    pub(crate) fn width_px(self) -> f32 {
        self.width_px
    }

    pub(crate) fn width_cols(self) -> usize {
        self.width_cols
    }

    pub(crate) fn has_positive_width(self) -> bool {
        self.width_px > 0.0
    }

    pub(crate) fn is_empty(self) -> bool {
        self.width_px <= 0.0 && self.width_cols == 0
    }

    fn from_glyphs(glyphs: &[Glyph], char_width_px: f32) -> Self {
        glyphs.iter().fold(Self::default(), |mut metrics, glyph| {
            if glyph_row_writer::is_run_member_padding(glyph) {
                return metrics;
            }
            let width_cols = glyph_column_width(glyph, char_width_px);
            let width_px = if glyph.pixel_width > 0.0 {
                glyph.pixel_width
            } else {
                width_cols as f32 * char_width_px.max(1.0)
            };
            metrics.width_cols += width_cols;
            metrics.width_px += width_px;
            metrics
        })
    }

    fn add(&mut self, other: Self) {
        self.width_px += other.width_px;
        self.width_cols += other.width_cols;
    }

    /// Growth of one materialized glyph area since `before`.
    ///
    /// Most characters append a new tail glyph, but a contextual-script run
    /// grows the earlier Composite base and appends a zero-accounting padding
    /// cell.  Taking the captured existing-glyph delta makes both
    /// representations report the same incremental progress to the
    /// source-position authority without rescanning the whole row.
    fn growth_since(self, before: Self) -> Self {
        Self::new(
            (self.width_px - before.width_px).max(0.0),
            self.width_cols.saturating_sub(before.width_cols),
        )
    }
}

/// Metric state captured immediately before one text character is emitted.
///
/// A text write can append tail glyphs and, for contextual shaping or a
/// grapheme continuation, grow exactly one existing non-padding tail glyph.
/// Encoding those two mutation regions here avoids taking whole-row metric
/// snapshots before and after every character.  The `must_use` contract makes
/// the caller finish metric accounting after layout/clipping mutations.
#[must_use = "finish the pending row write after all glyph mutations"]
#[derive(Clone, Copy, Debug)]
struct PendingDisplayRowWriteMetrics {
    appended_from: usize,
    existing_tail: Option<ExistingGlyphMetricCheckpoint>,
}

#[derive(Clone, Copy, Debug)]
struct ExistingGlyphMetricCheckpoint {
    index: usize,
    metrics: DisplayRowWriteMetrics,
}

impl PendingDisplayRowWriteMetrics {
    fn capture(
        glyphs: &[Glyph],
        char_width_px: f32,
        kind: DisplayRowTextNaturalAdvanceKind,
    ) -> Self {
        let existing_tail = matches!(
            kind,
            DisplayRowTextNaturalAdvanceKind::ClusterContinuation
                | DisplayRowTextNaturalAdvanceKind::ComplexRunMember
        )
        .then(|| {
            glyphs
                .iter()
                .rposition(|glyph| !glyph.padding)
                .map(|index| ExistingGlyphMetricCheckpoint {
                    index,
                    metrics: DisplayRowWriteMetrics::from_glyphs(
                        std::slice::from_ref(&glyphs[index]),
                        char_width_px,
                    ),
                })
        })
        .flatten();

        Self {
            appended_from: glyphs.len(),
            existing_tail,
        }
    }

    fn finish(self, glyphs: &[Glyph], char_width_px: f32) -> DisplayRowWriteMetrics {
        let mut written =
            DisplayRowWriteMetrics::from_glyphs(&glyphs[self.appended_from..], char_width_px);
        if let Some(checkpoint) = self.existing_tail
            && let Some(glyph) = glyphs.get(checkpoint.index)
        {
            let current =
                DisplayRowWriteMetrics::from_glyphs(std::slice::from_ref(glyph), char_width_px);
            written.add(current.growth_since(checkpoint.metrics));
        }
        written
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DisplayRowGlyphCheckpoint {
    area_lengths: [usize; 3],
    displays_text: bool,
    ends_in_newline_from_string: bool,
    ends_in_ellipsis: bool,
    pointer_appearances_len: usize,
    images_len: usize,
    string_sources_len: usize,
    omitted_visible_extents: neomacs_display_protocol::glyph_matrix::OmittedRowVisibleExtents,
    /// Frame seed versus produced glyphs. A rollback that restores the
    /// pre-item height must restore this too, or the next glyph includes
    /// into the seed instead of replacing it (`replace_text_row_seed`).
    text_row_extent: TextRowExtent,
}

impl DisplayRowGlyphCheckpoint {
    pub(crate) fn capture(row: &GlyphRow) -> Self {
        Self {
            area_lengths: [
                row.glyphs[GlyphArea::LeftMargin.index()].len(),
                row.glyphs[GlyphArea::Text.index()].len(),
                row.glyphs[GlyphArea::RightMargin.index()].len(),
            ],
            displays_text: row.displays_text,
            ends_in_newline_from_string: row.ends_in_newline_from_string,
            ends_in_ellipsis: row.ends_in_ellipsis,
            pointer_appearances_len: row.pointer_appearances().len(),
            images_len: row.images().len(),
            string_sources_len: row.string_sources().len(),
            omitted_visible_extents: row.omitted_visible_extents,
            text_row_extent: row.text_row_extent.0,
        }
    }

    pub(crate) fn text_glyph_count(self) -> usize {
        self.area_lengths[GlyphArea::Text.index()]
    }

    pub(crate) fn restore(self, row: &mut GlyphRow) {
        row.glyphs[GlyphArea::LeftMargin.index()].truncate(self.area_lengths[0]);
        row.glyphs[GlyphArea::Text.index()].truncate(self.area_lengths[1]);
        row.glyphs[GlyphArea::RightMargin.index()].truncate(self.area_lengths[2]);
        row.displays_text = self.displays_text;
        row.ends_in_newline_from_string = self.ends_in_newline_from_string;
        row.ends_in_ellipsis = self.ends_in_ellipsis;
        row.truncate_pointer_appearances(self.pointer_appearances_len);
        row.truncate_images(self.images_len);
        row.truncate_string_sources(self.string_sources_len);
        row.omitted_visible_extents = self.omitted_visible_extents;
        row.text_row_extent = TextRowExtentState(self.text_row_extent);
    }

    /// Keep only glyphs appended after this checkpoint while retaining the
    /// row-local dependency tables that those glyphs reference.
    ///
    /// A rendered structural fragment can contain string-source, pointer, or
    /// image tokens whose indices are meaningful only with the source row's
    /// side tables.  Draining the earlier glyphs instead of rebuilding the
    /// fragment preserves those typed references without exposing raw table
    /// indices to callers.  Unreferenced earlier entries are harmless and are
    /// preferable to an incomplete fragment.
    pub(crate) fn retain_added_glyphs(self, row: &mut GlyphRow) {
        for area in GlyphArea::ALL {
            let area_index = area.index();
            let added_from = self.area_lengths[area_index].min(row.glyphs[area_index].len());
            row.glyphs[area_index].drain(..added_from);
        }
        row.displays_text = false;
    }

    pub(crate) fn first_new_text_glyph(
        self,
        row: &GlyphRow,
    ) -> Option<&neomacs_display_protocol::glyph_matrix::Glyph> {
        row.glyphs[GlyphArea::Text.index()].get(self.area_lengths[GlyphArea::Text.index()])
    }

    /// Derive a checkpoint `added` text glyphs further along than `self`. Used by
    /// the whole-text-run word-wrap path, which records candidates *after* the
    /// run is appended: the base checkpoint snapshots the row before the run, and
    /// each candidate supplies the writer's actual primitive offset, including
    /// padding and composition. Any added text glyph
    /// means the row now displays text.
    pub(crate) fn with_added_text_glyphs(
        self,
        added: usize,
        after_append: DisplayRowGlyphCheckpoint,
    ) -> Self {
        let mut area_lengths = self.area_lengths;
        area_lengths[GlyphArea::Text.index()] += added;
        Self {
            area_lengths,
            displays_text: self.displays_text || added > 0,
            ends_in_newline_from_string: self.ends_in_newline_from_string,
            ends_in_ellipsis: self.ends_in_ellipsis,
            pointer_appearances_len: if added > 0 {
                after_append.pointer_appearances_len
            } else {
                self.pointer_appearances_len
            },
            images_len: if added > 0 {
                after_append.images_len
            } else {
                self.images_len
            },
            string_sources_len: if added > 0 {
                after_append.string_sources_len
            } else {
                self.string_sources_len
            },
            omitted_visible_extents: if added > 0 {
                after_append.omitted_visible_extents
            } else {
                self.omitted_visible_extents
            },
            text_row_extent: if added > 0 {
                after_append.text_row_extent
            } else {
                self.text_row_extent
            },
        }
    }
}

pub(crate) fn new_display_row(layout: &DisplayRowLayout) -> GlyphRow {
    let mut row = new_display_row_for_role(layout.role);
    layout.apply_to_row(&mut row);
    row
}

pub(crate) fn new_display_row_for_role(role: GlyphRowRole) -> GlyphRow {
    let mut row = GlyphRow::new(role);
    row.enabled = true;
    row
}

pub(crate) fn display_row_text_glyph_count(row: &GlyphRow) -> usize {
    row.glyphs[GlyphArea::Text.index()].len()
}

pub(crate) fn display_row_text_is_empty(row: &GlyphRow) -> bool {
    display_row_text_glyph_count(row) == 0
}

/// A row extent measured in terminal/display columns, not backing-vector
/// glyphs.  A single stretch glyph can occupy many columns, so keeping this as
/// a distinct type prevents structural decorators from accidentally treating
/// `Vec<Glyph>::len()` as a screen coordinate.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct DisplayRowColumnCount(usize);

impl DisplayRowColumnCount {
    pub(crate) fn from_text_area(row: &GlyphRow, char_width_px: f32) -> Self {
        Self::of_glyphs(&row.glyphs[GlyphArea::Text.index()], char_width_px)
    }

    fn of_glyphs(glyphs: &[Glyph], char_width_px: f32) -> Self {
        Self(
            glyphs
                .iter()
                .map(|glyph| glyph_column_width(glyph, char_width_px))
                .sum(),
        )
    }

    pub(crate) const fn get(self) -> usize {
        self.0
    }
}

/// Result of trimming `GlyphArea::Text` to a target column budget.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TrimmedTextRow {
    pub(crate) popped_wide: bool,
    pub(crate) text_cols: DisplayRowColumnCount,
}

/// Cut `TEXT_AREA` at its end until it fits `target` columns.
///
/// Measures `GlyphArea::Text` strictly (never `LeftMargin` or `RightMargin`),
/// matching GNU's TTY truncation path (`src/xdisp.c:26608-26650`), which
/// operates exclusively on `row->glyphs[TEXT_AREA]` / `row->used[TEXT_AREA]`.
/// Runs in a single O(text_len) pass by subtracting each popped glyph's column
/// width instead of rescanning the row on every pop.
///
/// Returns whether any popped glyph was a wide glyph or a wide-glyph padding
/// cell (GNU's TTY truncation overwrites the cut wide character's cells with
/// the truncation glyph — `src/xdisp.c:26611-26641`, issue #446) along with
/// the remaining `TEXT_AREA` column count.
pub(crate) fn trim_display_row_text_to_columns(
    row: &mut GlyphRow,
    target: usize,
    char_width_px: f32,
) -> TrimmedTextRow {
    trim_glyphs_to_columns(
        &mut row.glyphs[GlyphArea::Text.index()],
        target,
        char_width_px,
    )
}

/// Cut the glyphs of one area at their end until they fit `target` columns.
pub(crate) fn trim_glyphs_to_columns(
    text_area: &mut Vec<Glyph>,
    target: usize,
    char_width_px: f32,
) -> TrimmedTextRow {
    let mut text_cols = DisplayRowColumnCount::of_glyphs(text_area, char_width_px).get();
    let mut popped_wide = false;
    while text_cols > target {
        let Some(glyph) = text_area.pop() else {
            text_cols = 0;
            break;
        };
        text_cols = text_cols.saturating_sub(glyph_column_width(&glyph, char_width_px));
        popped_wide |= glyph.wide || glyph.padding;
        if let Some(kept) = leading_columns_of_blank(glyph, target.saturating_sub(text_cols)) {
            text_area.push(kept);
            text_cols = target;
        }
    }
    TrimmedTextRow {
        popped_wide,
        text_cols: DisplayRowColumnCount(text_cols),
    }
}

/// The first `cols` columns of a tab, a `space` or a face's fill. Each of them
/// is a glyph of its own on a GNU terminal, so a cut leaves those before it.
fn leading_columns_of_blank(mut glyph: Glyph, cols: usize) -> Option<Glyph> {
    let GlyphType::Stretch { width_cols } = &mut glyph.glyph_type else {
        return None;
    };
    let kept = u16::try_from(cols)
        .ok()
        .filter(|kept| (1..*width_cols).contains(kept))?;
    glyph.pixel_width *= f32::from(kept) / f32::from(*width_cols);
    *width_cols = kept;
    Some(glyph)
}

/// Take the `$` of a truncated row off its end. A `$` of the text itself is
/// not that mark.
pub(crate) fn pop_display_row_truncation_mark(row: &mut GlyphRow) -> Option<Glyph> {
    row.glyphs[GlyphArea::Text.index()].pop_if(|glyph| {
        matches!(glyph.provenance, GlyphProvenance::Mark)
            && matches!(glyph.glyph_type, GlyphType::Char { ch: '$' })
    })
}

pub(crate) fn apply_display_row_source_slot_bounds(
    row: &mut GlyphRow,
    slots: &[DisplayRowGlyphSlot],
) {
    let Some((start, end)) = display_row_buffer_source_slot_bounds(slots) else {
        return;
    };
    set_display_row_buffer_source_bounds(row, start, end);
}

pub(crate) fn merge_display_row_source_slot_bounds(
    row: &mut GlyphRow,
    slots: &[DisplayRowGlyphSlot],
) {
    let Some((start, end)) = display_row_buffer_source_slot_bounds(slots) else {
        return;
    };
    merge_display_row_buffer_source_bounds(row, start, end);
}

fn display_row_buffer_source_slot_bounds(slots: &[DisplayRowGlyphSlot]) -> Option<(usize, usize)> {
    slots.iter().fold(None::<(usize, usize)>, |bounds, slot| {
        let DisplaySourcePosition::Buffer { char_pos, .. } = slot.source else {
            return bounds;
        };
        let start = char_pos.get();
        let end = start.saturating_add(slot.consumed_chars());
        Some(match bounds {
            Some((old_start, old_end)) => (old_start.min(start), old_end.max(end)),
            None => (start, end),
        })
    })
}

fn merge_display_row_buffer_source_bounds(row: &mut GlyphRow, start: usize, end: usize) {
    // Row bounds are real from the row's BEGIN (stamped with the walk-start
    // position), so glyph spans always MERGE — never replace. No numeric
    // "unset" state exists to test for.
    set_display_row_buffer_source_bounds(
        row,
        row.start_charpos.min(start),
        row.end_charpos.max(end),
    );
}

fn set_display_row_buffer_source_bounds(row: &mut GlyphRow, start: usize, end: usize) {
    row.start_charpos = start;
    row.end_charpos = end;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DisplayRowPosition {
    x_px: f32,
    col: usize,
    tab_coordinates: DisplayTabCoordinates,
    tab_end: DisplayTabEnd,
}

impl DisplayRowPosition {
    pub(crate) const fn new(x_px: f32, col: usize) -> Self {
        Self {
            x_px,
            col,
            tab_coordinates: DisplayTabCoordinates::ScreenLine,
            tab_end: DisplayTabEnd::TabStop,
        }
    }

    /// The same position for a tab that is cut at the edge of the row.
    pub(crate) const fn with_tab_cut_at(mut self, right_edge_px: f32) -> Self {
        self.tab_end = DisplayTabEnd::RowEdge { right_edge_px };
        self
    }

    pub(crate) fn x_px(self) -> f32 {
        self.x_px
    }

    pub(crate) fn col(self) -> usize {
        self.col
    }

    pub(crate) const fn with_tab_coordinates(
        mut self,
        tab_coordinates: DisplayTabCoordinates,
    ) -> Self {
        self.tab_coordinates = tab_coordinates;
        self
    }

    pub(crate) const fn tab_coordinates(self) -> DisplayTabCoordinates {
        self.tab_coordinates
    }

    pub(crate) const fn on_screen_line_tab_grid(mut self) -> Self {
        self.tab_coordinates = DisplayTabCoordinates::ScreenLine;
        self
    }

    pub(crate) const fn is_hscrolled_source(self) -> bool {
        matches!(
            self.tab_coordinates,
            DisplayTabCoordinates::HscrolledPhysicalLine { .. }
        )
    }

    /// Move the renderer pen while retaining the TAB coordinate space.
    ///
    /// A continued physical line's TAB origin is walk state, not a property
    /// of its current screen-row x/column.  Fit probes and alternate row
    /// routes use this instead of reconstructing a screen-local position.
    pub(crate) const fn at_screen_position(mut self, x_px: f32, col: usize) -> Self {
        self.x_px = x_px;
        self.col = col;
        self
    }

    pub(crate) fn advance_by(self, metrics: DisplayRowWriteMetrics) -> Self {
        Self {
            x_px: self.x_px + metrics.width_px,
            col: self.col + metrics.width_cols,
            ..self
        }
    }

    pub(crate) fn saturating_width_to(self, end: Self) -> DisplayRowWriteMetrics {
        DisplayRowWriteMetrics::new(
            (end.x_px - self.x_px).max(0.0),
            end.col.saturating_sub(self.col),
        )
    }
}

fn append_start_position(
    requested: DisplayRowPosition,
    current_tail: DisplayRowPosition,
) -> DisplayRowPosition {
    if current_tail.col > requested.col || current_tail.x_px > requested.x_px {
        // Row-local structural glyphs may advance the screen pen, but the
        // source walk remains the authority for GNU's physical-line TAB
        // coordinate. Reconcile geometry without replacing that typed state.
        requested.at_screen_position(current_tail.x_px, current_tail.col)
    } else {
        requested
    }
}

/// Chooses which coordinate authority starts an append into an existing row.
///
/// Structural glyphs can share `TEXT_AREA` with source glyphs without belonging
/// to the source walk.  GNU line numbers are the canonical example: they advance
/// the glyph-row tail, while the buffer iterator has already moved its requested
/// pixel origin past the reserved gutter.  Reconciling those two positions
/// would count the gutter twice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowAppendStartPolicy {
    /// Continue after every glyph already materialized in the target area.
    ReconcileWithRowTail,
    /// Trust the source walk's position; structural glyphs are already reflected
    /// in that position's coordinate origin.
    SourcePosition,
    /// Fresh window chrome can use source progress only while its render-local
    /// exact-integer prefix certificate proves equality with the row tail.
    /// Without that certificate this variant always reconciles.
    ExactIntegerFreshChrome,
}

impl DisplayRowAppendStartPolicy {
    fn resolve(
        self,
        requested: DisplayRowPosition,
        current_tail: impl FnOnce() -> DisplayRowPosition,
    ) -> DisplayRowPosition {
        match self {
            Self::ReconcileWithRowTail | Self::ExactIntegerFreshChrome => {
                append_start_position(requested, current_tail())
            }
            Self::SourcePosition => requested,
        }
    }
}

/// Owned proof for one fresh chrome row's exact-integer ordinary-glyph prefix.
/// Consume it after every item; failure cannot leave a stale valid certificate.
#[derive(Debug)]
pub(super) struct ExactIntegerChromePen {
    len: usize,
    x_px: f32,
    col: usize,
    char_width_px: f32,
    tail: Option<(char, DisplayRowWriteMetrics)>,
}

static_assertions::assert_impl_all!(ExactIntegerChromePen: Send, Sync, std::fmt::Debug);
static_assertions::assert_not_impl_any!(ExactIntegerChromePen: Clone, Copy);

impl ExactIntegerChromePen {
    const MAX_EXACT_INTEGER: f32 = 16_777_216.0;

    pub(super) fn new(
        row: &GlyphRow,
        area: GlyphArea,
        start: DisplayRowPosition,
        tab_origin_x_px: f32,
        char_width_px: f32,
    ) -> Option<Self> {
        if area != GlyphArea::Text
            || !matches!(
                row.role,
                GlyphRowRole::ModeLine | GlyphRowRole::HeaderLine | GlyphRowRole::TabLine
            )
            || row.glyphs.iter().any(|glyphs| !glyphs.is_empty())
            || row.pixel_x != 0.0
            || row.start_col != 0
            || start.x_px() != 0.0
            || start.col() != 0
            || tab_origin_x_px != 0.0
            || !char_width_px.is_finite()
            || char_width_px <= 0.0
        {
            return None;
        }
        Some(Self {
            len: 0,
            x_px: 0.0,
            col: 0,
            char_width_px,
            tail: None,
        })
    }

    fn eligible_glyph(&self, glyph: &Glyph) -> Option<(char, DisplayRowWriteMetrics)> {
        let GlyphType::Char { ch } = &glyph.glyph_type else {
            return None;
        };
        if glyph.padding || glyph.wide || base_width_cols(*ch) != 1 {
            return None;
        }
        // The checked Char and flags force canonical row-tail accounting to
        // one column. Specialize that case instead of folding a glyph slice.
        let width = if glyph.pixel_width > 0.0 {
            glyph.pixel_width
        } else {
            self.char_width_px.max(1.0)
        };
        // Establish the conversion domain first. Every integer through 2^24
        // is exactly representable, so this round trip also proves integrality.
        if !width.is_finite() || width < 0.0 || width > Self::MAX_EXACT_INTEGER {
            return None;
        }
        if (width as u32) as f32 != width {
            return None;
        }
        Some((*ch, DisplayRowWriteMetrics::new(width, 1)))
    }

    // This tail was previously certified. Same character inherits its static
    // one-column width; equality with its recorded width inherits the finite,
    // integral and bounded proof. Normalize raw fallback widths anew.
    fn tail_is_unchanged(&self, glyph: &Glyph) -> bool {
        let Some((recorded_ch, recorded_metrics)) = self.tail else {
            return false;
        };
        let GlyphType::Char { ch } = &glyph.glyph_type else {
            return false;
        };
        if *ch != recorded_ch || glyph.padding || glyph.wide {
            return false;
        }
        let width = if glyph.pixel_width > 0.0 {
            glyph.pixel_width
        } else {
            self.char_width_px.max(1.0)
        };
        width == recorded_metrics.width_px()
    }

    pub(super) fn after_append(mut self, row: &GlyphRow, end: DisplayRowPosition) -> Option<Self> {
        let glyphs = &row.glyphs[GlyphArea::Text.index()];
        if row.pixel_x != 0.0
            || row.start_col != 0
            || !row.glyphs[GlyphArea::LeftMargin.index()].is_empty()
            || !row.glyphs[GlyphArea::RightMargin.index()].is_empty()
            || glyphs.len() < self.len
            || (self.len > 0 && !self.tail_is_unchanged(&glyphs[self.len - 1]))
        {
            return None;
        }
        // An eligible prefix has no padding or composite base. The existing
        // glyph a contextual text write can grow is therefore its last glyph
        // (see PendingDisplayRowWriteMetrics), checked above. Visit only new
        // glyphs here, never rescan the certified prefix.
        for glyph in &glyphs[self.len..] {
            let (ch, metrics) = self.eligible_glyph(glyph)?;
            let width = metrics.width_px();
            // Guard BEFORE addition: rounded overflow could otherwise land
            // back on the largest exactly representable integer endpoint.
            if width > Self::MAX_EXACT_INTEGER - self.x_px {
                return None;
            }
            self.x_px += width;
            self.col = self.col.checked_add(metrics.width_cols())?;
            self.tail = Some((ch, metrics));
        }
        if end.x_px() != self.x_px || end.col() != self.col {
            return None;
        }
        self.len = glyphs.len();
        Some(self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowAppendStatus {
    Complete,
    Clipped,
    RowBreak,
}

/// Admission and publication are different: a cropped source primitive still
/// provides cursor evidence without publishing an ordinary hit span.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DisplayRowSlotVisibility {
    #[default]
    Visible,
    LeftHscrollHidden,
}

/// Numeric metrics and actual frame-face identity of one admitted primitive.
/// No glyph, string token, or Lisp reference escapes its working row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DisplayRowCursorPrimitive {
    pub(crate) face_id: FaceId,
    pub(crate) width_px: f32,
    pub(crate) height_px: f32,
    pub(crate) ascent_px: f32,
    pub(crate) stretch_like: bool,
}

impl DisplayRowCursorPrimitive {
    fn from_glyph(glyph: &Glyph) -> Option<Self> {
        if glyph.padding
            || !glyph.pixel_width.is_finite()
            || glyph.pixel_width < 0.0
            || !glyph.pixel_height.is_finite()
            || glyph.pixel_height < 0.0
        {
            return None;
        }
        // Admission follows the stored primitive. Inherited-height stretches
        // have no intrinsic rectangle but still emit a real source glyph.
        Some(Self {
            face_id: glyph.face_id,
            width_px: glyph.pixel_width,
            height_px: glyph.pixel_height,
            ascent_px: glyph.pixel_ascent,
            stretch_like: matches!(glyph.glyph_type, GlyphType::Stretch { .. }),
        })
    }
}

/// A source member may emit a head, or join an already admitted cluster.
/// Neither case is the absence of a source primitive (e.g. height-zero space).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DisplayRowCursorAdmission {
    Emitted(DisplayRowCursorPrimitive),
    Existing {
        text_glyph: usize,
        primitive: DisplayRowCursorPrimitive,
    },
}

impl DisplayRowCursorAdmission {
    pub(crate) fn primitive(self) -> DisplayRowCursorPrimitive {
        match self {
            Self::Emitted(primitive) | Self::Existing { primitive, .. } => primitive,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayRowGlyphSlot {
    source: DisplaySourcePosition,
    x_px: f32,
    col: usize,
    width_px: f32,
    width_cols: usize,
    coverage: DisplayRowGlyphCoverage,
    grouping: DisplayRowGlyphSlotGrouping,
    default_cell_height: bool,
    tab: Option<DisplayRowSlotTab>,
    // Primitive boundary relative to the start of this text append. Source
    // characters and stored glyphs differ for padding and composition.
    text_glyph_offset: Option<usize>,
    selected_primitive_dimensions: Option<neovm_core::window::LogicalCursorDimensions>,
    cursor_primitive_admission: Option<DisplayRowCursorAdmission>,
    visibility: DisplayRowSlotVisibility,
    /// For glyphs produced from a `'display` replacement string, the owning
    /// string `(source_id, charpos)` where `charpos` is the 0-based character
    /// index inside the Lisp string.
    display_string_origin: Option<(u32, u32)>,
}

/// Whether contiguous slots sharing a buffer position merge into one output
/// span or stay individual glyphs (GNU `row->glyphs[TEXT_AREA][it.hpos]`,
/// `src/dispnew.c:6396-6414`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayRowGlyphSlotGrouping {
    MergeContiguous,
    PerGlyph,
}

/// Source positions and paint primitives are not one-to-one. Composition
/// members retain addressable positions, but only their head emits a glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayRowGlyphCoverage {
    Primitive {
        source_chars: std::num::NonZeroUsize,
    },
    CompositionMember,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PrintableAsciiCursorGeometry {
    admission: Option<DisplayRowCursorAdmission>,
    dimensions: Option<neovm_core::window::LogicalCursorDimensions>,
}

impl PrintableAsciiCursorGeometry {
    #[inline]
    fn compute(face_id: FaceId, width_px: f32, height_px: f32, ascent_px: f32) -> Self {
        let height_valid = height_px.is_finite() && height_px >= 0.0;
        let admission = (height_valid && width_px.is_finite() && width_px >= 0.0).then_some(
            DisplayRowCursorAdmission::Emitted(DisplayRowCursorPrimitive {
                face_id,
                width_px,
                height_px,
                ascent_px,
                stretch_like: false,
            }),
        );
        let dimensions =
            crate::display_cursor::measured_logical_cursor_dimensions(width_px, height_px);
        Self {
            admission,
            dimensions,
        }
    }
}

impl DisplayRowGlyphSlot {
    #[cfg(test)]
    pub(crate) fn new(
        source: DisplaySourcePosition,
        x_px: f32,
        col: usize,
        width_px: f32,
        width_cols: usize,
    ) -> Self {
        Self::with_pointer_appearance(source, x_px, col, width_px, width_cols, None)
    }

    /// Record a source slot's advance and pointer appearance. A vertical
    /// measurement is attached separately only when a primitive was emitted.
    pub(crate) fn with_pointer_appearance(
        source: DisplaySourcePosition,
        x_px: f32,
        col: usize,
        width_px: f32,
        width_cols: usize,
        _pointer_appearance: Option<crate::display_item::DisplayPointerAppearance>,
    ) -> Self {
        Self {
            source,
            x_px,
            col,
            width_px,
            width_cols,
            coverage: DisplayRowGlyphCoverage::Primitive {
                source_chars: std::num::NonZeroUsize::MIN,
            },
            grouping: DisplayRowGlyphSlotGrouping::MergeContiguous,
            default_cell_height: false,
            tab: None,
            text_glyph_offset: None,
            selected_primitive_dimensions: None,
            cursor_primitive_admission: None,
            visibility: DisplayRowSlotVisibility::Visible,
            display_string_origin: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn direct_terminal_char(
        source: DisplaySourcePosition,
        x_px: f32,
        col: usize,
        width_px: f32,
        width_cols: usize,
        text_glyph_offset: usize,
        cursor_geometry: PrintableAsciiCursorGeometry,
    ) -> Self {
        Self {
            source,
            x_px,
            col,
            width_px,
            width_cols,
            coverage: DisplayRowGlyphCoverage::Primitive {
                source_chars: std::num::NonZeroUsize::MIN,
            },
            grouping: DisplayRowGlyphSlotGrouping::MergeContiguous,
            default_cell_height: false,
            tab: None,
            text_glyph_offset: Some(text_glyph_offset),
            selected_primitive_dimensions: cursor_geometry.dimensions,
            cursor_primitive_admission: cursor_geometry.admission,
            visibility: DisplayRowSlotVisibility::Visible,
            display_string_origin: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn printable_ascii(
        source: DisplaySourcePosition,
        x_px: f32,
        col: usize,
        width_px: f32,
        text_glyph_offset: usize,
        cursor_geometry: PrintableAsciiCursorGeometry,
        display_string_origin: Option<(u32, u32)>,
    ) -> Self {
        Self {
            source,
            x_px,
            col,
            width_px,
            width_cols: 1,
            coverage: DisplayRowGlyphCoverage::Primitive {
                source_chars: std::num::NonZeroUsize::MIN,
            },
            grouping: DisplayRowGlyphSlotGrouping::MergeContiguous,
            default_cell_height: false,
            tab: None,
            text_glyph_offset: Some(text_glyph_offset),
            selected_primitive_dimensions: cursor_geometry.dimensions,
            cursor_primitive_admission: cursor_geometry.admission,
            visibility: DisplayRowSlotVisibility::Visible,
            display_string_origin,
        }
    }

    /// Buffer TAB hit cells use the window default height, independently
    /// of the font supplying the tab's horizontal space advance.
    fn with_default_cell_height(mut self, use_default: bool) -> Self {
        self.default_cell_height = use_default;
        self
    }

    fn with_tab(mut self, ch: char, position: DisplayRowPosition) -> Self {
        self.tab = (ch == '\t').then(|| match position.tab_end {
            DisplayTabEnd::TabStop => DisplayRowSlotTab::Whole,
            DisplayTabEnd::RowEdge { .. } => DisplayRowSlotTab::CutAtRowEdge,
        });
        self
    }

    pub(crate) fn is_tab(&self) -> bool {
        self.tab.is_some()
    }

    /// The characters this row is done with once the slot is drawn. A tab that
    /// is cut at the edge belongs to the next row, which starts with it.
    fn consumed_chars(&self) -> usize {
        match self.tab {
            Some(DisplayRowSlotTab::CutAtRowEdge) => 0,
            Some(DisplayRowSlotTab::Whole) | None => 1,
        }
    }

    pub(crate) fn mark_left_hscroll_hidden(&mut self) {
        self.visibility = DisplayRowSlotVisibility::LeftHscrollHidden;
    }

    pub(crate) fn is_left_hscroll_hidden(&self) -> bool {
        self.visibility == DisplayRowSlotVisibility::LeftHscrollHidden
    }

    pub(crate) fn cursor_primitive_admission(&self) -> Option<DisplayRowCursorAdmission> {
        self.cursor_primitive_admission
    }

    pub(crate) fn project_horizontal(&mut self, x_px: f32, col: usize) {
        self.x_px = x_px;
        self.col = col;
    }

    pub(crate) fn cell_height(&self, face_height: f32, default_height: f32) -> f32 {
        if self.default_cell_height {
            default_height
        } else {
            face_height
        }
    }

    pub(crate) fn with_grouping(mut self, grouping: DisplayRowGlyphSlotGrouping) -> Self {
        self.grouping = grouping;
        self
    }

    pub(crate) fn set_grouping(&mut self, grouping: DisplayRowGlyphSlotGrouping) {
        self.grouping = grouping;
    }

    pub(crate) fn grouping(&self) -> DisplayRowGlyphSlotGrouping {
        self.grouping
    }

    pub(crate) fn with_text_glyph_offset(mut self, offset: usize) -> Self {
        self.text_glyph_offset = Some(offset);
        self
    }

    pub(crate) fn with_display_string_origin(mut self, origin: Option<(u32, u32)>) -> Self {
        self.display_string_origin = origin;
        self
    }

    pub(crate) const fn display_string_origin(&self) -> Option<(u32, u32)> {
        self.display_string_origin
    }

    pub(crate) const fn display_string_charpos(&self) -> Option<u32> {
        match self.display_string_origin {
            Some((_, charpos)) => Some(charpos),
            None => None,
        }
    }

    /// Preserve both dimensions from one emitted primitive, not the aggregate
    /// advance of a source character that may expand into several glyphs.
    fn with_selected_primitive(mut self, glyph: Option<&Glyph>) -> Self {
        self.cursor_primitive_admission = glyph
            .and_then(DisplayRowCursorPrimitive::from_glyph)
            .map(DisplayRowCursorAdmission::Emitted);
        self.selected_primitive_dimensions = glyph.and_then(|glyph| {
            crate::display_cursor::measured_logical_cursor_dimensions(
                glyph.pixel_width,
                glyph.pixel_height,
            )
        });
        self
    }

    fn with_existing_cursor_head(mut self, existing: Option<DisplayRowCursorAdmission>) -> Self {
        if self.cursor_primitive_admission.is_none() {
            self.cursor_primitive_admission = existing;
        }
        self
    }

    pub(crate) fn selected_primitive_dimensions(
        &self,
    ) -> Option<neovm_core::window::LogicalCursorDimensions> {
        self.selected_primitive_dimensions
    }

    /// Per-glyph height for an overlay-string hit box (GNU `dispnew.c:6413`:
    /// `glyph->ascent + glyph->descent`), falling back to `fallback_height`
    /// when no concrete glyph primitive was measured. Shared by canonical
    /// layout (`overlay_string.rs`) and offscreen row programs (`program.rs`).
    pub(crate) fn overlay_glyph_height(&self, fallback_height: f32) -> f32 {
        self.selected_primitive_dimensions
            .map_or(fallback_height, |dims| dims.height as f32)
    }

    /// Resolve `(string_index, charpos)` for an overlay-string glyph slot.
    /// When `fixed_root_source` is `Some((expected_source_id, string_index))`,
    /// matches only slots emitted by that root source; when `None` (offscreen
    /// prepared rows), derives `string_index = source_id - 1`.
    pub(crate) fn overlay_string_glyph_pos(
        &self,
        fixed_root_source: Option<(u64, u32)>,
    ) -> Option<crate::window_output::DisplayStringGlyphPos> {
        let DisplaySourcePosition::LispString {
            source_id,
            char_index,
            ..
        } = &self.source
        else {
            return None;
        };
        let charpos = u32::try_from(*char_index).ok()?;
        let string_index = match fixed_root_source {
            Some((expected_source_id, string_index)) => {
                (source_id.get() == expected_source_id).then_some(string_index)?
            }
            None => u32::try_from(source_id.get()).ok()?.checked_sub(1)?,
        };
        Some(crate::window_output::DisplayStringGlyphPos::new(
            string_index,
            charpos,
        ))
    }

    pub(crate) fn text_glyph_offset(&self) -> Option<usize> {
        self.text_glyph_offset
    }

    pub(crate) fn source(&self) -> DisplaySourcePosition {
        self.source.clone()
    }

    pub(crate) fn x_px(&self) -> f32 {
        self.x_px
    }

    pub(crate) fn col(&self) -> usize {
        self.col
    }

    pub(crate) fn width_px(&self) -> f32 {
        self.width_px
    }

    pub(crate) fn width_cols(&self) -> usize {
        self.width_cols
    }

    /// Source characters represented by this slot's paint primitive. A
    /// composition member is a source address only, not another paint glyph.
    pub(crate) fn primitive_source_chars(&self) -> Option<std::num::NonZeroUsize> {
        match self.coverage {
            DisplayRowGlyphCoverage::Primitive { source_chars } => Some(source_chars),
            DisplayRowGlyphCoverage::CompositionMember => None,
        }
    }

    /// Convert a completed frame-coordinate append slot once at the owned
    /// row-program output boundary; source/provenance and widths stay intact.
    pub(crate) fn into_window_local(
        mut self,
        origin: crate::display_row::geometry::DisplayRowTextAreaOrigin,
    ) -> Self {
        self.x_px = origin.window_local(self.x_px);
        self
    }

    pub(crate) fn start_position(&self) -> DisplayRowPosition {
        DisplayRowPosition::new(self.x_px(), self.col())
    }

    pub(crate) fn end_position(&self) -> DisplayRowPosition {
        DisplayRowPosition::new(
            self.x_px() + self.width_px(),
            self.col() + self.width_cols(),
        )
    }
}

/// Zero-allocation representation of `count` contiguous 1-column printable
/// ASCII terminal glyph slots produced by
/// [`append_direct_terminal_printable_ascii_to_text_row`]. Every slot's
/// source position, `x_px`, `col`, `text_glyph_offset`, and cursor geometry is
/// a closed-form O(1) function of its ordinal `0..count`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContiguousAsciiGlyphSlots {
    start_source: DisplaySourcePosition,
    start_x_px: f32,
    start_col: usize,
    step_px: f32,
    count: usize,
    cursor_geometry: Option<PrintableAsciiCursorGeometry>,
}

impl ContiguousAsciiGlyphSlots {
    pub(crate) const fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn start_source(&self) -> &DisplaySourcePosition {
        &self.start_source
    }

    pub(crate) const fn start_x_px(&self) -> f32 {
        self.start_x_px
    }

    pub(crate) const fn start_col(&self) -> usize {
        self.start_col
    }

    pub(crate) const fn step_px(&self) -> f32 {
        self.step_px
    }

    #[inline]
    pub(crate) fn slot_at(&self, ordinal: usize) -> Option<DisplayRowGlyphSlot> {
        if ordinal >= self.count {
            return None;
        }
        let source = self.start_source.advanced_by(ordinal, ordinal);
        let x_px = self.start_x_px + (ordinal as f32) * self.step_px;
        let col = self.start_col + ordinal;
        let slot = match self.cursor_geometry {
            Some(cursor_geometry) => DisplayRowGlyphSlot::printable_ascii(
                source,
                x_px,
                col,
                self.step_px,
                ordinal,
                cursor_geometry,
                None,
            ),
            None => DisplayRowGlyphSlot::with_pointer_appearance(
                source,
                x_px,
                col,
                self.step_px,
                1,
                None,
            )
            .with_text_glyph_offset(ordinal),
        };
        Some(slot)
    }

    pub(crate) fn materialize(&self) -> Vec<DisplayRowGlyphSlot> {
        let mut slots = Vec::with_capacity(self.count);
        for ordinal in 0..self.count {
            if let Some(slot) = self.slot_at(ordinal) {
                slots.push(slot);
            }
        }
        slots
    }
}

#[derive(Clone, Debug, PartialEq)]
enum DisplayRowAppendSlots {
    Materialized(Vec<DisplayRowGlyphSlot>),
    ContiguousAscii(ContiguousAsciiGlyphSlots),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayRowAppendProgress {
    start: DisplayRowPosition,
    end: DisplayRowPosition,
    metrics: DisplayRowWriteMetrics,
    status: DisplayRowAppendStatus,
    slots: DisplayRowAppendSlots,
}

impl DisplayRowAppendProgress {
    pub(crate) fn new(
        start: DisplayRowPosition,
        end: DisplayRowPosition,
        metrics: DisplayRowWriteMetrics,
        status: DisplayRowAppendStatus,
        slots: Vec<DisplayRowGlyphSlot>,
    ) -> Self {
        Self {
            start,
            end,
            metrics,
            status,
            slots: DisplayRowAppendSlots::Materialized(slots),
        }
    }

    pub(crate) fn new_contiguous_ascii(
        start: DisplayRowPosition,
        end: DisplayRowPosition,
        metrics: DisplayRowWriteMetrics,
        status: DisplayRowAppendStatus,
        slots: ContiguousAsciiGlyphSlots,
    ) -> Self {
        Self {
            start,
            end,
            metrics,
            status,
            slots: DisplayRowAppendSlots::ContiguousAscii(slots),
        }
    }

    pub(crate) fn from_positions(
        start: DisplayRowPosition,
        end: DisplayRowPosition,
        status: DisplayRowAppendStatus,
        slots: Vec<DisplayRowGlyphSlot>,
    ) -> Self {
        Self::new(start, end, start.saturating_width_to(end), status, slots)
    }

    pub(crate) fn start(&self) -> DisplayRowPosition {
        self.start
    }

    pub(crate) fn end(&self) -> DisplayRowPosition {
        self.end
    }

    pub(crate) fn metrics(&self) -> DisplayRowWriteMetrics {
        self.metrics
    }

    pub(crate) fn status(&self) -> DisplayRowAppendStatus {
        self.status
    }

    pub(crate) fn contiguous_ascii_slots(&self) -> Option<&ContiguousAsciiGlyphSlots> {
        match &self.slots {
            DisplayRowAppendSlots::ContiguousAscii(slots) => Some(slots),
            DisplayRowAppendSlots::Materialized(_) => None,
        }
    }

    pub(crate) fn has_slots(&self) -> bool {
        self.emitted_glyphs() > 0
    }

    pub(crate) fn last_buffer_source(
        &self,
    ) -> Option<(
        neovm_core::buffer::CharPos0,
        neovm_core::buffer::EmacsBytePos,
    )> {
        match &self.slots {
            DisplayRowAppendSlots::Materialized(slots) => match slots.last()?.source() {
                DisplaySourcePosition::Buffer {
                    char_pos, byte_pos, ..
                } => Some((char_pos, byte_pos)),
                _ => None,
            },
            DisplayRowAppendSlots::ContiguousAscii(slots) => {
                let last_ordinal = slots.count.checked_sub(1)?;
                match slots.start_source {
                    DisplaySourcePosition::Buffer {
                        char_pos, byte_pos, ..
                    } => Some((
                        neovm_core::buffer::CharPos0::new(
                            char_pos.get().saturating_add(last_ordinal),
                        ),
                        neovm_core::buffer::EmacsBytePos::new(
                            byte_pos.get().saturating_add(last_ordinal),
                        ),
                    )),
                    _ => None,
                }
            }
        }
    }

    pub(crate) fn first_visible_or_first_slot(
        &self,
    ) -> Option<std::borrow::Cow<'_, DisplayRowGlyphSlot>> {
        match &self.slots {
            DisplayRowAppendSlots::Materialized(slots) => slots
                .iter()
                .find(|slot| !slot.is_left_hscroll_hidden())
                .or_else(|| slots.first())
                .map(std::borrow::Cow::Borrowed),
            DisplayRowAppendSlots::ContiguousAscii(slots) => {
                slots.slot_at(0).map(std::borrow::Cow::Owned)
            }
        }
    }

    pub(crate) fn slots(&self) -> std::borrow::Cow<'_, [DisplayRowGlyphSlot]> {
        match &self.slots {
            DisplayRowAppendSlots::Materialized(slots) => std::borrow::Cow::Borrowed(slots),
            DisplayRowAppendSlots::ContiguousAscii(slots) => {
                std::borrow::Cow::Owned(slots.materialize())
            }
        }
    }

    /// The row ends inside the last tab, and the next row starts with it.
    pub(crate) fn ends_inside_tab(&self) -> bool {
        match &self.slots {
            DisplayRowAppendSlots::Materialized(slots) => slots
                .last()
                .is_some_and(|slot| slot.tab == Some(DisplayRowSlotTab::CutAtRowEdge)),
            DisplayRowAppendSlots::ContiguousAscii(_) => false,
        }
    }

    /// The characters this append is done with.
    pub(crate) fn consumed_chars(&self) -> usize {
        match &self.slots {
            DisplayRowAppendSlots::Materialized(slots) => {
                slots.iter().map(DisplayRowGlyphSlot::consumed_chars).sum()
            }
            DisplayRowAppendSlots::ContiguousAscii(slots) => slots.count,
        }
    }

    pub(crate) fn into_slots(self) -> Vec<DisplayRowGlyphSlot> {
        match self.slots {
            DisplayRowAppendSlots::Materialized(slots) => slots,
            DisplayRowAppendSlots::ContiguousAscii(slots) => slots.materialize(),
        }
    }

    /// How many glyphs of the appended item reached the row.
    ///
    /// The writer pushes one slot per emitted glyph (the text path pushes one
    /// per character, media and replacements push one for their single glyph)
    /// and pushes none when it refuses the item -- either because the item
    /// draws past the right edge of a text row, or because a structural lane
    /// has no room for it.  GNU reads the same count off
    /// `row->used[TEXT_AREA] - n_glyphs_before` (`display_line`,
    /// src/xdisp.c:26304) to decide whether an element was produced at all.
    pub(crate) fn emitted_glyphs(&self) -> usize {
        match &self.slots {
            DisplayRowAppendSlots::Materialized(slots) => slots.len(),
            DisplayRowAppendSlots::ContiguousAscii(slots) => slots.count,
        }
    }

    pub(crate) fn is_complete_with_positive_width(&self) -> bool {
        self.status == DisplayRowAppendStatus::Complete && self.metrics.has_positive_width()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayTextClustering {
    UnicodeFallback,
    Independent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayTextSourceMapping<'a> {
    NaturalText,
    SourceMapped {
        glyph_string_start: Option<&'a DisplaySourcePosition>,
    },
}

impl DisplayTextSourceMapping<'_> {
    fn resolve(self, span: &SourceSpan, row: &mut GlyphRow) -> ResolvedDisplayTextSourceMapping {
        let provenance = match self {
            Self::NaturalText => natural_text_glyph(&span.start, 0),
            Self::SourceMapped { glyph_string_start } => {
                source_mapped_text_glyph(span, glyph_string_start, 0)
            }
        };
        let advances = match self {
            Self::NaturalText => !matches!(span.start, DisplaySourcePosition::Synthetic { .. }),
            Self::SourceMapped { glyph_string_start } => glyph_string_start.is_some(),
        };
        let start = match provenance {
            ProducedGlyphProvenance::Buffer { charpos } => GlyphProvenance::buffer(charpos),
            ProducedGlyphProvenance::Str {
                string,
                index,
                covered_buffer,
            } => {
                let source = match covered_buffer {
                    Some(range) => GlyphStringSource::replacement(string, range),
                    None => GlyphStringSource::new(string),
                };
                let source = row
                    .push_string_source(source)
                    .expect("display row string-source table exhausted");
                GlyphProvenance::string(source, index)
            }
            ProducedGlyphProvenance::Redisplay(provenance) => {
                GlyphProvenance::redisplay(provenance)
            }
        };
        ResolvedDisplayTextSourceMapping { start, advances }
    }

    fn slot_source(
        self,
        span_start: &DisplaySourcePosition,
        char_offset: usize,
        byte_offset: usize,
    ) -> DisplaySourcePosition {
        match self {
            Self::NaturalText => span_start.advanced_by(char_offset, byte_offset),
            Self::SourceMapped { .. } => span_start.clone(),
        }
    }

    /// `(source_id, start_char_index)` when this mapping projects a Lisp
    /// `'display` replacement string onto glyph slots.
    #[inline]
    fn display_string_origin_base(self) -> Option<(u32, usize)> {
        match self {
            Self::SourceMapped {
                glyph_string_start:
                    Some(DisplaySourcePosition::LispString {
                        source_id,
                        char_index,
                        ..
                    }),
            } => u32::try_from(source_id.get())
                .ok()
                .map(|id| (id, *char_index)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ResolvedDisplayTextSourceMapping {
    start: GlyphProvenance,
    advances: bool,
}

impl ResolvedDisplayTextSourceMapping {
    const fn provenance(self, char_offset: usize) -> GlyphProvenance {
        if self.advances {
            self.start.advanced_by(char_offset)
        } else {
            self.start
        }
    }
}

#[cfg(test)]
struct DisplayRowBuilder<'a> {
    layout: DisplayRowLayout,
    row: GlyphRow,
    glyph_measurer: Option<&'a mut dyn DisplayGlyphMeasurer>,
}

struct DisplayRowWriter<'layout, 'row, 'measurer> {
    layout: &'layout DisplayRowLayout,
    row: &'row mut GlyphRow,
    glyph_measurer: Option<&'measurer mut dyn DisplayGlyphMeasurer>,
    // Keep the semantic target instead of erasing it to a usize.  Structural
    // margin lanes have different boundary behavior from flowing text, and an
    // exhaustive enum match makes that distinction compile-time checked.
    area: GlyphArea,
    /// The width of the rows that this one continues, for `:align-to`.
    continued_px: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayRowOverflowPolicy {
    RejectOverflowingGlyph,
    ClipToStructuralLane,
}

/// Per-item admission at the row's right edge.
///
/// GNU's `display_line` deliberately keeps an xwidget that
/// `produce_xwidget_glyph` classified as `LeaveWhole`, even when its layout
/// advance crosses a truncating row's boundary.  The native xwidget clip then
/// limits what is presented.  Keeping this as an xwidget-branded capability
/// prevents that exception from silently becoming the policy for images,
/// videos, surfaces, or ordinary glyphs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayItemRightEdgeAdmission {
    EnforceRowBoundary,
    PreserveWholeXwidget,
    /// An image the row already cropped to its right edge
    /// (`DisplayImageOverflowAction::CropToVisibleWidth`).
    ///
    /// The crop is the boundary handling, so re-deriving the edge from the
    /// rounded frame coordinates below can only disagree with it by an
    /// ulp -- and the disagreement would drop the glyph this path exists to
    /// keep.
    CroppedImageAtRowEdge,
}

pub(crate) struct DisplayRowProgressWriter<'layout, 'row, 'measurer> {
    writer: DisplayRowWriter<'layout, 'row, 'measurer>,
    position: DisplayRowPosition,
    max_x_px: f32,
    /// Where `position` and `max_x_px` are measured from in GNU's
    /// window-local terms; see `DisplayRowTextAreaOrigin`.
    text_area_origin: DisplayRowTextAreaOrigin,
    text_run_measurement: Option<DisplayTextRunMeasurement>,
    tab_overflow: DisplayTabOverflow,
    content_kind: neovm_core::window::SnapshotContentKind,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayRowAppendCursor {
    position: DisplayRowPosition,
    max_x_px: f32,
}

#[cfg(test)]
impl DisplayRowAppendCursor {
    fn new(position: DisplayRowPosition, max_x_px: f32) -> Self {
        Self { position, max_x_px }
    }

    fn position(&self) -> DisplayRowPosition {
        self.position
    }

    #[cfg(test)]
    fn append_item_to_current_text_row(
        &mut self,
        builder: &mut DisplayOutputBuilder,
        layout: &DisplayRowLayout,
        item: DisplayItem,
    ) -> Option<DisplayRowAppendProgress> {
        let progress = append_display_item_to_current_text_row(
            builder,
            layout,
            item,
            self.position,
            self.max_x_px,
        )?;
        self.position = progress.end();
        Some(progress)
    }

    fn append_measured_item_to_current_text_row(
        &mut self,
        builder: &mut DisplayOutputBuilder,
        layout: &DisplayRowLayout,
        item: DisplayItem,
        glyph_measurer: &mut dyn DisplayGlyphMeasurer,
    ) -> Option<DisplayRowAppendProgress> {
        let progress = append_measured_display_item_to_current_text_row(
            builder,
            layout,
            item,
            glyph_measurer,
            self.position,
            self.max_x_px,
        )?;
        self.position = progress.end();
        Some(progress)
    }
}

#[cfg(test)]
fn append_display_item_to_current_text_row(
    builder: &mut DisplayOutputBuilder,
    layout: &DisplayRowLayout,
    item: DisplayItem,
    position: DisplayRowPosition,
    max_x_px: f32,
) -> Option<DisplayRowAppendProgress> {
    builder.edit_current_row_for_test(|row| {
        let mut writer = DisplayRowProgressWriter::new(layout, row, position, max_x_px);
        writer.push_item(item)
    })
}

#[cfg(test)]
fn append_measured_display_item_to_current_text_row(
    builder: &mut DisplayOutputBuilder,
    layout: &DisplayRowLayout,
    item: DisplayItem,
    glyph_measurer: &mut dyn DisplayGlyphMeasurer,
    position: DisplayRowPosition,
    max_x_px: f32,
) -> Option<DisplayRowAppendProgress> {
    builder.edit_current_row_for_test(|row| {
        let mut writer = DisplayRowProgressWriter::with_glyph_measurer(
            layout,
            row,
            glyph_measurer,
            position,
            max_x_px,
        );
        writer.push_item(item)
    })
}

#[cfg(test)]
impl DisplayRowBuilder<'_> {
    fn new(layout: DisplayRowLayout) -> Self {
        let row = new_display_row(&layout);
        Self {
            layout,
            row,
            glyph_measurer: None,
        }
    }
}

#[cfg(test)]
impl<'a> DisplayRowBuilder<'a> {
    #[cfg(test)]
    fn with_glyph_measurer(
        layout: DisplayRowLayout,
        glyph_measurer: &'a mut dyn DisplayGlyphMeasurer,
    ) -> Self {
        let mut builder = Self::new(layout);
        builder.glyph_measurer = Some(glyph_measurer);
        builder
    }

    fn push_item(&mut self, item: DisplayItem) -> DisplayRowWriteMetrics {
        if let Some(glyph_measurer) = self.glyph_measurer.as_deref_mut() {
            let mut writer =
                DisplayRowWriter::with_glyph_measurer(&self.layout, &mut self.row, glyph_measurer);
            writer.push_item(item)
        } else {
            let mut writer = DisplayRowWriter::new(&self.layout, &mut self.row);
            writer.push_item(item)
        }
    }

    fn push_measured_item(
        &mut self,
        item: DisplayItem,
        glyph_measurer: &mut dyn DisplayGlyphMeasurer,
    ) -> DisplayRowWriteMetrics {
        let mut writer =
            DisplayRowWriter::with_glyph_measurer(&self.layout, &mut self.row, glyph_measurer);
        writer.push_item(item)
    }

    fn push_source(
        &mut self,
        source: &mut impl DisplayItemSource,
        context: &mut DisplaySourceContext<'_>,
    ) -> DisplayRowWriteMetrics {
        if let Some(glyph_measurer) = self.glyph_measurer.as_deref_mut() {
            let mut writer =
                DisplayRowWriter::with_glyph_measurer(&self.layout, &mut self.row, glyph_measurer);
            writer.push_source(source, context)
        } else {
            let mut writer = DisplayRowWriter::new(&self.layout, &mut self.row);
            writer.push_source(source, context)
        }
    }

    fn finish(mut self) -> GlyphRow {
        glyph_row_writer::normalize_external_row(&mut self.row);
        self.row
    }
}

impl<'layout, 'row> DisplayRowProgressWriter<'layout, 'row, '_> {
    #[cfg(test)]
    pub(crate) fn new(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        position: DisplayRowPosition,
        max_x_px: f32,
    ) -> Self {
        let mut writer = DisplayRowWriter::new(layout, row);
        writer.set_empty_row_start(position);
        let position = append_start_position(position, writer.current_text_position());
        Self {
            writer,
            position,
            max_x_px,
            text_area_origin: DisplayRowTextAreaOrigin::row_local(),
            text_run_measurement: None,
            tab_overflow: DisplayTabOverflow::default(),
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        }
    }
}

impl<'layout, 'row, 'measurer> DisplayRowProgressWriter<'layout, 'row, 'measurer> {
    #[cfg(test)]
    pub(crate) fn with_glyph_measurer(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        glyph_measurer: &'measurer mut dyn DisplayGlyphMeasurer,
        position: DisplayRowPosition,
        max_x_px: f32,
    ) -> Self {
        Self::with_glyph_measurer_for_area(
            layout,
            row,
            glyph_measurer,
            position,
            max_x_px,
            GlyphArea::Text,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_glyph_measurer_for_area(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        glyph_measurer: &'measurer mut dyn DisplayGlyphMeasurer,
        position: DisplayRowPosition,
        max_x_px: f32,
        area: GlyphArea,
    ) -> Self {
        Self::with_glyph_measurer_for_area_and_start_policy(
            layout,
            row,
            glyph_measurer,
            position,
            max_x_px,
            DisplayRowTextAreaOrigin::row_local(),
            area,
            DisplayRowAppendStartPolicy::ReconcileWithRowTail,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_glyph_measurer_for_area_and_start_policy(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        glyph_measurer: &'measurer mut dyn DisplayGlyphMeasurer,
        position: DisplayRowPosition,
        max_x_px: f32,
        text_area_origin: DisplayRowTextAreaOrigin,
        area: GlyphArea,
        start_policy: DisplayRowAppendStartPolicy,
    ) -> Self {
        let mut writer =
            DisplayRowWriter::with_glyph_measurer_for_area(layout, row, glyph_measurer, area);
        writer.set_empty_row_start(position);
        let position = start_policy.resolve(position, || writer.current_text_position());
        Self {
            writer,
            position,
            max_x_px,
            text_area_origin,
            text_run_measurement: None,
            tab_overflow: DisplayTabOverflow::default(),
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_text_run_measurement(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        text_run_measurement: DisplayTextRunMeasurement,
        position: DisplayRowPosition,
        max_x_px: f32,
    ) -> Self {
        Self::with_text_run_measurement_for_area(
            layout,
            row,
            text_run_measurement,
            position,
            max_x_px,
            GlyphArea::Text,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_text_run_measurement_for_area(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        text_run_measurement: DisplayTextRunMeasurement,
        position: DisplayRowPosition,
        max_x_px: f32,
        area: GlyphArea,
    ) -> Self {
        let mut writer = DisplayRowWriter::for_area(layout, row, area);
        writer.set_empty_row_start(position);
        let position = append_start_position(position, writer.current_text_position());
        Self {
            writer,
            position,
            max_x_px,
            text_area_origin: DisplayRowTextAreaOrigin::row_local(),
            text_run_measurement: Some(text_run_measurement),
            tab_overflow: DisplayTabOverflow::default(),
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_text_run_measurement_and_glyph_measurer_for_area_and_start_policy(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        text_run_measurement: DisplayTextRunMeasurement,
        glyph_measurer: &'measurer mut dyn DisplayGlyphMeasurer,
        position: DisplayRowPosition,
        max_x_px: f32,
        text_area_origin: DisplayRowTextAreaOrigin,
        area: GlyphArea,
        start_policy: DisplayRowAppendStartPolicy,
    ) -> Self {
        let mut writer =
            DisplayRowWriter::with_glyph_measurer_for_area(layout, row, glyph_measurer, area);
        writer.set_empty_row_start(position);
        let position = start_policy.resolve(position, || writer.current_text_position());
        Self {
            writer,
            position,
            max_x_px,
            text_area_origin,
            text_run_measurement: Some(text_run_measurement),
            tab_overflow: DisplayTabOverflow::default(),
            content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        }
    }

    #[cfg(test)]
    pub(crate) fn position(&self) -> DisplayRowPosition {
        self.position
    }

    /// Structural lanes and string writers retain their own clipping policy.
    pub(crate) fn with_tab_overflow(mut self, tab_overflow: DisplayTabOverflow) -> Self {
        self.tab_overflow = tab_overflow;
        self
    }

    fn admit_at_edge(&self, ch: char, advance_px: f32) -> EdgeAdmission {
        if advance_px <= 0.0 || self.position.x_px + advance_px <= self.max_x_px {
            return EdgeAdmission::Fits;
        }
        match self.tab_overflow {
            DisplayTabOverflow::KeepWhole if ch == '\t' => EdgeAdmission::Fits,
            DisplayTabOverflow::Split if ch == '\t' && self.position.x_px < self.max_x_px => {
                EdgeAdmission::CutTab
            }
            DisplayTabOverflow::Reject
            | DisplayTabOverflow::KeepWhole
            | DisplayTabOverflow::Split => EdgeAdmission::Crosses,
        }
    }

    pub(crate) fn with_content_kind(
        mut self,
        content_kind: neovm_core::window::SnapshotContentKind,
    ) -> Self {
        self.content_kind = content_kind;
        self
    }

    pub(crate) fn push_item_with_chrome_reuse(
        &mut self,
        item: &DisplayItem,
        reuse: &ChromePrimitiveReuse,
    ) -> DisplayRowAppendProgress {
        match reuse {
            ChromePrimitiveReuse::Canonical => {}
            ChromePrimitiveReuse::Retained(reservoir) => {
                if let Some(progress) = self.try_push_reused_chrome_text(item, reservoir) {
                    return progress;
                }
            }
        }
        self.push_item(item.clone())
    }

    /// Rebind independent paint primitives through the current canonical item.
    /// Validation finishes before the receiving row or its token tables change.
    fn try_push_reused_chrome_text(
        &mut self,
        item: &DisplayItem,
        reservoir: &crate::incremental_layout::chrome_memo::ChromeGlyphReservoir,
    ) -> Option<DisplayRowAppendProgress> {
        use neovm_core::buffer::{CharLen, CharPos0, CharRange, EmacsByteLen};
        let DisplayItemKind::TextRun(run) = &item.kind else {
            return None;
        };
        match run.composition {
            DisplayTextComposition::UnicodeFallback | DisplayTextComposition::Independent => {}
            DisplayTextComposition::Automatic(_) => return None,
        }
        if item.layout != DisplayItemLayout::default()
            || item.min_width.is_some()
            || self.writer.area != GlyphArea::Text
            || self.text_run_measurement.is_some()
        {
            return None;
        }
        let (
            DisplaySourcePosition::LispString {
                source_id,
                char_index: start,
                byte_index: start_byte,
            },
            DisplaySourcePosition::LispString {
                source_id: end_source,
                char_index: end,
                byte_index: end_byte,
            },
        ) = (&item.span.start, &item.span.end)
        else {
            return None;
        };
        if source_id.get() != super::DisplayRowLispStringSourceId::ROOT.raw()
            || source_id != end_source
            || start != start_byte
            || end != end_byte
            || end < start
        {
            return None;
        }
        let range = CharRange::new(CharPos0::new(*start), CharPos0::new(*end));
        let face_id = self.writer.face_id(item.face);
        let glyphs = reservoir.glyphs_for(range, &run.text, face_id)?;
        // Run boundaries may change when a neighboring character becomes a
        // special display item. Only the existing pure fixed-cell capability
        // certifies that reused advances do not depend on prior shaping runs.
        let fixed = self
            .writer
            .glyph_measurer
            .as_deref()?
            .fixed_terminal_cell_advances(face_id, self.writer.layout.char_width_px.max(1.0))?;
        let advance = fixed.advance_for_columns(1)?;
        if glyphs.iter().any(|glyph| glyph.pixel_width != advance) {
            return None;
        }
        match run.composition {
            DisplayTextComposition::UnicodeFallback => {
                let first = run.text.chars().next()?;
                if self.writer.text_char_state(first, face_id).kind()
                    != DisplayRowTextCharState::independent(first).kind()
                {
                    return None;
                }
            }
            DisplayTextComposition::Independent => {}
            DisplayTextComposition::Automatic(_) => return None,
        }
        let end_x = glyphs
            .iter()
            .fold(self.position.x_px(), |x, glyph| x + glyph.pixel_width);
        if !self.position.x_px().is_finite() || !end_x.is_finite() || end_x > self.max_x_px {
            return None;
        }

        let start_position = self.position;
        let glyph_start = self.area_len();
        let mapping = DisplayTextSourceMapping::NaturalText;
        let source = mapping.resolve(&item.span, self.writer.row);
        let pointer_metadata = item
            .pointer_appearance
            .as_ref()
            .and_then(|appearance| appearance.glyph_metadata())
            .and_then(|appearance| self.writer.row.intern_pointer_appearance(appearance));
        let mut metrics = DisplayRowWriteMetrics::default();
        let mut slots = Vec::with_capacity(glyphs.len());
        for (ordinal, retained) in glyphs.iter().enumerate() {
            // Admission proves one printable ASCII byte, source character and
            // primitive per ordinal. Convert at the existing untyped mapping API.
            let char_offset = CharLen::new(ordinal);
            let byte_offset = EmacsByteLen::new(ordinal);
            let mut glyph = retained.clone();
            glyph.provenance = source.provenance(char_offset.get());
            glyph.pointer_appearance = pointer_metadata;
            let written = DisplayRowWriteMetrics::from_glyphs(
                std::slice::from_ref(&glyph),
                self.writer.layout.char_width_px,
            );
            slots.push(
                DisplayRowGlyphSlot::with_pointer_appearance(
                    mapping.slot_source(&item.span.start, char_offset.get(), byte_offset.get()),
                    self.position.x_px(),
                    self.position.col(),
                    written.width_px(),
                    written.width_cols(),
                    item.pointer_appearance.clone(),
                )
                .with_text_glyph_offset(char_offset.get()),
            );
            self.writer.row.glyphs[GlyphArea::Text.index()].push(glyph);
            self.advance(written);
            metrics.add(written);
        }
        self.writer.row.displays_text = true;
        self.writer
            .apply_item_layout_since(glyph_start, face_id, item.layout);
        self.apply_item_box_run_topology(
            glyph_start,
            item.box_run_membership,
            item.box_vertical_edges,
            true,
        );
        // Retained layout can still mutate space extents. Read the paired
        // measurement only after all item layout has been applied.
        for (slot, glyph) in slots
            .iter_mut()
            .zip(&self.writer.row.glyphs[GlyphArea::Text.index()][glyph_start..])
        {
            slot.cursor_primitive_admission = DisplayRowCursorPrimitive::from_glyph(glyph)
                .map(DisplayRowCursorAdmission::Emitted);
            slot.selected_primitive_dimensions =
                crate::display_cursor::measured_logical_cursor_dimensions(
                    glyph.pixel_width,
                    glyph.pixel_height,
                );
        }
        Some(DisplayRowAppendProgress::new(
            start_position,
            self.position,
            metrics,
            DisplayRowAppendStatus::Complete,
            slots,
        ))
    }

    /// Append one canonical item and report its addressable source slots with
    /// the metrics of the actual emitted primitives, including clipped output.
    pub(crate) fn push_item(&mut self, item: DisplayItem) -> DisplayRowAppendProgress {
        let start = self.position;
        let mut metrics = DisplayRowWriteMetrics::default();
        let mut slots = Vec::new();
        let DisplayItem {
            span,
            face,
            kind,
            layout: item_layout,
            min_width: _,
            pointer_appearance,
            box_vertical_edges,
            box_run_membership,
        } = item;
        let item_glyph_start = self.area_len();
        let box_run = BoxRunTopology {
            membership: box_run_membership,
            edges: box_vertical_edges,
        };
        let status = match kind {
            DisplayItemKind::RowBreak(_) => DisplayRowAppendStatus::RowBreak,
            DisplayItemKind::TextRun(run) => match run.composition {
                DisplayTextComposition::UnicodeFallback => self.push_text_item(
                    &span,
                    face,
                    item_layout,
                    run.text.as_ref(),
                    DisplayTextClustering::UnicodeFallback,
                    DisplayTextSourceMapping::NaturalText,
                    box_run,
                    pointer_appearance.as_ref(),
                    &mut metrics,
                    &mut slots,
                ),
                DisplayTextComposition::Independent => self.push_text_item(
                    &span,
                    face,
                    item_layout,
                    run.text.as_ref(),
                    DisplayTextClustering::Independent,
                    DisplayTextSourceMapping::NaturalText,
                    box_run,
                    pointer_appearance.as_ref(),
                    &mut metrics,
                    &mut slots,
                ),
                DisplayTextComposition::Automatic(auto) => self.push_automatic_text_item(
                    &span,
                    face,
                    item_layout,
                    run.text.as_ref(),
                    auto.advance_px,
                    auto.terminal,
                    box_run,
                    pointer_appearance.as_ref(),
                    &mut metrics,
                    &mut slots,
                ),
            },
            DisplayItemKind::SourceMappedText(text) => {
                let slots_before = slots.len();
                let per_glyph = text.is_per_glyph_expansion();
                let status = self.push_text_item(
                    &span,
                    face,
                    item_layout,
                    text.text.as_ref(),
                    DisplayTextClustering::UnicodeFallback,
                    DisplayTextSourceMapping::SourceMapped {
                        glyph_string_start: text.glyph_string_start(),
                    },
                    box_run,
                    pointer_appearance.as_ref(),
                    &mut metrics,
                    &mut slots,
                );
                if per_glyph {
                    for slot in &mut slots[slots_before..] {
                        slot.set_grouping(DisplayRowGlyphSlotGrouping::PerGlyph);
                    }
                }
                status
            }
            kind => {
                let slot_start = self.position;
                let slot_source = span.start.clone();
                let before_len = self.area_len();
                // GNU crops a wide xwidget's advance, and a wide image's
                // advance *and* source slice, when it produces the glyph --
                // before `display_line` measures the row; see
                // `DisplayXwidgetOverflowAction` and
                // `DisplayImageOverflowAction`.  Media in body text only:
                // margin lanes keep their own structural clip below.
                let (kind, right_edge_admission) = match kind {
                    DisplayItemKind::MediaReplacement(media)
                        if self.writer.overflow_policy()
                            == DisplayRowOverflowPolicy::RejectOverflowingGlyph =>
                    {
                        match (*media).into_xwidget() {
                            Ok(xwidget) => {
                                let extent = WindowLocalRowExtent::from_frame_coordinates(
                                    self.text_area_origin,
                                    self.position.x_px(),
                                    self.max_x_px,
                                );
                                let Ok(extent) = extent else {
                                    return DisplayRowAppendProgress::new(
                                        start,
                                        self.position,
                                        metrics,
                                        DisplayRowAppendStatus::Clipped,
                                        slots,
                                    );
                                };
                                let row_is_empty = before_len == 0
                                    && !self.writer.row.omitted_visible_extents.has_any();
                                let action = DisplayXwidgetOverflowAction::for_xwidget(
                                    xwidget.layout_advance(),
                                    extent,
                                    row_is_empty,
                                );
                                let admission = match action {
                                    DisplayXwidgetOverflowAction::Fits
                                    | DisplayXwidgetOverflowAction::CropAdvanceToVisibleWidth {
                                        ..
                                    } => DisplayItemRightEdgeAdmission::EnforceRowBoundary,
                                    DisplayXwidgetOverflowAction::LeaveWhole => {
                                        DisplayItemRightEdgeAdmission::PreserveWholeXwidget
                                    }
                                };
                                (
                                    DisplayItemKind::media_replacement(
                                        xwidget.apply_overflow(action).into_media(),
                                    ),
                                    admission,
                                )
                            }
                            Err(media) => match media.into_image() {
                                Ok(image) => {
                                    let extent = WindowLocalRowExtent::from_frame_coordinates(
                                        self.text_area_origin,
                                        self.position.x_px(),
                                        self.max_x_px,
                                    );
                                    // A window-local extent this row cannot
                                    // form (a pen outside the text area) is not
                                    // a crop: leave the glyph whole and let the
                                    // boundary check below decide, exactly as
                                    // an uncroppable image does.  The xwidget
                                    // arm rejects instead because GNU crops a
                                    // widget on a width alone, with no floor to
                                    // fall back on.
                                    let action = extent.map_or(
                                        DisplayImageOverflowAction::LeaveWhole,
                                        |extent| {
                                            DisplayImageOverflowAction::for_image(
                                                image.layout_advance_px(),
                                                extent,
                                                before_len == 0
                                                    && !self
                                                        .writer
                                                        .row
                                                        .omitted_visible_extents
                                                        .has_any(),
                                                self.writer.layout.char_width_px,
                                                self.writer.layout.line_number_width_px,
                                                self.writer.layout.line_wrap,
                                            )
                                        },
                                    );
                                    match action {
                                        DisplayImageOverflowAction::CropToVisibleWidth {
                                            advance,
                                        } => match image.crop_to_visible_width(advance) {
                                            Some(cropped) => (
                                                DisplayItemKind::media_replacement(cropped),
                                                DisplayItemRightEdgeAdmission::CroppedImageAtRowEdge,
                                            ),
                                            // Nothing of the slice would
                                            // survive the crop; GNU emits a
                                            // zero-width glyph here, this port
                                            // lets the row's own boundary
                                            // policy decide.
                                            None => (
                                                DisplayItemKind::media_replacement(
                                                    image.into_media(),
                                                ),
                                                DisplayItemRightEdgeAdmission::EnforceRowBoundary,
                                            ),
                                        },
                                        DisplayImageOverflowAction::Fits
                                        | DisplayImageOverflowAction::LeaveWhole => (
                                            DisplayItemKind::media_replacement(image.into_media()),
                                            DisplayItemRightEdgeAdmission::EnforceRowBoundary,
                                        ),
                                    }
                                }
                                Err(media) => (
                                    DisplayItemKind::media_replacement(media),
                                    DisplayItemRightEdgeAdmission::EnforceRowBoundary,
                                ),
                            },
                        }
                    }
                    kind => (kind, DisplayItemRightEdgeAdmission::EnforceRowBoundary),
                };
                let is_space = matches!(kind, DisplayItemKind::Stretch(_));
                self.writer.continued_px = self.position.tab_coordinates().continued_px();
                let checkpoint = DisplayRowGlyphCheckpoint::capture(self.writer.row);
                let mut written = self.writer.push_item(
                    DisplayItem::new(span, face, kind)
                        .with_layout(item_layout)
                        .with_box_vertical_edges(box_vertical_edges)
                        .with_pointer_appearance(pointer_appearance.clone()),
                );
                let mut status = DisplayRowAppendStatus::Complete;
                if written.has_positive_width()
                    && self.position.x_px() + written.width_px() > self.max_x_px
                    && right_edge_admission == DisplayItemRightEdgeAdmission::EnforceRowBoundary
                {
                    let available_px = (self.max_x_px - self.position.x_px()).max(0.0);
                    let space_overflow = (is_space
                        && self.writer.layout.role == GlyphRowRole::Text
                        && self.writer.overflow_policy()
                            == DisplayRowOverflowPolicy::RejectOverflowingGlyph)
                        .then(|| {
                            DisplayStretchOverflowAction::past_edge(
                                available_px,
                                self.writer.layout.line_wrap,
                                self.geometry_backend(),
                            )
                        });
                    match space_overflow {
                        // The raster crops its cells at the window, and the
                        // pen advances by the full width below, as GNU's
                        // `it->current_x` does. The row is then over-full,
                        // every following element finds no room, and the row
                        // ends with the truncation glyph (issue #446).
                        Some(DisplayStretchOverflowAction::LeaveWhole) => {
                            status = DisplayRowAppendStatus::Clipped;
                        }
                        Some(DisplayStretchOverflowAction::CropToVisibleWidth { width_px }) => {
                            written = self.crop_new_space(before_len, width_px);
                        }
                        None => match self.writer.overflow_policy() {
                            DisplayRowOverflowPolicy::RejectOverflowingGlyph
                            | DisplayRowOverflowPolicy::ClipToStructuralLane
                                if available_px <= 0.0 =>
                            {
                                checkpoint.restore(self.writer.row);
                                return DisplayRowAppendProgress::new(
                                    start,
                                    self.position,
                                    metrics,
                                    DisplayRowAppendStatus::Clipped,
                                    slots,
                                );
                            }
                            DisplayRowOverflowPolicy::RejectOverflowingGlyph => {
                                checkpoint.restore(self.writer.row);
                                return DisplayRowAppendProgress::new(
                                    start,
                                    self.position,
                                    metrics,
                                    DisplayRowAppendStatus::Clipped,
                                    slots,
                                );
                            }
                            DisplayRowOverflowPolicy::ClipToStructuralLane => {
                                self.clip_new_glyphs_to_available_width(before_len, available_px);
                                written = self.metrics_since(before_len);
                                status = DisplayRowAppendStatus::Clipped;
                            }
                        },
                    }
                }
                if !written.is_empty() {
                    // GNU `buffer_posn_from_coords` (`src/dispnew.c:6396-6414`)
                    // resolves each glyph in `row->glyphs[TEXT_AREA]`
                    // individually (`^` and `M` for `^M`, each char of an
                    // acronym, etc.), while a single stretch/image glyph keeps
                    // its full width.  Emit one slot per non-padding glyph so
                    // `posn-at-x-y` and `posn-at-point` report single-glyph
                    // width, `dx`, and `col` for multi-glyph items.
                    let char_width_px = self.writer.layout.char_width_px;
                    let appended = &self.writer.row.glyphs[self.writer.area_index()][before_len..];
                    let mut slot_x = slot_start.x_px();
                    let mut slot_col = slot_start.col();
                    for glyph in appended {
                        if glyph_row_writer::is_run_member_padding(glyph) {
                            continue;
                        }
                        let glyph_cols = glyph_column_width(glyph, char_width_px);
                        let glyph_px = if glyph.pixel_width > 0.0 {
                            glyph.pixel_width
                        } else {
                            glyph_cols as f32 * char_width_px.max(1.0)
                        };
                        slots.push(
                            DisplayRowGlyphSlot::with_pointer_appearance(
                                slot_source.clone(),
                                slot_x,
                                slot_col,
                                glyph_px,
                                glyph_cols,
                                pointer_appearance.clone(),
                            )
                            .with_grouping(DisplayRowGlyphSlotGrouping::PerGlyph)
                            .with_selected_primitive(Some(glyph)),
                        );
                        slot_x += glyph_px;
                        slot_col += glyph_cols;
                    }
                }
                self.advance(written);
                metrics.add(written);
                status
            }
        };

        self.apply_item_box_run_topology(
            item_glyph_start,
            box_run_membership,
            box_vertical_edges,
            status == DisplayRowAppendStatus::Complete,
        );

        DisplayRowAppendProgress::new(start, self.position, metrics, status, slots)
    }

    /// Feed owned input back through the canonical append implementation.
    /// Capture stays outside the synchronous append hot path.
    #[cfg(test)]
    pub(crate) fn push_resolved_text(
        &mut self,
        input: ResolvedTextInput,
    ) -> DisplayRowAppendProgress {
        self.push_item(DisplayItem {
            span: input.span,
            face: RenderFaceRef::FaceId(input.face),
            kind: DisplayItemKind::TextRun(input.run),
            layout: input.layout,
            min_width: None,
            pointer_appearance: input.pointer_appearance,
            box_vertical_edges: input.box_vertical_edges,
            box_run_membership: input.box_run_membership,
        })
    }

    #[cfg(test)]
    pub(crate) fn push_resolved_mapped_text(
        &mut self,
        input: ResolvedMappedTextInput,
    ) -> DisplayRowAppendProgress {
        self.push_item(DisplayItem {
            span: input.span,
            face: RenderFaceRef::FaceId(input.face),
            kind: DisplayItemKind::SourceMappedText(
                crate::display_item::DisplaySourceMappedText::face_segment(
                    input.text,
                    input.glyph_string_start,
                )
                .with_measurement_face(input.measurement_face),
            ),
            layout: input.layout,
            min_width: None,
            pointer_appearance: input.pointer_appearance,
            box_vertical_edges: input.box_vertical_edges,
            box_run_membership: input.box_run_membership,
        })
    }

    fn apply_item_box_run_topology(
        &mut self,
        before_len: usize,
        membership: neomacs_display_protocol::face::BoxRunMembership,
        source_edges: neomacs_display_protocol::face::BoxVerticalEdges,
        source_item_complete: bool,
    ) {
        let area_index = self.writer.area_index();
        let glyphs = &mut self.writer.row.glyphs[area_index][before_len..];
        apply_box_run_topology_to_glyphs(glyphs, membership, source_edges, source_item_complete);
    }

    /// Keep each character's source slot paired with its emitted primitive
    /// after measurement and clipping, rather than using the row's defaults.
    #[allow(clippy::too_many_arguments)]
    fn push_text_item(
        &mut self,
        span: &SourceSpan,
        face: RenderFaceRef,
        item_layout: DisplayItemLayout,
        text: &str,
        clustering: DisplayTextClustering,
        source_mapping: DisplayTextSourceMapping<'_>,
        box_run: BoxRunTopology,
        pointer_appearance: Option<&crate::display_item::DisplayPointerAppearance>,
        metrics: &mut DisplayRowWriteMetrics,
        slots: &mut Vec<DisplayRowGlyphSlot>,
    ) -> DisplayRowAppendStatus {
        let glyph_start = self.area_len();
        let slot_start = slots.len();
        let face_id = self.writer.face_id(face);
        let box_advance = BoxRunAdvance::for_text(
            text,
            clustering,
            box_run,
            self.writer.box_line_advance_px(face_id),
        );
        // Printable-ASCII (`0x20..0x7f`) runs contain no complex scripts,
        // combining marks, or grapheme clusters, so `for_mixed_text` always
        // resolves every character as `OrdinaryChar` via per-char font metrics
        // regardless of `clustering`. Skip `measurement_spans` and its
        // temporary `Vec` allocations whenever `omits_glyph_rows()` is set on
        // an independent run, or whenever the measurer certifies per-char
        // parity.
        let printable_ascii_str = PrintableAsciiStr::try_new(text);
        let printable_ascii = printable_ascii_str.is_some();
        let printable_ascii_independent =
            printable_ascii && matches!(clustering, DisplayTextClustering::Independent);
        let use_per_char_ascii = (self.content_kind.omits_glyph_rows()
            && printable_ascii_independent)
            || (printable_ascii
                && self
                    .writer
                    .glyph_measurer
                    .as_deref()
                    .is_some_and(DisplayGlyphMeasurer::printable_ascii_uses_per_char_advances));
        let measurement = if let Some(explicit) = self.text_run_measurement.clone() {
            explicit
        } else if use_per_char_ascii {
            DisplayTextRunMeasurement::PerChar
        } else {
            self.writer.text_run_measurement(text, face_id)
        };
        // An explicit or supplied measured plan remains authoritative. Query
        // a pure capability once for an unmeasured item, never per character.
        let fixed_terminal_advances = if matches!(&measurement, DisplayTextRunMeasurement::PerChar)
        {
            self.writer.glyph_measurer.as_deref().and_then(|measurer| {
                measurer.fixed_terminal_cell_advances(
                    face_id,
                    self.writer.layout.char_width_px.max(1.0),
                )
            })
        } else {
            None
        };
        // Geometry-only measurement mode (GNU `it->glyph_row == NULL`,
        // `src/xdisp.c:10134`, `src/term.c:1631`): advance row position, update
        // row vertical metrics (`height_px`/`ascent_px`), and emit source slots
        // without constructing presentation `Glyph`s or running box/pointer
        // mutations.
        if self.content_kind.omits_glyph_rows() {
            if let Some(fixed) = fixed_terminal_advances
                && item_layout.space_width.is_none()
                && item_layout.raise.is_none()
                && item_layout.height.is_none()
                && printable_ascii_independent
                && box_advance.is_none()
            {
                let char_w = fixed.one_column_px;
                let total = text.len();
                let mut fit_chars = if char_w <= 0.0 {
                    total
                } else if self.position.x_px >= self.max_x_px {
                    0
                } else {
                    let avail = self.max_x_px - self.position.x_px;
                    let mut n = ((avail / char_w).floor().max(0.0) as usize).min(total);
                    // Guard floating-point rounding at the exact right edge so
                    // admission matches the per-character loop bit-for-bit.
                    while n < total && self.position.x_px + (n + 1) as f32 * char_w <= self.max_x_px
                    {
                        n += 1;
                    }
                    while n > 0 && self.position.x_px + n as f32 * char_w > self.max_x_px {
                        n -= 1;
                    }
                    n
                };
                let clipped = fit_chars < total;
                if clipped
                    && self.writer.overflow_policy()
                        != DisplayRowOverflowPolicy::RejectOverflowingGlyph
                    && self.position.x_px + fit_chars as f32 * char_w < self.max_x_px
                {
                    // Admit the partially visible overflowing glyph clipped to
                    // available width, mirroring the per-character loop.
                    fit_chars += 1;
                }
                let start_x = self.position.x_px();
                let start_col = self.position.col();
                slots.reserve(fit_chars);
                for char_offset in 0..fit_chars {
                    let slot_x = start_x + char_offset as f32 * char_w;
                    let slot_col = start_col + char_offset;
                    let width_px = if clipped
                        && char_offset + 1 == fit_chars
                        && slot_x + char_w > self.max_x_px
                    {
                        (self.max_x_px - slot_x).max(0.0)
                    } else {
                        char_w
                    };
                    let width_cols = if width_px > 0.0 { 1 } else { 0 };
                    slots.push(
                        DisplayRowGlyphSlot::with_pointer_appearance(
                            source_mapping.slot_source(&span.start, char_offset, char_offset),
                            slot_x,
                            slot_col,
                            width_px,
                            width_cols,
                            None,
                        )
                        .with_text_glyph_offset(char_offset),
                    );
                }
                if fit_chars > 0 {
                    if self.writer.area_index() == GlyphArea::Text.index() {
                        self.writer.row.displays_text = true;
                    }
                    let face_fallback_vertical =
                        self.writer.glyph_measurer.as_deref().and_then(|measurer| {
                            measurer.face_fallback_vertical_metrics_px(face_id)
                        });
                    if let Some((fh, fa)) = face_fallback_vertical {
                        self.writer
                            .row
                            .omitted_visible_extents
                            .record_metrics(fh, fa, 0.0);
                    } else {
                        self.writer.row.omitted_visible_extents.record_fallback(0.0);
                    }
                    let total_px = if clipped && start_x + fit_chars as f32 * char_w > self.max_x_px
                    {
                        (self.max_x_px - start_x).max(0.0)
                    } else {
                        fit_chars as f32 * char_w
                    };
                    let written = DisplayRowWriteMetrics::new(total_px, fit_chars);
                    self.advance(written);
                    metrics.add(written);
                }
                return if clipped {
                    DisplayRowAppendStatus::Clipped
                } else {
                    DisplayRowAppendStatus::Complete
                };
            }
            if matches!(clustering, DisplayTextClustering::Independent) {
                let geometry_backend = self
                    .writer
                    .glyph_measurer
                    .as_deref()
                    .map(DisplayGlyphMeasurer::display_geometry_backend)
                    .unwrap_or(DisplayGeometryBackend::WindowSystemPixels);
                let applied_space_width = match geometry_backend {
                    DisplayGeometryBackend::TerminalCells => None,
                    DisplayGeometryBackend::WindowSystemPixels => item_layout.space_width,
                };
                let face_space_vertical_metrics = applied_space_width.and_then(|_| {
                    self.writer
                        .glyph_measurer
                        .as_deref_mut()
                        .and_then(|measurer| measurer.space_width_vertical_metrics_px(face_id))
                });
                let raise_reference_height = item_layout.raise.and_then(|_| {
                    self.writer
                        .glyph_measurer
                        .as_deref_mut()
                        .and_then(|measurer| measurer.face_vertical_metrics_px(face_id))
                        .map(|m| m.height_px)
                        .filter(|h| *h > 0.0)
                });
                let face_fallback_vertical = self
                    .writer
                    .glyph_measurer
                    .as_deref()
                    .and_then(|measurer| measurer.face_fallback_vertical_metrics_px(face_id));
                let mut status = DisplayRowAppendStatus::Complete;
                let mut byte_offset = 0usize;
                let mut admitted_any = false;
                for (char_offset, ch) in text.chars().enumerate() {
                    let char_state = DisplayRowTextCharState::independent(ch);
                    let advance_request = DisplayRowTextCharAdvanceRequest::new(
                        char_state,
                        face_id,
                        self.position,
                        char_offset,
                        byte_offset,
                        &measurement,
                    );
                    let resolved_advance = advance_request
                        .resolve_for_admission(&mut self.writer, fixed_terminal_advances);
                    let advance = self.writer.item_horizontal_advance_px(
                        ch,
                        face_id,
                        resolved_advance.natural_advance_px,
                        item_layout,
                    ) + box_advance.for_char(char_offset, advance_request.kind());
                    let admission = self.admit_at_edge(ch, advance);
                    let overflowing = admission == EdgeAdmission::Crosses;
                    let slot_start = admission.draw_position(self.position, self.max_x_px);
                    if overflowing
                        && (self.writer.overflow_policy()
                            == DisplayRowOverflowPolicy::RejectOverflowingGlyph
                            || self.position.x_px() >= self.max_x_px)
                    {
                        status = DisplayRowAppendStatus::Clipped;
                        break;
                    }
                    admitted_any = true;
                    // Mirror `push_text_char_state_with_advance_resolution`,
                    // `apply_item_layout_since`, and `display_row_visible_content_metrics_opt`
                    // so `row.height_px`, `row.ascent_px`, and `omitted_visible_extents`
                    // match `FullPresentation` bit-for-bit.
                    let glyph_vertical = if ch == ' ' && applied_space_width.is_some() {
                        face_space_vertical_metrics.or_else(|| {
                            self.writer
                                .glyph_measurer
                                .as_deref_mut()
                                .and_then(|measurer| {
                                    measurer.glyph_vertical_metrics_px(ch, face_id)
                                })
                        })
                    } else {
                        self.writer
                            .glyph_measurer
                            .as_deref_mut()
                            .and_then(|measurer| measurer.glyph_vertical_metrics_px(ch, face_id))
                    };
                    let ref_h = raise_reference_height
                        .or_else(|| glyph_vertical.map(|m| m.height_px).filter(|h| *h > 0.0))
                        .unwrap_or(self.writer.layout.height_px);
                    let offset = item_layout.vertical_offset_px(ref_h);
                    if let Some(vmetrics) = glyph_vertical {
                        let adjusted = vmetrics.with_vertical_offset(offset);
                        // Geometry-only rows omit the glyphs, so the same
                        // first-glyph replacement `apply_item_layout_since`
                        // applies to a full row has to happen before
                        // `record_metrics` marks the seed as claimed.
                        if text_row_extent_is_frame_seed(self.writer.row) {
                            adjusted.replace_text_row_seed(self.writer.row);
                        } else {
                            adjusted.include_in_row(self.writer.row);
                        }
                        self.writer.row.omitted_visible_extents.record_metrics(
                            vmetrics.height_px,
                            vmetrics.ascent_px,
                            offset,
                        );
                    } else if let Some((fh, fa)) = face_fallback_vertical {
                        self.writer
                            .row
                            .omitted_visible_extents
                            .record_metrics(fh, fa, offset);
                    } else {
                        self.writer
                            .row
                            .omitted_visible_extents
                            .record_fallback(offset);
                    }
                    let (emitted_px, width_cols) = if ch == '\t' {
                        let tab_adv = self.writer.tab_advance_at_position(face_id, slot_start);
                        (
                            tab_adv.pixel_width,
                            tab_adv.width_cols.min(usize::from(u16::MAX)).max(1),
                        )
                    } else {
                        let cols = match base_width_cols(ch) {
                            0 => 0,
                            1 => 1,
                            _ => 2,
                        };
                        (advance, cols)
                    };
                    let width_px = if overflowing {
                        status = DisplayRowAppendStatus::Clipped;
                        (self.max_x_px - slot_start.x_px()).max(0.0)
                    } else {
                        emitted_px
                    };
                    let written = DisplayRowWriteMetrics::new(width_px, width_cols);
                    slots.push(
                        DisplayRowGlyphSlot::with_pointer_appearance(
                            source_mapping.slot_source(&span.start, char_offset, byte_offset),
                            slot_start.x_px(),
                            slot_start.col(),
                            written.width_px(),
                            written.width_cols(),
                            None,
                        )
                        .with_default_cell_height(
                            ch == '\t'
                                && matches!(source_mapping, DisplayTextSourceMapping::NaturalText),
                        )
                        .with_tab(ch, slot_start)
                        .with_text_glyph_offset(char_offset),
                    );
                    self.advance(written);
                    metrics.add(written);
                    byte_offset += ch.len_utf8();
                    match admission {
                        EdgeAdmission::Fits => {}
                        EdgeAdmission::CutTab => {
                            status = DisplayRowAppendStatus::Clipped;
                            break;
                        }
                        EdgeAdmission::Crosses => break,
                    }
                }
                if admitted_any && self.writer.area_index() == GlyphArea::Text.index() {
                    self.writer.row.displays_text = true;
                }
                return status;
            }
        }
        let glyph_pointer_appearance =
            pointer_appearance.and_then(|appearance| appearance.glyph_metadata());
        let reserve_hint = if printable_ascii {
            let char_w = self.writer.layout.char_width_px.max(1.0);
            let max_fit = ((self.max_x_px - self.position.x_px).max(0.0) / char_w).ceil() as usize;
            text.len().min(max_fit.saturating_add(1))
        } else {
            0
        };
        if reserve_hint > 0 {
            let area_index = self.writer.area_index();
            self.writer.row.glyphs[area_index].reserve(reserve_hint);
            slots.reserve(reserve_hint);
        }
        // Fast path for plain printable-ASCII runs (`0x20..=0x7E`, no layout
        // modifiers, no pointer appearance, no ZWJ tail that could absorb an
        // ASCII char): emits glyphs and slots in one pass with pre-resolved
        // advances, precomputed cursor dimensions, and a single row vertical
        // metric update per run instead of per character.
        if let Some(ascii_text) = printable_ascii_str
            && item_layout.raise.is_none()
            && item_layout.height.is_none()
            && item_layout.space_width.is_none()
            && box_advance.is_none()
            && pointer_appearance.is_none()
            && matches!(measurement, DisplayTextRunMeasurement::PerChar)
            && (matches!(clustering, DisplayTextClustering::Independent)
                || !matches!(
                    crate::composition::last_text_cluster_tail_in_glyphs(
                        &self.writer.row.glyphs[self.writer.area_index()],
                    ),
                    Some(('\u{200D}', _))
                ))
            && let Some(ascii_metrics) = self.writer.glyph_measurer.as_deref_mut().and_then(|m| {
                m.printable_ascii_face_metrics(face_id, self.writer.layout.char_width_px.max(1.0))
            })
        {
            return self.push_printable_ascii_text_item_fast(
                span,
                face_id,
                ascii_text,
                source_mapping,
                ascii_metrics,
                metrics,
                slots,
            );
        }
        let mut pointer_metadata = None;
        let mut resolved_source_mapping = None;
        let mut status = DisplayRowAppendStatus::Complete;
        let mut byte_offset = 0usize;
        for (char_offset, ch) in text.chars().enumerate() {
            let char_state = match clustering {
                DisplayTextClustering::UnicodeFallback => self.writer.text_char_state(ch, face_id),
                DisplayTextClustering::Independent => DisplayRowTextCharState::independent(ch),
            };
            let advance_request = DisplayRowTextCharAdvanceRequest::new(
                char_state,
                face_id,
                self.position,
                char_offset,
                byte_offset,
                &measurement,
            );
            let box_px = box_advance.for_char(char_offset, advance_request.kind());
            let mut resolved_advance =
                advance_request.resolve_for_admission(&mut self.writer, fixed_terminal_advances);
            let advance = self.writer.item_horizontal_advance_px(
                ch,
                face_id,
                resolved_advance.natural_advance_px,
                item_layout,
            ) + box_px;
            let admission = self.admit_at_edge(ch, advance);
            let overflowing = admission == EdgeAdmission::Crosses;
            let slot_start = admission.draw_position(self.position, self.max_x_px);
            resolved_advance.request.position = slot_start;
            if overflowing
                && (self.writer.overflow_policy()
                    == DisplayRowOverflowPolicy::RejectOverflowingGlyph
                    || self.position.x_px() >= self.max_x_px)
            {
                status = DisplayRowAppendStatus::Clipped;
                break;
            }

            let before_len = self.area_len();
            let pending_metrics = PendingDisplayRowWriteMetrics::capture(
                &self.writer.row.glyphs[self.writer.area_index()],
                self.writer.layout.char_width_px,
                advance_request.kind(),
            );
            if resolved_source_mapping.is_none() {
                resolved_source_mapping = Some(source_mapping.resolve(span, self.writer.row));
            }
            self.writer.push_text_char_state_with_resolved_advance(
                resolved_source_mapping
                    .expect("text source mapping resolved before glyph emission")
                    .provenance(char_offset),
                resolved_advance,
            );
            self.writer
                .apply_item_layout_since(before_len, face_id, item_layout);
            self.writer.widen_last_glyph(box_px);
            if overflowing {
                let available_px = (self.max_x_px - slot_start.x_px()).max(0.0);
                self.clip_new_glyphs_to_available_width(before_len, available_px);
                status = DisplayRowAppendStatus::Clipped;
            }
            if self.area_len() > before_len
                && pointer_metadata.is_none()
                && let Some(appearance) = glyph_pointer_appearance
            {
                pointer_metadata = self.writer.row.intern_pointer_appearance(appearance);
            }
            let area_index = self.writer.area_index();
            if pointer_metadata.is_some() {
                for glyph in &mut self.writer.row.glyphs[area_index][before_len..] {
                    glyph.pointer_appearance = pointer_metadata;
                }
            }
            let written = pending_metrics.finish(
                &self.writer.row.glyphs[self.writer.area_index()],
                self.writer.layout.char_width_px,
            );
            let display_string_origin =
                source_mapping
                    .display_string_origin_base()
                    .and_then(|(id, base_char)| {
                        u32::try_from(base_char.saturating_add(char_offset))
                            .ok()
                            .map(|idx| (id, idx))
                    });
            let existing_cursor_head = pending_metrics.existing_tail.and_then(|tail| {
                self.writer.row.glyphs[area_index]
                    .get(tail.index)
                    .and_then(DisplayRowCursorPrimitive::from_glyph)
                    .map(|primitive| DisplayRowCursorAdmission::Existing {
                        text_glyph: tail.index,
                        primitive,
                    })
            });
            slots.push(
                DisplayRowGlyphSlot::with_pointer_appearance(
                    source_mapping.slot_source(&span.start, char_offset, byte_offset),
                    slot_start.x_px(),
                    slot_start.col(),
                    written.width_px(),
                    written.width_cols(),
                    pointer_appearance.cloned(),
                )
                .with_default_cell_height(
                    ch == '\t' && matches!(source_mapping, DisplayTextSourceMapping::NaturalText),
                )
                .with_tab(ch, slot_start)
                .with_text_glyph_offset(before_len - glyph_start)
                .with_selected_primitive(self.writer.row.glyphs[area_index].get(before_len))
                .with_display_string_origin(display_string_origin)
                .with_existing_cursor_head(existing_cursor_head),
            );
            self.advance(written);
            metrics.add(written);
            byte_offset += ch.len_utf8();
            match admission {
                EdgeAdmission::Fits => {}
                EdgeAdmission::CutTab => {
                    status = DisplayRowAppendStatus::Clipped;
                    break;
                }
                EdgeAdmission::Crosses => break,
            }
        }
        // Later contextual members can grow the head selected by an earlier
        // slot. Refresh that same primitive only after this append is complete.
        // A continuation that emitted nothing must stay unselected even if its
        // boundary offset is now occupied by a later character's glyph.
        let glyphs = &self.writer.row.glyphs[self.writer.area_index()];
        for slot in &mut slots[slot_start..] {
            if let Some(DisplayRowCursorAdmission::Existing { text_glyph, .. }) =
                slot.cursor_primitive_admission
            {
                slot.cursor_primitive_admission = glyphs
                    .get(text_glyph)
                    .and_then(DisplayRowCursorPrimitive::from_glyph)
                    .map(|primitive| DisplayRowCursorAdmission::Existing {
                        text_glyph,
                        primitive,
                    });
            }
            if slot.selected_primitive_dimensions.is_some()
                && let Some(offset) = slot.text_glyph_offset
            {
                slot.cursor_primitive_admission = glyphs
                    .get(glyph_start + offset)
                    .and_then(DisplayRowCursorPrimitive::from_glyph)
                    .map(DisplayRowCursorAdmission::Emitted);
                slot.selected_primitive_dimensions =
                    glyphs.get(glyph_start + offset).and_then(|glyph| {
                        crate::display_cursor::measured_logical_cursor_dimensions(
                            glyph.pixel_width,
                            glyph.pixel_height,
                        )
                    });
            }
        }
        status
    }

    #[allow(clippy::too_many_arguments)]
    fn push_printable_ascii_text_item_fast(
        &mut self,
        span: &SourceSpan,
        face_id: FaceId,
        text: PrintableAsciiStr<'_>,
        source_mapping: DisplayTextSourceMapping<'_>,
        ascii_metrics: PrintableAsciiFaceMetrics,
        metrics: &mut DisplayRowWriteMetrics,
        slots: &mut Vec<DisplayRowGlyphSlot>,
    ) -> DisplayRowAppendStatus {
        let area_index = self.writer.area_index();
        let char_w = self.writer.layout.char_width_px.max(1.0);
        let overflow_rejects =
            self.writer.overflow_policy() == DisplayRowOverflowPolicy::RejectOverflowingGlyph;
        let pixel_height = ascii_metrics.vertical.map_or(0.0, |v| v.height_px);
        let pixel_ascent = ascii_metrics.vertical.map_or(0.0, |v| v.ascent_px);
        let sanitize_advance = |raw: f32| -> f32 {
            if raw.is_finite() && raw >= 0.0 {
                raw
            } else {
                char_w
            }
        };
        let sanitize_glyph_width =
            |w: f32| -> f32 { if w.is_finite() && w > 0.0 { w } else { 0.0 } };
        let uniform_cached = match ascii_metrics.advances {
            PrintableAsciiAdvances::Uniform(raw_adv) => {
                let adv = sanitize_advance(raw_adv);
                let glyph_w = sanitize_glyph_width(adv);
                let cursor_geometry = PrintableAsciiCursorGeometry::compute(
                    face_id,
                    glyph_w,
                    pixel_height,
                    pixel_ascent,
                );
                Some((adv, glyph_w, cursor_geometry))
            }
            PrintableAsciiAdvances::PerByte(_) => None,
        };
        let display_string_base = source_mapping.display_string_origin_base();

        let mut resolved_source_mapping: Option<ResolvedDisplayTextSourceMapping> = None;
        let mut status = DisplayRowAppendStatus::Complete;
        let mut cur_x = self.position.x_px();
        let mut cur_col = self.position.col();
        let mut total_px = 0.0f32;
        let mut emitted = 0usize;

        for (char_offset, byte) in text.bytes().enumerate() {
            let adv = match uniform_cached {
                Some((u_adv, _, _)) => u_adv,
                None => sanitize_advance(ascii_metrics.advances.advance_for_byte(byte)),
            };
            let overflowing = adv > 0.0 && cur_x + adv > self.max_x_px;
            if overflowing && (overflow_rejects || cur_x >= self.max_x_px) {
                status = DisplayRowAppendStatus::Clipped;
                break;
            }
            let mapping = *resolved_source_mapping
                .get_or_insert_with(|| source_mapping.resolve(span, self.writer.row));
            let glyph_w = if overflowing {
                status = DisplayRowAppendStatus::Clipped;
                (self.max_x_px - cur_x).max(0.0).min(adv)
            } else {
                match uniform_cached {
                    Some((_, u_glyph_w, _)) => u_glyph_w,
                    None => sanitize_glyph_width(adv),
                }
            };
            let written_px = if glyph_w > 0.0 { glyph_w } else { char_w };
            let cursor_geometry = if !overflowing
                && let Some((_, _, cached_geometry)) = uniform_cached
            {
                cached_geometry
            } else {
                PrintableAsciiCursorGeometry::compute(face_id, glyph_w, pixel_height, pixel_ascent)
            };

            let mut glyph = Glyph::char_with_provenance(
                byte.as_char(),
                face_id,
                mapping.provenance(char_offset),
            );
            glyph.pixel_width = glyph_w;
            glyph.pixel_height = pixel_height;
            glyph.pixel_ascent = pixel_ascent;
            self.writer.row.glyphs[area_index].push(glyph);

            let display_string_origin = display_string_base.and_then(|(id, base_char)| {
                u32::try_from(base_char.saturating_add(char_offset))
                    .ok()
                    .map(|idx| (id, idx))
            });
            slots.push(DisplayRowGlyphSlot::printable_ascii(
                source_mapping.slot_source(&span.start, char_offset, char_offset),
                cur_x,
                cur_col,
                written_px,
                emitted,
                cursor_geometry,
                display_string_origin,
            ));
            cur_x += written_px;
            cur_col += 1;
            total_px += written_px;
            emitted += 1;
            if overflowing {
                break;
            }
        }

        if emitted > 0 {
            if area_index == GlyphArea::Text.index() {
                self.writer.row.displays_text = true;
            }
            if let Some(vertical) = ascii_metrics.vertical.filter(|v| v.height_px > 0.0) {
                // Match `apply_item_layout_since`'s `with_vertical_offset(0.0)`
                // normalization, which clamps `ascent` into `0..=height`.
                let vertical = vertical.with_vertical_offset(0.0);
                if text_row_extent_is_frame_seed(self.writer.row) {
                    vertical.replace_text_row_seed(self.writer.row);
                } else {
                    vertical.include_in_row(self.writer.row);
                }
            }
            self.position.x_px = cur_x;
            self.position.col = cur_col;
            metrics.add(DisplayRowWriteMetrics::new(total_px, emitted));
        }

        status
    }

    /// Emit a composition once while retaining all source positions. Only its
    /// head owns primitive metrics; members must not invent measured extents.
    #[allow(clippy::too_many_arguments)]
    fn push_automatic_text_item(
        &mut self,
        span: &SourceSpan,
        face: RenderFaceRef,
        item_layout: DisplayItemLayout,
        text: &str,
        automatic_advance_px: Option<f32>,
        terminal: TerminalComposition,
        box_run: BoxRunTopology,
        pointer_appearance: Option<&crate::display_item::DisplayPointerAppearance>,
        metrics: &mut DisplayRowWriteMetrics,
        slots: &mut Vec<DisplayRowGlyphSlot>,
    ) -> DisplayRowAppendStatus {
        let face_id = self.writer.face_id(face);
        // The caller's whole-item measurement is authoritative when it exists:
        // a prepared worker row can only replay the advances it captured, and
        // its measurer deliberately refuses to shape new run text.  A source
        // walk installing a uniform per-character plan would stamp every
        // member with the head cluster's advance, so the render policy passes
        // no measurement for an automatic composition and the writer measures
        // the composite text fresh through its own font service.
        let advance = self.writer.automatic_composition_advance_px(
            text,
            face_id,
            &terminal,
            self.text_run_measurement.clone(),
            automatic_advance_px,
        ) + box_run.whole_item_advance_px(self.writer.box_line_advance_px(face_id));
        if advance > 0.0 && self.position.x_px() + advance > self.max_x_px {
            return DisplayRowAppendStatus::Clipped;
        }

        let slot_start = self.position;
        let source_mapping = DisplayTextSourceMapping::NaturalText;
        let resolved = source_mapping.resolve(span, self.writer.row);
        let before_len = self.area_len();
        self.writer
            .push_automatic_composition(text, terminal, face_id, resolved, advance);
        self.writer
            .apply_item_layout_since(before_len, face_id, item_layout);

        let glyph_pointer_appearance =
            pointer_appearance.and_then(|appearance| appearance.glyph_metadata());
        let pointer_metadata = glyph_pointer_appearance
            .and_then(|appearance| self.writer.row.intern_pointer_appearance(appearance));
        let area_index = self.writer.area_index();
        for glyph in &mut self.writer.row.glyphs[area_index][before_len..] {
            glyph.pointer_appearance = pointer_metadata;
        }

        let written = DisplayRowWriteMetrics::from_glyphs(
            &self.writer.row.glyphs[area_index][before_len..],
            self.writer.layout.char_width_px,
        );
        let source_chars = std::num::NonZeroUsize::new(text.chars().count())
            .expect("a selected automatic composition contains source characters");
        let mut byte_offset = 0usize;
        for (char_offset, ch) in text.chars().enumerate() {
            let mut slot = DisplayRowGlyphSlot::with_pointer_appearance(
                source_mapping.slot_source(&span.start, char_offset, byte_offset),
                slot_start.x_px(),
                slot_start.col(),
                if char_offset == 0 {
                    written.width_px()
                } else {
                    0.0
                },
                if char_offset == 0 {
                    written.width_cols()
                } else {
                    0
                },
                pointer_appearance.cloned(),
            );
            if char_offset == 0 {
                slot = slot
                    .with_selected_primitive(self.writer.row.glyphs[area_index].get(before_len));
            }
            if char_offset != 0 {
                slot.cursor_primitive_admission = self.writer.row.glyphs[area_index]
                    .get(before_len)
                    .and_then(DisplayRowCursorPrimitive::from_glyph)
                    .map(|primitive| DisplayRowCursorAdmission::Existing {
                        text_glyph: before_len,
                        primitive,
                    });
            }
            slot.coverage = if char_offset == 0 {
                DisplayRowGlyphCoverage::Primitive { source_chars }
            } else {
                DisplayRowGlyphCoverage::CompositionMember
            };
            slots.push(slot);
            byte_offset += ch.len_utf8();
        }
        self.advance(written);
        metrics.add(written);
        DisplayRowAppendStatus::Complete
    }

    fn geometry_backend(&self) -> DisplayGeometryBackend {
        self.writer
            .glyph_measurer
            .as_deref()
            .map_or(DisplayGeometryBackend::WindowSystemPixels, |measurer| {
                measurer.display_geometry_backend()
            })
    }

    /// Give the space appended since `before_len` this width, and drop its
    /// glyph when no width is left. A space without a height has no glyph.
    fn crop_new_space(&mut self, before_len: usize, width_px: f32) -> DisplayRowWriteMetrics {
        let area_index = self.writer.area_index();
        let width_cols = (width_px / self.writer.layout.char_width_px.max(1.0)).ceil() as u16;
        let glyphs = &mut self.writer.row.glyphs[area_index];
        if width_px <= 0.0 {
            glyphs.truncate(before_len);
        }
        for glyph in &mut glyphs[before_len..] {
            glyph.pixel_width = width_px;
            glyph.glyph_type = GlyphType::Stretch { width_cols };
        }
        DisplayRowWriteMetrics {
            width_px,
            width_cols: usize::from(width_cols),
        }
    }

    /// Constrain newly appended structural glyphs to their lane's remaining
    /// pixel extent.  The final fitting glyph is retained with a clipped cell,
    /// while later glyphs are discarded.  This preserves both visibility and
    /// the authoritative start position of the following text lane.
    fn clip_new_glyphs_to_available_width(&mut self, before_len: usize, available_px: f32) {
        let area_index = self.writer.area_index();
        let char_width_px = self.writer.layout.char_width_px;
        let glyphs = &mut self.writer.row.glyphs[area_index];
        let mut remaining_px = available_px.max(0.0);
        let mut keep_len = before_len;

        for (index, glyph) in glyphs.iter_mut().enumerate().skip(before_len) {
            if remaining_px <= 0.0 {
                break;
            }
            let width =
                DisplayRowWriteMetrics::from_glyphs(std::slice::from_ref(glyph), char_width_px)
                    .width_px();
            keep_len = index + 1;
            if width > remaining_px {
                glyph.pixel_width = remaining_px;
                break;
            }
            remaining_px -= width;
        }
        glyphs.truncate(keep_len);
    }

    fn area_len(&self) -> usize {
        self.writer.row.glyphs[self.writer.area_index()].len()
    }

    fn metrics_since(&self, before_len: usize) -> DisplayRowWriteMetrics {
        DisplayRowWriteMetrics::from_glyphs(
            &self.writer.row.glyphs[self.writer.area_index()][before_len..],
            self.writer.layout.char_width_px,
        )
    }

    fn advance(&mut self, metrics: DisplayRowWriteMetrics) {
        self.position = self.position.advance_by(metrics);
    }
}

impl<'layout, 'row, 'measurer> DisplayRowWriter<'layout, 'row, 'measurer> {
    fn area_index(&self) -> usize {
        self.area.index()
    }

    fn overflow_policy(&self) -> DisplayRowOverflowPolicy {
        match self.area {
            GlyphArea::Text => DisplayRowOverflowPolicy::RejectOverflowingGlyph,
            GlyphArea::LeftMargin | GlyphArea::RightMargin => {
                DisplayRowOverflowPolicy::ClipToStructuralLane
            }
        }
    }

    #[cfg(test)]
    fn new(layout: &'layout DisplayRowLayout, row: &'row mut GlyphRow) -> Self {
        Self::for_area(layout, row, GlyphArea::Text)
    }

    #[cfg(test)]
    fn for_area(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        area: GlyphArea,
    ) -> Self {
        layout.apply_to_row(row);
        Self {
            layout,
            row,
            glyph_measurer: None,
            area,
            continued_px: 0.0,
        }
    }

    #[cfg(test)]
    fn with_glyph_measurer(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        glyph_measurer: &'measurer mut dyn DisplayGlyphMeasurer,
    ) -> Self {
        Self::with_glyph_measurer_for_area(layout, row, glyph_measurer, GlyphArea::Text)
    }

    fn with_glyph_measurer_for_area(
        layout: &'layout DisplayRowLayout,
        row: &'row mut GlyphRow,
        glyph_measurer: &'measurer mut dyn DisplayGlyphMeasurer,
        area: GlyphArea,
    ) -> Self {
        layout.apply_to_row(row);
        Self {
            layout,
            row,
            glyph_measurer: Some(glyph_measurer),
            area,
            continued_px: 0.0,
        }
    }

    fn push_item(&mut self, item: DisplayItem) -> DisplayRowWriteMetrics {
        let item_layout = item.layout;
        let pointer_appearance = item
            .pointer_appearance
            .as_ref()
            .and_then(|appearance| appearance.glyph_metadata());
        let face_id = self.face_id(item.face);
        let area_index = self.area_index();
        let before_len = self.row.glyphs[area_index].len();
        let box_run = BoxRunTopology::of(&item);
        match item.kind {
            DisplayItemKind::TextRun(run) => match run.composition {
                DisplayTextComposition::UnicodeFallback => self.push_text_item(
                    run.text.as_ref(),
                    face_id,
                    &item.span,
                    DisplayTextClustering::UnicodeFallback,
                    DisplayTextSourceMapping::NaturalText,
                ),
                DisplayTextComposition::Independent => self.push_text_item(
                    run.text.as_ref(),
                    face_id,
                    &item.span,
                    DisplayTextClustering::Independent,
                    DisplayTextSourceMapping::NaturalText,
                ),
                DisplayTextComposition::Automatic(auto) => {
                    let mapping =
                        DisplayTextSourceMapping::NaturalText.resolve(&item.span, self.row);
                    let advance = self.automatic_composition_advance_px(
                        &run.text,
                        face_id,
                        &auto.terminal,
                        None,
                        auto.advance_px,
                    );
                    self.push_automatic_composition(
                        &run.text,
                        auto.terminal,
                        face_id,
                        mapping,
                        advance,
                    );
                }
            },
            DisplayItemKind::SourceMappedText(text) => {
                self.push_text_item(
                    text.text.as_ref(),
                    face_id,
                    &item.span,
                    DisplayTextClustering::UnicodeFallback,
                    DisplayTextSourceMapping::SourceMapped {
                        glyph_string_start: text.glyph_string_start(),
                    },
                );
            }
            DisplayItemKind::Stretch(stretch) => {
                if let Some(zero_height_metrics) = self.push_stretch(*stretch, face_id, &item.span)
                {
                    return zero_height_metrics;
                }
            }
            DisplayItemKind::MediaReplacement(media) => self.push_media(
                (*media).apply_box_expansion(box_run.edges),
                face_id,
                &item.span,
            ),
            DisplayItemKind::ControlChar { ch } => {
                self.push_control_char(ch, face_id, &item.span);
            }
            DisplayItemKind::Glyphless(glyphless) => {
                self.push_glyphless(glyphless, face_id, &item.span);
            }
            DisplayItemKind::RowBreak(_) => {}
        }
        self.apply_item_layout_since(before_len, face_id, item_layout);
        let pointer_appearance = if self.row.glyphs[area_index].len() > before_len {
            pointer_appearance.and_then(|appearance| self.row.intern_pointer_appearance(appearance))
        } else {
            None
        };
        for glyph in &mut self.row.glyphs[area_index][before_len..] {
            glyph.pointer_appearance = pointer_appearance;
        }
        let appended = &mut self.row.glyphs[area_index][before_len..];
        apply_box_run_topology_to_glyphs(appended, box_run.membership, box_run.edges, true);
        DisplayRowWriteMetrics::from_glyphs(
            &self.row.glyphs[area_index][before_len..],
            self.layout.char_width_px,
        )
    }

    #[cfg(test)]
    fn push_source(
        &mut self,
        source: &mut impl DisplayItemSource,
        context: &mut DisplaySourceContext<'_>,
    ) -> DisplayRowWriteMetrics {
        let mut metrics = DisplayRowWriteMetrics::default();
        while let Some(item) = source.next_item(context) {
            metrics.add(self.push_item(item));
        }
        metrics
    }

    fn push_text_item(
        &mut self,
        text: &str,
        face_id: FaceId,
        span: &SourceSpan,
        clustering: DisplayTextClustering,
        source_mapping: DisplayTextSourceMapping<'_>,
    ) {
        if text.is_empty() {
            return;
        }
        let source_mapping = source_mapping.resolve(span, self.row);
        let use_per_char_ascii = text.as_bytes().iter().all(|&b| (0x20..0x7f).contains(&b))
            && self
                .glyph_measurer
                .as_deref()
                .is_some_and(DisplayGlyphMeasurer::printable_ascii_uses_per_char_advances);
        let measurement = if use_per_char_ascii {
            DisplayTextRunMeasurement::PerChar
        } else {
            self.text_run_measurement(text, face_id)
        };
        let mut byte_offset = 0usize;
        for (char_offset, ch) in text.chars().enumerate() {
            let char_state = match clustering {
                DisplayTextClustering::UnicodeFallback => self.text_char_state(ch, face_id),
                DisplayTextClustering::Independent => DisplayRowTextCharState::independent(ch),
            };
            self.push_text_char_with_measurement(
                char_state,
                face_id,
                source_mapping.provenance(char_offset),
                char_offset,
                byte_offset,
                &measurement,
            );
            byte_offset += ch.len_utf8();
        }
    }

    fn automatic_composition_advance_px(
        &mut self,
        text: &str,
        face_id: FaceId,
        terminal: &TerminalComposition,
        measurement: Option<DisplayTextRunMeasurement>,
        resolved_gstring_advance_px: Option<f32>,
    ) -> f32 {
        // A snapshot resolved this composition's rule on the evaluator
        // thread: GNU's composition width is the gstring's own glyph sum
        // (WADJUST when present), not a fresh measurement of the text.
        if let Some(advance) = resolved_gstring_advance_px
            && advance.is_finite()
            && advance >= 0.0
        {
            return advance;
        }
        let backend = self
            .glyph_measurer
            .as_deref()
            .map(DisplayGlyphMeasurer::display_geometry_backend)
            .unwrap_or(DisplayGeometryBackend::WindowSystemPixels);
        if backend == DisplayGeometryBackend::TerminalCells {
            return f32::from(terminal.width_cols) * self.layout.char_width_px.max(1.0);
        }

        let plan = measurement.unwrap_or_else(|| self.text_run_measurement(text, face_id));
        // GNU's composition width is the sum of the gstring's integer
        // LGLYPH_WIDTH slots (src/composite.c:764-770), and the gstring driver
        // rounds each glyph's advance.  Round each measured advance before
        // summing: summing fractional advances first and rounding once can be
        // one pixel wider than the gstring the Lisp side sees.
        plan.measured_advances()
            .map(|advances| {
                advances
                    .iter()
                    .map(|advance| advance.advance_px.round())
                    .sum()
            })
            .filter(|width: &f32| width.is_finite() && *width > 0.0)
            .unwrap_or_else(|| f32::from(terminal.width_cols) * self.layout.char_width_px.max(1.0))
    }

    fn push_automatic_composition(
        &mut self,
        text: &str,
        terminal: TerminalComposition,
        face_id: FaceId,
        source_mapping: ResolvedDisplayTextSourceMapping,
        pixel_width: f32,
    ) {
        let Some(first) = text.chars().next() else {
            return;
        };
        let area_index = self.area_index();
        let mut base = Glyph::char_with_provenance(first, face_id, source_mapping.provenance(0));
        base.glyph_type = GlyphType::AutomaticComposite {
            text: text.into(),
            terminal: terminal.into(),
        };
        base.pixel_width = pixel_width.max(0.0);
        if let Some(vertical) = self
            .glyph_measurer
            .as_deref_mut()
            .and_then(|measurer| measurer.glyph_vertical_metrics_px(first, face_id))
        {
            base.pixel_height = vertical.height_px;
            base.pixel_ascent = vertical.ascent_px;
        }
        self.row.glyphs[area_index].push(base);
        for (char_offset, ch) in text.chars().enumerate().skip(1) {
            let mut padding =
                Glyph::padding_with_provenance(face_id, source_mapping.provenance(char_offset));
            padding.glyph_type = GlyphType::Char { ch };
            self.row.glyphs[area_index].push(padding);
        }
        if area_index == GlyphArea::Text.index() {
            self.row.displays_text = true;
        }
    }

    fn resolve_item_provenance(&mut self, span: &SourceSpan) -> GlyphProvenance {
        DisplayTextSourceMapping::NaturalText
            .resolve(span, self.row)
            .start
    }

    fn push_text_char(&mut self, ch: char, face_id: FaceId, provenance: GlyphProvenance) {
        let char_state = self.text_char_state(ch, face_id);
        self.push_text_char_state_at_position(
            char_state,
            face_id,
            provenance,
            self.current_text_position(),
        );
    }

    fn push_text_char_with_measurement(
        &mut self,
        char_state: DisplayRowTextCharState,
        face_id: FaceId,
        provenance: GlyphProvenance,
        char_offset: usize,
        byte_offset: usize,
        measurement: &DisplayTextRunMeasurement,
    ) {
        self.push_text_char_state_with_advance_request(
            provenance,
            DisplayRowTextCharAdvanceRequest::new(
                char_state,
                face_id,
                self.current_text_position(),
                char_offset,
                byte_offset,
                measurement,
            ),
        );
    }

    fn push_text_char_state_at_position(
        &mut self,
        char_state: DisplayRowTextCharState,
        face_id: FaceId,
        provenance: GlyphProvenance,
        position: DisplayRowPosition,
    ) {
        let measurement = DisplayTextRunMeasurement::PerChar;
        self.push_text_char_state_with_advance_request(
            provenance,
            DisplayRowTextCharAdvanceRequest::per_char(char_state, face_id, position, &measurement),
        );
    }

    fn push_text_char_state_with_advance_request(
        &mut self,
        provenance: GlyphProvenance,
        advance_request: DisplayRowTextCharAdvanceRequest<'_>,
    ) {
        self.push_text_char_state_with_advance_resolution(
            provenance,
            advance_request,
            |writer, request| request.resolve_advance_px_with_writer(writer),
        );
    }

    fn push_text_char_state_with_resolved_advance(
        &mut self,
        provenance: GlyphProvenance,
        resolved: DisplayRowResolvedTextCharAdvance<'_>,
    ) {
        self.push_text_char_state_with_advance_resolution(
            provenance,
            resolved.request,
            |_writer, _request| resolved.natural_advance_px,
        );
    }

    fn push_text_char_state_with_advance_resolution<'request>(
        &mut self,
        provenance: GlyphProvenance,
        advance_request: DisplayRowTextCharAdvanceRequest<'request>,
        resolve_advance: impl FnOnce(&mut Self, DisplayRowTextCharAdvanceRequest<'request>) -> f32,
    ) {
        let ch = advance_request.ch();
        let face_id = advance_request.face_id;
        let area_index = self.area_index();
        let before_len = self.row.glyphs[area_index].len();
        match advance_request.kind() {
            DisplayRowTextNaturalAdvanceKind::Tab => {
                self.push_tab_at_position(
                    advance_request.face_id,
                    advance_request.position,
                    provenance,
                );
            }
            DisplayRowTextNaturalAdvanceKind::ClusterContinuation => {
                glyph_row_writer::push_cluster_continuation_to_area(
                    self.row,
                    area_index,
                    ch,
                    advance_request.face_id,
                    provenance,
                );
            }
            DisplayRowTextNaturalAdvanceKind::ComplexRunMember => {
                let advance = resolve_advance(self, advance_request);
                glyph_row_writer::push_run_member_to_area(
                    self.row,
                    area_index,
                    ch,
                    advance_request.face_id,
                    provenance,
                    advance,
                );
            }
            DisplayRowTextNaturalAdvanceKind::FaceColumns { columns } if columns > 1 => {
                let advance = resolve_advance(self, advance_request);
                glyph_row_writer::push_wide_char_to_area(
                    self.row,
                    area_index,
                    ch,
                    advance_request.face_id,
                    provenance,
                    advance,
                );
            }
            DisplayRowTextNaturalAdvanceKind::StandaloneZeroWidth => {
                glyph_row_writer::push_standalone_zero_width_char_to_area(
                    self.row,
                    area_index,
                    ch,
                    advance_request.face_id,
                    provenance,
                );
            }
            DisplayRowTextNaturalAdvanceKind::FaceColumns { .. } => {
                let advance = resolve_advance(self, advance_request);
                glyph_row_writer::push_char_to_area(
                    self.row,
                    area_index,
                    ch,
                    advance_request.face_id,
                    provenance,
                    advance,
                );
            }
        }
        let Some(metrics) = self
            .glyph_measurer
            .as_deref_mut()
            .and_then(|measurer| measurer.glyph_vertical_metrics_px(ch, face_id))
        else {
            return;
        };
        for glyph in &mut self.row.glyphs[area_index][before_len..] {
            if !glyph.padding {
                glyph.pixel_height = metrics.height_px;
                glyph.pixel_ascent = metrics.ascent_px;
            }
        }
    }

    fn apply_item_layout_since(
        &mut self,
        before_len: usize,
        face_id: FaceId,
        item_layout: DisplayItemLayout,
    ) {
        let area_index = self.area_index();
        if item_layout.raise.is_some()
            || item_layout.height.is_some()
            || item_layout.space_width.is_some()
        {
            let geometry_backend = self
                .glyph_measurer
                .as_deref()
                .map(DisplayGlyphMeasurer::display_geometry_backend)
                .unwrap_or(DisplayGeometryBackend::WindowSystemPixels);
            let applied_space_width = match geometry_backend {
                DisplayGeometryBackend::TerminalCells => None,
                DisplayGeometryBackend::WindowSystemPixels => item_layout.space_width,
            };
            let face_space_width = applied_space_width.and_then(|_| {
                self.glyph_measurer
                    .as_deref_mut()
                    .and_then(|measurer| measurer.face_space_width_px(face_id))
                    .filter(|width| width.is_finite() && *width > 0.0)
            });
            let face_vertical_metrics = applied_space_width.and_then(|_| {
                self.glyph_measurer
                    .as_deref_mut()
                    .and_then(|measurer| measurer.space_width_vertical_metrics_px(face_id))
            });
            // GNU `handle_single_display_spec` (`src/xdisp.c:6325-6328`) computes
            // `(raise FACTOR)` against the face's primary font height, before
            // `:box` or `overline-margin` are added to `it->ascent`.
            let raise_reference_height = item_layout.raise.and_then(|_| {
                self.glyph_measurer
                    .as_deref_mut()
                    .and_then(|measurer| measurer.face_vertical_metrics_px(face_id))
                    .map(|m| m.height_px)
                    .filter(|h| *h > 0.0)
            });
            for glyph in &mut self.row.glyphs[area_index][before_len..] {
                if matches!(glyph.glyph_type, GlyphType::Char { ch: ' ' }) {
                    // GNU xdisp turns a space carrying `(space-width FACTOR)`
                    // into a stretch glyph.  Its width and vertical box come
                    // from the face's PRIMARY font, not from the fallback font
                    // that happens to cover U+0020.
                    if applied_space_width.is_some() {
                        glyph.glyph_type = GlyphType::Stretch { width_cols: 1 };
                        let natural_width = face_space_width.unwrap_or(glyph.pixel_width);
                        glyph.pixel_width = item_layout.horizontal_advance_px(' ', natural_width);
                        if let Some(metrics) = face_vertical_metrics {
                            glyph.pixel_height = metrics.height_px;
                            glyph.pixel_ascent = metrics.ascent_px;
                        }
                    }
                }
                let reference_height = raise_reference_height
                    .or_else(|| (glyph.pixel_height > 0.0).then_some(glyph.pixel_height))
                    .unwrap_or(self.layout.height_px);
                glyph.vertical_offset_px = item_layout.vertical_offset_px(reference_height);
            }
        } else {
            // Without `raise`, `height`, or `space-width`, `vertical_offset_px`
            // is unconditionally 0.0 and freshly pushed glyphs already start at
            // 0.0; verify that invariant in debug builds.
            debug_assert!(
                self.row.glyphs[area_index][before_len..]
                    .iter()
                    .all(|glyph| glyph.vertical_offset_px == 0.0),
                "fresh glyphs without raise/height/space-width must start with zero vertical offset"
            );
        }
        // Read one glyph's metrics before mutating the row extent. Keeping
        // those borrows separate avoids allocating a temporary vector for
        // every emitted character, while preserving the accumulation order.
        // The first produced glyph on a text row replaces the frame seed.
        // GNU resets max ascent and descent per display line in `move_it_to`
        // (`src/xdisp.c:11206`, `src/xdisp.c:11229`) and `display_line`
        // (`src/xdisp.c:24117`); `src/xdisp.c:3936` is only the `start_display`
        // reset. Produced glyphs then take the max (`src/xdisp.c:34356`).
        // Chrome rows keep the layout floor.
        let mut replace_seed = text_row_extent_is_frame_seed(self.row);
        for index in before_len..self.row.glyphs[area_index].len() {
            let metrics = {
                let glyph = &self.row.glyphs[area_index][index];
                DisplayRowVerticalMetrics::from_glyph(glyph)
                    .map(|metrics| metrics.with_vertical_offset(glyph.vertical_offset_px))
            };
            if let Some(metrics) = metrics {
                if replace_seed {
                    metrics.replace_text_row_seed(self.row);
                    replace_seed = false;
                } else {
                    metrics.include_in_row(self.row);
                }
            }
        }
    }

    fn box_line_advance_px(&self, face_id: FaceId) -> f32 {
        self.glyph_measurer
            .as_deref()
            .map_or(0.0, |measurer| measurer.box_line_advance_px(face_id))
    }

    /// Give the glyph written last this much more width. The members of a
    /// contextual run share one glyph, which is not the last cell of the row.
    fn widen_last_glyph(&mut self, extra_px: f32) {
        if extra_px <= 0.0 {
            return;
        }
        let area_index = self.area_index();
        if let Some(glyph) = self.row.glyphs[area_index]
            .iter_mut()
            .rev()
            .find(|glyph| !glyph.padding && glyph.pixel_width > 0.0)
        {
            glyph.pixel_width += extra_px;
        }
    }

    fn item_horizontal_advance_px(
        &mut self,
        ch: char,
        face_id: FaceId,
        natural_advance_px: f32,
        item_layout: DisplayItemLayout,
    ) -> f32 {
        let geometry_backend = self
            .glyph_measurer
            .as_deref()
            .map(DisplayGlyphMeasurer::display_geometry_backend)
            .unwrap_or(DisplayGeometryBackend::WindowSystemPixels);
        let applied_space_width = match geometry_backend {
            DisplayGeometryBackend::TerminalCells => None,
            DisplayGeometryBackend::WindowSystemPixels => item_layout.space_width,
        };
        let natural_advance_px = if ch == ' ' && applied_space_width.is_some() {
            self.glyph_measurer
                .as_deref_mut()
                .and_then(|measurer| measurer.face_space_width_px(face_id))
                .filter(|width| width.is_finite() && *width > 0.0)
                .unwrap_or(natural_advance_px)
        } else {
            natural_advance_px
        };
        DisplayItemLayout {
            space_width: applied_space_width,
            ..item_layout
        }
        .horizontal_advance_px(ch, natural_advance_px)
    }

    fn text_char_state(&self, ch: char, face_id: FaceId) -> DisplayRowTextCharState {
        DisplayRowTextCharState::for_glyphs_with_face(
            ch,
            face_id,
            &self.row.glyphs[self.area_index()],
        )
    }

    fn text_run_measurement(&mut self, text: &str, face_id: FaceId) -> DisplayTextRunMeasurement {
        self.glyph_measurer
            .as_mut()
            .map(|measurer| {
                measurer.text_run_advances_px(text, face_id, self.layout.char_width_px.max(1.0))
            })
            .unwrap_or(DisplayTextRunMeasurement::PerChar)
    }

    fn tab_advance_at_position(
        &mut self,
        face_id: FaceId,
        position: DisplayRowPosition,
    ) -> DisplayTabAdvance {
        // GNU's gui_produce_glyphs uses the TAB face's primary font
        // `space_width`, not character fallback selection for U+0020.
        let space_width_px = self
            .glyph_measurer
            .as_deref_mut()
            .and_then(|measurer| measurer.face_space_width_px(face_id))
            .filter(|width| width.is_finite() && *width > 0.0)
            .unwrap_or_else(|| self.glyph_advance_px(' ', face_id, 1));
        self.layout
            .tab_policy
            .advance_from(position, space_width_px)
    }

    fn push_tab_at_position(
        &mut self,
        face_id: FaceId,
        position: DisplayRowPosition,
        provenance: GlyphProvenance,
    ) {
        let advance = self.tab_advance_at_position(face_id, position);
        let width_cols = advance.width_cols.min(usize::from(u16::MAX)) as u16;
        glyph_row_writer::push_stretch_to_area(
            self.row,
            self.area_index(),
            width_cols,
            face_id,
            advance.pixel_width,
            0.0,
            0.0,
            // A TAB is a buffer character that happens to render as a
            // stretch; its glyph addresses the tab itself.
            provenance,
        );
    }

    fn current_text_position(&self) -> DisplayRowPosition {
        let metrics = self.current_text_metrics();
        DisplayRowPosition::new(
            self.layout.tab_policy.origin_x_px + self.row.pixel_x + metrics.width_px(),
            usize::from(self.row.start_col) + metrics.width_cols(),
        )
    }

    /// Capture the initial pen and display-slot position on the row itself.
    ///
    /// The old media side channel remembered this position separately while
    /// ordinary glyph materialization always began at column zero.  Stamp an
    /// empty text row once so every primitive follows the same geometry.  A
    /// non-empty row already owns its origin and must never be repositioned by
    /// a later append fragment.
    fn set_empty_row_start(&mut self, requested: DisplayRowPosition) {
        if self.area != GlyphArea::Text || display_row_has_glyphs(self.row) {
            return;
        }

        let origin_x = self.layout.tab_policy.origin_x_px;
        if requested.x_px() >= origin_x || requested.is_hscrolled_source() {
            self.row.pixel_x = requested.x_px() - origin_x;
        }
        self.row.start_col = requested.col().min(usize::from(u16::MAX)) as u16;
    }

    fn current_text_metrics(&self) -> DisplayRowWriteMetrics {
        DisplayRowWriteMetrics::from_glyphs(
            &self.row.glyphs[self.area_index()],
            self.layout.char_width_px,
        )
    }

    fn glyph_advance_px(&mut self, ch: char, face_id: FaceId, columns: usize) -> f32 {
        let fallback = self.layout.char_width_px.max(1.0) * columns.max(1) as f32;
        let measured_columns = columns.min(usize::from(u8::MAX)) as u8;
        self.glyph_measurer
            .as_mut()
            .and_then(|measurer| measurer.glyph_advance_px(ch, face_id, measured_columns, fallback))
            .filter(|advance| advance.is_finite() && *advance >= 0.0)
            .unwrap_or(fallback)
    }

    fn push_stretch(
        &mut self,
        stretch: DisplayStretch,
        face_id: FaceId,
        span: &SourceSpan,
    ) -> Option<DisplayRowWriteMetrics> {
        let Some((width_cols, pixel_width)) = self.stretch_width(&stretch.width, face_id) else {
            return None;
        };
        // GNU `produce_stretch_glyph` accepts zero as the result of valid
        // `:width` and `:align-to` forms, but only appends a glyph when the
        // computed width is positive (xdisp.c:32970).  Keeping a zero-width
        // Stretch in the matrix is not inert: terminal column accounting
        // deliberately gives every materialized glyph at least one cell.
        if pixel_width <= 0.0 {
            return None;
        }
        let explicit_height = stretch.height.as_ref().and_then(|length| {
            self.length_pixels(
                length,
                self.layout.height_px,
                PixelCalcAxis::Vertical,
                face_id,
            )
        });
        // GNU `produce_stretch_glyph` (`src/xdisp.c:32970, 32994-33000`):
        // an explicit `:height 0` stretch appends no glyph (`height > 0` fails),
        // yet advances `it->current_x` by `pixel_width` without contributing
        // the active face's height.
        if explicit_height.is_some_and(|height| height <= 0.0) {
            return Some(DisplayRowWriteMetrics {
                width_px: pixel_width,
                width_cols: usize::from(width_cols.max(1)),
            });
        }
        let pixel_height = explicit_height.unwrap_or(0.0);
        let pixel_ascent = stretch
            .ascent
            .as_ref()
            .and_then(|length| {
                self.length_pixels(
                    length,
                    self.layout.ascent_px,
                    PixelCalcAxis::Vertical,
                    face_id,
                )
            })
            .unwrap_or(0.0);
        let provenance = self.resolve_item_provenance(span);

        glyph_row_writer::push_stretch_to_area(
            self.row,
            self.area_index(),
            width_cols,
            face_id,
            pixel_width,
            pixel_height,
            pixel_ascent,
            provenance,
        );
        self.promote_row_metrics_for_explicit_stretch();
        None
    }

    fn push_media(&mut self, media: DisplayMediaReplacement, face_id: FaceId, span: &SourceSpan) {
        if matches!(media.kind, DisplayMediaReplacementKind::EmptyImageSlice) {
            return;
        }
        let Some((width_cols, pixel_width)) =
            self.stretch_width(&media.replacement_stretch().width, face_id)
        else {
            return;
        };
        let glyph_type = match media.kind {
            DisplayMediaReplacementKind::Image(img) => {
                let margins = neomacs_display_protocol::ImageMargins::asymmetric(
                    img.margin_left,
                    img.margin_right,
                    img.margin_top,
                    img.margin_bottom,
                );
                let image = neomacs_display_protocol::RowImage {
                    margins,
                    shown: img.shown,
                };
                let Some(row_image) = self.row.intern_image(image) else {
                    return;
                };
                GlyphType::Image {
                    image_id: img.image_id as i32,
                    width_cols,
                    source_rect: img.source_rect,
                    row_image,
                    opaque_background: neomacs_display_protocol::ImageOpaqueBackground::new(
                        img.opaque_background,
                    ),
                    presentation: img.presentation,
                }
            }
            DisplayMediaReplacementKind::EmptyImageSlice => {
                unreachable!("empty image slices return before glyph construction")
            }
            DisplayMediaReplacementKind::Video {
                video_id,
                opacity,
                fit_window,
            } => GlyphType::Video {
                fit_window,
                video_id,
                width_cols,
                opacity,
            },
            DisplayMediaReplacementKind::Xwidget {
                xwidget_id,
                webview_id,
                content,
            } => GlyphType::Xwidget {
                xwidget_id,
                webview_id,
                width_cols,
                content,
            },
            DisplayMediaReplacementKind::Surface { surface_id } => GlyphType::Surface {
                surface_id: surface_id as i32,
                width_cols,
            },
        };
        let mut glyph = Glyph::stretch(width_cols, face_id).with_pixel_geometry(
            pixel_width,
            media.height,
            media.ascent,
        );
        glyph.glyph_type = glyph_type;
        glyph.provenance = self.resolve_item_provenance(span);
        let area_index = self.area_index();
        self.row.glyphs[area_index].push(glyph);
        if self.area == GlyphArea::Text {
            self.row.displays_text = true;
        }
        self.promote_row_metrics_for_explicit_stretch();
    }

    fn promote_row_metrics_for_explicit_stretch(&mut self) {
        let Some(glyph) = self.row.glyphs[self.area_index()].last() else {
            return;
        };
        if let Some(metrics) = DisplayRowVerticalMetrics::from_glyph(glyph) {
            if display_row_glyph_count(self.row) == 1 && !self.row.omitted_visible_extents.has_any()
            {
                self.row.height_px = metrics.height_px.max(1.0);
                self.row.ascent_px = metrics.ascent_px.max(0.0);
            } else {
                metrics.include_in_row(self.row);
            }
        }
    }

    fn push_control_char(&mut self, ch: char, face_id: FaceId, span: &SourceSpan) {
        let Some(caret_char) = control_char_caret_char(ch) else {
            return;
        };
        let provenance = self.resolve_item_provenance(span);
        self.push_text_char('^', face_id, provenance);
        self.push_text_char(caret_char, face_id, provenance);
    }

    fn push_glyphless(&mut self, glyphless: DisplayGlyphless, face_id: FaceId, span: &SourceSpan) {
        if let GlyphlessMethod::Acronym(acronym) = glyphless.method {
            let area_index = self.area_index();
            let before_len = self.row.glyphs[area_index].len();
            let provenance = self.resolve_item_provenance(span);
            // GNU `produce_glyphless_glyph` (`src/xdisp.c:33429`) never applies
            // `IT_APPLY_FACE_BOX` or `overline-margin` to glyphless acronyms.
            let undecorated = self
                .glyph_measurer
                .as_deref_mut()
                .and_then(|measurer| measurer.face_vertical_metrics_px(face_id));
            for ch in acronym.tty_text().chars() {
                self.push_text_char(ch, face_id, provenance);
            }
            if let Some(metrics) = undecorated {
                for glyph in &mut self.row.glyphs[area_index][before_len..] {
                    if !glyph.padding {
                        glyph.pixel_height = metrics.height_px;
                        glyph.pixel_ascent = metrics.ascent_px;
                    }
                }
            }
            return;
        }
        let Some((presentation, pixel_width)) = self.glyphless_presentation(&glyphless) else {
            return;
        };
        let provenance = self.resolve_item_provenance(span);
        let glyph = Glyph {
            glyph_type: GlyphType::Glyphless {
                ch: glyphless.ch,
                presentation,
            },
            face_id,
            provenance,
            bidi_level: 0,
            wide: false,
            pixel_width,
            pixel_height: 0.0,
            pixel_ascent: 0.0,
            vertical_offset_px: 0.0,
            padding: false,
            box_vertical_edges: Default::default(),
            pointer_appearance: None,
        };
        let area_index = self.area_index();
        self.row.glyphs[area_index].push(glyph);
        if self.area == GlyphArea::Text {
            self.row.displays_text = true;
        }
    }

    fn glyphless_presentation(
        &self,
        glyphless: &DisplayGlyphless,
    ) -> Option<(
        neomacs_display_protocol::glyph_matrix::GlyphlessPresentation,
        f32,
    )> {
        use neomacs_display_protocol::glyph_matrix::GlyphlessPresentation;
        let char_width_px = self.layout.char_width_px.max(1.0);
        match glyphless.method {
            GlyphlessMethod::ZeroWidth => None,
            GlyphlessMethod::ThinSpace => {
                // GNU's docstring for `glyphless-char-display-control`:
                // thin-space is a "thin (1-pixel width) space" on a graphical
                // frame, and one character cell on a terminal.  A quarter of
                // the frame cell made every `Cf` character (ZWSP in the ETAF
                // corpus) two pixels wide where GNU measures one.
                Some((GlyphlessPresentation::ThinSpace, 1.0))
            }
            GlyphlessMethod::EmptyBox => Some((GlyphlessPresentation::EmptyBox, {
                let width_cols = base_width_cols(glyphless.ch).clamp(1, 4);
                char_width_px * f32::from(width_cols)
            })),
            GlyphlessMethod::HexCode => Some((GlyphlessPresentation::HexCode, {
                let label_cols = if (glyphless.ch as u32) < 0x10000 {
                    6
                } else {
                    8
                };
                char_width_px * label_cols as f32
            })),
            GlyphlessMethod::Acronym(_) => {
                unreachable!("glyphless acronyms are lowered to text before presentation")
            }
        }
    }

    fn stretch_width(
        &mut self,
        width: &DisplayStretchWidth,
        face_id: FaceId,
    ) -> Option<(u16, f32)> {
        match width {
            DisplayStretchWidth::Length(length) => {
                let pixels = self.length_pixels(
                    length,
                    self.layout.char_width_px,
                    PixelCalcAxis::Horizontal,
                    face_id,
                )?;
                let cols = (pixels / self.layout.char_width_px.max(1.0))
                    .ceil()
                    .max(1.0) as u16;
                Some((cols, pixels))
            }
            DisplayStretchWidth::RelativeToSource { factor, source } => {
                let source_char = source.as_rust_char().unwrap_or(' ');
                let source_columns = usize::from(base_width_cols(source_char).max(1));
                let geometry_backend = self
                    .glyph_measurer
                    .as_deref()
                    .map(DisplayGlyphMeasurer::display_geometry_backend)
                    .unwrap_or(DisplayGeometryBackend::WindowSystemPixels);
                match geometry_backend {
                    // On a TTY GNU's `it2.pixel_width` is a terminal-cell
                    // count. Assignment to integer `width` truncates the
                    // factor product before the nonzero fallback, and only
                    // then do we map those cells into this engine's logical
                    // pixel coordinates.
                    DisplayGeometryBackend::TerminalCells => {
                        let columns = (*factor * source_columns as f32).trunc().max(1.0) as u16;
                        Some((
                            columns,
                            f32::from(columns) * self.layout.char_width_px.max(1.0),
                        ))
                    }
                    // A window-system frame performs the same integer
                    // assignment in concrete pixels after measuring the
                    // covered character in its selected font.
                    DisplayGeometryBackend::WindowSystemPixels => {
                        let source_advance =
                            self.glyph_advance_px(source_char, face_id, source_columns);
                        let pixels = (*factor * source_advance).trunc().max(1.0);
                        let columns = (pixels / self.layout.char_width_px.max(1.0))
                            .ceil()
                            .max(1.0) as u16;
                        Some((columns, pixels))
                    }
                }
            }
            DisplayStretchWidth::AlignTo(prop) => {
                // GNU `display_line`/`produce_stretch_glyph` (xdisp.c) feeds
                // the `:align-to` operand to `calc_pixel_width_or_height` with
                // `*align_to == -1`, then takes the difference from the current
                // pen X. We mirror the buffer text path exactly (see
                // `DisplaySpaceWidthPolicy::resolve`), substituting
                // the chrome row's pen X as `current_x`. For window chrome
                // rows, GNU then adds `window_box_left_offset (TEXT_AREA)` to
                // raw numeric targets; region-symbol targets have already set
                // `align_to >= 0` and keep the resolved region coordinate.
                let mut align_to: i32 = -1;
                // An `(image …)` operand resolves to the image's own pixel
                // width (GNU `lookup_image`, xdisp.c:30506). Resolve the
                // operand's images for this evaluation; the sizes are owned, so
                // the evaluator itself stays free of the display host.
                let pixel_calc = self.pixel_calc_for_space_spec(prop, face_id)?;
                let evaluated =
                    calc_pixel_width_or_height(&pixel_calc, prop, true, Some(&mut align_to));
                // GNU xdisp.c:32878 — when no width form computes, the stretch
                // falls back to the canonical char width rather than vanishing.
                let Some(pixels) = evaluated else {
                    return Some((1, self.layout.char_width_px.max(1.0)));
                };
                let content_x = self.layout.tab_policy.origin_x_px;
                let chrome_row = matches!(
                    self.layout.role,
                    GlyphRowRole::ModeLine | GlyphRowRole::HeaderLine | GlyphRowRole::TabLine
                );
                // Buffer rows: the text area's left edge, where GNU measures
                // both a raw number (with the line-number field folded into
                // it, xdisp.c:30493) and a region coordinate made
                // text-area-relative (xdisp.c:32853-32859); the row origin
                // `content_x` lies past the field.  Chrome rows: their own
                // left offset for raw numbers, window coordinates otherwise.
                let text_area_x = content_x - self.layout.line_number_width_px;
                let raw_align_base_x = if chrome_row {
                    self.layout.pixel_calc.text_area_left as f32
                } else {
                    text_area_x
                };
                // A resolved region coordinate (`left`/`center`/`right`, …):
                // GNU `produce_stretch_glyph` (xdisp.c:32853-32859) makes it
                // text-area-relative for buffer text, `align_to -
                // window_box_left_offset (it->w, TEXT_AREA)`, and keeps
                // window coordinates for mode/header/tab lines, then subtracts
                // the pen.  Buffer rows resolve the symbol in text-area
                // coordinates already (`text_area_left == 0`) while `current`
                // below is measured from the row origin `content_x` (the text
                // area's left edge), so the target moves into that space;
                // chrome rows have a zero origin and window-coordinate
                // targets, so nothing is added.  Under `display-line-numbers`
                // the origin is the field's right edge and the pen excludes
                // the field, which is where GNU's `x -= it->lnum_pixel_width`
                // lands too (xdisp.c:32846-32852; oracle: `:align-to 10` ends
                // ten columns past the field, `center` at the field plus half
                // of the remaining width).  Declared, not ported: GNU adjusts
                // a horizontally scrolled row's pen by
                // `stretch_adjust`/`first_visible_x` (xdisp.c:32862-32874).
                let target_x = if align_to >= 0 {
                    let base = if chrome_row { 0.0 } else { text_area_x };
                    base + align_to as f32 + pixels as f32
                } else {
                    raw_align_base_x + pixels as f32
                };
                // The row's glyphs so far include the line-number field, which
                // the origin already lies past: take it out of the pen as GNU
                // does (`x -= it->lnum_pixel_width`, xdisp.c:32846-32848).
                let current = self.layout.tab_policy.origin_x_px
                    + self.current_text_metrics().width_px()
                    + self.continued_px
                    - if chrome_row {
                        0.0
                    } else {
                        self.layout.line_number_width_px
                    };
                let width_px = (target_x - current).max(0.0);
                if !width_px.is_finite() {
                    return None;
                }
                // The same column rule as the `Length` arm above: GNU's
                // `produce_stretch_glyph` gives a GUI stretch one glyph and
                // lays the following text out at the stretch's pixel width,
                // while this engine's matrix counts cells.  Rounding to
                // nearest let the two spellings of the same target diverge:
                // a buffer `(space :align-to center)` resolves through
                // `DisplaySpaceWidthPolicy` to a `Length` (ceil), while the
                // same space inside a display string lands here.  With a
                // 16-pixel scroll bar and a 7-pixel column, a 304-pixel
                // stretch is 43.4 columns -- 44 for the buffer form, 43 for
                // the string form -- and the two forms must agree
                // (src/xdisp.c:32878, `produce_stretch_glyph`).
                let cols = (width_px / self.layout.char_width_px.max(1.0)).ceil() as u16;
                Some((cols, width_px))
            }
        }
    }

    fn pixel_calc_for_space_spec(
        &mut self,
        spec: &neovm_core::emacs_core::Value,
        face_id: FaceId,
    ) -> Option<PixelCalcContext> {
        if !self
            .layout
            .space_image_params
            .as_ref()
            .is_some_and(|inputs| inputs.catalog.is_some())
            || !crate::display_pixel_calc::PixelCalcImageSizes::contains_image_operand(spec)
        {
            // Numeric and non-window expressions need no font service.
            return Some(self.layout.pixel_calc.clone());
        }
        let font = crate::font::metrics::image_font_or_diagnose(
            self.glyph_measurer
                .as_deref_mut()
                .ok_or(crate::font::metrics::ImageFontUnavailable::MissingService)
                .and_then(|measurer| measurer.face_image_font_context(face_id)),
        )?;
        Some(self.layout.pixel_calc_for_space_spec(spec, &font))
    }

    /// Evaluate a `(space :width/:height/:ascent …)` length.
    ///
    /// `axis` selects GNU's `width_p`: `:width` is horizontal (xdisp.c:32794),
    /// while `:height` (:32893) and `:ascent` (:32914) are vertical, so bare
    /// numbers scale by `FRAME_LINE_HEIGHT` rather than `FRAME_COLUMN_WIDTH`
    /// and `in`/`mm`/`cm` convert through the vertical resolution.
    fn length_pixels(
        &mut self,
        length: &DisplayLength,
        em_px: f32,
        axis: PixelCalcAxis,
        face_id: FaceId,
    ) -> Option<f32> {
        match length {
            DisplayLength::Pixels(px) => Some(*px),
            DisplayLength::Em(em) => Some(*em * em_px.max(1.0)),
            // `:width`/`:height` arithmetic forms route through the single
            // GNU-faithful evaluator. `em_px` (the caller's base unit) is the
            // frame column/line size in the pixel-calc context already, so the
            // authority scales bare numbers consistently with the explicit
            // `Em` arm above.
            DisplayLength::Expr(prop) => {
                let pixel_calc = self.pixel_calc_for_space_spec(prop, face_id)?;
                calc_pixel_width_or_height(&pixel_calc, prop, axis.is_horizontal(), None)
                    .map(|pixels| pixels as f32)
            }
        }
        .filter(|pixels| pixels.is_finite() && *pixels >= 0.0)
    }

    fn face_id(&self, face: RenderFaceRef) -> FaceId {
        render_face_ref_id(
            face,
            render_face_ref_id(self.layout.base_face, FaceId::new(0)),
        )
    }
}

/// Direct single-item append for a plain printable-ASCII `TextRun` onto a
/// logical-cell (terminal) `GlyphRow` when the item's face is already
/// published in the frame face arena.
///
/// Mirrors `DisplayRowLayout::apply_to_row` + `push_printable_ascii_text_item_fast`
/// for `GlyphArea::Text` / `DisplayRowOverflowPolicy::RejectOverflowingGlyph`
/// without constructing `DisplayRowFace`, `PixelCalcContext`,
/// `DisplayRowSourceState`, or `DisplayRowProgressWriter`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_direct_terminal_printable_ascii_to_text_row(
    row: &mut GlyphRow,
    y_px: f32,
    height_px: f32,
    ascent_px: f32,
    char_width_px: f32,
    position: DisplayRowPosition,
    max_x_px: f32,
    span: &SourceSpan,
    face_id: FaceId,
    text: &str,
    box_run_membership: neomacs_display_protocol::face::BoxRunMembership,
    box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges,
    omit_glyphs: bool,
) -> Option<(
    DisplayRowAppendStatus,
    DisplayRowPosition,
    DisplayRowWriteMetrics,
    ContiguousAsciiGlyphSlots,
)> {
    let ascii_text = PrintableAsciiStr::try_new(text)?;
    let char_w = char_width_px.max(1.0);
    let adv = crate::glyph_advance::resolve_integer_glyph_advance_px(None, char_w, char_w);
    let glyph_w = if adv.is_finite() && adv > 0.0 {
        adv
    } else {
        0.0
    };
    let written_px = if glyph_w > 0.0 { glyph_w } else { char_w };

    // Mirror `DisplayRowLayout::apply_to_row` for `GlyphRowRole::Text`.
    row.enabled = true;
    row.role = GlyphRowRole::Text;
    row.mode_line = false;
    row.pixel_y = y_px;
    if height_px <= 0.0 {
        if !display_row_has_glyphs(row) {
            row.height_px = 0.0;
            row.ascent_px = 0.0;
        }
    } else if text_row_extent_is_frame_seed(row) {
        let row_height = height_px.max(1.0);
        let row_ascent = ascent_px.max(0.0).min(row_height);
        if !display_row_has_glyphs(row) {
            row.height_px = row_height;
            row.ascent_px = row_ascent;
        } else {
            DisplayRowVerticalMetrics::new(row_height, row_ascent).include_in_row(row);
        }
    }

    let area_index = GlyphArea::Text.index();
    let before_glyphs = row.glyphs[area_index].len();
    let mut status = DisplayRowAppendStatus::Complete;
    let mut cur_x = position.x_px();
    let mut cur_col = position.col();
    let mut total_px = 0.0f32;
    let mut emitted = 0usize;

    let cursor_geometry = if omit_glyphs {
        // RowGeometryOnly: no glyphs or materialized slots are written.
        // When `written_px` is an exact finite integer pixel advance (the
        // logical-cell case), count fitting characters in O(1) while
        // preserving the exact `cur_x + adv <= max_x_px` clip boundary.
        let bytes_len = text.len();
        if adv > 0.0 {
            if written_px.fract() == 0.0
                && position.x_px().is_finite()
                && position.x_px().fract() == 0.0
                && max_x_px.is_finite()
                && position.x_px() + (bytes_len as f32) * written_px < 16_777_216.0
            {
                let remaining = (max_x_px - position.x_px()).max(0.0);
                let mut fit = (remaining / written_px).floor() as usize;
                if fit > bytes_len {
                    fit = bytes_len;
                }
                while fit > 0 && position.x_px() + ((fit - 1) as f32) * written_px + adv > max_x_px
                {
                    fit -= 1;
                }
                while fit < bytes_len
                    && position.x_px() + (fit as f32) * written_px + adv <= max_x_px
                {
                    fit += 1;
                }
                emitted = fit;
                if emitted < bytes_len {
                    status = DisplayRowAppendStatus::Clipped;
                }
                total_px = (emitted as f32) * written_px;
                cur_x = position.x_px() + total_px;
                cur_col = position.col() + emitted;
            } else {
                for _ in 0..bytes_len {
                    if cur_x + adv > max_x_px {
                        status = DisplayRowAppendStatus::Clipped;
                        break;
                    }
                    cur_x += written_px;
                    cur_col += 1;
                    total_px += written_px;
                    emitted += 1;
                }
            }
        } else {
            emitted = bytes_len;
            total_px = (emitted as f32) * written_px;
            cur_x = position.x_px() + total_px;
            cur_col = position.col() + emitted;
        }
        None
    } else {
        let max_fit = ((max_x_px - position.x_px()).max(0.0) / written_px).ceil() as usize;
        let reserve_hint = text.len().min(max_fit.saturating_add(1));
        if reserve_hint > 0 {
            row.glyphs[area_index].reserve(reserve_hint);
        }
        let source_mapping = DisplayTextSourceMapping::NaturalText;
        let mut resolved_source_mapping: Option<ResolvedDisplayTextSourceMapping> = None;
        for (char_offset, byte) in ascii_text.bytes().enumerate() {
            if adv > 0.0 && cur_x + adv > max_x_px {
                status = DisplayRowAppendStatus::Clipped;
                break;
            }
            let mapping =
                *resolved_source_mapping.get_or_insert_with(|| source_mapping.resolve(span, row));
            let mut glyph = Glyph::char_with_provenance(
                byte.as_char(),
                face_id,
                mapping.provenance(char_offset),
            );
            glyph.pixel_width = glyph_w;
            glyph.pixel_height = 0.0;
            glyph.pixel_ascent = 0.0;
            row.glyphs[area_index].push(glyph);
            cur_x += written_px;
            cur_col += 1;
            total_px += written_px;
            emitted += 1;
        }
        if box_run_membership.is_boxed() {
            apply_box_run_topology_to_glyphs(
                &mut row.glyphs[area_index][before_glyphs..],
                box_run_membership,
                box_vertical_edges,
                status == DisplayRowAppendStatus::Complete,
            );
        }
        Some(PrintableAsciiCursorGeometry::compute(
            face_id, glyph_w, 0.0, 0.0,
        ))
    };

    if emitted > 0 {
        if let DisplaySourcePosition::Buffer { char_pos, .. } = span.start {
            merge_display_row_buffer_source_bounds(
                row,
                char_pos.get(),
                char_pos.get().saturating_add(emitted),
            );
        }
        row.displays_text = true;
        if omit_glyphs {
            row.omitted_visible_extents.record_fallback(0.0);
        }
    }
    let mut end_position = position;
    if emitted > 0 {
        end_position.x_px = cur_x;
        end_position.col = cur_col;
        end_position.tab_end = DisplayTabEnd::TabStop;
    }
    Some((
        status,
        end_position,
        DisplayRowWriteMetrics::new(total_px, emitted),
        ContiguousAsciiGlyphSlots {
            start_source: span.start.clone(),
            start_x_px: position.x_px(),
            start_col: position.col(),
            step_px: written_px,
            count: emitted,
            cursor_geometry,
        },
    ))
}

/// Direct single-item append for an independent printable 1- or 2-column
/// Unicode `TextRun` (containing no control characters, tabs, zero-width
/// scalars, or cluster extenders) on a logical-cell (terminal) frame without
/// constructing `DisplayRowFace`, `PixelCalcContext`, or `DisplayRowProgressWriter`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_direct_terminal_unicode_text_to_text_row(
    row: &mut GlyphRow,
    y_px: f32,
    height_px: f32,
    ascent_px: f32,
    face_char_width_px: f32,
    fallback_char_width_px: f32,
    position: DisplayRowPosition,
    max_x_px: f32,
    span: &SourceSpan,
    face_id: FaceId,
    text: &str,
    box_run_membership: neomacs_display_protocol::face::BoxRunMembership,
    box_vertical_edges: neomacs_display_protocol::face::BoxVerticalEdges,
    omit_glyphs: bool,
) -> (
    DisplayRowAppendStatus,
    DisplayRowPosition,
    DisplayRowWriteMetrics,
    Vec<DisplayRowGlyphSlot>,
) {
    let fallback_w = fallback_char_width_px.max(1.0);
    let face_w = face_char_width_px;
    let one_adv = crate::glyph_advance::resolve_integer_glyph_advance_px(
        None,
        fallback_w.max(face_w),
        face_w,
    );
    let two_adv = crate::glyph_advance::resolve_integer_glyph_advance_px(
        None,
        (fallback_w * 2.0).max(face_w * 2.0),
        face_w * 2.0,
    );
    let one_glyph_w = if one_adv.is_finite() && one_adv > 0.0 {
        one_adv
    } else {
        0.0
    };
    let two_glyph_w = if two_adv.is_finite() && two_adv > 0.0 {
        two_adv
    } else {
        0.0
    };
    let one_written_px = if one_glyph_w > 0.0 {
        one_glyph_w
    } else {
        fallback_w
    };
    let two_written_px = if two_glyph_w > 0.0 {
        two_glyph_w
    } else {
        fallback_w * 2.0
    };

    // Mirror `DisplayRowLayout::apply_to_row` for `GlyphRowRole::Text`.
    row.enabled = true;
    row.role = GlyphRowRole::Text;
    row.mode_line = false;
    row.pixel_y = y_px;
    if height_px <= 0.0 {
        if !display_row_has_glyphs(row) {
            row.height_px = 0.0;
            row.ascent_px = 0.0;
        }
    } else if text_row_extent_is_frame_seed(row) {
        let row_height = height_px.max(1.0);
        let row_ascent = ascent_px.max(0.0).min(row_height);
        if !display_row_has_glyphs(row) {
            row.height_px = row_height;
            row.ascent_px = row_ascent;
        } else {
            DisplayRowVerticalMetrics::new(row_height, row_ascent).include_in_row(row);
        }
    }

    let area_index = GlyphArea::Text.index();
    let before_glyphs = row.glyphs[area_index].len();
    let mut slots = Vec::with_capacity(text.len().min(64));
    let source_mapping = DisplayTextSourceMapping::NaturalText;
    let mut resolved_source_mapping: Option<ResolvedDisplayTextSourceMapping> = None;
    let cursor_one = PrintableAsciiCursorGeometry::compute(face_id, one_glyph_w, 0.0, 0.0);
    let cursor_two = PrintableAsciiCursorGeometry::compute(face_id, two_glyph_w, 0.0, 0.0);

    let mut status = DisplayRowAppendStatus::Complete;
    let mut cur_x = position.x_px();
    let mut cur_col = position.col();
    let mut total_px = 0.0f32;
    let mut total_cols = 0usize;
    let mut emitted_chars = 0usize;
    let mut emitted_glyphs = 0usize;

    for (char_offset, (byte_offset, ch)) in text.char_indices().enumerate() {
        let cols = crate::composition::base_width_cols(ch) as usize;
        let (adv, written_px, cursor_geom) = if cols > 1 {
            (two_adv, two_written_px, cursor_two)
        } else {
            (one_adv, one_written_px, cursor_one)
        };
        if adv > 0.0 && cur_x + adv > max_x_px {
            status = DisplayRowAppendStatus::Clipped;
            break;
        }
        let glyph_offset = if omit_glyphs {
            emitted_glyphs
        } else {
            row.glyphs[area_index].len() - before_glyphs
        };
        if !omit_glyphs {
            let mapping =
                *resolved_source_mapping.get_or_insert_with(|| source_mapping.resolve(span, row));
            let provenance = mapping.provenance(char_offset);
            if cols > 1 {
                glyph_row_writer::push_wide_char_to_area(
                    row, area_index, ch, face_id, provenance, adv,
                );
            } else {
                glyph_row_writer::push_char_to_area(row, area_index, ch, face_id, provenance, adv);
            }
            slots.push(DisplayRowGlyphSlot::direct_terminal_char(
                source_mapping.slot_source(&span.start, char_offset, byte_offset),
                cur_x,
                cur_col,
                written_px,
                cols,
                glyph_offset,
                cursor_geom,
            ));
        } else {
            slots.push(
                DisplayRowGlyphSlot::with_pointer_appearance(
                    source_mapping.slot_source(&span.start, char_offset, byte_offset),
                    cur_x,
                    cur_col,
                    written_px,
                    cols,
                    None,
                )
                .with_text_glyph_offset(glyph_offset),
            );
            emitted_glyphs += if cols > 1 { 2 } else { 1 };
        }
        cur_x += written_px;
        cur_col += cols;
        total_px += written_px;
        total_cols += cols;
        emitted_chars += 1;
    }

    if !omit_glyphs && box_run_membership.is_boxed() {
        apply_box_run_topology_to_glyphs(
            &mut row.glyphs[area_index][before_glyphs..],
            box_run_membership,
            box_vertical_edges,
            status == DisplayRowAppendStatus::Complete,
        );
    }

    if emitted_chars > 0 {
        if let DisplaySourcePosition::Buffer { char_pos, .. } = span.start {
            merge_display_row_buffer_source_bounds(
                row,
                char_pos.get(),
                char_pos.get().saturating_add(emitted_chars),
            );
        }
        row.displays_text = true;
        if omit_glyphs {
            row.omitted_visible_extents.record_fallback(0.0);
        }
    }
    let mut end_position = position;
    if emitted_chars > 0 {
        end_position.x_px = cur_x;
        end_position.col = cur_col;
        end_position.tab_end = DisplayTabEnd::TabStop;
    }
    (
        status,
        end_position,
        DisplayRowWriteMetrics::new(total_px, total_cols),
        slots,
    )
}

#[cfg(test)]
#[path = "builder/tests/builder_test.rs"]
mod tests;
