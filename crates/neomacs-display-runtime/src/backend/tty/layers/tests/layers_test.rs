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
        .sync_after_root_rasterize(&mut rif.desired, &mut rif.cursor);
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

#[test]
fn child_frame_layer_composites_under_tooltip_and_menu_and_restores_root() {
    use neomacs_display_protocol::frame_glyphs::{
        CursorStyle, DisplaySlotId, GlyphRowRole, PhysCursor,
    };
    use neomacs_display_protocol::glyph_matrix::{
        FrameDisplayState, Glyph, GlyphArea, GlyphMatrix, GlyphRow, MatrixRow, WindowMatrixEntry,
    };
    use neomacs_display_protocol::types::{Color, FaceId, Rect};
    use neomacs_display_protocol::{DisplayFrameId, DisplayWindowId};

    let make_frame = |id: u64,
                      parent_id: Option<u64>,
                      x: f32,
                      y: f32,
                      cols: usize,
                      rows: usize,
                      text: &str,
                      cursor_col: Option<f32>| {
        let mut state = FrameDisplayState::new(cols, rows, 1.0, 1.0);
        state.frame_placement = neomacs_display_protocol::PresentedFramePlacement::new(
            DisplayFrameId::new(id),
            state.presentation_id,
            parent_id.map(DisplayFrameId::new),
            neomacs_display_protocol::ParentFrameRect::new(x, y, cols as f32, rows as f32).unwrap(),
            0,
        );
        state.background = Color::rgb(0.0, 0.0, 0.0);
        let mut matrix = GlyphMatrix::new(rows, cols);
        for r in 0..rows {
            let mut row = GlyphRow::new(GlyphRowRole::Text);
            for (i, ch) in text.chars().take(cols).enumerate() {
                row.glyphs[GlyphArea::Text as usize].push(Glyph::char(ch, FaceId::new(0), i));
            }
            matrix.rows[r] = MatrixRow::new(row);
        }
        let window_id = DisplayWindowId::new((id + 100) as i64);
        state.window_matrices.push(WindowMatrixEntry {
            window_id,
            matrix: matrix.seal(),
            pixel_bounds: Rect::new(0.0, 0.0, cols as f32, rows as f32),
            text_pixel_bounds: Rect::new(0.0, 0.0, cols as f32, rows as f32),
            text_clip_bounds: None,
            selected: cursor_col.is_some(),
        });
        state.phys_cursor = cursor_col.map(|col| PhysCursor {
            window_id,
            charpos: 1,
            row: 0,
            col: col as u16,
            slot_id: DisplaySlotId {
                window_id,
                row: 0,
                col: col as u16,
            },
            x: col,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            ascent: 1.0,
            style: CursorStyle::FilledBox,
            color: Color::WHITE,
            cursor_fg: Color::BLACK,
            anchor: None,
        });
        state
    };

    let root = make_frame(1, None, 0.0, 0.0, 12, 5, "rootrootroot", Some(0.0));
    let child = make_frame(2, Some(1), 3.0, 2.0, 4, 1, "CHLD", Some(2.0));

    let mut rif = TtyRif::new(12, 5);
    rif.rasterize_frame_tree(&root, &[child]);
    rif.diff_and_render();
    let _ = rif.take_output();

    assert_eq!(rif.overlays.child_frame_count(), 1);
    assert_eq!(row_text(&rif, 1), "ro+----+root");
    assert_eq!(row_text(&rif, 2), "ro|CHLD|root");
    assert_eq!(row_text(&rif, 3), "ro+----+root");
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 2,
            col: 5,
            shape: TerminalCursorShape::Block,
        },
        "child frame cursor must override root cursor"
    );

    // Layer Tooltip above ChildFrame: preserves child frame cursor.
    rif.set_tooltip_overlay(tooltip_plane(2, 4, "TIP"));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 2), "ro|CTIP|root");
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 2,
            col: 5,
            shape: TerminalCursorShape::Block,
        }
    );

    // Layer Menu above Tooltip and ChildFrame: parks hidden cursor on menu.
    rif.set_menu_overlay(&picture(&[(2, 5, "MM")], (2, 5)));
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 2), "ro|CTMM|root");
    assert_eq!(rif.cursor, TerminalCursorState::HiddenAt { row: 2, col: 5 });

    // Closing Menu uncovers Tooltip and restores child frame cursor.
    rif.close_menu();
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 2), "ro|CTIP|root");
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 2,
            col: 5,
            shape: TerminalCursorShape::Block,
        }
    );

    // Clearing Tooltip uncovers ChildFrame.
    rif.clear_tooltip_overlay();
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(row_text(&rif, 2), "ro|CHLD|root");

    // Re-rasterizing without child frames clears the ChildFrame layer and restores root.
    rif.rasterize_frame_tree(&root, &[]);
    rif.diff_and_render();
    let _ = rif.take_output();
    assert_eq!(rif.overlays.child_frame_count(), 0);
    assert_eq!(row_text(&rif, 2), "rootrootroot");
    assert_eq!(
        rif.cursor,
        TerminalCursorState::Visible {
            row: 0,
            col: 0,
            shape: TerminalCursorShape::Block,
        }
    );
}

#[test]
fn unmarked_unicode_menu_label_keeps_terminal_resolved_advance() {
    let mut rif = screen("abcdefgh", 2);
    rif.set_menu_overlay(&picture(&[(0, 1, "·A")], (0, 1)));
    assert_eq!(
        rif.desired.cells[1].terminal_advance(),
        TerminalAdvance::TerminalResolved,
        "non-ASCII unmarked menu glyph must preserve TerminalResolved advance"
    );
    assert_eq!(
        rif.desired.cells[2].terminal_advance(),
        TerminalAdvance::OneColumn,
        "ASCII menu glyph keeps OneColumn advance"
    );
}

#[test]
fn child_wide_glyph_over_offset_root_wide_glyph_is_not_erased() {
    let mut rif = TtyRif::new(6, 1);
    // Root has a wide glyph at cols 1..=2 (`a字bcd` -> a at 0, 字 at 1, pad at 2, b at 3).
    rif.desired.set(0, 0, 'a', CellAttrs::default(), false);
    rif.desired.set(0, 1, '字', CellAttrs::default(), false);
    rif.desired.set(0, 2, ' ', CellAttrs::default(), true);
    rif.desired.set(0, 3, 'b', CellAttrs::default(), false);
    rif.desired.set(0, 4, 'c', CellAttrs::default(), false);
    rif.desired.set(0, 5, 'd', CellAttrs::default(), false);

    // Undecorated child places `[漢, pad, X]` at cols 0..=2 overlapping root `[字, pad]` at 1..=2.
    let child_plane = TtyOverlayPlane::child_frame(
        vec![TtyOverlayRow {
            row: 0,
            col: 0,
            cells: vec![
                TtyCell::new(TtyCellValue {
                    ch: '漢',
                    attrs: CellAttrs::default(),
                    blank_erase: BlankErase::Explicit,
                    materialization: CellMaterialization::Written,
                    padding: false,
                    extenders: None,
                    terminal_advance: TerminalAdvance::TerminalResolved,
                }),
                TtyCell::new(TtyCellValue {
                    ch: ' ',
                    attrs: CellAttrs::default(),
                    blank_erase: BlankErase::Explicit,
                    materialization: CellMaterialization::Written,
                    padding: true,
                    extenders: None,
                    terminal_advance: TerminalAdvance::OneColumn,
                }),
                TtyCell::new(TtyCellValue {
                    ch: 'X',
                    attrs: CellAttrs::default(),
                    blank_erase: BlankErase::Explicit,
                    materialization: CellMaterialization::Written,
                    padding: false,
                    extenders: None,
                    terminal_advance: TerminalAdvance::OneColumn,
                }),
            ],
        }],
        None,
    );
    child_plane.composite_onto(&mut rif.desired);

    assert_eq!(rif.desired.cells[0].ch(), '漢');
    assert!(!rif.desired.cells[0].padding());
    assert!(rif.desired.cells[1].padding());
    assert_eq!(rif.desired.cells[2].ch(), 'X');
    assert!(!rif.desired.cells[2].padding());
    assert_eq!(rif.desired.cells[3].ch(), 'b');
}
