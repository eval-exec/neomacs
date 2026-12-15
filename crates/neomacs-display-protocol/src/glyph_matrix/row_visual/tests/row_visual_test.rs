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

    let anchor = plan.content_anchor(content);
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
    let anchor = plan.content_anchor(content);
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

    let mut other_row = GlyphRow::new(crate::frame_glyphs::GlyphRowRole::Text);
    other_row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'b',
        face(),
        GlyphProvenance::buffer(0),
    ));
    let other =
        RowSlotPlan::try_new(&other_row, DisplayWindowId::new(1), RowIndex::new(3)).unwrap();
    let foreign = other
        .content_cell_for(GlyphArea::Text, 0)
        .expect("other content cell");
    assert!(
        plan.place_cursor(
            0,
            other.content_anchor(foreign),
            CursorOutputCol::new(0),
            CursorDisplayCol::new(0),
            CursorStyle::FilledBox,
            rect,
            12.0,
        )
        .is_none(),
        "a ContentCellId from another plan must not validate"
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
            other_window.content_anchor(other_window_cell),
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
