use super::*;
use crate::backend::tty::rif::CellAttrs;
use crate::backend::tty::rif::painter::TtyPainter;
use neomacs_display_protocol::menu::{TerminalMenuCell, TerminalMenuGlyph};
use std::io;

const MENU_FACE: CellAttrs = CellAttrs {
    fg: None,
    bg: None,
    bold: false,
    italic: false,
    underline: 0,
    underline_color: None,
    strikethrough: false,
    inverse: true,
};

const TOOLTIP_FACE: CellAttrs = CellAttrs {
    fg: None,
    bg: None,
    bold: true,
    italic: false,
    underline: 1,
    underline_color: None,
    strikethrough: false,
    inverse: false,
};

fn screen(text: &str, height: usize) -> TtyRif {
    let mut rif = TtyRif::new(text.len(), height);
    fill(&mut rif, 0..height, text);
    rif.cursor = TerminalCursorState::Visible {
        row: 0,
        col: 0,
        shape: TerminalCursorShape::Block,
    };
    rif.diff_and_render();
    let _ = rif.take_output();
    rif
}

fn fill(rif: &mut TtyRif, rows: std::ops::Range<usize>, text: &str) {
    for row in rows {
        for (col, ch) in text.chars().enumerate() {
            rif.desired.set(row, col, ch, CellAttrs::default(), false);
        }
    }
}

fn picture(rows: &[(usize, usize, &str)], cursor: (usize, usize)) -> TerminalMenuPicture {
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
                attrs: MENU_FACE,
            })
            .collect(),
        cursor: TerminalMenuCell {
            row: cursor.0,
            column: cursor.1,
        },
    }
}

fn tooltip_plane(row: usize, col: usize, text: &str) -> TtyOverlayPlane {
    let cells = text
        .chars()
        .map(|ch| {
            let mut cell = TtyCell::default();
            cell.set_ch(ch);
            cell.set_attrs(TOOLTIP_FACE);
            cell
        })
        .collect();
    TtyOverlayPlane::tooltip(vec![TtyOverlayRow { row, col, cells }])
}

fn row_text(rif: &TtyRif, row: usize) -> String {
    let start = row * rif.current.width;
    rif.current.cells[start..start + rif.current.width]
        .iter()
        .filter(|cell| !cell.padding())
        .map(TtyCell::ch)
        .collect()
}

#[test]
fn closed_menu_pane_uncovers_base_screen_through_single_diff_writer() {
    let mut rif = screen("abcdefgh", 3);

    rif.set_menu_overlay(&picture(
        &[(0, 1, "XX"), (0, 3, "YY"), (1, 3, "ZZ")],
        (1, 3),
    ));
    let ops = rif.plan_for_test();
    assert!(!ops.is_empty(), "first pane should plan writes: {ops:?}");
    assert_eq!(rif.cursor, TerminalCursorState::HiddenAt { row: 1, col: 3 });

    // Re-apply through full diff_and_render so `current` reflects the first pane.
    rif = screen("abcdefgh", 3);
    rif.set_menu_overlay(&picture(
        &[(0, 1, "XX"), (0, 3, "YY"), (1, 3, "ZZ")],
        (1, 3),
    ));
    rif.diff_and_render();
    let bytes = String::from_utf8(rif.take_output()).unwrap();
    assert!(bytes.contains("XXYY"), "{bytes:?}");
    assert!(bytes.contains("ZZ"), "{bytes:?}");
    assert!(
        bytes.contains("\x1b[2;4H"),
        "hidden cursor parked on (1, 3): {bytes:?}"
    );
    assert!(
        !bytes.contains("\x1b[?25h"),
        "menu keeps cursor hidden: {bytes:?}"
    );
    assert_eq!(row_text(&rif, 0), "aXXYYfgh");
    assert_eq!(row_text(&rif, 1), "abcZZfgh");

    // Closing the right pane uncovers `de` on rows 0 and 1.
    rif.set_menu_overlay(&picture(&[(0, 1, "XX")], (0, 1)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "aXXdefgh");
    assert_eq!(row_text(&rif, 1), "abcdefgh");
    assert_eq!(rif.cursor, TerminalCursorState::HiddenAt { row: 0, col: 1 });

    // Repeating the exact same menu picture emits no cell writes.
    rif.set_menu_overlay(&picture(&[(0, 1, "XX")], (0, 1)));
    let ops = rif.plan_for_test();
    assert!(
        ops.is_empty(),
        "unchanged menu picture should emit 0 cell ops: {ops:?}"
    );
}

#[test]
fn menu_overlay_neutralizes_split_wide_characters() {
    let mut rif = screen("abcdefgh", 1);

    rif.set_menu_overlay(&picture(&[(0, 2, "字X")], (0, 2)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "ab字Xfgh");

    // Second menu row overwrites the right half of `字`.
    rif.set_menu_overlay(&picture(&[(0, 2, "字X"), (0, 3, "YY")], (0, 3)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "ab YYfgh");

    // Empty picture uncovers the original base row cleanly.
    rif.set_menu_overlay(&picture(&[], (0, 0)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "abcdefgh");
}

#[test]
fn menu_layer_composites_above_tooltip_and_uncovers_tooltip_on_close() {
    let mut rif = screen("abcdefgh", 2);

    // Show tooltip on row 0 cols 1..6.
    rif.set_tooltip_overlay(tooltip_plane(0, 1, "TIP!!"));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "aTIP!!gh");
    // Tooltip does not steal the visible frame cursor.
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 0,
            col: 0,
            shape: TerminalCursorShape::Block,
        }
    );

    // Open menu overlapping tooltip at row 0 cols 2..5.
    rif.set_menu_overlay(&picture(&[(0, 2, "MMM")], (0, 2)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "aTMMM!gh");
    assert_eq!(rif.cursor, TerminalCursorState::HiddenAt { row: 0, col: 2 });

    // Close menu: tooltip remains intact underneath and cursor returns to base.
    rif.close_menu();
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "aTIP!!gh");
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 0,
            col: 0,
            shape: TerminalCursorShape::Block,
        }
    );

    // Clear tooltip: original base screen is restored.
    rif.clear_tooltip_overlay();
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "abcdefgh");
}

#[test]
fn background_base_update_keeps_active_menu_on_top() {
    let mut rif = screen("abcdefgh", 3);
    rif.set_menu_overlay(&picture(&[(0, 1, "XX"), (1, 1, "YY")], (0, 1)));
    rif.diff_and_render();
    let _ = rif.take_output();

    // Simulate redisplay rasterizing a new base frame while the menu is open.
    fill(&mut rif, 0..2, "abcdefgh");
    fill(&mut rif, 2..3, "message ");
    rif.cursor = TerminalCursorState::Visible {
        row: 2,
        col: 7,
        shape: TerminalCursorShape::Block,
    };
    rif.overlays
        .sync_after_base_rasterize(&mut rif.desired, &mut rif.cursor);
    rif.diff_and_render();
    let _ = rif.take_output();

    assert_eq!(row_text(&rif, 0), "aXXdefgh");
    assert_eq!(row_text(&rif, 1), "aYYdefgh");
    assert_eq!(row_text(&rif, 2), "message ");
    assert_eq!(rif.cursor, TerminalCursorState::HiddenAt { row: 0, col: 1 });

    // Closing the menu restores the UPDATED base frame (including "message ").
    rif.close_menu();
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "abcdefgh");
    assert_eq!(row_text(&rif, 2), "message ");
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 2,
            col: 7,
            shape: TerminalCursorShape::Block,
        }
    );
}

#[test]
fn paint_writer_delivers_hidden_parked_cursor_for_menu_overlay() {
    #[derive(Default)]
    struct CapturePainter {
        rows: Vec<usize>,
        cursor: Option<TerminalCursorState>,
        fail: bool,
    }
    impl TtyPainter for CapturePainter {
        fn begin(&mut self, _: usize, _: usize) -> io::Result<()> {
            Ok(())
        }
        fn row(&mut self, row: usize, _: &[TtyCell]) -> io::Result<()> {
            self.rows.push(row);
            Ok(())
        }
        fn finish(&mut self, cursor: TerminalCursorState) -> io::Result<()> {
            self.cursor = Some(cursor);
            if self.fail {
                Err(io::Error::other("write failed"))
            } else {
                Ok(())
            }
        }
    }

    let mut rif = screen("abc", 2);
    rif.set_menu_overlay(&picture(&[(0, 0, "X")], (0, 0)));

    // Failed write keeps `current` unchanged and forces retry on next paint.
    let mut failing = CapturePainter {
        fail: true,
        ..Default::default()
    };
    assert!(rif.paint(&mut failing).is_err());
    assert_eq!(row_text(&rif, 0), "abc");

    let mut ok = CapturePainter::default();
    rif.paint(&mut ok).unwrap();
    assert_eq!(ok.rows, [0, 1]);
    assert_eq!(
        ok.cursor,
        Some(TerminalCursorState::HiddenAt { row: 0, col: 0 })
    );
    assert_eq!(row_text(&rif, 0), "Xbc");
}

#[test]
fn carry_is_disabled_while_transient_overlay_is_active() {
    let mut rif = screen("abcdefgh", 2);
    assert!(rif.carry_permitted(0));

    rif.set_menu_overlay(&picture(&[(0, 1, "XX")], (0, 1)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert!(!rif.carry_permitted(0));

    // Once the menu closes and the restored base frame renders, carry is
    // permitted again.
    rif.close_menu();
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 0), "abcdefgh");
    assert!(rif.carry_permitted(0));
}
