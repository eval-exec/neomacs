use super::*;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;

#[test]
fn cursor_row_lookup_includes_the_first_empty_eob_row() {
    let mut grid = OutputWindowRowGrid::new(6, 80);

    let mut content = GlyphRow::new(GlyphRowRole::Text);
    content.enabled = true;
    content.displays_text = true;
    content.start_charpos = 10;
    content.end_charpos = 11;
    grid.replace_row(3, content);

    let mut eob = GlyphRow::new(GlyphRowRole::Text);
    eob.enabled = true;
    eob.displays_text = false;
    eob.ends_at_zv = true;
    eob.start_charpos = 12;
    eob.end_charpos = 12;
    grid.replace_row(4, eob.clone());

    // `indicate-empty-lines` may add more rows at the same ZV.  The first
    // empty row is the one GNU assigns the hardware cursor to.
    grid.replace_row(5, eob);

    assert_eq!(grid.find_cursor_row_for_charpos(12), Some(4));
}

/// GNU `row_containing_pos` scans top-to-bottom and returns the first real
/// displayed row containing point (`src/xdisp.c:22425-22504`).  Blank matrix
/// rows below visible EOB can carry the same shifted anchor after an insertion,
/// but they must not steal the cursor from an earlier displayed span.
#[test]
fn cursor_row_lookup_prefers_an_earlier_displayed_span_over_synthetic_blank_anchors() {
    let mut grid = OutputWindowRowGrid::new(6, 80);

    let mut content = GlyphRow::new(GlyphRowRole::Text);
    content.enabled = true;
    content.displays_text = true;
    content.start_charpos = 0;
    content.end_charpos = 13;
    grid.replace_row(0, content);

    let mut synthetic_blank = GlyphRow::new(GlyphRowRole::Text);
    synthetic_blank.enabled = true;
    synthetic_blank.displays_text = false;
    synthetic_blank.start_charpos = 1;
    synthetic_blank.end_charpos = 1;
    grid.replace_row(4, synthetic_blank.clone());
    grid.replace_row(5, synthetic_blank);

    assert_eq!(grid.find_cursor_row_for_charpos(1), Some(0));
}

/// GNU assigns a shared non-ZV endpoint to the next display row; only visible
/// ZV lets the earlier row retain it (`row_for_charpos_p`, src/xdisp.c).
#[test]
fn cursor_row_lookup_assigns_a_shared_non_zv_endpoint_to_the_following_row() {
    let mut grid = OutputWindowRowGrid::new(2, 80);

    let mut first = GlyphRow::new(GlyphRowRole::Text);
    first.enabled = true;
    first.displays_text = true;
    first.start_charpos = 0;
    first.end_charpos = 5;
    grid.replace_row(0, first);

    let mut second = GlyphRow::new(GlyphRowRole::Text);
    second.enabled = true;
    second.displays_text = true;
    second.start_charpos = 5;
    second.end_charpos = 10;
    grid.replace_row(1, second);

    assert_eq!(grid.find_cursor_row_for_charpos(5), Some(1));
}

/// GNU `cursor_row_p` keeps the cursor on a continued row that ends inside the
/// character at its end, such as a tab that goes on in the next row.
#[test]
fn cursor_row_lookup_keeps_the_row_that_ends_inside_the_character() {
    use neomacs_display_protocol::glyph_matrix::{Glyph, GlyphArea, GlyphProvenance};
    use neomacs_display_protocol::types::FaceId;

    for (last_shown, owner) in [(5, 0), (4, 1)] {
        let mut grid = OutputWindowRowGrid::new(2, 80);
        for (index, (start, end, shown)) in [(0, 5, last_shown), (5, 10, 5)].into_iter().enumerate()
        {
            let mut row = GlyphRow::new(GlyphRowRole::Text);
            row.enabled = true;
            row.displays_text = true;
            row.continued = index == 0;
            row.start_charpos = start;
            row.end_charpos = end;
            row.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
                ' ',
                FaceId::new(0),
                GlyphProvenance::buffer(shown),
            ));
            grid.replace_row(index, row);
        }

        assert_eq!(grid.find_cursor_row_for_charpos(5), Some(owner));
    }
}

/// GNU `row_for_charpos_p` (`src/xdisp.c:25009-25013`): a row ending in an
/// ellipsis does not own `end_charpos`; that position belongs to the next row
/// even when the next row has not been installed or has an overlapping start.
#[test]
fn cursor_row_lookup_rejects_end_charpos_on_ellipsis_and_string_newline_rows() {
    let mut grid = OutputWindowRowGrid::new(3, 80);

    let mut folded = GlyphRow::new(GlyphRowRole::Text);
    folded.enabled = true;
    folded.displays_text = true;
    folded.ends_in_ellipsis = true;
    folded.start_charpos = 16;
    folded.end_charpos = 256;
    grid.replace_row(0, folded);

    let mut next = GlyphRow::new(GlyphRowRole::Text);
    next.enabled = true;
    next.displays_text = true;
    next.start_charpos = 256;
    next.end_charpos = 265;
    grid.replace_row(1, next);

    assert_eq!(grid.find_cursor_row_for_charpos(256), Some(1));

    // Even when no row below is enabled yet, an `ends_in_ellipsis` or
    // `ends_in_newline_from_string` row must not claim `end_charpos`.
    let mut solo_grid = OutputWindowRowGrid::new(2, 80);
    let mut string_nl = GlyphRow::new(GlyphRowRole::Text);
    string_nl.enabled = true;
    string_nl.displays_text = true;
    string_nl.ends_in_newline_from_string = true;
    string_nl.start_charpos = 0;
    string_nl.end_charpos = 6;
    solo_grid.replace_row(0, string_nl);
    assert_eq!(solo_grid.find_cursor_row_for_charpos(6), None);
    assert_eq!(solo_grid.find_cursor_row_for_charpos(5), Some(0));

    // Multi-line display string ("foo\nbar") where row 1 starts BEFORE row 0's end_charpos:
    // row 0 still rejects `end_charpos` via `ends_in_newline_from_string`.
    let mut multiline = OutputWindowRowGrid::new(2, 80);
    let mut r0 = GlyphRow::new(GlyphRowRole::Text);
    r0.enabled = true;
    r0.displays_text = true;
    r0.ends_in_newline_from_string = true;
    r0.start_charpos = 0;
    r0.end_charpos = 2;
    multiline.replace_row(0, r0);
    let mut r1 = GlyphRow::new(GlyphRowRole::Text);
    r1.enabled = true;
    r1.displays_text = true;
    r1.start_charpos = 1;
    r1.end_charpos = 3;
    multiline.replace_row(1, r1);
    assert_eq!(multiline.find_cursor_row_for_charpos(1), Some(0));
    assert_eq!(multiline.find_cursor_row_for_charpos(2), Some(1));
}

/// Real empty buffer lines (`start == end == newline`, `displays_text == false`,
/// carrying the appended `LineEnd` space glyph) own their newline position.
#[test]
fn cursor_row_lookup_includes_real_empty_buffer_line() {
    use neomacs_display_protocol::glyph_matrix::{Glyph, GlyphArea, GlyphProvenance};
    use neomacs_display_protocol::types::FaceId;

    let mut grid = OutputWindowRowGrid::new(3, 80);
    let mut first = GlyphRow::new(GlyphRowRole::Text);
    first.enabled = true;
    first.displays_text = true;
    first.ends_in_newline_from_string = true;
    first.start_charpos = 0;
    first.end_charpos = 5;
    grid.replace_row(0, first);

    let mut empty = GlyphRow::new(GlyphRowRole::Text);
    empty.enabled = true;
    empty.displays_text = false;
    empty.start_charpos = 5;
    empty.end_charpos = 5;
    empty.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        ' ',
        FaceId::new(0),
        GlyphProvenance::line_end(),
    ));
    grid.replace_row(1, empty);

    let mut third = GlyphRow::new(GlyphRowRole::Text);
    third.enabled = true;
    third.displays_text = true;
    third.start_charpos = 6;
    third.end_charpos = 11;
    grid.replace_row(2, third);

    assert_eq!(grid.find_cursor_row_for_charpos(5), Some(1));
}

/// N3: GNU `row_containing_pos` (`src/xdisp.c:22476-22483`) does not require
/// `displays_text` for an interior position (`start <= charpos < end`), so an
/// all-invisible-without-ellipsis row (`displays_text == false`, `start < end`)
/// owns its interior positions without forcing a full layout fallback.
#[test]
fn cursor_row_lookup_admits_interior_point_on_non_displays_text_row() {
    let mut grid = OutputWindowRowGrid::new(2, 80);

    let mut hidden_line = GlyphRow::new(GlyphRowRole::Text);
    hidden_line.enabled = true;
    hidden_line.displays_text = false;
    hidden_line.start_charpos = 0;
    hidden_line.end_charpos = 4;
    grid.replace_row(0, hidden_line);

    let mut next = GlyphRow::new(GlyphRowRole::Text);
    next.enabled = true;
    next.displays_text = true;
    next.start_charpos = 5;
    next.end_charpos = 9;
    grid.replace_row(1, next);

    assert_eq!(grid.find_cursor_row_for_charpos(0), Some(0));
    assert_eq!(grid.find_cursor_row_for_charpos(2), Some(0));
    assert_eq!(
        grid.find_cursor_row_for_charpos(4),
        Some(0),
        "EOL newline on a zero-width-only line (e.g. hidden \\r before \\n) belongs to row 0"
    );
    assert_eq!(grid.find_cursor_row_for_charpos(5), Some(1));
}

/// N4 (#20714): GNU `row_containing_pos` (`src/xdisp.c:22486-22512`):
/// when bidi reordering wraps a continued line so multiple rows have
/// overlapping `[start_charpos, end_charpos]` intervals surrounding `charpos`,
/// pick `best_row` by minimum `|glyph_charpos - charpos|` over non-string
/// TEXT_AREA glyphs (exact match wins immediately; `Str` glyphs are ignored).
#[test]
fn cursor_row_lookup_bidi_best_row_picks_exact_and_nearest_across_overlapping_continued_rows() {
    use neomacs_display_protocol::glyph_matrix::{
        Glyph, GlyphArea, GlyphProvenance, GlyphStringBufferRange, GlyphStringId, GlyphStringSource,
    };
    use neomacs_display_protocol::types::FaceId;

    let mut grid = OutputWindowRowGrid::new(3, 80);

    // Row 0 (continued): [0..16], holds LTR prefix 0..5 + high end of RTL run 11..16,
    // plus a non-replacing overlay string glyph at string index 8 (which must
    // be ignored like GNU `!STRINGP (g->object)` at `xdisp.c:22498`).
    let mut r0 = GlyphRow::new(GlyphRowRole::Text);
    r0.enabled = true;
    r0.displays_text = true;
    r0.continued = true;
    r0.start_charpos = 0;
    r0.end_charpos = 16;
    for pos in [0, 1, 2, 3, 4, 15, 14, 13, 12, 11] {
        r0.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
            'a',
            FaceId::new(0),
            GlyphProvenance::buffer(pos),
        ));
    }
    let str_src = r0
        .push_string_source(GlyphStringSource::new(GlyphStringId::new(1)))
        .expect("string source");
    r0.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'S',
        FaceId::new(0),
        GlyphProvenance::string(str_src, 8),
    ));
    grid.replace_row(0, r0);

    // Row 1 (end of continued line): [6..16], holds low end of RTL run 6, 7, 8, 10
    // (pos 9 is hidden/invisible).
    let mut r1 = GlyphRow::new(GlyphRowRole::Text);
    r1.enabled = true;
    r1.displays_text = true;
    r1.continued = false;
    r1.start_charpos = 6;
    r1.end_charpos = 16;
    for pos in [10, 8, 7, 6] {
        r1.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
            'א',
            FaceId::new(0),
            GlyphProvenance::buffer(pos),
        ));
    }
    grid.replace_row(1, r1);

    let mut r2 = GlyphRow::new(GlyphRowRole::Text);
    r2.enabled = true;
    r2.displays_text = true;
    r2.start_charpos = 17;
    r2.end_charpos = 20;
    grid.replace_row(2, r2);

    // Exact match on row 1 beats earlier overlapping continued row 0.
    assert_eq!(grid.find_cursor_row_for_charpos(8), Some(1));
    // Exact match on row 0 wins immediately.
    assert_eq!(grid.find_cursor_row_for_charpos(13), Some(0));
    // Hidden position 9 has closest buffer glyph at 8/10 (diff 1) on row 1 vs 11 (diff 2) on row 0.
    assert_eq!(grid.find_cursor_row_for_charpos(9), Some(1));
    // Non-continued row below still resolves directly.
    assert_eq!(grid.find_cursor_row_for_charpos(18), Some(2));
    // With `bidi-display-reordering == nil` (`LiteralOrder`), the first matching
    // row wins immediately without scanning glyphs (`src/xdisp.c:22487`).
    assert_eq!(
        grid.find_cursor_row_for_charpos_with_policy(8, CursorRowBidiPolicy::LiteralOrder),
        Some(0)
    );

    // 3-row continued chain where row 1 (still continued) does not match `charpos`
    // must keep scanning into row 2 (`else if (best_row && !row->continued_p)`).
    let mut chain = OutputWindowRowGrid::new(3, 80);
    let mut c0 = GlyphRow::new(GlyphRowRole::Text);
    c0.enabled = true;
    c0.displays_text = true;
    c0.continued = true;
    c0.start_charpos = 0;
    c0.end_charpos = 30;
    c0.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'a',
        FaceId::new(0),
        GlyphProvenance::buffer(25),
    ));
    chain.replace_row(0, c0);

    let mut c1 = GlyphRow::new(GlyphRowRole::Text);
    c1.enabled = true;
    c1.displays_text = true;
    c1.continued = true;
    c1.start_charpos = 21;
    c1.end_charpos = 24;
    chain.replace_row(1, c1);

    let mut c2 = GlyphRow::new(GlyphRowRole::Text);
    c2.enabled = true;
    c2.displays_text = true;
    c2.continued = false;
    c2.start_charpos = 10;
    c2.end_charpos = 21;
    c2.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'א',
        FaceId::new(0),
        GlyphProvenance::buffer(15),
    ));
    chain.replace_row(2, c2);

    assert_eq!(chain.find_cursor_row_for_charpos(15), Some(2));

    // Wrapped `'display` replacement string at BOL (N2d): row 0 contains only
    // replacement glyphs covering `0..1`, while row 1 continues the string and
    // shows buffer char `1`. Under `BidiReordered`, `charpos = 0` must land on
    // row 0 (where the replacement starts), not fall through to row 1.
    let mut wrapped_disp = OutputWindowRowGrid::new(2, 80);
    let mut d0 = GlyphRow::new(GlyphRowRole::Text);
    d0.enabled = true;
    d0.displays_text = true;
    d0.continued = true;
    d0.start_charpos = 0;
    d0.end_charpos = 1;
    let d0_src = d0
        .push_string_source(GlyphStringSource::replacement(
            GlyphStringId::new(2),
            GlyphStringBufferRange::new(0, 1),
        ))
        .expect("display replacement source");
    d0.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'W',
        FaceId::new(0),
        GlyphProvenance::string(d0_src, 0),
    ));
    wrapped_disp.replace_row(0, d0);

    let mut d1 = GlyphRow::new(GlyphRowRole::Text);
    d1.enabled = true;
    d1.displays_text = true;
    d1.continued = false;
    d1.start_charpos = 0;
    d1.end_charpos = 3;
    let d1_src = d1
        .push_string_source(GlyphStringSource::replacement(
            GlyphStringId::new(2),
            GlyphStringBufferRange::new(0, 1),
        ))
        .expect("display replacement continuation source");
    d1.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'W',
        FaceId::new(0),
        GlyphProvenance::string(d1_src, 80),
    ));
    d1.glyphs[GlyphArea::Text.index()].push(Glyph::char_with_provenance(
        'c',
        FaceId::new(0),
        GlyphProvenance::buffer(1),
    ));
    wrapped_disp.replace_row(1, d1);

    assert_eq!(wrapped_disp.find_cursor_row_for_charpos(0), Some(0));
    assert_eq!(wrapped_disp.find_cursor_row_for_charpos(1), Some(1));
}
