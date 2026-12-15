use neomacs_display_protocol::frame_glyphs::{CursorStyle, GlyphRowRole};
use neomacs_display_protocol::glyph_matrix::{
    Glyph, GlyphArea, GlyphProvenance, GlyphRow, RowIndex, RowSlotPlan, VisualCol,
    CursorOutputCol, CursorDisplayCol,
};
use neomacs_display_protocol::types::{DisplayWindowId, FaceId, Rect};

fn main() {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'a',
        FaceId::new(1),
        GlyphProvenance::buffer(0),
    ));
    let plan = RowSlotPlan::try_new(&row, DisplayWindowId::new(1), RowIndex::new(0))
        .expect("row fits the slot grid");
    let cell = plan
        .content_cell_at_col(VisualCol::new(0))
        .expect("buffer glyph is a content cell");
    let anchor = plan.content_anchor(cell).expect("content anchor");
    let placement = plan
        .place_cursor(
            0,
            anchor,
            CursorOutputCol::new(0),
            CursorDisplayCol::new(0),
            CursorStyle::FilledBox,
            Rect::new(0.0, 0.0, 8.0, 16.0),
            12.0,
        )
        .expect("valid placement");
    assert_eq!(placement.content_cell(), Some(cell));
}
