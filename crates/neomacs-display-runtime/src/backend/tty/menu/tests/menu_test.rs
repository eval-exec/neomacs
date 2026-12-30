use super::*;
use crate::backend::tty::rif::CellAttrs;
use neomacs_display_protocol::menu::{TerminalMenuCell, TerminalMenuGlyph};

const FACE: CellAttrs = CellAttrs {
    fg: None,
    bg: None,
    bold: false,
    italic: false,
    underline: 0,
    underline_color: None,
    strikethrough: false,
    inverse: true,
};

/// A terminal that shows TEXT on every row.
fn screen(text: &str, height: usize) -> TtyRif {
    let mut rif = TtyRif::new(text.len(), height);
    fill(&mut rif, 0..height, text);
    rif.diff_and_render();
    rif
}

fn fill(rif: &mut TtyRif, rows: std::ops::Range<usize>, text: &str) {
    for row in rows {
        for (col, ch) in text.chars().enumerate() {
            rif.desired.set(row, col, ch, CellAttrs::default(), false);
        }
    }
}

fn picture(rows: &[(usize, usize, &str)]) -> TerminalMenuPicture {
    let glyph = |base: char| TerminalMenuGlyph {
        base,
        marks: String::new(),
        columns: if base == '字' { 2 } else { 1 },
    };
    TerminalMenuPicture {
        rows: rows
            .iter()
            .map(|&(row, column, text)| TerminalMenuRow {
                start: TerminalMenuCell { row, column },
                glyphs: text.chars().map(glyph).collect(),
                attrs: FACE,
            })
            .collect(),
        cursor: TerminalMenuCell { row: 0, column: 0 },
    }
}

/// The cells PICTURE writes, as (row, column, text, on the menu).
fn shown(rif: &mut TtyRif, rows: &[(usize, usize, &str)]) -> Vec<(usize, usize, String, bool)> {
    let mut written = Vec::new();
    rif.show_menu(&picture(rows), |runs| {
        for run in runs {
            for part in run.cells.chunk_by(|a, b| a.attrs() == b.attrs()) {
                let text = part.iter().filter(|cell| !cell.padding());
                let col = run.cells.as_ptr_range().start;
                let offset = (part.as_ptr() as usize - col as usize) / size_of::<TtyCell>();
                written.push((
                    run.row,
                    run.col + offset,
                    text.map(TtyCell::ch).collect(),
                    part[0].attrs() == FACE,
                ));
            }
        }
        Ok(())
    })
    .unwrap();
    written
}

fn on(row: usize, col: usize, text: &str) -> (usize, usize, String, bool) {
    (row, col, text.to_owned(), true)
}

fn behind(row: usize, col: usize, text: &str) -> (usize, usize, String, bool) {
    (row, col, text.to_owned(), false)
}

#[test]
fn a_closed_pane_uncovers_the_screen_behind_it() {
    let mut rif = screen("abcdefgh", 3);
    assert_eq!(
        shown(&mut rif, &[(0, 1, "XX"), (0, 3, "YY"), (1, 3, "ZZ")]),
        [on(0, 1, "XXYY"), on(1, 3, "ZZ")]
    );
    assert_eq!(
        shown(&mut rif, &[(0, 1, "XX")]),
        [behind(0, 3, "de"), behind(1, 3, "de")]
    );
    assert_eq!(shown(&mut rif, &[(0, 1, "XX")]), []);
}

#[test]
fn a_menu_covers_wide_characters_whole() {
    let mut rif = screen("abcdefgh", 1);
    assert_eq!(shown(&mut rif, &[(0, 2, "字X")]), [on(0, 2, "字X")]);
    // The second row covers half of the wide character.
    assert_eq!(
        shown(&mut rif, &[(0, 2, "字X"), (0, 3, "YY")]),
        [on(0, 2, " YY")]
    );
    assert_eq!(shown(&mut rif, &[]), [behind(0, 2, "cde")]);
}

#[test]
fn a_frame_behind_the_menu_makes_its_rows_unknown() {
    let mut rif = screen("abcdefgh", 3);
    shown(&mut rif, &[(0, 1, "XX"), (1, 1, "YY")]);
    fill(&mut rif, 0..2, "abcdefgh");
    fill(&mut rif, 2..3, "message ");
    rif.diff_and_render();
    assert_eq!(
        shown(&mut rif, &[(0, 1, "XX"), (1, 1, "YY")]),
        [behind(2, 0, "message ")]
    );
}

#[test]
fn a_failed_write_is_repeated_whole() {
    let mut rif = screen("abc", 1);
    let failed = rif.show_menu(&picture(&[(0, 0, "X")]), |_| {
        Err(io::Error::other("the terminal is gone"))
    });
    assert!(failed.is_err());
    assert_eq!(
        shown(&mut rif, &[(0, 0, "X")]),
        [on(0, 0, "X"), behind(0, 1, "bc")]
    );
}

#[test]
fn a_closed_menu_is_painted_over() {
    let mut rif = screen("abc", 1);
    shown(&mut rif, &[(0, 0, "X")]);
    rif.close_menu();
    fill(&mut rif, 0..1, "abc");
    rif.diff_and_render();
    let output = String::from_utf8(rif.take_output()).unwrap();
    assert!(output.contains("abc"), "{output:?}");
}
