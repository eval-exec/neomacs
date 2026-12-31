//! Each expected tuple is `(POINT, COL, ROW, DX, DY, WIDTH, HEIGHT)` of the
//! posn GNU Emacs 31.1 printed for the same text and click, on a frame with
//! 7x14 cells and a text area 560 pixels wide.

use super::*;
use crate::emacs_core::eval::data::window_state::{
    DisplayRowSnapshot, PresentedBodyRowSnapshot, ScrolledPlace,
};
use neomacs_display_protocol::Rect;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::{HiddenLineEnd, TextGeometryUnits};
use neomacs_display_protocol::types::FaceId;

const CELL: f32 = 7.0;
const LINE: i64 = 14;

type Posn = (i64, i64, i64, i64, i64, i64, i64);

/// One screen line: its glyphs from left to right, and the 1-based position
/// of its first and last characters.
struct Line {
    row: GlyphRow,
    start: i64,
    end: i64,
    end_source: DisplayRowEndSource,
}

fn glyph(position: i64, width: f32) -> Glyph {
    Glyph::char('x', FaceId::new(0), position as usize - 1).with_pixel_width(width)
}

fn line(start: i64, widths: &[f32], end_source: DisplayRowEndSource) -> Line {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()] = (start..)
        .zip(widths)
        .map(|(position, width)| glyph(position, *width))
        .collect();
    Line {
        row,
        start,
        end: start + widths.len() as i64,
        end_source,
    }
}

fn newline(start: i64, text: usize) -> Line {
    line(start, &vec![CELL; text], DisplayRowEndSource::BufferNewline)
}

fn last_line(start: i64, text: usize) -> Line {
    let mut line = line(start, &vec![CELL; text], DisplayRowEndSource::Buffer);
    line.row.ends_at_zv = true;
    line
}

fn window(lines: Vec<Line>) -> WindowDisplaySnapshot {
    let mut snapshot = WindowDisplaySnapshot {
        regions_materialized: true,
        ..Default::default()
    };
    snapshot.regions.outer = Rect::new(0.0, 0.0, 593.0, 490.0);
    snapshot.regions.text_body = Rect::new(8.0, 0.0, 560.0, 476.0);
    snapshot.regions.left_fringe = Some(Rect::new(0.0, 0.0, 8.0, 476.0));
    snapshot.regions.right_fringe = Some(Rect::new(568.0, 0.0, 10.0, 476.0));
    snapshot.regions.right_scroll_bar = Some(Rect::new(578.0, 0.0, 15.0, 476.0));
    for (row, line) in (0..).zip(&lines) {
        let y = row * LINE;
        snapshot.rows.push(DisplayRowSnapshot {
            row,
            y,
            height: LINE,
            start_buffer_pos: Some(LispCharPos1::new(line.start)),
            end_buffer_pos: Some(LispCharPos1::new(line.end)),
            end_source: line.end_source,
            ..Default::default()
        });
        snapshot.body_rows.push(PresentedBodyRowSnapshot {
            output_row: row,
            body_row: row,
            body_y: y,
        });
    }
    let rows: Vec<_> = lines
        .into_iter()
        .map(|line| MatrixRow::new(line.row))
        .collect();
    snapshot.shown_rows = Some(ShownRows::new(
        &rows,
        CELL,
        LINE as f32,
        TextGeometryUnits::Pixels,
        LineBreaks::AtEdge,
    ));
    snapshot
}

fn part_posn(snapshot: &WindowDisplaySnapshot, part: WindowPart, x: i64, y: i64) -> Posn {
    let at = part.walk_coordinate(x, y, 8, 0);
    tuple(
        &snapshot
            .window_posn(part, x, at, GlyphChoice::Under)
            .unwrap(),
    )
}

fn text_posn(snapshot: &WindowDisplaySnapshot, x: i64, y: i64) -> Posn {
    part_posn(snapshot, WindowPart::Text, x + 8, y)
}

fn closest_point(snapshot: &WindowDisplaySnapshot, x: i64) -> (i64, i64, i64) {
    let at = TextAreaCoordinate::new(x, 3, 0);
    let posn = snapshot
        .window_posn(WindowPart::Text, x + 8, at, GlyphChoice::Closest)
        .unwrap();
    (posn.point.as_i64(), posn.col, posn.dx)
}

fn tuple(posn: &WindowPosn<'_>) -> Posn {
    (
        posn.point.as_i64(),
        posn.col,
        posn.row,
        posn.dx,
        posn.dy,
        posn.width,
        posn.height,
    )
}

/// "abcdef\nghi\n\nlast"
fn plain() -> WindowDisplaySnapshot {
    window(vec![
        newline(1, 6),
        newline(8, 3),
        newline(12, 0),
        last_line(13, 4),
    ])
}

#[test]
fn offset_counts_from_the_glyph_under_the_click() {
    let plain = plain();
    assert_eq!(text_posn(&plain, 3, 3), (1, 0, 0, 3, 3, 7, 14));
    assert_eq!(text_posn(&plain, 9, 3), (2, 1, 0, 2, 3, 7, 14));
    assert_eq!(text_posn(&plain, 38, 3), (6, 5, 0, 3, 3, 7, 14));
}

#[test]
fn columns_go_on_past_the_line_end() {
    let plain = plain();
    assert_eq!(text_posn(&plain, 87, 3), (7, 12, 0, 45, 3, 7, 14));
    assert_eq!(text_posn(&plain, 38, 18), (11, 5, 1, 17, 4, 7, 14));
    assert_eq!(text_posn(&plain, 38, 32), (12, 5, 2, 38, 4, 7, 14));
}

#[test]
fn a_click_below_the_text_means_the_end_of_the_buffer() {
    let plain = plain();
    // The last line has no newline, so its last glyph's width still counts.
    assert_eq!(text_posn(&plain, 0, 117), (17, 4, 3, -28, 75, 7, 14));
    assert_eq!(text_posn(&plain, 38, 117), (17, 4, 3, 10, 75, 7, 14));
    assert_eq!(text_posn(&plain, 213, 117), (17, 29, 3, 185, 75, 7, 14));
}

#[test]
fn the_first_column_of_a_numbered_line_precedes_its_number() {
    let mut row = newline(1, 6);
    row.row.glyphs[GlyphArea::Text.index()].splice(
        0..0,
        (0..4).map(|_| {
            Glyph::char_with_provenance('1', FaceId::new(0), GlyphProvenance::Mark)
                .with_pixel_width(CELL)
        }),
    );
    let mut numbered = window(vec![row]);
    numbered.line_number_cols = 4;
    assert_eq!(text_posn(&numbered, 0, 3), (1, 0, 0, 0, 3, 7, 14));
    assert_eq!(text_posn(&numbered, 3, 3), (1, 4, 0, -25, 3, 7, 14));
    assert_eq!(text_posn(&numbered, 38, 3), (2, 5, 0, 3, 3, 7, 14));
    assert_eq!(text_posn(&numbered, 87, 3), (7, 12, 0, 17, 3, 7, 14));
}

#[test]
fn a_line_scrolled_out_of_view_ends_left_of_the_text() {
    let hidden = |mut line: Line, gap_px: f32, last_advance_px: f32| {
        line.row.glyphs[GlyphArea::Text.index()].clear();
        line.row.hidden_line_end = Some(HiddenLineEnd {
            gap_px,
            last_advance_px,
        });
        line.start = line.end;
        line
    };
    let scrolled = window(vec![
        hidden(newline(18, 3), 7.0, 7.0),
        hidden(newline(22, 0), 28.0, 0.0),
        hidden(last_line(44, 4), 0.0, 7.0),
    ]);
    assert_eq!(text_posn(&scrolled, 0, 4), (21, 1, 0, 7, 4, 7, 14));
    assert_eq!(text_posn(&scrolled, 38, 4), (21, 6, 0, 45, 4, 7, 14));
    assert_eq!(text_posn(&scrolled, 9, 18), (22, 5, 1, 37, 4, 7, 14));
    assert_eq!(text_posn(&scrolled, 213, 33), (48, 29, 2, 213, 5, 7, 14));
}

#[test]
fn a_right_to_left_line_is_read_from_its_right_edge() {
    // The array runs from left to right, so the first character is last.
    let mut row = newline(10, 3);
    row.row.glyphs[GlyphArea::Text.index()].reverse();
    row.row.reversed_p = true;
    let mut end = last_line(14, 0);
    end.row.reversed_p = true;
    let rtl = window(vec![row, end]);
    assert_eq!(text_posn(&rtl, 0, 3), (13, 79, 0, 538, 3, 7, 14));
    // The rightmost pixel is the first character.
    let first = text_posn(&rtl, 559, 3);
    assert_eq!((first.0, first.1, first.3), (10, 0, 0));
    assert_eq!(text_posn(&rtl, 0, 17), (14, 79, 1, 559, 3, 553, 14));
}

#[test]
fn a_wrapped_line_has_no_end_of_its_own() {
    let wrapped = window(vec![
        line(1, &[CELL; 80], DisplayRowEndSource::Buffer),
        last_line(81, 2),
    ]);
    assert_eq!(text_posn(&wrapped, 559, 3), (80, 79, 0, 6, 3, 7, 14));
    // The right fringe is behind the last column, where the next row starts.
    assert_eq!(
        part_posn(&wrapped, WindowPart::RightFringe, 570, 3),
        (81, 0, 0, 10, 3, 0, 14)
    );
}

#[test]
fn the_closest_glyph_is_the_one_whose_edge_is_nearer() {
    let wide = window(vec![line(
        1,
        &[CELL, 42.0, CELL],
        DisplayRowEndSource::BufferNewline,
    )]);
    assert_eq!(closest_point(&wide, 27), (2, 1, 20));
    // The offset still counts from the click, so it is negative.
    assert_eq!(closest_point(&wide, 29), (3, 2, -20));
    assert_eq!(closest_point(&wide, 54), (4, 3, -2));
}

#[test]
fn the_parts_around_the_text_have_their_own_offsets() {
    let plain = plain();
    assert_eq!(
        part_posn(&plain, WindowPart::LeftFringe, 2, 18),
        (8, 0, 1, 2, 18, 7, 14)
    );
    assert_eq!(
        part_posn(&plain, WindowPart::RightFringe, 570, 18),
        (11, 0, 1, 10, 18, 7, 14)
    );
    // The border reaches down beside the mode line, below the text area.
    let two_lines = window(vec![newline(1, 3), newline(5, 3), last_line(9, 0)]);
    assert_eq!(
        part_posn(&two_lines, WindowPart::VerticalBorder, 592, 485),
        (9, 0, 2, 0, 485, 1, 14)
    );
    let bar = part_posn(&plain, WindowPart::VerticalScrollBar, 580, 18);
    assert_eq!((bar.0, bar.3, bar.4, bar.5), (11, 580, 18, 15));
}

#[test]
fn an_empty_margin_answers_by_the_row() {
    let mut margins = plain();
    margins.regions.left_margin = Some(Rect::new(0.0, 0.0, 21.0, 476.0));
    margins.regions.left_fringe = Some(Rect::new(21.0, 0.0, 8.0, 476.0));
    margins.regions.text_body = Rect::new(29.0, 0.0, 525.0, 476.0);
    let posn = |x, y| {
        let part = WindowPart::LeftMargin;
        let at = part.walk_coordinate(x, y, 29, 0);
        tuple(
            &margins
                .window_posn(part, x, at, GlyphChoice::Under)
                .unwrap(),
        )
    };
    assert_eq!(posn(2, 18), (8, 0, 1, 2, 4, 0, 14));
    // Below the text the margin is one blank as wide as itself.
    assert_eq!(posn(2, 131), (17, 0, 9, 2, 5, 21, 14));
}

/// GNU 31.1 for "abc" in a right-to-left paragraph: `posn-at-point` gives 545,
/// 552 and 559 for the letters, 538 for the newline, and 559 on a blank line.
#[test]
fn positions_of_a_reversed_row_count_from_its_right_edge() {
    let reversed = |mut line: Line| {
        line.row.reversed_p = true;
        for glyph in &mut line.row.glyphs[GlyphArea::Text.index()] {
            glyph.bidi_level = 2;
        }
        line
    };
    let snapshot = window(vec![
        reversed(newline(1, 3)),
        reversed(newline(5, 0)),
        newline(6, 3),
    ]);
    let x = |row, position: Option<i64>, logical_x| {
        snapshot.visual_x(row, position.map(LispCharPos1::new), logical_x)
    };
    // The letters are shown left to right, so the last one is nearest the
    // right edge, whatever the layout had come to when it reached it.
    assert_eq!(
        [x(0, Some(1), 0), x(0, Some(2), 7), x(0, Some(3), 14)],
        [545, 552, 559]
    );
    assert_eq!(x(0, Some(4), 21), 538);
    assert_eq!(x(1, Some(5), 0), 559);
    assert_eq!(x(1, None, 0), 559);
    // A left-to-right row keeps the layout's own answer.
    assert_eq!(x(2, Some(7), 7), 7);
}

/// A terminal window: its cells are the pixels, and each row holds GLYPHS.
fn terminal(rows: Vec<(GlyphRow, i64, i64, DisplayRowEndSource)>) -> WindowDisplaySnapshot {
    let lines = rows
        .into_iter()
        .map(|(row, start, end, end_source)| Line {
            row,
            start,
            end,
            end_source,
        })
        .collect();
    let mut snapshot = window(lines);
    snapshot.regions.outer = Rect::new(0.0, 0.0, 40.0, 38.0);
    snapshot.regions.text_body = Rect::new(0.0, 0.0, 40.0, 37.0);
    snapshot.regions.left_fringe = None;
    snapshot.regions.right_fringe = None;
    snapshot.regions.right_scroll_bar = None;
    for (y, (row, body)) in (0..).zip(snapshot.rows.iter_mut().zip(&mut snapshot.body_rows)) {
        (row.y, row.height, body.body_y) = (y, 1, y);
    }
    let shown = snapshot.shown_rows.take().unwrap();
    snapshot.shown_rows = Some(ShownRows::new(
        &shown.rows,
        1.0,
        1.0,
        TextGeometryUnits::TerminalCells,
        LineBreaks::AtEdge,
    ));
    snapshot
}

fn cells(glyphs: Vec<Glyph>) -> GlyphRow {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    row.glyphs[GlyphArea::Text.index()] = glyphs;
    row
}

fn mark(ch: char) -> Glyph {
    Glyph::char_with_provenance(ch, FaceId::new(0), GlyphProvenance::Mark).with_pixel_width(1.0)
}

/// Queries a cell of the text area, which starts at the window's corner.
fn cell_posn(snapshot: &WindowDisplaySnapshot, x: i64, y: i64) -> Posn {
    let at = TextAreaCoordinate::new(x, y, 0);
    tuple(
        &snapshot
            .window_posn(WindowPart::Text, x, at, GlyphChoice::Under)
            .unwrap(),
    )
}

/// GNU 31.1 on a terminal, "ab\tcd".
#[test]
fn each_cell_of_a_terminal_tab_is_an_element() {
    let row = cells(vec![
        glyph(1, 1.0),
        glyph(2, 1.0),
        glyph(3, 6.0),
        glyph(4, 1.0),
        glyph(5, 1.0),
    ]);
    let tab = terminal(vec![(row, 1, 6, DisplayRowEndSource::BufferNewline)]);
    assert_eq!(cell_posn(&tab, 2, 0), (3, 2, 0, 0, 0, 1, 0));
    assert_eq!(cell_posn(&tab, 7, 0), (3, 7, 0, 0, 0, 1, 0));
    assert_eq!(cell_posn(&tab, 8, 0), (4, 8, 0, 0, 0, 1, 0));
    assert_eq!(cell_posn(&tab, 12, 0), (6, 12, 0, 2, 0, 1, 0));
}

/// GNU 31.1 on a terminal, a wrapped line of a right-to-left paragraph beside
/// another window: 38 characters and the mark over the next one.
#[test]
fn the_mark_of_a_reversed_terminal_row_stands_for_the_character_under_it() {
    let mut glyphs: Vec<_> = (1..=38).map(|position| glyph(position, 1.0)).collect();
    glyphs.push(mark('/'));
    glyphs.reverse();
    let mut row = cells(glyphs);
    row.reversed_p = true;
    let rtl = terminal(vec![(row, 1, 39, DisplayRowEndSource::Buffer)]);
    assert_eq!(cell_posn(&rtl, 0, 0), (39, 38, 0, 1, 0, 1, 0));
    assert_eq!(cell_posn(&rtl, 1, 0), (39, 38, 0, 0, 0, 1, 0));
    assert_eq!(cell_posn(&rtl, 2, 0), (38, 37, 0, 0, 0, 1, 0));
    assert_eq!(cell_posn(&rtl, 39, 0), (1, 0, 0, 0, 0, 1, 0));
}

/// GNU 31.1 on a terminal, a row of "word word ..." that ends with the space
/// at position 35.
#[test]
fn behind_a_word_break_the_space_before_it_answers() {
    let mut glyphs: Vec<_> = (1..=35).map(|position| glyph(position, 1.0)).collect();
    glyphs.push(mark('\\'));
    let mut wrapped = terminal(vec![(cells(glyphs), 1, 35, DisplayRowEndSource::Buffer)]);
    if let Some(shown) = &mut wrapped.shown_rows {
        shown.line_breaks = LineBreaks::BetweenWords;
    }
    assert_eq!(cell_posn(&wrapped, 34, 0), (35, 34, 0, 0, 0, 1, 0));
    assert_eq!(cell_posn(&wrapped, 35, 0), (35, 34, 0, 1, 0, 1, 0));
    assert_eq!(cell_posn(&wrapped, 38, 0), (35, 37, 0, 4, 0, 1, 0));
}

/// GNU 31.1 on a terminal, a line that starts left of the window and has a
/// number four cells wide before TEXT.
fn scrolled_and_numbered(
    text: Vec<Glyph>,
    scrolled_start: Option<ScrolledLineStart>,
    start: i64,
    end: i64,
) -> WindowDisplaySnapshot {
    let mut row = cells(
        [mark('$'), mark(' '), mark('1'), mark(' ')]
            .into_iter()
            .chain(text)
            .collect(),
    );
    row.truncated_left = true;
    let mut snapshot = terminal(vec![(row, start, end, DisplayRowEndSource::BufferNewline)]);
    snapshot.line_number_cols = 4;
    snapshot.rows[0].scrolled_start = scrolled_start;
    snapshot
}

/// "a\tbcd" scrolled by five columns, which leaves three cells of the tab.
#[test]
fn the_cells_of_a_tab_at_the_edge_precede_the_line_number() {
    let text = vec![glyph(2, 3.0), glyph(3, 1.0), glyph(4, 1.0), glyph(5, 1.0)];
    let begin = ScrolledLineStart {
        first_pos: Some(LispCharPos1::new(2)),
        first_x: -4,
        first_end: 3,
        rest_shown_x: 7,
        lag: 2,
    };
    let tab = scrolled_and_numbered(text, Some(begin), 2, 6);
    let asked = |x| {
        let (point, col, _, dx, ..) = cell_posn(&tab, x, 0);
        (point, col, dx)
    };
    assert_eq!(
        [asked(0), asked(1), asked(2)],
        [(2, 0, 0), (2, 5, 0), (2, 6, 0)]
    );
    // The number has no cell of its own, so the next character answers.
    assert_eq!(
        [asked(3), asked(4), asked(5)],
        [(3, 7, -2), (3, 7, -1), (3, 7, 0)]
    );
    assert_eq!(
        [asked(6), asked(8), asked(9)],
        [(4, 8, 0), (6, 10, 0), (6, 11, 1)]
    );
    let x = |position, shown_x| tab.visual_x(0, Some(LispCharPos1::new(position)), shown_x);
    assert_eq!([x(2, 4), x(3, 7), x(4, 8), x(6, 10)], [4, 5, 6, 8]);
    let shown = |x| ScrolledPlace::ShownAt(x);
    assert_eq!(begin.place_at(2), ScrolledPlace::First);
    assert_eq!(
        [4, 5, 6].map(|x| begin.place_at(x)),
        [shown(7), shown(7), shown(8)]
    );
}

/// "ab漢字x漢" scrolled by three columns, through the middle of 漢.
#[test]
fn the_hidden_cell_of_a_wide_character_is_not_counted() {
    let text = vec![glyph(3, 2.0), glyph(4, 2.0), glyph(5, 1.0), glyph(6, 2.0)];
    let begin = ScrolledLineStart {
        first_pos: Some(LispCharPos1::new(3)),
        first_x: -1,
        first_end: 1,
        rest_shown_x: 6,
        lag: 1,
    };
    let wide = scrolled_and_numbered(text, Some(begin), 3, 7);
    let asked = |x| {
        let (point, col, _, dx, ..) = cell_posn(&wide, x, 0);
        (point, col, dx)
    };
    assert_eq!(
        [asked(0), asked(1), asked(5)],
        [(3, 0, 0), (4, 5, -4), (4, 5, 0)]
    );
    assert_eq!(
        [asked(6), asked(7), asked(8)],
        [(4, 6, 0), (5, 7, 0), (6, 8, 0)]
    );
    let x = |position, shown_x| wide.visual_x(0, Some(LispCharPos1::new(position)), shown_x);
    assert_eq!([x(4, 6), x(5, 8), x(6, 9)], [5, 7, 8]);
}

#[test]
fn the_end_of_a_hidden_line_is_left_of_the_edge() {
    let mut row = cells(vec![mark('$'), mark(' '), mark('3'), mark(' ')]);
    row.truncated_left = true;
    row.hidden_line_end = Some(HiddenLineEnd {
        gap_px: 2.0,
        last_advance_px: 1.0,
    });
    let mut hidden = terminal(vec![(row, 24, 24, DisplayRowEndSource::BufferNewline)]);
    hidden.line_number_cols = 4;
    let x = |shown_x| hidden.visual_x(0, Some(LispCharPos1::new(24)), shown_x);
    assert_eq!(x(4), -2);
    // The number of such a line has no place at all.
    assert_eq!(cell_posn(&hidden, 3, 0), (24, 5, 0, 5, 0, 1, 0));
    // A position the scroll hides has its place already.
    assert_eq!(x(-4), -4);
}

/// GNU 31.1 on a graphical frame, "a\tbcd" scrolled by five columns: the tab
/// keeps its whole width and the offset counts from where it begins.
#[test]
fn a_graphical_tab_cut_by_the_edge_begins_left_of_it() {
    let mut row = line(
        2,
        &[21.0, CELL, CELL, CELL],
        DisplayRowEndSource::BufferNewline,
    );
    row.row.truncated_left = true;
    let mut cut = window(vec![row]);
    cut.rows[0].scrolled_start = Some(ScrolledLineStart {
        first_pos: Some(LispCharPos1::new(2)),
        first_x: -28,
        first_end: 21,
        rest_shown_x: 21,
        lag: 0,
    });
    assert_eq!(text_posn(&cut, 0, 3), (2, 0, 0, 28, 3, 49, 14));
    assert_eq!(text_posn(&cut, 9, 3), (2, 0, 0, 37, 3, 49, 14));
    assert_eq!(text_posn(&cut, 23, 3), (3, 1, 0, 2, 3, 7, 14));
}

#[test]
fn chrome_line_hit_reads_stretch_and_variable_width_glyphs_from_shown_rows() {
    use crate::emacs_core::eval::data::window_state::{ChromeLineUnits, WindowChromeLine};

    let mut mode_row = GlyphRow::new(GlyphRowRole::ModeLine);
    mode_row.glyphs[GlyphArea::Text.index()] = vec![
        glyph(1, 7.0),  // col 0: x 0..7
        glyph(2, 21.0), // col 1: 3-cell stretch, x 7..28
        glyph(3, 12.0), // col 2: variable-pitch glyph, x 28..40
    ];
    let mut header_row = GlyphRow::new(GlyphRowRole::HeaderLine);
    header_row.glyphs[GlyphArea::Text.index()] = vec![
        glyph(1, 14.0), // col 0: wide glyph, x 0..14
        glyph(2, 7.0),  // col 1: x 14..21
    ];

    let mut snapshot = WindowDisplaySnapshot {
        regions_materialized: true,
        header_line_height: LINE,
        mode_line_height: LINE,
        ..Default::default()
    };
    let window_height = 5 * LINE; // header(0..14), 3 text rows, mode(56..70)
    snapshot.rows.push(DisplayRowSnapshot {
        row: 0,
        y: 0,
        height: LINE,
        start_x: 0,
        end_x: 21,
        end_col: 3,
        ..Default::default()
    });
    snapshot.rows.push(DisplayRowSnapshot {
        row: 4,
        y: 4 * LINE,
        height: LINE,
        start_x: 0,
        end_x: 40,
        end_col: 5,
        ..Default::default()
    });
    snapshot.shown_rows = Some(ShownRows::new(
        &[MatrixRow::new(header_row), MatrixRow::new(mode_row)],
        CELL,
        LINE as f32,
        TextGeometryUnits::Pixels,
        LineBreaks::AtEdge,
    ));

    let units = ChromeLineUnits::graphical(CELL as i64, LINE);

    // Inside the 21px stretch glyph at col 1 (x = 17 => dx = 10, width = 21).
    let on_stretch = snapshot.chrome_line_hit(
        WindowChromeLine::ModeLine,
        17,
        4 * LINE + 3,
        window_height,
        units,
    );
    assert_eq!(
        (
            on_stretch.col,
            on_stretch.row,
            on_stretch.dx,
            on_stretch.dy,
            on_stretch.width,
            on_stretch.height
        ),
        (1, 3, 10, 3, 21, LINE)
    );

    // On the variable-pitch glyph after the stretch: col is 2 (glyph count),
    // NOT 4 (pixel division by 7).
    let after_stretch = snapshot.chrome_line_hit(
        WindowChromeLine::ModeLine,
        32,
        4 * LINE + 5,
        window_height,
        units,
    );
    assert_eq!(
        (
            after_stretch.col,
            after_stretch.dx,
            after_stretch.width,
            after_stretch.height
        ),
        (2, 4, 12, LINE)
    );

    // Past the end of the mode line: extra columns count by default cell width
    // with width = 0 and height = row_height (GNU `src/dispnew.c:6495-6498`).
    let past_eol = snapshot.chrome_line_hit(
        WindowChromeLine::ModeLine,
        55,
        4 * LINE + 2,
        window_height,
        units,
    );
    assert_eq!(
        (past_eol.col, past_eol.dx, past_eol.width, past_eol.height),
        (5, 15, 0, LINE)
    );

    // Header line row index is -1 above text; wide glyph counts as 1 GUI glyph.
    let on_header =
        snapshot.chrome_line_hit(WindowChromeLine::HeaderLine, 16, 4, window_height, units);
    assert_eq!(
        (
            on_header.col,
            on_header.row,
            on_header.dx,
            on_header.dy,
            on_header.width,
            on_header.height
        ),
        (1, -1, 2, 4, 7, LINE)
    );
}

#[test]
fn terminal_chrome_line_hit_counts_cells_and_reports_zero_glyph_height() {
    use crate::emacs_core::eval::data::window_state::{ChromeLineUnits, WindowChromeLine};

    let mut mode_row = GlyphRow::new(GlyphRowRole::ModeLine);
    mode_row.glyphs[GlyphArea::Text.index()] = vec![
        glyph(1, 1.0), // cell 0
        glyph(2, 2.0), // wide glyph spanning cells 1..3
        glyph(3, 1.0), // cell 3
    ];
    let mut snapshot = WindowDisplaySnapshot {
        regions_materialized: true,
        mode_line_height: 1,
        ..Default::default()
    };
    snapshot.rows.push(DisplayRowSnapshot {
        row: 4,
        y: 4,
        height: 1,
        start_x: 0,
        end_x: 4,
        end_col: 4,
        ..Default::default()
    });
    snapshot.shown_rows = Some(ShownRows::new(
        &[MatrixRow::new(mode_row)],
        1.0,
        1.0,
        TextGeometryUnits::TerminalCells,
        LineBreaks::AtEdge,
    ));

    let units = ChromeLineUnits::terminal();
    // Second cell of the wide glyph is cell 2, width 1, height 0.
    let wide_second = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, 2, 4, 5, units);
    assert_eq!(
        (
            wide_second.col,
            wide_second.row,
            wide_second.dx,
            wide_second.dy,
            wide_second.width,
            wide_second.height
        ),
        (2, 4, 0, 0, 1, 0)
    );
    // Cell after the wide glyph is cell 3.
    let after_wide = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, 3, 4, 5, units);
    assert_eq!(
        (after_wide.col, after_wide.width, after_wide.height),
        (3, 1, 0)
    );
    // Past EOL on terminal: width 0, height = row_height (1).
    let past_eol = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, 7, 4, 5, units);
    assert_eq!(
        (past_eol.col, past_eol.dx, past_eol.width, past_eol.height),
        (7, 3, 0, 1)
    );
}

#[test]
fn chrome_line_hit_splits_trailing_fill_and_finds_mode_line_above_bottom_divider() {
    use crate::emacs_core::eval::data::window_state::{ChromeLineUnits, WindowChromeLine};

    let mut mode_row = GlyphRow::new(GlyphRowRole::ModeLine);
    mode_row.glyphs[GlyphArea::Text.index()] = vec![
        glyph(1, 8.0),
        glyph(2, 24.0), // 3-cell stretch at x 8..32
        Glyph::stretch_with_provenance(40, FaceId::new(0), GlyphProvenance::line_end())
            .with_pixel_width(320.0), // trailing fill at x 32..352
    ];

    let mut snapshot = WindowDisplaySnapshot {
        regions_materialized: true,
        mode_line_height: 17,
        ..Default::default()
    };
    // Window has a 4px bottom divider below the mode line (mode line at y 472..489,
    // bottom divider at y 489..493, total window height = 493).
    snapshot.regions.outer = Rect::new(0.0, 0.0, 352.0, 493.0);
    snapshot.regions.mode_line = Some(Rect::new(0.0, 472.0, 352.0, 17.0));
    snapshot.regions.bottom_divider = Some(Rect::new(0.0, 489.0, 352.0, 4.0));
    snapshot.rows.push(DisplayRowSnapshot {
        row: 28,
        y: 472,
        height: 17,
        start_x: 0,
        end_x: 352,
        end_col: 42,
        ..Default::default()
    });
    snapshot.shown_rows = Some(ShownRows::new(
        &[MatrixRow::new(mode_row)],
        8.0,
        17.0,
        TextGeometryUnits::Pixels,
        LineBreaks::AtEdge,
    ));

    let units = ChromeLineUnits::graphical(8, 17);
    // Click inside the 24px stretch at x=18 => col=1, dx=10, dy=3, width=24, height=17.
    let on_stretch = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, 18, 475, 493, units);
    assert_eq!(
        (
            on_stretch.col,
            on_stretch.dx,
            on_stretch.dy,
            on_stretch.width,
            on_stretch.height
        ),
        (1, 10, 3, 24, 17)
    );
    // Click 90px into the trailing fill (x = 32 + 90 = 122 => 11 cells of 8px, dx = 2).
    let in_fill = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, 122, 475, 493, units);
    assert_eq!(
        (
            in_fill.col,
            in_fill.dx,
            in_fill.dy,
            in_fill.width,
            in_fill.height
        ),
        (13, 2, 3, 8, 17)
    );
    // Click past the 320px (40-cell) trailing fill: col advances by all 40 fill
    // cells (2 + 40 + 1 = 43) instead of dropping back to 3 + 1.
    let past_fill = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, 362, 475, 493, units);
    assert_eq!(
        (
            past_fill.col,
            past_fill.dx,
            past_fill.dy,
            past_fill.width,
            past_fill.height
        ),
        (43, 10, 3, 0, 17)
    );
}

#[test]
fn string_newline_row_end_reports_cell_extent_and_string_newline_index() {
    use crate::emacs_core::eval::Context;
    use crate::emacs_core::eval::data::window_state::{
        PresentedDisplayStringGlyph, PresentedWindowDisplayStrings,
    };
    use neomacs_display_protocol::glyph_matrix::GlyphStringSourceId;
    use neovm_value::tagged::transport::SharedRoot;
    use neovm_value::value::Value;

    let ctx = Context::new(crate::test_utils::unit_runtime());
    let source = GlyphStringSourceId::from_index(0).expect("string source id 0");
    // SAFETY: `Value::string` is allocated in `ctx`'s active tagged heap and
    // dropped before `ctx`.
    let root = unsafe { SharedRoot::new(&ctx.tagged_heap, Value::string("AB\nCD")) };

    for end_source in [
        DisplayRowEndSource::OverlayBeforeString,
        DisplayRowEndSource::DisplayStringNewline,
    ] {
        let mut row = GlyphRow::new(GlyphRowRole::Text);
        row.ends_in_newline_from_string = true;
        row.glyphs[GlyphArea::Text.index()] = vec![
            glyph(1, CELL),
            Glyph::char_with_provenance('A', FaceId::new(0), GlyphProvenance::string(source, 0))
                .with_pixel_width(CELL),
            Glyph::char_with_provenance('B', FaceId::new(0), GlyphProvenance::string(source, 1))
                .with_pixel_width(CELL),
        ];
        let mut snapshot = window(vec![Line {
            row,
            start: 1,
            end: 2,
            end_source,
        }]);
        snapshot.display_strings = PresentedWindowDisplayStrings::new(
            vec![root.clone()],
            vec![
                PresentedDisplayStringGlyph {
                    row: 0,
                    x: CELL as i64,
                    col: 1,
                    string_index: 0,
                    charpos: 0,
                    buffer_pos: LispCharPos1::new(2),
                },
                PresentedDisplayStringGlyph {
                    row: 0,
                    x: (2.0 * CELL) as i64,
                    col: 2,
                    string_index: 0,
                    charpos: 1,
                    buffer_pos: LispCharPos1::new(2),
                },
            ],
        );

        // Click past EOL on row 0 (x = 6 * CELL = 42): must report the newline
        // cell's (CELL, LINE) extent AND the string's newline charpos (2).
        let at = TextAreaCoordinate::new(6 * CELL as i64, 0, 0);
        let posn = snapshot
            .window_posn(
                WindowPart::Text,
                8 + 6 * CELL as i64,
                at,
                GlyphChoice::Under,
            )
            .expect("posn past string newline");
        assert_eq!(
            posn.point,
            LispCharPos1::new(2),
            "end_source={end_source:?}"
        );
        assert_eq!(posn.col, 6, "end_source={end_source:?}");
        assert_eq!(posn.row, 0, "end_source={end_source:?}");
        assert_eq!(posn.dx, 3 * CELL as i64, "end_source={end_source:?}");
        assert_eq!(posn.width, CELL as i64, "end_source={end_source:?}");
        assert_eq!(posn.height, LINE, "end_source={end_source:?}");
        assert_eq!(
            posn.string.map(|(_, idx)| idx),
            Some(2),
            "end_source={end_source:?}"
        );
    }
    drop(root);
    drop(ctx);
}
