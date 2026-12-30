//! The expected cells are what GNU Emacs 31.1 did in a 100x24 terminal.
use super::*;

const FRAME: TtyMenuFrame = TtyMenuFrame {
    text_columns: 100,
    text_lines: 23,
    total_lines: 24,
    echo: TtyMenuEchoArea::Empty,
};

/// "First", "Second", "Third" under the title "Pick".
const PICK: TtyMenuExtent = TtyMenuExtent {
    title_width: 4,
    pane_width: 6,
    items: 3,
};

const LONG: TtyMenuExtent = TtyMenuExtent {
    title_width: 4,
    pane_width: 7,
    items: 40,
};

fn cell(column: i64, row: i64) -> TtyCell {
    TtyCell { column, row }
}

fn open(at: TtyCell, extent: TtyMenuExtent) -> TtyMenuPointer {
    TtyMenuPointer::new(tty_menu_anchor(at, extent, FRAME), extent, FRAME)
}

#[test]
fn the_pointer_chooses_the_item_under_it() {
    let mut menu = open(cell(19, 7), PICK);
    assert_eq!(menu.item(), Some(0));
    for (at, item) in [
        (cell(19, 8), Some(1)),
        (cell(19, 9), Some(2)),
        (cell(19, 10), None),
        (cell(19, 6), None),
        (cell(18, 7), Some(0)),
        (cell(17, 7), None),
        (cell(25, 7), Some(0)),
        (cell(26, 7), None),
    ] {
        menu.move_to(at);
        assert_eq!(menu.item(), item, "{at:?}");
    }
}

#[test]
fn a_menu_near_the_edges_moves_inside_the_frame() {
    assert_eq!(tty_menu_anchor(cell(19, 20), PICK, FRAME), cell(19, 18));
    assert_eq!(tty_menu_anchor(cell(97, 7), PICK, FRAME), cell(91, 7));
    assert_eq!(tty_menu_anchor(cell(0, 0), PICK, FRAME), cell(1, 1));
}

#[test]
fn the_arrows_wrap_and_scroll() {
    let mut menu = open(cell(19, 7), PICK);
    menu.previous_item();
    assert_eq!(menu.item(), Some(2));
    menu.next_item();
    assert_eq!(menu.item(), Some(0));

    let mut menu = open(cell(19, 7), LONG);
    menu.previous_item();
    assert_eq!(menu.item(), Some(39));
    menu.next_item();
    assert_eq!((menu.item(), menu.first_item()), (Some(0), 0));
    for _ in 0..25 {
        menu.next_item();
    }
    assert_eq!(menu.item(), Some(25));
    assert!(menu.first_item() > 0, "a long menu scrolls");
}

#[test]
fn an_arrow_keeps_the_pointer_beside_the_menu() {
    let mut menu = open(cell(19, 7), PICK);
    menu.move_to(cell(59, 7));
    menu.next_item();
    assert_eq!(menu.item(), None);
}
