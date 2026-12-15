use super::super::*;
use crate::frame_glyphs::{ContentRole, CursorStyle, DecorationKind, GlyphRole};
use crate::glyph_matrix::{Glyph, GlyphArea, GlyphProvenance, GlyphRow};
use crate::types::{DisplayWindowId, FaceId};

fn face() -> FaceId {
    FaceId::new(1)
}

#[test]
fn plan_projects_roles_slots_and_trimmed_cursor_end() {
    let mut row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    row.start_col = 2;
    row.glyphs[GlyphArea::LeftMargin.index()].push(Glyph::char('1', face(), 0));
    row.glyphs[GlyphArea::LeftMargin.index()].push(Glyph::stretch(2, face()));
    let text = &mut row.glyphs[GlyphArea::Text.index()];
    text.push(Glyph::char_with_provenance(
        'a',
        face(),
        GlyphProvenance::buffer(0),
    ));
    text.push(Glyph::stretch(3, face()).with_provenance(GlyphProvenance::line_end()));
    text.push(Glyph::char_with_provenance(
        '|',
        face(),
        GlyphProvenance::line_end(),
    ));

    let plan = RowSlotPlan::try_new(&row, DisplayWindowId::new(7), RowIndex::new(4))
        .expect("row fits slot grid");
    assert_eq!(plan.left_margin_cols(), VisualCol::new(3));
    assert_eq!(plan.text_start_col(), VisualCol::new(5));
    assert_eq!(plan.end_col(), VisualCol::new(10));
    assert_eq!(plan.text_cursor_end(), 1, "line-end fill is trimmed");

    let cells: Vec<_> = plan.cells().collect();
    assert_eq!(cells.len(), 5);
    assert_eq!(cells[0].render_cell().col(), VisualCol::new(2));
    assert_eq!(cells[1].render_cell().col(), VisualCol::new(3));
    assert_eq!(cells[2].render_cell().col(), VisualCol::new(5));
    assert_eq!(cells[2].role(), GlyphRole::Content(ContentRole::Source));
    assert_eq!(cells[3].render_cell().col(), VisualCol::new(6));
    assert_eq!(
        cells[3].role(),
        GlyphRole::Decoration(DecorationKind::LineEndFill)
    );
    assert!(!cells[3].is_cursor_anchor());
    assert_eq!(cells[4].render_cell().col(), VisualCol::new(9));
    assert!(!cells[4].is_cursor_anchor());

    let content = plan
        .content_cell_for(GlyphArea::Text, 0)
        .expect("buffer glyph is content");
    assert_eq!(content.slot_id().col, 5);
    assert_eq!(plan.content_cell_for(GlyphArea::Text, 1), None);
    assert_eq!(plan.content_cell_for(GlyphArea::Text, 2), None);

    let anchor = plan.content_anchor(content).expect("content anchor");
    assert_eq!(anchor.content_cell(), Some(content));
    assert_eq!(anchor.render_cell(), Some(content.render_cell()));
    let boundary = plan.boundary_anchor(VisualCol::new(6));
    assert!(boundary.is_boundary());
    assert_eq!(boundary.render_cell(), None);
}

#[test]
fn plan_reports_column_overflow() {
    let mut row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    row.start_col = u16::MAX;
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'a',
        face(),
        GlyphProvenance::buffer(0),
    ));
    let err = RowSlotPlan::try_new(&row, DisplayWindowId::new(0), RowIndex::new(0))
        .expect_err("one slot past u16::MAX overflows");
    assert!(matches!(err, RowPlanError::ColumnOverflow { .. }));
}

#[test]
fn place_cursor_accepts_anchor_from_its_plan_and_rejects_foreign_or_decoration_cells() {
    let mut row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'a',
        face(),
        GlyphProvenance::buffer(0),
    ));
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        '|',
        face(),
        GlyphProvenance::line_end(),
    ));
    let plan = RowSlotPlan::try_new(&row, DisplayWindowId::new(1), RowIndex::new(2)).unwrap();
    let content = plan
        .content_cell_for(GlyphArea::Text, 0)
        .expect("content cell");
    let anchor = plan.content_anchor(content).expect("content anchor");
    let rect = crate::types::Rect::new(10.0, 20.0, 8.0, 16.0);
    let placement = plan
        .place_cursor(
            0,
            anchor,
            CursorOutputCol::new(0),
            CursorDisplayCol::new(0),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .expect("content placement validates");
    assert_eq!(placement.anchor(), anchor);
    assert_eq!(placement.content_cell(), Some(content));
    assert_eq!(placement.rect(), rect);

    let boundary = plan.boundary_anchor(VisualCol::new(1));
    assert!(
        plan.place_cursor(
            1,
            boundary,
            CursorOutputCol::new(1),
            CursorDisplayCol::new(1),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .is_some()
    );

    // A foreign plan over the same window/row names the decorative column as
    // content; placement must reject both the foreign anchor factory and the
    // content-role check at the sealed slot.
    let mut other_row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    other_row.start_col = 1;
    other_row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'b',
        face(),
        GlyphProvenance::buffer(0),
    ));
    let other =
        RowSlotPlan::try_new(&other_row, DisplayWindowId::new(1), RowIndex::new(2)).unwrap();
    let foreign = other
        .content_cell_for(GlyphArea::Text, 0)
        .expect("other content cell");
    assert!(
        plan.content_anchor(foreign).is_none(),
        "content_anchor rejects a cell not present as content in this plan"
    );
    assert!(
        plan.place_cursor(
            1,
            other.content_anchor(foreign).expect("other anchor"),
            CursorOutputCol::new(1),
            CursorDisplayCol::new(1),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .is_none(),
        "a ContentCellId at this plan's decorative column must not validate"
    );

    assert!(
        plan.place_cursor(
            0,
            plan.boundary_anchor(VisualCol::new(200)),
            CursorOutputCol::new(0),
            CursorDisplayCol::new(200),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .is_none(),
        "boundary beyond row extent is rejected"
    );

    assert!(
        plan.place_cursor(
            1,
            plan.boundary_anchor(VisualCol::new(0)),
            CursorOutputCol::new(0),
            CursorDisplayCol::new(1),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .is_none(),
        "anchor column must match the sealed display column"
    );

    let other_window =
        RowSlotPlan::try_new(&row, DisplayWindowId::new(99), RowIndex::new(2)).unwrap();
    let other_window_cell = other_window
        .content_cell_for(GlyphArea::Text, 0)
        .expect("other-window content cell");
    assert!(
        plan.place_cursor(
            0,
            other_window
                .content_anchor(other_window_cell)
                .expect("other window anchor"),
            CursorOutputCol::new(0),
            CursorDisplayCol::new(0),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .is_none(),
        "an anchor carrying another window id is rejected"
    );
}

#[test]
fn saturating_plan_records_overflow_and_keeps_fitting_cells() {
    let mut row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    row.start_col = u16::MAX - 1;
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'a',
        face(),
        GlyphProvenance::buffer(0),
    ));
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'b',
        face(),
        GlyphProvenance::buffer(1),
    ));
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'c',
        face(),
        GlyphProvenance::buffer(2),
    ));
    let (plan, overflow) = RowSlotPlan::saturating(&row, DisplayWindowId::new(1), RowIndex::new(0));
    assert!(matches!(
        overflow,
        Some(RowPlanError::ColumnOverflow { .. })
    ));
    let cells: Vec<_> = plan.cells().collect();
    assert_eq!(cells.len(), 2, "iteration stops after the overflowed slot");
    assert_eq!(cells[0].render_cell().col(), VisualCol::new(u16::MAX - 1));
    assert_eq!(cells[1].render_cell().col(), VisualCol::new(u16::MAX));
    assert_ne!(cells[0].render_cell(), cells[1].render_cell());
    assert!(plan.content_cell_for(GlyphArea::Text, 0).is_some());
    assert!(plan.content_cell_for(GlyphArea::Text, 1).is_some());
    assert!(plan.content_cell_for(GlyphArea::Text, 2).is_none());
}

#[test]
fn overflow_stops_the_area_but_allows_later_areas_to_take_the_last_slot() {
    let mut row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'a',
        face(),
        GlyphProvenance::buffer(0),
    ));
    row.glyphs[GlyphArea::Text.index()].push(Glyph::stretch(u16::MAX, face()));
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'b',
        face(),
        GlyphProvenance::buffer(1),
    ));
    row.glyphs[GlyphArea::RightMargin.index()].push(Glyph::char_with_provenance(
        'r',
        face(),
        GlyphProvenance::buffer(2),
    ));
    let (plan, overflow) = RowSlotPlan::saturating(&row, DisplayWindowId::new(1), RowIndex::new(0));
    assert!(matches!(
        overflow,
        Some(RowPlanError::ColumnOverflow { .. })
    ));
    assert!(plan.overflowed());
    let cells: Vec<_> = plan.cells().collect();
    let columns: Vec<_> = cells.iter().map(|cell| cell.render_cell().col()).collect();
    assert_eq!(
        columns,
        vec![
            VisualCol::new(0),
            VisualCol::new(1),
            VisualCol::new(u16::MAX)
        ]
    );
    assert_eq!(cells[2].area(), GlyphArea::RightMargin);
    assert_eq!(
        cells[2].role(),
        GlyphRole::Decoration(DecorationKind::RightMarginGlyph)
    );
    assert!(!cells[2].is_cursor_anchor());
    let render_cells: std::collections::HashSet<_> =
        cells.iter().map(|cell| cell.render_cell()).collect();
    assert_eq!(render_cells.len(), cells.len());
}
