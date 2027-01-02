use crate::coords::layout_i64_char_pos_to_lisp_char_pos;
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::geometry::DisplayRowTextPosition;
use crate::display_row::width::DisplayRowCharWidthPolicy;
use crate::display_source::DisplayPropertyReplacementCursorPolicy;
use crate::types::{VisualCursorSpec, WindowParams};
use crate::unicode::{EmacsTextSlice, is_cluster_extender, is_wide_char};
use crate::window_output::{
    RowMetricsSnapshot, TextWindowCursor, TextWindowCursorRole, TextWindowCursorSlots,
    TextWindowDecorativeCursor, TextWindowOutputTarget, WindowOutputEmitter,
    publish_text_window_cursor, publish_text_window_decorative_cursor,
};
use neomacs_display_protocol::frame_glyphs::{CursorStyle, DisplaySlotId};
use neomacs_display_protocol::glyph_matrix::{
    CursorAnchor, CursorDisplayCol, CursorOutputCol, Glyph, GlyphArea, GlyphProvenance, GlyphRow,
    GlyphStringSourceId, RowIndex, RowSlotPlan, VisualCol,
};
use neomacs_display_protocol::types::{Color, DisplayWindowId, Rect};
use neovm_core::buffer::CharPos0;
use neovm_core::emacs_core::Value;
use neovm_core::window::{DisplayPointSnapshot, WindowCursorPos};

/// The ordinary face colors of the glyph underneath a cursor.
///
/// Keeping this pair typed prevents cursor reconstruction paths from confusing
/// a glyph foreground with the cursor-box background.  GNU's GUI ports need
/// both values when they merge the cursor GC with a non-default glyph face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CursorGlyphFaceColors {
    pub(crate) foreground: Color,
    pub(crate) background: Color,
}

impl CursorGlyphFaceColors {
    pub(crate) const fn new(foreground: Color, background: Color) -> Self {
        Self {
            foreground,
            background,
        }
    }
}

/// Fully resolved box-cursor paint, ready for the display protocol.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResolvedBoxCursorPaint {
    pub(crate) background: Color,
    pub(crate) glyph_foreground: Color,
}

impl ResolvedBoxCursorPaint {
    /// Port of GNU xterm.c `x_set_cursor_gc` / pgtkterm.c
    /// `pgtk_set_cursor_gc`.
    pub(crate) fn resolve_gnu(
        cursor_background: Color,
        glyph_face: CursorGlyphFaceColors,
        frame_cursor_foreground: Color,
    ) -> Self {
        let mut paint = Self {
            background: cursor_background,
            glyph_foreground: glyph_face.background,
        };

        if paint.glyph_foreground == paint.background {
            paint.glyph_foreground = glyph_face.foreground;
        }
        if paint.glyph_foreground == paint.background {
            paint.glyph_foreground = frame_cursor_foreground;
        }
        if paint.glyph_foreground == paint.background {
            paint.glyph_foreground = glyph_face.foreground;
        }

        // GNU also keeps the cursor visually distinct when the proposed paint
        // would reproduce the ordinary glyph face unchanged.
        if paint.background == glyph_face.background
            && paint.glyph_foreground == glyph_face.foreground
        {
            paint.background = glyph_face.foreground;
            paint.glyph_foreground = glyph_face.background;
        }

        paint
    }
}

/// GNU's synthetic newline glyph uses finalized row extents, not its face alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorVerticalSource {
    PointGlyph,
    /// Prefer the finalized point glyph (including fallback fonts); retain the
    /// active face only when no measured glyph represents the capture.
    ActiveFace,
    SyntheticNewline,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CapturedCursorInfo {
    pub(crate) vertical_source: CursorVerticalSource,
    pub(crate) x: f32,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) y: f32,
    pub(crate) face_w: f32,
    pub(crate) face_h: f32,
    pub(crate) face_ascent: f32,
    pub(crate) fg: Color,
    pub(crate) bg: Color,
    pub(crate) byte_idx: usize,
    pub(crate) col: usize,
    pub(crate) display_row_offset: usize,
    pub(crate) slot_width: Option<f32>,
    /// Raw selected extent for explicit string candidates, before paint clamps.
    pub(crate) logical_dimensions: Option<neovm_core::window::LogicalCursorDimensions>,
    pub(crate) stretch_like: bool,
    pub(crate) slot_state: CursorSlotResolutionState,
    /// For a cursor sitting at a `display`-property replacement slot: the 1-based
    /// buffer position of the real glyph immediately preceding the slot (the
    /// replaced region's start minus one). The cursor's integer/grid x is derived
    /// from that glyph's already-rounded display point (`x + width`) rather than
    /// re-rounding the accumulated sub-pixel slot start, so it stays byte-identical
    /// to the glyph edge for every font size. `None` for ordinary cursors and for a
    /// replacement at the very start of the buffer (no preceding glyph).
    pub(crate) display_replacement_anchor_charpos: Option<i64>,
}

/// The buffer-position policy encoded by a display-string `cursor` property.
///
/// GNU `set_cursor_from_row` gives integer values stronger semantics than an
/// ordinary non-nil marker: an integer covers positions starting at the
/// overlay's start, while a non-integer marker is only a fallback at the
/// string's attachment position.  Naming those cases here keeps raw Lisp
/// truthiness out of cursor arbitration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayStringCursorPolicy {
    AtAttachment,
    CoversFromOverlayStart { additional_positions: usize },
}

impl DisplayStringCursorPolicy {
    fn from_lisp(value: Value) -> Option<Self> {
        if value.is_nil() {
            return None;
        }
        match value.as_fixnum() {
            Some(additional_positions) if additional_positions >= 0 => {
                Some(Self::CoversFromOverlayStart {
                    additional_positions: usize::try_from(additional_positions)
                        .unwrap_or(usize::MAX),
                })
            }
            // A negative integer cannot extend forward from overlay-start in
            // GNU's range test.  It can still serve as the ordinary fallback
            // when the attachment itself represents point.
            Some(_) | None => Some(Self::AtAttachment),
        }
    }

    fn represents_point(self, context: DisplayStringCursorContext) -> bool {
        match self {
            Self::AtAttachment => context.point == context.attachment,
            Self::CoversFromOverlayStart {
                additional_positions,
            } => {
                let start = context.overlay_start.get();
                let point = context.point.get();
                start <= point && point <= start.saturating_add(additional_positions)
            }
        }
    }
}

/// Buffer facts needed to decide whether an overlay string represents point.
///
/// Keeping the overlay start distinct from the visual attachment is
/// intentional: an after-string is attached at `overlay-end`, but GNU defines
/// integer `cursor` coverage from `overlay-start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayStringCursorContext {
    overlay_start: CharPos0,
    attachment: CharPos0,
    point: CharPos0,
}

impl DisplayStringCursorContext {
    pub(crate) const fn for_overlay(
        overlay_start: CharPos0,
        attachment: CharPos0,
        point: CharPos0,
    ) -> Self {
        Self {
            overlay_start,
            attachment,
            point,
        }
    }

    pub(crate) fn resolve(
        self,
        property: Value,
        info: CapturedCursorInfo,
    ) -> Option<EligibleDisplayStringCursor> {
        let policy = DisplayStringCursorPolicy::from_lisp(property)?;
        if !policy.represents_point(self) {
            return None;
        }
        Some(EligibleDisplayStringCursor {
            kind: match policy {
                DisplayStringCursorPolicy::AtAttachment => {
                    DisplayStringCursorCandidateKind::FallbackAtAttachment
                }
                DisplayStringCursorPolicy::CoversFromOverlayStart { .. } => {
                    DisplayStringCursorCandidateKind::IntegerCoverageOverride
                }
            },
            info,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayStringCursorCandidateKind {
    /// GNU permits an integer `cursor` property to replace the ordinary point
    /// glyph, but only on the row that represents point.
    IntegerCoverageOverride,
    /// A non-integer non-nil value is only a fallback when no exact point glyph
    /// exists on the attachment row.
    FallbackAtAttachment,
}

/// Opaque proof that a display-string cursor candidate passed the
/// buffer-position policy for the current point.
///
/// Private fields ensure only [`DisplayStringCursorContext::resolve`] can
/// construct this proof.  The private kind retains policy strength for final,
/// point-row-scoped arbitration.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EligibleDisplayStringCursor {
    kind: DisplayStringCursorCandidateKind,
    info: CapturedCursorInfo,
}

impl EligibleDisplayStringCursor {
    pub(crate) fn is_fallback(self) -> bool {
        self.kind == DisplayStringCursorCandidateKind::FallbackAtAttachment
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferCursorCandidateKind {
    ExactVisibleGlyph,
    Approximation,
}

#[derive(Clone, Copy, Debug)]
struct BufferCursorCandidate {
    info: CapturedCursorInfo,
    kind: BufferCursorCandidateKind,
}

impl BufferCursorCandidate {
    const fn exact(info: CapturedCursorInfo) -> Self {
        Self {
            info,
            kind: BufferCursorCandidateKind::ExactVisibleGlyph,
        }
    }

    const fn approximation(info: CapturedCursorInfo) -> Self {
        Self {
            info,
            kind: BufferCursorCandidateKind::Approximation,
        }
    }
}

/// Numeric candidate provenance owned by one exclusive row walk. Each
/// mutator has disjoint cursor state; no Lisp value is retained here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EobCursorCandidateKind {
    BufferPosition,
    ExplicitStringProperty,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CursorCaptureState {
    captured: Option<BufferCursorCandidate>,
    /// Fallback for a point whose display vector emitted no glyphs. The next
    /// visible glyph may replace it with GNU's preferred cursor approximation;
    /// if no glyph follows, finalization still has a usable insertion cursor.
    deferred_zero_width: Option<CapturedCursorInfo>,
    integer_string_overrides: Vec<CapturedCursorInfo>,
    string_fallbacks: Vec<CapturedCursorInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CapturedCursorSlotWidth {
    FaceChar,
    Explicit(f32),
}

/// Preserve measured zero width; missing or invalid measurements retain the
/// legacy source-point fallback instead of inventing a logical rectangle.
pub(crate) fn measured_logical_cursor_dimensions(
    width: f32,
    height: f32,
) -> Option<neovm_core::window::LogicalCursorDimensions> {
    (width.is_finite() && width >= 0.0 && height.is_finite() && height > 0.0).then(|| {
        neovm_core::window::LogicalCursorDimensions {
            width: width.round() as u32,
            height: height.round() as u32,
        }
    })
}

impl CapturedCursorSlotWidth {
    fn resolve(self, face_char_width: f32) -> f32 {
        match self {
            Self::FaceChar => face_char_width,
            Self::Explicit(width) => width,
        }
        .max(1.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CapturedCursorPlacement {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) byte_idx: usize,
    pub(crate) col: usize,
    pub(crate) display_row_offset: usize,
    pub(crate) slot_width: CapturedCursorSlotWidth,
    pub(crate) stretch_like: bool,
}

pub(crate) fn cursor_window_matches_current(cursor_window_id: i64, current_window_id: u64) -> bool {
    cursor_window_id >= 0 && cursor_window_id as u64 == current_window_id
}

#[derive(Clone, Copy)]
pub(crate) struct CursorVisualColumnRows<'a> {
    rows: &'a [neomacs_display_protocol::glyph_matrix::MatrixRow],
}

impl<'a> CursorVisualColumnRows<'a> {
    pub(crate) fn new(rows: &'a [neomacs_display_protocol::glyph_matrix::MatrixRow]) -> Self {
        Self { rows }
    }

    fn row(self, row: usize) -> Option<&'a GlyphRow> {
        self.rows.get(row).map(|row| row.as_ref())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CursorVisualColumnResolutionContext<'a> {
    current_window_id: u64,
    rows: Option<CursorVisualColumnRows<'a>>,
}

impl<'a> CursorVisualColumnResolutionContext<'a> {
    pub(crate) fn new(current_window_id: u64, rows: Option<CursorVisualColumnRows<'a>>) -> Self {
        Self {
            current_window_id,
            rows,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CursorVisualColumnResolutionRequest {
    window_id: i64,
    row: usize,
    charpos: usize,
    slot_state: CursorSlotResolutionState,
}

/// A full walk captures point or a particular occurrence of an overlay
/// string. Both need the final row order. A synthetic slot with no string
/// glyph keeps its captured placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CursorSlotResolutionState {
    Unresolved,
    DisplayStringGlyph {
        source: GlyphStringSourceId,
        index: usize,
    },
    Resolved,
}

/// Semantic result of locating point in a materialized glyph row.
///
/// Deliberately carries no pixel geometry.  The display walk owns the exact
/// row-pen coordinate captured in `PhysCursor::x`; the presentation protocol
/// may later snap character cursors to measured slot geometry.  Keeping x out
/// of this type makes it impossible for gutter-aware slot resolution to replace
/// measured layout geometry with an unrelated window-grid estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedCursorSlot {
    BufferGlyph {
        col: u16,
        text_glyph: usize,
    },
    ReplacementString {
        col: u16,
        text_glyph: usize,
    },
    /// Point is left of the horizontally visible source range, not merely
    /// hidden inside it. GNU clamps this cursor to the visible text edge.
    HorizontallyClipped(u16),
    FollowingVisibleGlyph(u16),
    RowEnd(u16),
    /// Point is after the last character of a right-to-left row, whose end is
    /// left of its text. No slot is there, so this names the one past the row.
    ReversedRowEnd(u16),
}

/// One semantic cursor lookup expressed in both coordinate spaces consumed by
/// redisplay. `output_col` follows the live row's buffer-text cursor, while
/// `display_slot` addresses the materialized row including structural prefixes
/// such as line numbers and GNU's hscroll replacement marker. Fast paths must
/// carry the pair instead of deriving one identity by mutating the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedCursorCoordinatePair {
    window_id: DisplayWindowId,
    row: u32,
    output_col: CursorOutputCol,
    display_col: CursorDisplayCol,
    anchor: Option<CursorAnchor>,
}

/// Coherent cursor placement after a late row decoration changed the
/// materialized glyph sequence.
///
/// The slot, measured pen and optional glyph extent are deliberately one value. A decoration
/// cannot publish a new column while leaving `PhysCursor::x` in the old row
/// geometry, which is observable on TTY frames and in cursor effects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResolvedDecoratedCursorPlacement {
    coordinates: ResolvedCursorCoordinatePair,
    x: f32,
    logical_dimensions: Option<neovm_core::window::LogicalCursorDimensions>,
}

impl ResolvedDecoratedCursorPlacement {
    pub(crate) const fn x(&self) -> f32 {
        self.x
    }

    pub(crate) const fn logical_dimensions(
        &self,
    ) -> Option<neovm_core::window::LogicalCursorDimensions> {
        self.logical_dimensions
    }

    pub(crate) const fn coordinates(&self) -> ResolvedCursorCoordinatePair {
        self.coordinates
    }

    pub(crate) fn apply_to(self, cursor: &mut neomacs_display_protocol::frame_glyphs::PhysCursor) {
        self.coordinates.apply_display_to(cursor);
        cursor.x = self.x;
    }
}

impl ResolvedCursorCoordinatePair {
    pub(crate) const fn same(slot: DisplaySlotId) -> Self {
        Self {
            window_id: slot.window_id,
            row: slot.row,
            output_col: CursorOutputCol::new(slot.col),
            display_col: CursorDisplayCol::new(slot.col),
            anchor: None,
        }
    }

    pub(crate) fn from_slots(output: DisplaySlotId, display: DisplaySlotId) -> Option<Self> {
        (output.window_id == display.window_id && output.row == display.row).then_some(Self {
            window_id: output.window_id,
            row: output.row,
            output_col: CursorOutputCol::new(output.col),
            display_col: CursorDisplayCol::new(display.col),
            anchor: None,
        })
    }

    pub(crate) const fn output_col(self) -> u16 {
        self.output_col.get()
    }

    pub(crate) const fn display_col(self) -> u16 {
        self.display_col.get()
    }

    pub(crate) const fn anchor(self) -> Option<CursorAnchor> {
        self.anchor
    }

    pub(crate) const fn output_slot_id(self) -> DisplaySlotId {
        DisplaySlotId {
            window_id: self.window_id,
            row: self.row,
            col: self.output_col.get(),
        }
    }

    pub(crate) fn display_slot_id(self) -> DisplaySlotId {
        if let Some(cell) = self.anchor.and_then(CursorAnchor::content_cell) {
            debug_assert_eq!(
                cell.col().get(),
                self.display_col.get(),
                "content anchor must name the resolved display column"
            );
            return cell.slot_id();
        }
        DisplaySlotId {
            window_id: self.window_id,
            row: self.row,
            col: self.display_col.get(),
        }
    }

    pub(crate) fn apply_display_to(
        self,
        cursor: &mut neomacs_display_protocol::frame_glyphs::PhysCursor,
    ) {
        cursor.row = self.row as usize;
        cursor.col = self.display_col.get();
        cursor.slot_id = self.display_slot_id();
        cursor.anchor = self.anchor;
    }
}

impl ResolvedCursorSlot {
    /// Return only an exact selected glyph, never a row-end or visibility approximation.
    fn glyph(self, row: &GlyphRow) -> Option<&Glyph> {
        let index = match self {
            Self::BufferGlyph { text_glyph, .. } | Self::ReplacementString { text_glyph, .. } => {
                text_glyph
            }
            _ => return None,
        };
        row.glyphs[GlyphArea::Text.index()].get(index)
    }

    pub(crate) const fn col(self) -> u16 {
        match self {
            Self::BufferGlyph { col, .. } | Self::ReplacementString { col, .. } => col,
            Self::HorizontallyClipped(col)
            | Self::FollowingVisibleGlyph(col)
            | Self::RowEnd(col)
            | Self::ReversedRowEnd(col) => col,
        }
    }

    fn anchor(self, plan: &RowSlotPlan<'_>) -> Option<CursorAnchor> {
        match self {
            Self::BufferGlyph { text_glyph, .. } | Self::ReplacementString { text_glyph, .. } => {
                plan.content_cell_for(GlyphArea::Text, text_glyph)
                    .and_then(|cell| plan.content_anchor(cell))
            }
            Self::HorizontallyClipped(col) => {
                Some(plan.horizontally_clipped_anchor(VisualCol::new(col)))
            }
            Self::FollowingVisibleGlyph(col) => {
                let col = VisualCol::new(col);
                Some(
                    match plan
                        .content_cell_at_col(col)
                        .and_then(|cell| plan.content_anchor(cell))
                    {
                        Some(anchor) => anchor,
                        None => plan.boundary_anchor(col),
                    },
                )
            }
            Self::RowEnd(col) | Self::ReversedRowEnd(col) => {
                Some(plan.boundary_anchor(VisualCol::new(col)))
            }
        }
    }
}

fn row_slot_plan<'row>(
    row: &'row GlyphRow,
    window_id: DisplayWindowId,
    row_index: RowIndex,
) -> RowSlotPlan<'row> {
    match RowSlotPlan::try_new(row, window_id, row_index) {
        Ok(plan) => plan,
        Err(error) => {
            tracing::warn!(
                %error,
                window_id = window_id.get(),
                row = row_index.get(),
                "cursor row slot columns overflow; using saturated columns"
            );
            RowSlotPlan::saturating(row, window_id, row_index).0
        }
    }
}

impl CursorVisualColumnResolutionRequest {
    pub(crate) fn row_index(self) -> usize {
        self.row
    }

    pub(crate) fn new(window_id: i64, row: usize, charpos: usize) -> Self {
        Self {
            window_id,
            row,
            charpos,
            slot_state: CursorSlotResolutionState::Unresolved,
        }
    }

    pub(crate) fn with_slot_state(mut self, state: CursorSlotResolutionState) -> Self {
        self.slot_state = state;
        self
    }

    pub(crate) fn from_cursor(cursor: &neomacs_display_protocol::frame_glyphs::PhysCursor) -> Self {
        Self::new(cursor.window_id.get(), cursor.row, cursor.charpos)
    }

    /// Resolve the materialize-grid column the cursor at `charpos` on `row`
    /// actually occupies, or `None` when the cursor is not on the current
    /// window's matrix.
    ///
    /// The column must equal the one `FrameDisplayState::materialize_grid_row`
    /// assigns to point's glyph: a single running counter over the LeftMargin
    /// (line numbers, fringe) area and then the Text area, skipping padding
    /// cells and weighting each glyph by its cell span. Counting only the
    /// Text-area index drops the line-number gutter, so the renderer would snap
    /// the cursor to a glyph `lnum_cols` cells to the left (or into the gutter
    /// on short lines), drawing a stray second cursor. GNU accounts for the
    /// same gutter in `set_cursor_from_row`, where the line-number glyphs live
    /// at the start of TEXT_AREA (src/xdisp.c).
    ///
    /// An exact charpos match places the cursor on point's own glyph. When point
    /// sits on invisible/hidden text (e.g. an org heading's collapsed `#+title:`
    /// or leading stars produce no glyph for that charpos), GNU's
    /// set_cursor_from_row instead places the cursor on the first visible glyph
    /// that follows point. We track the glyph with the smallest charpos greater
    /// than point as that fallback, so the cursor never reverts to the captured
    /// column (which would land on the line-number gutter and draw a stray
    /// second cursor).
    /// Select the materialized slot and source glyph together, before inspecting
    /// its measurements. Bidi strings can share coverage but not cursor identity.
    fn resolve_row_slot(
        row: &GlyphRow,
        point: usize,
        window_id: DisplayWindowId,
        row_index: RowIndex,
    ) -> Option<ResolvedCursorSlot> {
        let plan = row_slot_plan(row, window_id, row_index);
        Self::resolve_row_slot_with_plan(&plan, row, point)
    }

    fn requested_slot(self, plan: &RowSlotPlan<'_>, row: &GlyphRow) -> Option<ResolvedCursorSlot> {
        match self.slot_state {
            CursorSlotResolutionState::Unresolved => {
                Self::resolve_row_slot_with_plan(plan, row, self.charpos)
            }
            CursorSlotResolutionState::DisplayStringGlyph { source, index } => {
                // GNU set_cursor_from_row takes hpos from the selected string
                // glyph in TEXT_AREA. Its attachment can also have a buffer
                // glyph, so resolving by point would lose the override.
                let cell = plan
                    .text_cells()
                    .find(|cell| cell.glyph().provenance.string_index() == Some((source, index)))?;
                Some(ResolvedCursorSlot::ReplacementString {
                    col: cell.render_cell().col().get(),
                    text_glyph: cell.glyph_index(),
                })
            }
            CursorSlotResolutionState::Resolved => None,
        }
    }

    fn resolve_row_slot_with_plan(
        plan: &RowSlotPlan<'_>,
        row: &GlyphRow,
        point: usize,
    ) -> Option<ResolvedCursorSlot> {
        let text_glyphs = &row.glyphs[GlyphArea::Text.index()];
        let text_end = plan.text_cursor_end();
        let mut col_acc = plan.text_start_col().get();

        enum NearestAfterCandidate {
            Buffer {
                charpos: usize,
                col: u16,
            },
            ReplacementString {
                start_charpos: usize,
                source: neomacs_display_protocol::glyph_matrix::GlyphStringSourceId,
                string_index: usize,
                col: u16,
                text_glyph: usize,
            },
        }
        impl NearestAfterCandidate {
            const fn charpos(&self) -> usize {
                match *self {
                    Self::Buffer { charpos, .. } => charpos,
                    Self::ReplacementString { start_charpos, .. } => start_charpos,
                }
            }
        }

        let mut exact_buffer_match: Option<(u16, usize)> = None;
        let mut nearest_after: Option<NearestAfterCandidate> = None;
        let mut replacement_candidate: Option<(usize, u16, usize)> = None;
        let text_start_col = col_acc;
        let mut has_buffer_before_point = false;
        for cell in plan.text_cells() {
            let text_glyph = cell.glyph_index();
            if text_glyph >= text_end {
                break;
            }
            let glyph = cell.glyph();
            col_acc = cell.render_cell().col().get();
            match glyph.provenance {
                GlyphProvenance::Buffer { charpos } => {
                    has_buffer_before_point |= charpos < point;
                    // GNU `set_cursor_from_row` Step 1 (`src/xdisp.c:18725-18882`):
                    // `!row->reversed_p` scans left-to-right (first/leftmost glyph
                    // with matching or minimal-after charpos wins); `row->reversed_p`
                    // scans right-to-left (last/rightmost visual glyph — first in
                    // logical RTL order — wins ties such as split ellipsis dots).
                    if charpos == point {
                        if !row.reversed_p {
                            return Some(ResolvedCursorSlot::BufferGlyph {
                                col: col_acc,
                                text_glyph,
                            });
                        }
                        exact_buffer_match = Some((col_acc, text_glyph));
                    }
                    if charpos > point {
                        let is_better = match nearest_after {
                            None => true,
                            Some(ref after) if charpos < after.charpos() => true,
                            Some(NearestAfterCandidate::Buffer { charpos: prev, .. })
                                if row.reversed_p && charpos == prev =>
                            {
                                true
                            }
                            _ => false,
                        };
                        if is_better {
                            nearest_after = Some(NearestAfterCandidate::Buffer {
                                charpos,
                                col: col_acc,
                            });
                        }
                    }
                }
                GlyphProvenance::Str { source, index } => {
                    if let Some(covered) = row
                        .string_source(source)
                        .and_then(|entry| entry.covered_buffer_range())
                    {
                        let start = covered.start();
                        has_buffer_before_point |= start < point;
                        // GNU `set_cursor_from_row` Step 2 (`src/xdisp.c:18999-19056`):
                        // `tem = string_buffer_position_lim(...)` is the start of
                        // the `display` property. The string captures the cursor
                        // when `tem == pt` (exact start) or `pt < tem < pos_after`
                        // (invisible/zero-width text preceding the string), picking
                        // the glyph with the smallest string index (for bidi
                        // reordering). When `tem < pt < covered.end` (point is
                        // strictly inside the replaced span), GNU skips the string
                        // and falls through to `glyph_after` / row end.
                        if start == point {
                            if replacement_candidate
                                .is_none_or(|(candidate_index, _, _)| index < candidate_index)
                            {
                                replacement_candidate = Some((index, col_acc, text_glyph));
                            }
                        } else if start > point {
                            let replace_nearest = match nearest_after {
                                None => true,
                                Some(ref after) if start < after.charpos() => true,
                                Some(NearestAfterCandidate::ReplacementString {
                                    source: prev_source,
                                    string_index: prev_index,
                                    ..
                                }) if prev_source == source && index < prev_index => true,
                                _ => false,
                            };
                            if replace_nearest {
                                nearest_after = Some(NearestAfterCandidate::ReplacementString {
                                    start_charpos: start,
                                    source,
                                    string_index: index,
                                    col: col_acc,
                                    text_glyph,
                                });
                            }
                        }
                    }
                }
                GlyphProvenance::LineEnd
                | GlyphProvenance::Mark
                | GlyphProvenance::LeftTruncation
                | GlyphProvenance::EmptyLineNewline { .. } => {}
            }
            col_acc = cell
                .render_cell()
                .col()
                .get()
                .saturating_add(cell.span().get());
        }
        // No glyph carries point's charpos. Point is either before the first
        // visible glyph (a hidden prefix -- use the first following glyph's
        // column, tracked in nearest_after) or past the row's last glyph (end
        // of line, or a blank line that has only gutter glyphs -- use col_acc,
        // the first cell after all the gutter and text). Returning col_acc
        // rather than None keeps a blank/EOL cursor out of the line-number
        // gutter (where the captured Text-index 0 would land it), matching GNU
        // set_cursor_from_row placing the cursor in the empty area after a row.
        Some(if let Some((col, text_glyph)) = exact_buffer_match {
            ResolvedCursorSlot::BufferGlyph { col, text_glyph }
        } else if let Some((_, col, text_glyph)) = replacement_candidate {
            ResolvedCursorSlot::ReplacementString { col, text_glyph }
        } else if let Some(after) = nearest_after {
            if row.truncated_left && !has_buffer_before_point {
                ResolvedCursorSlot::HorizontallyClipped(Self::clipped_cursor_col(plan, row))
            } else {
                match after {
                    NearestAfterCandidate::Buffer { col, .. } => {
                        ResolvedCursorSlot::FollowingVisibleGlyph(col)
                    }
                    NearestAfterCandidate::ReplacementString {
                        col, text_glyph, ..
                    } => ResolvedCursorSlot::ReplacementString { col, text_glyph },
                }
            }
        } else if row.truncated_left
            && !has_buffer_before_point
            && Self::hidden_line_clips_point(row, point)
        {
            ResolvedCursorSlot::HorizontallyClipped(Self::clipped_cursor_col(plan, row))
        } else if row.ends_in_ellipsis && !row.ends_at_zv {
            // Resolve per-glyph spans once for these backward/forward scans
            // instead of rescanning the row plan from the start per glyph.
            let mut slot_spans = vec![0_u16; text_glyphs.len()];
            for cell in plan.text_cells() {
                slot_spans[cell.glyph_index()] = cell.span().get();
            }
            let slot_span = |glyph_index: usize| -> u16 { slot_spans[glyph_index] };
            // GNU `set_cursor_from_row` (`src/xdisp.c:18905-18931`): on a
            // non-ZV row that ends inside an ellipsis, scan back over the
            // ellipsis run from the logical row end so the cursor lands on the
            // first logical ellipsis glyph rather than past the row end.
            if !row.reversed_p {
                // LTR (`!reversed_p`, `src/xdisp.c:18910-18921`): scan left
                // from the physical right end over trailing non-buffer
                // decorations and the ellipsis run to land on the leftmost dot.
                let mut scan_end = text_end;
                let mut scan_col = col_acc;
                while scan_end > 0 {
                    let glyph = &text_glyphs[scan_end - 1];
                    if glyph.padding {
                        scan_end -= 1;
                        continue;
                    }
                    if matches!(glyph.provenance, GlyphProvenance::Buffer { .. }) {
                        break;
                    }
                    scan_col = scan_col.saturating_sub(slot_span(scan_end - 1));
                    scan_end -= 1;
                }
                if scan_end > 0
                    && let GlyphProvenance::Buffer {
                        charpos: ellipsis_pos,
                    } = text_glyphs[scan_end - 1].provenance
                {
                    while scan_end > 0 {
                        let glyph = &text_glyphs[scan_end - 1];
                        if glyph.padding {
                            scan_end -= 1;
                            continue;
                        }
                        if matches!(
                            glyph.provenance,
                            GlyphProvenance::Buffer { charpos } if charpos == ellipsis_pos
                        ) {
                            scan_col = scan_col.saturating_sub(slot_span(scan_end - 1));
                            scan_end -= 1;
                        } else {
                            break;
                        }
                    }
                }
                ResolvedCursorSlot::RowEnd(scan_col)
            } else {
                // RTL (`reversed_p`, `src/xdisp.c:18922-18930`): logical row
                // end sits at the physical left (`text_glyphs[0..]`). Skip any
                // leading non-buffer decorations, then scan right across all
                // glyphs sharing `ellipsis_pos` to land on the rightmost
                // (first logical) ellipsis glyph.
                let mut scan_idx = 0usize;
                let mut scan_col = text_start_col;
                while scan_idx < text_end {
                    let glyph = &text_glyphs[scan_idx];
                    if glyph.padding {
                        scan_idx += 1;
                        continue;
                    }
                    if matches!(glyph.provenance, GlyphProvenance::Buffer { .. }) {
                        break;
                    }
                    scan_col = scan_col.saturating_add(slot_span(scan_idx));
                    scan_idx += 1;
                }
                let mut target_col = scan_col;
                if scan_idx < text_end
                    && let GlyphProvenance::Buffer {
                        charpos: ellipsis_pos,
                    } = text_glyphs[scan_idx].provenance
                {
                    while scan_idx < text_end {
                        let glyph = &text_glyphs[scan_idx];
                        if glyph.padding {
                            scan_idx += 1;
                            continue;
                        }
                        if matches!(
                            glyph.provenance,
                            GlyphProvenance::Buffer { charpos } if charpos == ellipsis_pos
                        ) {
                            target_col = scan_col;
                            scan_col = scan_col.saturating_add(slot_span(scan_idx));
                            scan_idx += 1;
                        } else {
                            break;
                        }
                    }
                }
                ResolvedCursorSlot::RowEnd(target_col)
            }
        } else if row.reversed_p {
            ResolvedCursorSlot::ReversedRowEnd(col_acc)
        } else {
            ResolvedCursorSlot::RowEnd(col_acc)
        })
    }

    /// Whether a row without text of its own left of the window's edge keeps
    /// the cursor at that edge: `row->truncated_on_left_p && pt_old < bpos_min`
    /// (src/xdisp.c, `set_cursor_from_row`).
    ///
    /// At the end of the accessible text the cursor follows the line number.
    /// A row that shows nothing but the truncation mark displays no text for
    /// GNU, which then leaves the cursor on the mark.
    fn hidden_line_clips_point(row: &GlyphRow, point: usize) -> bool {
        let mut shown = row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|glyph| !matches!(glyph.provenance, GlyphProvenance::LineEnd));
        let only_mark =
            shown.all(|glyph| glyph.padding || glyph.provenance == GlyphProvenance::LeftTruncation);
        !row.ends_at_zv || point < row.end_charpos || only_mark
    }

    /// The cell of GNU's `glyph_before` when no text of the row precedes
    /// point: the last of the special glyphs in front of the text, which are
    /// the truncation mark and the line number.
    fn clipped_cursor_col(plan: &RowSlotPlan<'_>, row: &GlyphRow) -> u16 {
        let special = |cell: &neomacs_display_protocol::glyph_matrix::RowSlotCell<'_>| {
            matches!(
                cell.glyph().provenance,
                GlyphProvenance::Mark | GlyphProvenance::LeftTruncation
            )
        };
        let col = |cell: neomacs_display_protocol::glyph_matrix::RowSlotCell<'_>| {
            cell.render_cell().col().get()
        };
        let front = if row.reversed_p {
            let cells: Vec<_> = plan.text_cells().collect();
            let edge = cells.last().copied();
            cells.into_iter().rev().take_while(special).last().or(edge)
        } else {
            plan.text_cells().take_while(special).last()
        };
        front.map_or(plan.text_start_col().get(), col)
    }

    /// Return the exact covering point glyph selected for cursor placement.
    /// Hidden-text/row-end approximations have no covering glyph to substitute.
    pub(crate) fn point_glyph(row: &GlyphRow, point: usize) -> Option<&Glyph> {
        Self::resolve_row_slot(row, point, DisplayWindowId::new(0), RowIndex::new(0))?.glyph(row)
    }

    /// Row-relative top, height and ascent for a cursor that follows the point glyph.
    pub(crate) fn point_glyph_font_box(
        row: &GlyphRow,
        point: usize,
        display_col: u16,
        style: CursorStyle,
    ) -> Option<(f32, f32, f32)> {
        use neomacs_display_protocol::glyph_matrix::GlyphType;

        let slot @ ResolvedCursorSlot::BufferGlyph { col, .. } =
            Self::resolve_row_slot(row, point, DisplayWindowId::new(0), RowIndex::new(0))?
        else {
            return None;
        };
        let glyph = slot.glyph(row)?;
        if col != display_col
            || !matches!(
                glyph.glyph_type,
                GlyphType::Char { .. }
                    | GlyphType::Composite { .. }
                    | GlyphType::AutomaticComposite { .. }
            )
            || glyph.pixel_height <= 0.0
            || glyph.pixel_ascent <= 0.0
        {
            return None;
        }
        // GNU's hollow cursor retains the row's top and a frame-line minimum
        // height on baseline-aligned small text (get_phys_cursor_geometry).
        if style.is_hollow() && glyph.vertical_offset_px == 0.0 {
            return None;
        }
        let height = glyph.pixel_height.max(1.0);
        let ascent = glyph.pixel_ascent.min(height);
        let top = row.ascent_px + glyph.vertical_offset_px - ascent;
        // Synthetic or partially measured slots can lack a complete font box.
        // Keep the row cursor unless the finalized row contains the rectangle.
        (top >= -0.01 && top + height <= row.height_px + 0.01).then_some((
            top.max(0.0),
            height,
            ascent,
        ))
    }

    #[cfg(test)]
    pub(crate) fn resolve(self, context: CursorVisualColumnResolutionContext<'_>) -> Option<u16> {
        if !cursor_window_matches_current(self.window_id, context.current_window_id) {
            return None;
        }
        let row = context.rows?.row(self.row)?;
        let row_index = RowIndex::from_usize(self.row)?;
        let plan = row_slot_plan(row, DisplayWindowId::new(self.window_id), row_index);
        Some(self.requested_slot(&plan, row)?.col())
    }

    /// Resolve both GNU's output-space column and the renderer's materialized
    /// slot from the same finalized row.
    pub(crate) fn resolve_cursor_coordinates(
        self,
        context: CursorVisualColumnResolutionContext<'_>,
    ) -> Option<ResolvedCursorCoordinatePair> {
        if !cursor_window_matches_current(self.window_id, context.current_window_id) {
            return None;
        }
        let row = context.rows?.row(self.row)?;
        let row_index = RowIndex::from_usize(self.row)?;
        let plan = row_slot_plan(row, DisplayWindowId::new(self.window_id), row_index);
        let slot = self.requested_slot(&plan, row)?;
        Self::coordinates_for_slot_with_plan(self.window_id, self.row, slot, &plan)
    }

    /// Reuse one slot identity for coordinates, pen and extent publication.
    fn coordinates_for_slot_with_plan(
        window_id: i64,
        row_number: usize,
        display_slot: ResolvedCursorSlot,
        plan: &RowSlotPlan<'_>,
    ) -> Option<ResolvedCursorCoordinatePair> {
        let left_margin_cols = plan.left_margin_cols().get();
        // `output_col` is the column within `TEXT_AREA` (GNU `it.hpos`), so it
        // excludes `LeftMargin` while keeping `TEXT_AREA` prefixes such as
        // `display-line-numbers` (`maybe_produce_line_number`,
        // `src/xdisp.c:25717-25730`) and `DisplayPointSnapshot::col` aligned.
        let output_col = display_slot.col().saturating_sub(left_margin_cols);
        let row = u32::try_from(row_number).ok()?;
        let anchor = display_slot.anchor(plan)?;
        Some(ResolvedCursorCoordinatePair {
            window_id: DisplayWindowId::new(window_id),
            row,
            output_col: CursorOutputCol::new(output_col),
            display_col: CursorDisplayCol::new(display_slot.col()),
            anchor: Some(anchor),
        })
    }

    /// Resolve the cursor after a post-layout decoration has changed the row's
    /// glyphs.  Unlike ordinary semantic resolution, this also recomputes the
    /// exact measured text-area pen consumed by pixel and terminal backends.
    pub(crate) fn resolve_after_row_decoration(
        self,
        context: CursorVisualColumnResolutionContext<'_>,
        text_bounds: Rect,
        char_width: f32,
        units: neomacs_display_protocol::glyph_matrix::TextGeometryUnits,
    ) -> Option<ResolvedDecoratedCursorPlacement> {
        if !cursor_window_matches_current(self.window_id, context.current_window_id) {
            return None;
        }
        let row = context.rows?.row(self.row)?;
        let row_index = RowIndex::from_usize(self.row)?;
        let plan = row_slot_plan(row, DisplayWindowId::new(self.window_id), row_index);
        let slot = self.requested_slot(&plan, row)?;
        let coordinates =
            Self::coordinates_for_slot_with_plan(self.window_id, self.row, slot, &plan)?;
        let logical_dimensions = slot.glyph(row).and_then(|glyph| {
            measured_logical_cursor_dimensions(glyph.pixel_width, glyph.pixel_height)
        });
        let target_col = coordinates.display_col();
        let left_margin_cols = plan.text_start_col().get();
        if target_col < left_margin_cols {
            return None;
        }

        let geometry = neomacs_display_protocol::glyph_matrix::TextRowGeometry::new_with_units(
            row,
            text_bounds,
            char_width,
            units,
            neomacs_display_protocol::glyph_matrix::TerminalCharWidths::new(
                neovm_core::encoding::char_width,
            ),
        );
        let x = match slot {
            ResolvedCursorSlot::ReversedRowEnd(_) => geometry.x_at_reversed_row_end(),
            ResolvedCursorSlot::BufferGlyph { .. }
            | ResolvedCursorSlot::ReplacementString { .. }
            | ResolvedCursorSlot::HorizontallyClipped(_)
            | ResolvedCursorSlot::FollowingVisibleGlyph(_)
            | ResolvedCursorSlot::RowEnd(_) => {
                geometry.x_at_slot(neomacs_display_protocol::glyph_matrix::TextSlotColumn::new(
                    target_col - left_margin_cols,
                ))?
            }
        };
        Some(ResolvedDecoratedCursorPlacement {
            coordinates,
            x,
            logical_dimensions,
        })
    }
}

impl CapturedCursorPlacement {
    pub(crate) fn from_row_text_position(
        position: DisplayRowTextPosition,
        slot_width: CapturedCursorSlotWidth,
        stretch_like: bool,
    ) -> Self {
        Self {
            x: position.x,
            y: position.y,
            byte_idx: position.byte_idx,
            col: position.col,
            display_row_offset: position.row,
            slot_width,
            stretch_like,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CapturedCursorVisualState {
    pub(crate) face_width: f32,
    pub(crate) face_height: f32,
    pub(crate) face_ascent: f32,
    pub(crate) foreground: Color,
    pub(crate) background: Color,
}

impl CapturedCursorVisualState {
    pub(crate) fn from_active_face_state(active_face_state: &DisplayRowActiveFaceState) -> Self {
        let metrics = active_face_state.metrics();
        Self {
            face_width: metrics.char_width(),
            face_height: metrics.row_height(),
            face_ascent: metrics.ascent(),
            foreground: Color::from_pixel(active_face_state.resolved_face().fg),
            background: active_face_state.background(),
        }
    }

    pub(crate) fn display_box_from_active_face_state(
        active_face_state: &DisplayRowActiveFaceState,
        face_height: f32,
        face_ascent: f32,
    ) -> Self {
        let metrics = active_face_state.metrics();
        Self {
            face_width: metrics.char_width(),
            face_height,
            face_ascent,
            foreground: Color::from_pixel(active_face_state.resolved_face().fg),
            background: active_face_state.background(),
        }
    }
}

impl CapturedCursorInfo {
    pub(crate) fn from_rendered_glyph(
        glyph: &Glyph,
        face: &neomacs_display_protocol::face::Face,
        placement: CapturedCursorPlacement,
    ) -> Self {
        Self::from_visual_state(
            CapturedCursorVisualState {
                face_width: glyph.pixel_width.max(1.0),
                face_height: glyph.pixel_height.max(1.0),
                face_ascent: glyph.pixel_ascent.max(1.0),
                foreground: face.foreground,
                background: face.background,
            },
            placement,
        )
    }

    /// Capture the lightweight insertion position; selected extent is published
    /// separately so hidden cursors do not require a physical cursor snapshot.
    pub(crate) fn logical_cursor_position(
        &self,
        row_metric: RowMetricsSnapshot,
        display_text_row_base: usize,
        text_area_left: f32,
        window_top: f32,
    ) -> WindowCursorPos {
        WindowCursorPos {
            x: (self.x - text_area_left).round() as i64,
            y: (row_metric.pixel_y() - window_top).round() as i64,
            row: display_text_row_base as i64 + self.display_row_offset as i64,
            col: self.col as i64,
        }
    }

    pub(crate) fn resolved_slot_width(
        &self,
        style: CursorStyle,
        text: EmacsTextSlice<'_>,
        params: &WindowParams,
    ) -> f32 {
        if let Some(slot_width) = self.slot_width {
            slot_width.max(1.0)
        } else {
            CursorSlotWidthRequest::from_window_params(
                style,
                text,
                self.byte_idx,
                self.col as i32,
                params,
            )
            .width_px(self.face_w)
            .max(1.0)
        }
    }

    /// Capture visual defaults, not a claim about the selected glyph's extent.
    /// Callers attach an extent only when an emitted source slot measured it.
    pub(crate) fn from_visual_state(
        visual_state: CapturedCursorVisualState,
        placement: CapturedCursorPlacement,
    ) -> Self {
        Self {
            x: placement.x,
            y: placement.y,
            vertical_source: CursorVerticalSource::PointGlyph,
            face_w: visual_state.face_width,
            face_h: visual_state.face_height,
            face_ascent: visual_state.face_ascent,
            fg: visual_state.foreground,
            bg: visual_state.background,
            byte_idx: placement.byte_idx,
            col: placement.col,
            display_row_offset: placement.display_row_offset,
            slot_width: Some(placement.slot_width.resolve(visual_state.face_width)),
            // These are visual defaults, not necessarily the selected glyph's
            // measured height (notably for explicit overlay-string cursors).
            logical_dimensions: None,
            stretch_like: placement.stretch_like,
            slot_state: CursorSlotResolutionState::Unresolved,
            display_replacement_anchor_charpos: None,
        }
    }

    pub(crate) fn from_active_face_state(
        active_face_state: &DisplayRowActiveFaceState,
        placement: CapturedCursorPlacement,
    ) -> Self {
        Self {
            vertical_source: CursorVerticalSource::ActiveFace,
            ..Self::from_visual_state(
                CapturedCursorVisualState::from_active_face_state(active_face_state),
                placement,
            )
        }
    }

    pub(crate) fn display_box_from_active_face_state(
        active_face_state: &DisplayRowActiveFaceState,
        placement: CapturedCursorPlacement,
        face_height: f32,
        face_ascent: f32,
    ) -> Self {
        Self::from_visual_state(
            CapturedCursorVisualState::display_box_from_active_face_state(
                active_face_state,
                face_height,
                face_ascent,
            ),
            placement,
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResolvedCursorGeometry {
    pub(crate) slot_id: DisplaySlotId,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) ascent: f32,
    pub(crate) style: CursorStyle,
    pub(crate) color: Color,
    pub(crate) cursor_fg: Color,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CursorGeometrySource {
    pub(crate) slot_id: DisplaySlotId,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) slot_width: f32,
    pub(crate) face_height: f32,
    pub(crate) face_ascent: f32,
    pub(crate) row_height: f32,
    pub(crate) row_ascent: f32,
    pub(crate) default_line_height: f32,
    pub(crate) stretch_like: bool,
    pub(crate) ends_at_visible_eob: bool,
    pub(crate) glyph_face: CursorGlyphFaceColors,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CursorGeometryContext {
    pub(crate) window_id: i64,
    pub(crate) slot_width: f32,
    pub(crate) default_line_height: f32,
    pub(crate) ends_at_visible_eob: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisualCursorGeometryContext {
    pub(crate) window_id: i64,
    pub(crate) text_area_left: f32,
    pub(crate) window_top: f32,
    pub(crate) glyph_face: CursorGlyphFaceColors,
}

impl CursorGeometrySource {
    pub(crate) fn from_captured_cursor(
        cursor: &CapturedCursorInfo,
        row_metric: RowMetricsSnapshot,
        context: CursorGeometryContext,
    ) -> Self {
        Self {
            slot_id: DisplaySlotId {
                window_id: DisplayWindowId::new(context.window_id),
                row: row_metric.row() as u32,
                col: cursor.col as u16,
            },
            x: cursor.x,
            y: row_metric.pixel_y(),
            slot_width: context.slot_width.max(1.0),
            face_height: match cursor.vertical_source {
                CursorVerticalSource::PointGlyph | CursorVerticalSource::ActiveFace => {
                    cursor.face_h
                }
                CursorVerticalSource::SyntheticNewline => row_metric.height(),
            },
            face_ascent: match cursor.vertical_source {
                CursorVerticalSource::PointGlyph | CursorVerticalSource::ActiveFace => {
                    cursor.face_ascent
                }
                CursorVerticalSource::SyntheticNewline => row_metric.ascent(),
            },
            row_height: row_metric.height(),
            row_ascent: row_metric.ascent(),
            default_line_height: context.default_line_height,
            stretch_like: cursor.stretch_like,
            ends_at_visible_eob: context.ends_at_visible_eob,
            glyph_face: CursorGlyphFaceColors::new(cursor.fg, cursor.bg),
        }
    }

    pub(crate) fn from_display_point(
        point: &DisplayPointSnapshot,
        context: VisualCursorGeometryContext,
    ) -> Self {
        let point_h = (point.height as f32).max(1.0);
        Self {
            slot_id: DisplaySlotId {
                window_id: DisplayWindowId::new(context.window_id),
                row: point.row.max(0) as u32,
                col: point.col.max(0) as u16,
            },
            x: context.text_area_left + point.x as f32,
            y: context.window_top + point.y as f32,
            slot_width: (point.width as f32).max(1.0),
            face_height: point_h,
            face_ascent: point_h,
            row_height: point_h,
            row_ascent: point_h,
            default_line_height: point_h,
            stretch_like: false,
            ends_at_visible_eob: false,
            glyph_face: context.glyph_face,
        }
    }
}

impl ResolvedCursorGeometry {
    pub(crate) fn window_id(&self) -> i64 {
        self.slot_id.window_id.get()
    }
}

impl CursorCaptureState {
    pub(crate) fn new() -> Self {
        Self {
            captured: None,
            deferred_zero_width: None,
            integer_string_overrides: Vec::new(),
            string_fallbacks: Vec::new(),
        }
    }

    pub(crate) fn is_missing(&self) -> bool {
        self.captured.is_none()
    }

    pub(crate) fn has_deferred_zero_width(&self) -> bool {
        self.captured.is_none() && self.deferred_zero_width.is_some()
    }

    pub(crate) fn capture_once(&mut self, info: CapturedCursorInfo) {
        if self.captured.is_none() {
            self.captured = Some(BufferCursorCandidate::exact(info));
            self.deferred_zero_width = None;
        }
    }

    /// Capture a cursor position synthesized for point rather than backed by a
    /// visible glyph (EOB, hidden text, hscroll, or a row break).
    ///
    /// Keeping this distinct from an exact glyph lets GNU's non-integer
    /// display-string cursor marker replace an approximation without replacing
    /// a real point glyph.
    pub(crate) fn capture_approximation_once(&mut self, info: CapturedCursorInfo) {
        if self.captured.is_none() {
            self.captured = Some(BufferCursorCandidate::approximation(info));
            self.deferred_zero_width = None;
        }
    }

    pub(crate) fn defer_zero_width_to_next_glyph(&mut self, fallback: CapturedCursorInfo) {
        if self.captured.is_none() {
            self.deferred_zero_width = Some(fallback);
        }
    }

    /// Discard cursor evidence with the glyph suffix that word wrapping
    /// removes. GNU selects the cursor from the finalized row, after restoring
    /// its wrap iterator (xdisp.c:26379,26830); a captured discarded glyph must
    /// not prevent its continuation-row replacement from capturing point.
    pub(crate) fn rewind_word_wrap(
        &mut self,
        row: usize,
        boundary: crate::display_row::walk_state::WordWrapBreakCandidate,
        point_charpos: i64,
    ) {
        let discarded = |info: &CapturedCursorInfo| {
            info.display_row_offset == row && info.col >= boundary.row_position().col()
        };
        self.integer_string_overrides
            .retain(|info| !discarded(info));
        self.string_fallbacks.retain(|info| !discarded(info));
        if point_charpos < boundary.source_position().charpos() {
            // Point before the source break belongs to the row being closed,
            // even if its empty display vector had followed a now-discarded
            // glyph. Freeze a pending origin at that row's existing fallback.
            if let Some(candidate) = self.captured.as_mut()
                && discarded(&candidate.info)
            {
                // Its source position stays on this row, but its following
                // glyph no longer proves an exact match on the finalized row.
                candidate.kind = BufferCursorCandidateKind::Approximation;
            }
            if self.captured.is_none() {
                self.captured = self
                    .deferred_zero_width
                    .take()
                    .map(BufferCursorCandidate::approximation);
            }
        } else {
            self.captured = self
                .captured
                .filter(|candidate| !discarded(&candidate.info));
            // The rewound source reproduces its own empty display vector and
            // following visible glyph on the continuation row.
            self.deferred_zero_width = None;
        }
    }

    /// Whether the visible glyph at `glyph_charpos` should capture point.
    ///
    /// A zero-width display vector defers point to the next visible glyph,
    /// regardless of that glyph's buffer position.  Keeping that precedence
    /// here prevents each rendering path from growing its own interpretation
    /// of GNU's `glyph_after` cursor approximation.
    pub(crate) fn should_capture_visible_glyph_at(
        &self,
        glyph_charpos: i64,
        point_charpos: i64,
    ) -> bool {
        self.captured.is_none()
            && (self.deferred_zero_width.is_some() || glyph_charpos == point_charpos)
    }

    pub(crate) fn capture_display_string_cursor(&mut self, candidate: EligibleDisplayStringCursor) {
        let EligibleDisplayStringCursor { kind, info } = candidate;
        match kind {
            DisplayStringCursorCandidateKind::IntegerCoverageOverride => {
                if !self
                    .integer_string_overrides
                    .iter()
                    .any(|candidate| candidate.display_row_offset == info.display_row_offset)
                {
                    self.integer_string_overrides.push(info);
                }
            }
            DisplayStringCursorCandidateKind::FallbackAtAttachment => {
                // Keep earlier candidates until the row is finalized: a word
                // wrap can remove the last one and reveal its predecessor.
                self.string_fallbacks.push(info);
            }
        }
    }

    pub(crate) fn update_for_main_char(&mut self, byte_idx: usize, advance: f32) {
        let Some(cursor) = self.captured.as_mut().map(|candidate| &mut candidate.info) else {
            return;
        };
        if cursor.byte_idx != byte_idx {
            return;
        }
        cursor.slot_width = Some(advance.max(1.0));
    }

    #[cfg(test)]
    pub(crate) fn as_ref(&self) -> Option<&CapturedCursorInfo> {
        self.captured.as_ref().map(|candidate| &candidate.info)
    }

    /// Point-proven numeric candidates from this exclusive row walk. The
    /// kind distinguishes an explicit display-string cursor property from
    /// the buffer insertion approximation; it is not shared between mutators.
    #[inline]
    pub(crate) fn eob_row_candidates(
        &self,
    ) -> impl Iterator<Item = (usize, EobCursorCandidateKind)> + '_ {
        self.captured
            .iter()
            .map(|candidate| {
                (
                    candidate.info.display_row_offset,
                    EobCursorCandidateKind::BufferPosition,
                )
            })
            .chain(
                self.integer_string_overrides
                    .iter()
                    .chain(&self.string_fallbacks)
                    .map(|candidate| {
                        (
                            candidate.display_row_offset,
                            EobCursorCandidateKind::ExplicitStringProperty,
                        )
                    }),
            )
    }

    pub(crate) fn captured(&self) -> Option<CapturedCursorInfo> {
        let buffer_candidate = self.captured.or_else(|| {
            self.deferred_zero_width
                .map(BufferCursorCandidate::approximation)
        });

        let point_row = buffer_candidate.map(|candidate| candidate.info.display_row_offset)?;
        let integer_override = self
            .integer_string_overrides
            .iter()
            .find(|candidate| candidate.display_row_offset == point_row);
        if let Some(integer_override) = integer_override {
            return Some(*integer_override);
        }

        let fallback = match buffer_candidate {
            Some(BufferCursorCandidate {
                info,
                kind: BufferCursorCandidateKind::Approximation,
            }) => self
                .string_fallbacks
                .iter()
                .rev()
                .find(|candidate| candidate.display_row_offset == info.display_row_offset),
            Some(BufferCursorCandidate {
                kind: BufferCursorCandidateKind::ExactVisibleGlyph,
                ..
            }) => None,
            None => unreachable!("point row proof above requires a buffer cursor candidate"),
        };
        if let Some(fallback) = fallback {
            return Some(*fallback);
        }

        buffer_candidate.map(|candidate| candidate.info)
    }
}

pub(crate) fn capture_cursor_info(target: &mut CursorCaptureState, info: CapturedCursorInfo) {
    target.capture_once(info);
}

pub(crate) fn capture_cursor_approximation(
    target: &mut CursorCaptureState,
    info: CapturedCursorInfo,
) {
    target.capture_approximation_once(info);
}

pub(crate) fn update_cursor_info_for_main_char(
    target: &mut CursorCaptureState,
    byte_idx: usize,
    advance: f32,
) {
    target.update_for_main_char(byte_idx, advance);
}

pub(crate) fn display_property_replacement_cursor_info(
    policy: DisplayPropertyReplacementCursorPolicy,
    active_face_state: &DisplayRowActiveFaceState,
    position: DisplayRowTextPosition,
    preceding_charpos: Option<i64>,
) -> CapturedCursorInfo {
    let mut info = match policy {
        DisplayPropertyReplacementCursorPolicy::TextSlot {
            width_px,
            stretch_like,
        } => CapturedCursorInfo::from_active_face_state(
            active_face_state,
            CapturedCursorPlacement::from_row_text_position(
                position,
                CapturedCursorSlotWidth::Explicit(width_px),
                stretch_like,
            ),
        ),
        DisplayPropertyReplacementCursorPolicy::DisplayBox {
            width_px,
            cursor_face_height_px,
            cursor_face_ascent_px,
        } => CapturedCursorInfo::display_box_from_active_face_state(
            active_face_state,
            CapturedCursorPlacement::from_row_text_position(
                position,
                CapturedCursorSlotWidth::Explicit(width_px),
                false,
            ),
            cursor_face_height_px,
            cursor_face_ascent_px,
        ),
        DisplayPropertyReplacementCursorPolicy::FaceChar => {
            CapturedCursorInfo::from_active_face_state(
                active_face_state,
                CapturedCursorPlacement::from_row_text_position(
                    position,
                    CapturedCursorSlotWidth::FaceChar,
                    false,
                ),
            )
        }
    };
    info.display_replacement_anchor_charpos = preceding_charpos;
    info
}

pub(crate) fn row_metrics_for_cursor(
    row_metrics: &[RowMetricsSnapshot],
    cursor_row: usize,
    current_row_fallback: RowMetricsSnapshot,
) -> RowMetricsSnapshot {
    row_metrics
        .iter()
        .find(|metric| metric.row() == cursor_row)
        .copied()
        .unwrap_or(current_row_fallback)
}

#[inline]
pub(crate) fn cursor_style_for_window(params: &WindowParams) -> Option<CursorStyle> {
    use neomacs_display_protocol::frame_glyphs::CursorKind;

    if params.cursor_kind == CursorKind::NoCursor {
        return None;
    }

    CursorStyle::from_kind(params.cursor_kind, params.cursor_bar_width)
}

pub(crate) fn cursor_style_for_visual(spec: &VisualCursorSpec) -> Option<CursorStyle> {
    use neomacs_display_protocol::frame_glyphs::CursorKind;

    if spec.cursor_kind == CursorKind::NoCursor {
        return None;
    }

    CursorStyle::from_kind(spec.cursor_kind, spec.cursor_bar_width)
}

pub(crate) fn resolve_cursor_vertical_metrics(
    cursor_y: f32,
    face_h: f32,
    face_ascent: f32,
    row_height: f32,
    row_ascent: f32,
    default_line_height: f32,
    ends_at_visible_eob: bool,
) -> (f32, f32, f32) {
    let row_height = row_height.max(1.0);
    let glyph_ascent = face_ascent.max(0.0).min(face_h.max(1.0));
    let glyph_descent = (face_h - glyph_ascent).max(0.0);
    let mut y = cursor_y;
    let mut ascent = row_ascent.max(0.0).min(row_height);

    if !ends_at_visible_eob && ascent < glyph_ascent {
        y -= glyph_ascent - ascent;
        ascent = glyph_ascent.min(row_height);
    }

    let minimum_height = default_line_height.max(1.0).min(row_height);
    let height = (ascent + glyph_descent).max(minimum_height).min(row_height);
    (y, height, ascent.min(height))
}

/// GNU caps non-stretching box/hbar cursors at one column, without
/// enlarging a narrower glyph; a vertical bar keeps its explicit ink width
/// up to its glyph's width.
pub(crate) fn resolve_cursor_width(
    style: CursorStyle,
    slot_width: f32,
    stretch_like: bool,
    x_stretch_cursor: bool,
    fallback_char_width: f32,
) -> f32 {
    let actual = match style {
        // GNU `x_draw_bar_cursor`: `width = min (cursor_glyph->pixel_width,
        // width)` becomes `w->phys_cursor_width` (src/xterm.c, BAR branch).
        CursorStyle::Bar(width) => CursorStyle::bar_paint_width(width, slot_width),
        CursorStyle::Hbar(_) | CursorStyle::FilledBox | CursorStyle::Hollow => slot_width.max(1.0),
    };
    if stretch_like && !x_stretch_cursor && !matches!(style, CursorStyle::Bar(_)) {
        actual.min(DisplayRowCharWidthPolicy::new(fallback_char_width).fallback())
    } else {
        actual
    }
}

/// Combine the selected slot's canonical width and vertical metrics with cursor
/// paint, without letting stretch policy change explicit vertical-bar geometry.
pub(crate) fn resolve_cursor_geometry(
    style: CursorStyle,
    source: CursorGeometrySource,
    x_stretch_cursor: bool,
    fallback_char_width: f32,
    color: Color,
    frame_cursor_foreground: Color,
) -> ResolvedCursorGeometry {
    let width = resolve_cursor_width(
        style,
        source.slot_width,
        source.stretch_like,
        x_stretch_cursor,
        fallback_char_width,
    );
    let (y, height, ascent) = resolve_cursor_vertical_metrics(
        source.y,
        source.face_height,
        source.face_ascent,
        source.row_height,
        source.row_ascent,
        source.default_line_height,
        source.ends_at_visible_eob,
    );

    let paint =
        ResolvedBoxCursorPaint::resolve_gnu(color, source.glyph_face, frame_cursor_foreground);

    ResolvedCursorGeometry {
        slot_id: source.slot_id,
        x: source.x,
        y,
        width,
        height,
        ascent,
        style,
        color: paint.background,
        cursor_fg: paint.glyph_foreground,
    }
}

pub(crate) fn visual_cursor_source_from_point(
    point: &DisplayPointSnapshot,
    window_id: i64,
    text_area_left: f32,
    window_top: f32,
    glyph_face: CursorGlyphFaceColors,
) -> CursorGeometrySource {
    CursorGeometrySource::from_display_point(
        point,
        VisualCursorGeometryContext {
            window_id,
            text_area_left,
            window_top,
            glyph_face,
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapturedTextWindowCursorPublishOutcome {
    NoWindowCursor,
    Clipped,
    Published,
}

#[derive(Clone, Copy)]
pub(crate) struct CapturedTextWindowCursorPublishContext<'a> {
    params: &'a WindowParams,
    text: EmacsTextSlice<'a>,
    display_text_row_base: usize,
    text_area_left: f32,
    window_top: f32,
    text_y: f32,
    text_height: f32,
    char_w: f32,
    char_h: f32,
    point_charpos: i64,
    ends_at_visible_eob: bool,
}

impl<'a> CapturedTextWindowCursorPublishContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        params: &'a WindowParams,
        text: EmacsTextSlice<'a>,
        display_text_row_base: usize,
        text_area_left: f32,
        window_top: f32,
        text_y: f32,
        text_height: f32,
        char_w: f32,
        char_h: f32,
        point_charpos: i64,
        ends_at_visible_eob: bool,
    ) -> Self {
        Self {
            params,
            text,
            display_text_row_base,
            text_area_left,
            window_top,
            text_y,
            text_height,
            char_w,
            char_h,
            point_charpos,
            ends_at_visible_eob,
        }
    }

    /// Publish logical anchors even when painting is disabled, then materialize
    /// the same selected slot's physical geometry and face when a cursor is shown.
    pub(crate) fn publish_captured_cursor(
        self,
        mut cursor: CapturedCursorInfo,
        row_metrics: &[RowMetricsSnapshot],
        fallback_row_metric: RowMetricsSnapshot,
        mut output: TextWindowOutputTarget<'_>,
        output_emitter: &mut WindowOutputEmitter,
    ) -> CapturedTextWindowCursorPublishOutcome {
        let row_metric = row_metrics_for_cursor(
            row_metrics,
            self.display_text_row_base + cursor.display_row_offset,
            fallback_row_metric,
        );

        // GNU uses the point glyph's actual descent, including a fallback
        // font's metrics, rather than the primary face captured before shaping.
        // Explicit image/stretch captures and synthetic newlines keep their
        // own contracts; unmeasured glyphs retain the fresh active-face fallback.
        if cursor.vertical_source == CursorVerticalSource::ActiveFace {
            let builder = output.builder();
            if let Some(row) = builder.current_window_row(row_metric.row()) {
                if let Some(glyph) = CursorVisualColumnResolutionRequest::point_glyph(
                    row,
                    self.point_charpos.max(0) as usize,
                )
                .filter(|glyph| glyph.pixel_height > 0.0)
                {
                    cursor.face_h = glyph.pixel_height;
                    cursor.face_ascent = glyph.pixel_ascent;
                    let stretch = matches!(
                        glyph.glyph_type,
                        neomacs_display_protocol::glyph_matrix::GlyphType::Stretch { .. }
                    );
                    if stretch || matches!(glyph.provenance, GlyphProvenance::Str { .. }) {
                        // Replacement/stretch width can differ from the buffer
                        // face captured before its display property was rendered.
                        cursor.stretch_like = stretch;
                        cursor.slot_width = Some(glyph.pixel_width);
                        if let Some(face) = builder.output_face(glyph.face_id) {
                            cursor.fg = face.foreground;
                            cursor.bg = face.background;
                        }
                    }
                }
            }
        }

        // For a cursor at a `display`-property replacement slot, derive its
        // integer grid x from the already-rounded display point of the glyph
        // immediately before the slot (`x + width`, both text-area-relative)
        // rather than re-rounding the accumulated sub-pixel slot start. GNU's
        // `set_cursor_from_row` reads the glyph's accumulated integer x from the
        // glyph matrix, so the caret aligns to the glyph edge by construction;
        // `round(x) + round(w)` (the glyph point) and `round(x + w)` (the raw
        // slot start) otherwise disagree by ±1px for ~27% of font sizes. Only the
        // integer snapshot/logical position is affected — the GUI renderer keeps
        // drawing the caret at the sub-pixel `resolved_cursor.x`.
        let cursor_display_row =
            self.display_text_row_base as i64 + cursor.display_row_offset as i64;
        let grid_x_override = cursor
            .display_replacement_anchor_charpos
            .and_then(|anchor| {
                output_emitter.last_point_right_edge_for_lisp_buffer_pos_on_row(
                    cursor_display_row,
                    layout_i64_char_pos_to_lisp_char_pos(anchor),
                )
            });

        let mut logical_cursor = cursor.logical_cursor_position(
            row_metric,
            self.display_text_row_base,
            self.text_area_left,
            self.window_top,
        );
        // Logical anchors and physical publication must accept the same
        // integer override only when bidi did not move the selected slot.
        let (finalized_x, finalized_col, logical_dimensions) =
            if cursor.slot_state != CursorSlotResolutionState::Resolved {
                output
                    .builder()
                    .resolve_finalized_cursor_placement(
                        CursorVisualColumnResolutionRequest::new(
                            self.params.window_id,
                            row_metric.row(),
                            self.point_charpos.max(0) as usize,
                        )
                        .with_slot_state(cursor.slot_state),
                        self.char_w,
                    )
                    .map_or(
                        (cursor.x, logical_cursor.col, cursor.logical_dimensions),
                        |placement| {
                            (
                                placement.x(),
                                i64::from(placement.coordinates().output_col()),
                                placement.logical_dimensions(),
                            )
                        },
                    )
            } else {
                (cursor.x, logical_cursor.col, cursor.logical_dimensions)
            };
        logical_cursor.col = finalized_col;
        logical_cursor.x = crate::window_output::cursor_snapshot_x(
            cursor.x,
            finalized_x,
            self.text_area_left,
            grid_x_override,
        );
        output_emitter.set_logical_cursor(logical_cursor, logical_dimensions);

        let Some(style) = cursor_style_for_window(self.params) else {
            return CapturedTextWindowCursorPublishOutcome::NoWindowCursor;
        };
        let source = CursorGeometrySource::from_captured_cursor(
            &cursor,
            row_metric,
            CursorGeometryContext {
                window_id: self.params.window_id,
                slot_width: cursor.resolved_slot_width(style, self.text, self.params),
                default_line_height: self.char_h,
                ends_at_visible_eob: self.ends_at_visible_eob,
            },
        );
        let resolved_cursor = resolve_cursor_geometry(
            style,
            source,
            self.params.x_stretch_cursor,
            self.char_w,
            Color::from_pixel(self.params.cursor_color),
            Color::from_pixel(self.params.cursor_foreground),
        );
        if is_cursor_vertically_clipped(
            row_metric.pixel_y(),
            row_metric.height(),
            self.text_y,
            self.text_height,
        ) {
            return CapturedTextWindowCursorPublishOutcome::Clipped;
        }

        publish_text_window_cursor(
            output,
            output_emitter,
            TextWindowCursor {
                role: TextWindowCursorRole::from_window_role(self.params.cursor_role),
                window_id: resolved_cursor.window_id(),
                charpos: self.point_charpos.max(0) as usize,
                slots: TextWindowCursorSlots::from_capture(
                    resolved_cursor.slot_id,
                    cursor.slot_state,
                    self.char_w,
                ),
                x: resolved_cursor.x,
                y: resolved_cursor.y,
                width: resolved_cursor.width,
                height: resolved_cursor.height,
                ascent: resolved_cursor.ascent,
                style: resolved_cursor.style,
                color: resolved_cursor.color,
                cursor_fg: resolved_cursor.cursor_fg,
                text_area_left: self.text_area_left,
                window_top: self.window_top,
                grid_x_override,
            },
            if self.params.cursor_follow_glyph
                && cursor.slot_state == CursorSlotResolutionState::Unresolved
            {
                crate::window_output::TextWindowCursorGeometry::Glyph
            } else {
                crate::window_output::TextWindowCursorGeometry::Row
            },
        );

        if self.ends_at_visible_eob {
            tracing::debug!(
                "layout_window_rust: emitting EOB cursor at x={:.1} y={:.1} w={:.1} h={:.1}",
                resolved_cursor.x,
                resolved_cursor.y,
                resolved_cursor.width,
                resolved_cursor.height
            );
        }

        CapturedTextWindowCursorPublishOutcome::Published
    }
}

/// Whether a cursor row falls completely outside the visible text area
/// `[text_y, text_y + text_height)`.
///
/// Mirrors GNU `set_cursor_from_row` (`src/xdisp.c:35208`,
/// `MATRIX_ROW_BOTTOM_Y (row) > 0 && row->y < WINDOW_BOX_TEXT_HEIGHT (w)`):
/// a cursor is published whenever its row vertically overlaps the text area
/// (including mixed-height tall rows where the glyph under point is shorter
/// than the row, and top-vscrolled rows where `row_y < text_y` while the row
/// extends into the text area). Actual painting is clipped to `text_body` at
/// the renderer (`x_clip_to_row`).
#[inline]
fn is_cursor_vertically_clipped(y: f32, height: f32, text_y: f32, text_height: f32) -> bool {
    let text_bottom = text_y + text_height;
    y + height <= text_y || y >= text_bottom
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VisualTextWindowCursorPublishSummary {
    pub(crate) requested: usize,
    pub(crate) no_cursor: usize,
    pub(crate) missing_point: usize,
    pub(crate) clipped: usize,
    pub(crate) published: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct VisualTextWindowCursorPublishContext<'a> {
    params: &'a WindowParams,
    text_area_left: f32,
    window_top: f32,
    text_y: f32,
    text_height: f32,
    char_w: f32,
}

impl<'a> VisualTextWindowCursorPublishContext<'a> {
    pub(crate) fn new(
        params: &'a WindowParams,
        text_area_left: f32,
        window_top: f32,
        text_y: f32,
        text_height: f32,
        char_w: f32,
    ) -> Self {
        Self {
            params,
            text_area_left,
            window_top,
            text_y,
            text_height,
            char_w,
        }
    }

    pub(crate) fn publish_visual_cursors(
        self,
        mut output: TextWindowOutputTarget<'_>,
        output_emitter: &WindowOutputEmitter,
    ) -> VisualTextWindowCursorPublishSummary {
        let mut summary = VisualTextWindowCursorPublishSummary::default();

        for spec in &self.params.visual_cursors {
            summary.requested += 1;
            let Some(style) = cursor_style_for_visual(spec) else {
                summary.no_cursor += 1;
                continue;
            };
            let Some(point) = output_emitter
                .point_for_lisp_buffer_pos(layout_i64_char_pos_to_lisp_char_pos(spec.charpos))
            else {
                summary.missing_point += 1;
                continue;
            };
            let source = visual_cursor_source_from_point(
                &point,
                spec.id as i64,
                self.text_area_left,
                self.window_top,
                CursorGlyphFaceColors::new(
                    Color::from_pixel(self.params.default_fg),
                    Color::from_pixel(self.params.default_bg),
                ),
            );
            let resolved_cursor = resolve_cursor_geometry(
                style,
                source,
                self.params.x_stretch_cursor,
                self.char_w,
                Color::from_pixel(spec.color),
                Color::from_pixel(self.params.cursor_foreground),
            );
            if is_cursor_vertically_clipped(
                resolved_cursor.y,
                resolved_cursor.height,
                self.text_y,
                self.text_height,
            ) {
                summary.clipped += 1;
                continue;
            }
            publish_text_window_decorative_cursor(
                output.reborrow(),
                TextWindowDecorativeCursor {
                    window_id: resolved_cursor.window_id(),
                    clip_window_id: Some(DisplayWindowId::new(self.params.window_id)),
                    slot_id: resolved_cursor.slot_id,
                    x: resolved_cursor.x,
                    y: resolved_cursor.y,
                    width: resolved_cursor.width,
                    height: resolved_cursor.height,
                    style: resolved_cursor.style,
                    color: resolved_cursor.color,
                    cursor_fg: resolved_cursor.cursor_fg,
                    effects: spec
                        .effects
                        .as_ref()
                        .map(|effects| effects.as_ref().clone()),
                },
            );
            summary.published += 1;
        }

        summary
    }
}

#[inline]
pub(crate) fn next_tab_stop_col(current_col: usize, tab_width: i32) -> usize {
    let tab_w = tab_width.max(1) as usize;
    ((current_col / tab_w) + 1) * tab_w
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CursorSlotWidthPolicy {
    ExplicitPixels(f32),
    GlyphColumns(usize),
    TabClamp { frame_char_width: f32 },
}

pub(crate) struct CursorSlotWidthRequest<'a> {
    style: CursorStyle,
    text: EmacsTextSlice<'a>,
    byte_idx: usize,
    col: i32,
    tab_width: i32,
    x_stretch_cursor: bool,
    frame_char_width: f32,
}

impl<'a> CursorSlotWidthRequest<'a> {
    pub(crate) fn from_window_params(
        style: CursorStyle,
        text: EmacsTextSlice<'a>,
        byte_idx: usize,
        col: i32,
        params: &'a WindowParams,
    ) -> Self {
        Self {
            style,
            text,
            byte_idx,
            col,
            tab_width: params.tab_width,
            x_stretch_cursor: params.x_stretch_cursor,
            frame_char_width: params.char_width,
        }
    }

    pub(crate) fn point_columns(&self) -> usize {
        let Some((character, _)) = self.text.decode_at(self.byte_idx) else {
            return 1;
        };
        let Some(ch) = character.as_rust_char() else {
            // Eight-bit raw byte or non-Unicode Emacs char renders as octal
            // (`\NNN`); the cursor sits on the first glyph cell (`\`), width 1.
            return 1;
        };
        match ch {
            '\t' => {
                let col_usize = self.col.max(0) as usize;
                let next_tab = next_tab_stop_col(col_usize, self.tab_width).max(col_usize + 1);
                next_tab - col_usize
            }
            '\n' | '\r' => 1,
            _ if is_cluster_extender(ch) => 0,
            _ if is_wide_char(ch) => 2,
            _ => 1,
        }
    }

    pub(crate) fn width_policy(&self) -> CursorSlotWidthPolicy {
        match self.style {
            CursorStyle::Bar(width) => CursorSlotWidthPolicy::ExplicitPixels(width),
            CursorStyle::Hbar(_) => CursorSlotWidthPolicy::GlyphColumns(self.point_columns()),
            CursorStyle::FilledBox | CursorStyle::Hollow => {
                if !self.x_stretch_cursor
                    && self
                        .text
                        .decode_at(self.byte_idx)
                        .is_some_and(|(character, _)| character.as_rust_char() == Some('\t'))
                {
                    return CursorSlotWidthPolicy::TabClamp {
                        frame_char_width: self.frame_char_width,
                    };
                }
                CursorSlotWidthPolicy::GlyphColumns(self.point_columns())
            }
        }
    }

    pub(crate) fn width_px(&self, face_char_w: f32) -> f32 {
        self.width_policy().width_px(face_char_w)
    }
}

impl CursorSlotWidthPolicy {
    pub(crate) fn width_px(self, face_char_w: f32) -> f32 {
        match self {
            Self::ExplicitPixels(width) => width,
            Self::GlyphColumns(columns) => columns as f32 * face_char_w,
            Self::TabClamp { frame_char_width } => frame_char_width.max(1.0),
        }
    }
}
