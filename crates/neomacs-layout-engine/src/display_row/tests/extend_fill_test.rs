//! Unit tests for the trailing `:extend` fill mutation (GNU
//! `extend_face_to_end_of_line`).
//!
//! These exercise `RowExtendFill` directly against a freshly built
//! `GlyphRow` (deterministic, no window fixture needed): a non-empty row gains
//! just the trailing stretch; an empty row first gains a leading face-anchor
//! space glyph then the stretch; an R2L row moves the logical trailing fill
//! to the physical left and reverses its source-side edge ownership.
//!
//! This fill is also the whole line end of a wrapped or truncated row, which
//! is why the appended-glyph contract is pinned here rather than on a break
//! reason nothing stamps.

use super::{RowExtendFill, RowTrailingFaceFill};
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::{Glyph, GlyphArea, GlyphRow, GlyphType};
use neomacs_display_protocol::types::Color;
use neomacs_display_protocol::types::FaceId;

const EXTEND_FACE_ID: FaceId = FaceId::new(17);

fn extend_bg() -> Color {
    Color::from_pixel(0x00112233)
}

fn fill() -> RowExtendFill {
    // bg, face_id, width_px, height_px, ascent_px, char_width
    RowExtendFill::new(extend_bg(), EXTEND_FACE_ID, 40.0, 16.0, 12.0, 8.0)
}

fn text_glyphs(row: &GlyphRow) -> &[Glyph] {
    &row.glyphs[GlyphArea::Text.index()]
}

fn char_glyph_count(row: &GlyphRow) -> usize {
    text_glyphs(row)
        .iter()
        .filter(|glyph| matches!(glyph.glyph_type, GlyphType::Char { .. }))
        .count()
}

#[test]
fn non_empty_row_gets_only_trailing_stretch() {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    // Pre-existing text "ab" so the row is non-empty.
    row.glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('a', FaceId::new(1), 0).with_pixel_width(8.0));
    row.glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('b', FaceId::new(1), 1).with_pixel_width(8.0));

    let applied = fill().apply_to(&mut row);
    assert!(applied, "fill should apply to a non-empty LTR row");

    let glyphs = text_glyphs(&row);
    assert_eq!(glyphs.len(), 3, "only one trailing stretch is appended");
    let last = glyphs.last().expect("trailing glyph");
    assert!(
        matches!(last.glyph_type, GlyphType::Stretch { .. }),
        "trailing glyph must be a stretch"
    );
    assert_eq!(last.face_id, EXTEND_FACE_ID);
    assert_eq!(last.pixel_width, 40.0);
    assert_eq!(last.pixel_height, 16.0);
    assert_eq!(last.pixel_ascent, 12.0);
    assert!(row.displays_text);
}

/// The lone line-end effect of a wrapped or truncated row.
///
/// GNU reaches `append_space_for_newline` only from `display_line`'s
/// `ITERATOR_AT_END_OF_LINE_P` branch (xdisp.c:26525-26533); every wrap and
/// truncation exit (xdisp.c:26324-26435) calls `extend_face_to_end_of_line`
/// alone, and this fill IS that call — `buffer_source/overflow.rs` and
/// `buffer_source/render.rs` invoke it without going near the line-end plan.
/// If this claim is false, a continued row grows a trailing space GNU never
/// puts there, which shifts the continuation marker and widens the buffer span
/// the row reports.
#[test]
fn the_wrap_and_truncate_line_end_fill_appends_no_character_glyph() {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('a', FaceId::new(1), 0).with_pixel_width(8.0));
    row.glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('b', FaceId::new(1), 1).with_pixel_width(8.0));

    let chars_before = char_glyph_count(&row);

    assert!(fill().apply_to(&mut row));

    assert_eq!(
        char_glyph_count(&row),
        chars_before,
        "the overflow exit must not append the newline space"
    );
}

#[test]
fn empty_row_gets_leading_space_then_stretch() {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    assert!(text_glyphs(&row).is_empty());

    let applied = fill().apply_to(&mut row);
    assert!(applied, "fill should apply to an empty highlighted row");

    let glyphs = text_glyphs(&row);
    assert_eq!(
        glyphs.len(),
        2,
        "empty row gets a leading space anchor + the fill stretch"
    );
    // Leading face-anchor space (GNU xdisp.c:24420).
    assert!(matches!(glyphs[0].glyph_type, GlyphType::Char { ch: ' ' }));
    assert_eq!(glyphs[0].face_id, EXTEND_FACE_ID);
    // Trailing stretch.
    assert!(matches!(glyphs[1].glyph_type, GlyphType::Stretch { .. }));
    assert_eq!(glyphs[1].face_id, EXTEND_FACE_ID);
    assert!(row.displays_text, "empty highlighted row now displays text");
}

#[test]
fn rtl_row_moves_fill_to_physical_left_and_swaps_terminal_edge() {
    use neomacs_display_protocol::face::BoxVerticalEdges;

    let mut row = GlyphRow::new(GlyphRowRole::Text);
    let mut source = Glyph::char('\u{05d0}', EXTEND_FACE_ID, 0).with_pixel_width(8.0);
    source.box_vertical_edges = BoxVerticalEdges::Left;
    row.glyphs[GlyphArea::Text.index()].push(source);

    assert!(
        fill()
            .with_box_vertical_edges(BoxVerticalEdges::Right)
            .apply_to(&mut row)
    );
    crate::glyph_row_writer::reorder_row_bidi(&mut row, None);

    assert!(row.reversed_p);
    let glyphs = text_glyphs(&row);
    assert!(matches!(glyphs[0].glyph_type, GlyphType::Stretch { .. }));
    assert_eq!(glyphs[0].box_vertical_edges, BoxVerticalEdges::Left);
}

#[test]
fn width_cols_covers_fill_width_at_face_advance() {
    // 40px / 8px advance => 5 columns.
    assert_eq!(fill().width_cols(), 5);
    // Sub-column widths round up to at least one column.
    let narrow = RowExtendFill::new(extend_bg(), EXTEND_FACE_ID, 3.0, 16.0, 12.0, 8.0);
    assert_eq!(narrow.width_cols(), 1);
}

#[test]
fn applying_the_same_fill_twice_is_idempotent() {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('a', FaceId::new(1), 0).with_pixel_width(8.0));

    assert!(fill().apply_to(&mut row));
    assert!(fill().apply_to(&mut row));

    assert_eq!(
        text_glyphs(&row).len(),
        2,
        "the legacy lifecycle may repeat the shared finalizer's exact fill"
    );
}

#[test]
fn a_different_synthetic_stretch_with_the_same_face_does_not_suppress_fill() {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    let mut existing = Glyph::stretch(1, EXTEND_FACE_ID).with_pixel_geometry(3.0, 2.0, 1.0);
    existing.provenance = neomacs_display_protocol::glyph_matrix::GlyphProvenance::line_end();
    row.glyphs[GlyphArea::Text.index()].push(existing);

    assert!(fill().apply_to(&mut row));

    let glyphs = text_glyphs(&row);
    assert_eq!(
        glyphs.len(),
        2,
        "a display-space stretch is content, not proof that EOL was filled"
    );
    assert_eq!(glyphs.last().expect("fill stretch").pixel_width, 40.0);
}

#[test]
fn no_cell_of_a_fill_starts_under_the_right_line_of_a_box() {
    let cells = |width_px| {
        RowTrailingFaceFill::new(EXTEND_FACE_ID, width_px, 16.0, 12.0, 8.0)
            .with_line_in_last_cell(3.0)
            .width_cols()
    };
    // The fifth cell would start exactly where the line does.
    assert_eq!(cells(35.0), 4);
    assert_eq!(cells(36.0), 5);
    // One cell and the line.
    assert_eq!(cells(11.0), 1);
}
