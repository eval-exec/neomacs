//! Canonical slot, role, and cursor-anchor projection for one layout row.
//!
//! The grid row is the semantic source of truth: it carries full
//! [`GlyphProvenance`]. Materialization, cursor resolution, pointer projection,
//! and TTY cell emission all need the same derived facts:
//!
//! - each non-padding glyph's stable render-cell identity and slot span;
//! - the closed semantic role that separates source content from redisplay
//!   decoration (GNU's nil-object, charpos <= 0 line-end suffix);
//! - whether a cell is a cursor anchor.
//!
//! [`RowSlotPlan`] derives those facts on demand and is shared by those
//! consumers instead of each re-summing and reclassifying independently.
//! Render-cell identity ([`RenderCellId`]) stays distinct from content identity
//! ([`ContentCellId`]); only the plan can mint a `ContentCellId`, and only for a
//! glyph whose [`GlyphRole`] is content.

use std::num::NonZeroU16;

use super::{Glyph, GlyphArea, GlyphProvenance, GlyphRow};
use crate::frame_glyphs::DisplaySlotId;
use crate::frame_glyphs::{ContentRole, CursorStyle, DecorationKind, GlyphRole};
use crate::types::{DisplayWindowId, Rect};

/// Zero-based visual row index within a materialized window matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
#[repr(transparent)]
pub struct RowIndex(u32);

impl RowIndex {
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub fn from_usize(index: usize) -> Option<Self> {
        u32::try_from(index).ok().map(Self)
    }
}

/// Visual column within a row's materialized slot grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
#[repr(transparent)]
pub struct VisualCol(u16);

impl VisualCol {
    pub const fn new(col: u16) -> Self {
        Self(col)
    }

    pub const fn get(self) -> u16 {
        self.0
    }

    pub const fn saturating_add(self, span: NonZeroU16) -> Self {
        Self(self.0.saturating_add(span.get()))
    }

    pub const fn saturating_sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

/// Stable identity of any painted render primitive cell in a frame.
///
/// This is the render/pointer/damage identity. Decoration glyphs receive one so
/// they remain paintable and hit-testable, but a render cell is not by itself
/// a cursor/content anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderCellId {
    window_id: DisplayWindowId,
    row: RowIndex,
    col: VisualCol,
}

impl RenderCellId {
    pub const fn new(window_id: DisplayWindowId, row: RowIndex, col: VisualCol) -> Self {
        Self {
            window_id,
            row,
            col,
        }
    }

    pub const fn from_slot_id(slot: DisplaySlotId) -> Self {
        Self {
            window_id: slot.window_id,
            row: RowIndex::new(slot.row),
            col: VisualCol::new(slot.col),
        }
    }

    pub const fn to_slot_id(self) -> DisplaySlotId {
        DisplaySlotId {
            window_id: self.window_id,
            row: self.row.get(),
            col: self.col.get(),
        }
    }

    pub const fn window_id(self) -> DisplayWindowId {
        self.window_id
    }

    pub const fn row(self) -> RowIndex {
        self.row
    }

    pub const fn col(self) -> VisualCol {
        self.col
    }
}

/// Proof-bearing identity of a source/content cell that may anchor a cursor.
///
/// Its field is private and there is no public constructor: only
/// [`RowSlotPlan`], after checking the glyph's [`GlyphRole`] is content, can
/// create one. A decoration `RenderCellId` therefore cannot be coerced into a
/// `ContentCellId`; the conversion is a checked plan lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentCellId {
    render: RenderCellId,
}

impl ContentCellId {
    const fn from_verified_cell(render: RenderCellId) -> Self {
        Self { render }
    }

    pub const fn render_cell(self) -> RenderCellId {
        self.render
    }

    pub const fn slot_id(self) -> DisplaySlotId {
        self.render.to_slot_id()
    }

    pub const fn row(self) -> RowIndex {
        self.render.row()
    }

    pub const fn col(self) -> VisualCol {
        self.render.col()
    }
}

/// Cursor-visible column inside TEXT_AREA, excluding structural margins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct CursorOutputCol(u16);

impl CursorOutputCol {
    pub const fn new(col: u16) -> Self {
        Self(col)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

/// Renderer-facing column in the fully materialized glyph row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct CursorDisplayCol(u16);

impl CursorDisplayCol {
    pub const fn new(col: u16) -> Self {
        Self(col)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CursorAnchorKind {
    Content(ContentCellId),
    Boundary,
    HorizontallyClipped,
}

/// A layout-resolved content anchor: either a source/content cell or an
/// explicit row boundary. Invalid construction is prevented by the private
/// field; create anchors through [`RowSlotPlan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CursorAnchor {
    window_id: DisplayWindowId,
    kind: CursorAnchorKind,
    row: RowIndex,
    col: VisualCol,
}

impl CursorAnchor {
    pub const fn window_id(self) -> DisplayWindowId {
        self.window_id
    }

    pub const fn row(self) -> RowIndex {
        self.row
    }

    pub const fn col(self) -> VisualCol {
        self.col
    }

    pub const fn content_cell(self) -> Option<ContentCellId> {
        match self.kind {
            CursorAnchorKind::Content(cell) => Some(cell),
            CursorAnchorKind::Boundary | CursorAnchorKind::HorizontallyClipped => None,
        }
    }

    pub const fn render_cell(self) -> Option<RenderCellId> {
        match self.kind {
            CursorAnchorKind::Content(cell) => Some(cell.render_cell()),
            CursorAnchorKind::Boundary | CursorAnchorKind::HorizontallyClipped => None,
        }
    }

    pub const fn is_boundary(self) -> bool {
        matches!(self.kind, CursorAnchorKind::Boundary)
    }

    pub const fn is_horizontally_clipped(self) -> bool {
        matches!(self.kind, CursorAnchorKind::HorizontallyClipped)
    }
}

/// Layout-owned, validated cursor geometry and anchor.
///
/// Fields are private and construction goes through
/// [`RowSlotPlan::place_cursor`], which checks that the anchor belongs to the
/// same row and that a content anchor really names a content cell. Renderers
/// consume the resolved rectangle and anchor; they must not rediscover cursor
/// semantics from glyph geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct CursorPlacement {
    window_id: DisplayWindowId,
    row: RowIndex,
    charpos: usize,
    output_col: CursorOutputCol,
    display_col: CursorDisplayCol,
    anchor: CursorAnchor,
    style: CursorStyle,
    rect: Rect,
    ascent: f32,
}

impl CursorPlacement {
    pub const fn window_id(&self) -> DisplayWindowId {
        self.window_id
    }

    pub const fn row(&self) -> RowIndex {
        self.row
    }

    pub const fn charpos(&self) -> usize {
        self.charpos
    }

    pub const fn output_col(&self) -> CursorOutputCol {
        self.output_col
    }

    pub const fn display_col(&self) -> CursorDisplayCol {
        self.display_col
    }

    pub const fn anchor(&self) -> CursorAnchor {
        self.anchor
    }

    pub const fn rect(&self) -> Rect {
        self.rect
    }

    pub const fn ascent(&self) -> f32 {
        self.ascent
    }

    pub const fn style(&self) -> CursorStyle {
        self.style
    }

    pub const fn content_cell(&self) -> Option<ContentCellId> {
        self.anchor.content_cell()
    }

    /// Replace the resolved pixel rectangle after a runtime frame transform
    /// (extra spacing, cursor animation) moved the cursor and its glyphs.
    ///
    /// Anchor, columns, and row identity stay validated; only finite positive
    /// geometry is accepted.
    pub(crate) fn relocate(&mut self, rect: Rect, style: CursorStyle) -> bool {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return false;
        }
        self.rect = rect;
        self.style = style;
        true
    }
}

/// Fallible construction/validation errors for a row slot plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowPlanError {
    /// The row's slot spans exceed the `u16` render-cell column space.
    ColumnOverflow {
        row: RowIndex,
        col: VisualCol,
        span: NonZeroU16,
    },
}

impl std::fmt::Display for RowPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ColumnOverflow { row, col, span } => write!(
                f,
                "row {} column {} + span {} overflows the materialized slot grid",
                row.get(),
                col.get(),
                span.get()
            ),
        }
    }
}

impl std::error::Error for RowPlanError {}

/// One non-padding glyph in a row's canonical materialized slot order.
#[derive(Clone, Copy, Debug)]
pub struct RowSlotCell<'row> {
    area: GlyphArea,
    glyph_index: usize,
    glyph: &'row Glyph,
    render: RenderCellId,
    span: NonZeroU16,
    role: GlyphRole,
}

impl<'row> RowSlotCell<'row> {
    pub const fn area(self) -> GlyphArea {
        self.area
    }

    /// Index in `row.glyphs[area]`; padding entries are skipped but retain
    /// their original index so resolved text-glyph indices stay exact.
    pub const fn glyph_index(self) -> usize {
        self.glyph_index
    }

    pub const fn glyph(self) -> &'row Glyph {
        self.glyph
    }

    pub const fn render_cell(self) -> RenderCellId {
        self.render
    }

    pub const fn slot_id(self) -> DisplaySlotId {
        self.render.to_slot_id()
    }

    pub const fn span(self) -> NonZeroU16 {
        self.span
    }

    pub const fn role(self) -> GlyphRole {
        self.role
    }

    pub const fn is_cursor_anchor(self) -> bool {
        self.role.is_cursor_anchor()
    }
}

/// Iterator over a row's non-padding glyph slots in materialization order.
pub struct RowSlotCells<'row> {
    row: &'row GlyphRow,
    window_id: DisplayWindowId,
    row_index: RowIndex,
    area_index: usize,
    glyph_index: usize,
    col: u16,
    exhausted: bool,
    skip_remaining_in_area: Option<GlyphArea>,
}

impl<'row> Iterator for RowSlotCells<'row> {
    type Item = RowSlotCell<'row>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.exhausted {
            return None;
        }
        while self.area_index < GlyphArea::ALL.len() {
            let area = GlyphArea::ALL[self.area_index];
            let glyphs = &self.row.glyphs[area.index()];
            if self.glyph_index >= glyphs.len() {
                self.area_index += 1;
                self.glyph_index = 0;
                if self.skip_remaining_in_area == Some(area) {
                    self.skip_remaining_in_area = None;
                }
                continue;
            }
            if self.skip_remaining_in_area == Some(area) {
                self.area_index += 1;
                self.glyph_index = 0;
                self.skip_remaining_in_area = None;
                continue;
            }
            let glyph_index = self.glyph_index;
            self.glyph_index += 1;
            let glyph = &glyphs[glyph_index];
            if glyph.padding {
                continue;
            }
            let span = non_zero_span(glyph);
            let col = VisualCol::new(self.col);
            // Emit one cell at the last representable column, then stop so an
            // overflowed row never reuses a RenderCellId/DisplaySlotId. When a
            // span overflows from an earlier column, the cell itself keeps
            // that unique start column; later areas may still use u16::MAX.
            match self.col.checked_add(span.get()) {
                Some(next) => self.col = next,
                None => {
                    if self.col == u16::MAX {
                        self.exhausted = true;
                    } else {
                        self.col = u16::MAX;
                        self.skip_remaining_in_area = Some(area);
                    }
                }
            }
            let role = if area == GlyphArea::RightMargin {
                GlyphRole::Decoration(DecorationKind::RightMarginGlyph)
            } else {
                glyph.provenance.materialized_role()
            };
            return Some(RowSlotCell {
                area,
                glyph_index,
                glyph,
                render: RenderCellId::new(self.window_id, self.row_index, col),
                span,
                role,
            });
        }
        None
    }
}

fn non_zero_span(glyph: &Glyph) -> NonZeroU16 {
    match NonZeroU16::new(glyph.materialized_slot_span().max(1)) {
        Some(span) => span,
        // `max(1)` guarantees success; keep the fallback total without `unwrap`.
        None => NonZeroU16::MIN,
    }
}

/// Canonical slot/role/anchor projection of one [`GlyphRow`].
#[derive(Clone, Copy, Debug)]
pub struct RowSlotPlan<'row> {
    row: &'row GlyphRow,
    window_id: DisplayWindowId,
    row_index: RowIndex,
    left_margin_cols: VisualCol,
    text_start_col: VisualCol,
    end_col: VisualCol,
    text_cursor_end: usize,
    overflowed: bool,
}

impl<'row> RowSlotPlan<'row> {
    /// Validate slot-column capacity and derive the row's shared projection.
    pub fn try_new(
        row: &'row GlyphRow,
        window_id: DisplayWindowId,
        row_index: RowIndex,
    ) -> Result<Self, RowPlanError> {
        let (plan, overflow) = Self::project(row, window_id, row_index, false);
        match overflow {
            Some(error) => Err(error),
            None => Ok(plan),
        }
    }

    /// Derive the row projection even when slot columns exceed the `u16`
    /// render-cell grid, returning the first overflow for the caller to report.
    ///
    /// Materialization uses this so glyphs before the representable range are
    /// still emitted instead of silently dropping the whole row; later columns
    /// saturate at `u16::MAX`.
    pub fn saturating(
        row: &'row GlyphRow,
        window_id: DisplayWindowId,
        row_index: RowIndex,
    ) -> (Self, Option<RowPlanError>) {
        Self::project(row, window_id, row_index, true)
    }

    fn project(
        row: &'row GlyphRow,
        window_id: DisplayWindowId,
        row_index: RowIndex,
        saturate: bool,
    ) -> (Self, Option<RowPlanError>) {
        let mut col = row.start_col;
        let mut left_margin_cols = 0_u16;
        let mut overflow = None;
        for area in GlyphArea::ALL {
            for glyph in &row.glyphs[area.index()] {
                if glyph.padding {
                    continue;
                }
                let span = non_zero_span(glyph);
                match col.checked_add(span.get()) {
                    Some(next) => col = next,
                    None => {
                        overflow.get_or_insert(RowPlanError::ColumnOverflow {
                            row: row_index,
                            col: VisualCol::new(col),
                            span,
                        });
                        if !saturate {
                            return (Self::empty(row, window_id, row_index), overflow);
                        }
                        col = u16::MAX;
                    }
                }
                if area == GlyphArea::LeftMargin {
                    match left_margin_cols.checked_add(span.get()) {
                        Some(next) => left_margin_cols = next,
                        None => {
                            overflow.get_or_insert(RowPlanError::ColumnOverflow {
                                row: row_index,
                                col: VisualCol::new(row.start_col),
                                span,
                            });
                            if !saturate {
                                return (Self::empty(row, window_id, row_index), overflow);
                            }
                            left_margin_cols = u16::MAX;
                        }
                    }
                }
            }
        }
        let text_start_col = if saturate {
            row.start_col.saturating_add(left_margin_cols)
        } else {
            match row.start_col.checked_add(left_margin_cols) {
                Some(value) => value,
                None => {
                    overflow = Some(RowPlanError::ColumnOverflow {
                        row: row_index,
                        col: VisualCol::new(row.start_col),
                        span: NonZeroU16::MIN,
                    });
                    row.start_col
                }
            }
        };
        let text_glyphs = &row.glyphs[GlyphArea::Text.index()];
        let mut text_cursor_end = text_glyphs.len();
        while text_cursor_end > 0 {
            let glyph = &text_glyphs[text_cursor_end - 1];
            if glyph.padding
                || matches!(
                    glyph.provenance.materialized_role().cursor_effect(),
                    crate::frame_glyphs::CursorEffect::Ignore
                )
            {
                text_cursor_end -= 1;
            } else {
                break;
            }
        }
        (
            Self {
                row,
                window_id,
                row_index,
                left_margin_cols: VisualCol::new(left_margin_cols),
                text_start_col: VisualCol::new(text_start_col),
                end_col: VisualCol::new(col),
                text_cursor_end,
                overflowed: overflow.is_some(),
            },
            overflow,
        )
    }

    fn empty(row: &'row GlyphRow, window_id: DisplayWindowId, row_index: RowIndex) -> Self {
        Self {
            row,
            window_id,
            row_index,
            left_margin_cols: VisualCol::new(0),
            text_start_col: VisualCol::new(row.start_col),
            end_col: VisualCol::new(row.start_col),
            text_cursor_end: 0,
            overflowed: false,
        }
    }

    pub const fn row_index(self) -> RowIndex {
        self.row_index
    }

    pub const fn window_id(self) -> DisplayWindowId {
        self.window_id
    }

    pub const fn left_margin_cols(self) -> VisualCol {
        self.left_margin_cols
    }

    pub const fn text_start_col(self) -> VisualCol {
        self.text_start_col
    }

    pub const fn end_col(self) -> VisualCol {
        self.end_col
    }

    /// Index in the Text area array where the cursor-visible content ends:
    /// trailing padding and redisplay line-end decorations are excluded.
    pub const fn text_cursor_end(self) -> usize {
        self.text_cursor_end
    }

    /// Whether the row exceeded the representable slot-column grid.
    pub const fn overflowed(self) -> bool {
        self.overflowed
    }

    pub fn cells(&self) -> RowSlotCells<'row> {
        RowSlotCells {
            row: self.row,
            window_id: self.window_id,
            row_index: self.row_index,
            area_index: 0,
            glyph_index: 0,
            col: self.row.start_col,
            exhausted: false,
            skip_remaining_in_area: None,
        }
    }

    pub fn cells_for_area(&self, area: GlyphArea) -> impl Iterator<Item = RowSlotCell<'row>> + '_ {
        self.cells().filter(move |cell| cell.area() == area)
    }

    pub fn text_cells(&self) -> impl Iterator<Item = RowSlotCell<'row>> + '_ {
        self.cells_for_area(GlyphArea::Text)
    }

    pub fn cell_for(&self, area: GlyphArea, glyph_index: usize) -> Option<RowSlotCell<'row>> {
        self.cells()
            .find(|cell| cell.area() == area && cell.glyph_index() == glyph_index)
    }

    /// Mint a content cell only after verifying the glyph's role.
    pub fn content_cell_for(&self, area: GlyphArea, glyph_index: usize) -> Option<ContentCellId> {
        let cell = self.cell_for(area, glyph_index)?;
        cell.is_cursor_anchor()
            .then(|| ContentCellId::from_verified_cell(cell.render_cell()))
    }

    pub fn content_cell_at_col(&self, col: VisualCol) -> Option<ContentCellId> {
        self.cells()
            .find(|cell| cell.render_cell().col() == col && cell.is_cursor_anchor())
            .map(|cell| ContentCellId::from_verified_cell(cell.render_cell()))
    }

    /// Mint a content anchor only when `cell` belongs to this plan's window,
    /// row, and current content column.
    pub fn content_anchor(&self, cell: ContentCellId) -> Option<CursorAnchor> {
        let render = cell.render_cell();
        if render.window_id() != self.window_id
            || render.row() != self.row_index
            || self.content_cell_at_col(render.col()) != Some(cell)
        {
            return None;
        }
        Some(CursorAnchor {
            window_id: self.window_id,
            kind: CursorAnchorKind::Content(cell),
            row: self.row_index,
            col: render.col(),
        })
    }

    pub fn boundary_anchor(&self, col: VisualCol) -> CursorAnchor {
        CursorAnchor {
            window_id: self.window_id,
            kind: CursorAnchorKind::Boundary,
            row: self.row_index,
            col,
        }
    }

    pub fn horizontally_clipped_anchor(&self, col: VisualCol) -> CursorAnchor {
        CursorAnchor {
            window_id: self.window_id,
            kind: CursorAnchorKind::HorizontallyClipped,
            row: self.row_index,
            col,
        }
    }

    /// Validate and seal a resolved cursor placement for this row.
    ///
    /// A content anchor must belong to this plan's window/row and name a
    /// content cell at its column; boundary anchors must lie within the row's
    /// slot extent. The rectangle must be finite and positive.
    pub fn place_cursor(
        &self,
        charpos: usize,
        anchor: CursorAnchor,
        output_col: CursorOutputCol,
        display_col: CursorDisplayCol,
        style: CursorStyle,
        rect: Rect,
        ascent: f32,
    ) -> Option<CursorPlacement> {
        if anchor.window_id() != self.window_id
            || anchor.row() != self.row_index
            || anchor.col() != VisualCol::new(display_col.get())
            || output_col.get() > display_col.get()
            || display_col.get() > self.end_col.get()
            || !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
            || !ascent.is_finite()
        {
            return None;
        }
        if let Some(cell) = anchor.content_cell() {
            let render = cell.render_cell();
            if render.window_id() != self.window_id
                || render.row() != self.row_index
                || self.content_cell_at_col(render.col()) != Some(cell)
            {
                return None;
            }
        } else if anchor.col() < self.text_start_col || anchor.col() > self.end_col {
            return None;
        }
        Some(CursorPlacement {
            window_id: self.window_id,
            row: self.row_index,
            charpos,
            output_col,
            display_col,
            anchor,
            style,
            rect,
            ascent,
        })
    }
}

impl GlyphProvenance {
    /// Exhaustive projection of grid provenance into the materialized role.
    pub const fn materialized_role(self) -> GlyphRole {
        match self {
            Self::LineEnd => GlyphRole::Decoration(DecorationKind::LineEndFill),
            Self::Buffer { .. } | Self::Str { .. } => GlyphRole::Content(ContentRole::Source),
            Self::Mark | Self::LeftTruncation | Self::EmptyLineNewline { .. } => {
                GlyphRole::Content(ContentRole::RedisplayMarker)
            }
        }
    }
}

#[cfg(test)]
#[path = "row_visual/tests/row_visual_test.rs"]
mod tests;
