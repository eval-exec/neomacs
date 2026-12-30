//! The expected cells are what GNU Emacs 31.1 did in a 100x24 terminal.
use super::*;
use neomacs_display_protocol::menu::{MenuIndicator, MenuItemKind};

const FRAME: TtyMenuFrame = TtyMenuFrame {
    text_columns: 100,
    text_lines: 23,
    total_lines: 24,
    echo: TtyMenuEchoArea::Empty,
};

const fn attrs(underline: u8) -> CellAttrs {
    CellAttrs {
        fg: None,
        bg: None,
        bold: false,
        italic: false,
        underline,
        underline_color: None,
        strikethrough: false,
        inverse: false,
    }
}

const FACES: TerminalMenuFaces = TerminalMenuFaces {
    disabled: attrs(1),
    enabled: attrs(2),
    pointed_disabled: attrs(3),
    pointed_enabled: attrs(4),
    truncation: attrs(5),
};

fn cell(column: i64, row: i64) -> TtyCell {
    TtyCell { column, row }
}

fn char_columns(ch: char) -> usize {
    match ch {
        '\u{301}' => 0,
        '字' => 2,
        _ => 1,
    }
}

fn pane(name: &str, labels: &[&str]) -> MenuPane {
    let entries = labels.iter().map(|label| {
        let (label, shortcut) = label.split_once('|').unwrap_or((label, ""));
        PopupMenuEntry {
            kind: MenuItemKind::Command {
                availability: MenuAvailability::Enabled,
                indicator: MenuIndicator::None,
            },
            label: label.to_owned(),
            help: Some(format!("Help {label}")),
            shortcut: shortcut.to_owned(),
            depth: 0,
        }
    });
    MenuPane::for_test(name, entries.collect())
}

fn open(at: TtyCell, panes: &[MenuPane]) -> TtyMenu {
    let contents = TtyMenuContents::new(panes, &char_columns).expect("a menu with panes");
    TtyMenu::new(contents, FACES, at, FRAME)
}

fn pick() -> [MenuPane; 1] {
    [pane("Pick", &["First", "Second", "Third"])]
}

fn long() -> [MenuPane; 1] {
    let labels: Vec<String> = (1..=40).map(|number| format!("item {number}")).collect();
    [pane(
        "Pick",
        &labels.iter().map(String::as_str).collect::<Vec<_>>(),
    )]
}

fn three() -> [MenuPane; 3] {
    [
        pane("First", &["aa", "text", "bbb"]),
        pane("Second pane", &["c", "a long item"]),
        pane("Third", &["z"]),
    ]
}

fn item(menu: &TtyMenu) -> Option<(usize, usize)> {
    menu.item().map(|at| (at.pane, at.item))
}

/// The screen a menu makes of blank rows, without the blanks at its end.
fn shown(menu: &TtyMenu) -> Vec<(usize, String)> {
    let mut screen = vec![vec![' '; 100]; 24];
    for row in menu.picture().rows {
        let mut column = row.start.column;
        for glyph in row.glyphs {
            screen[row.start.row][column] = glyph.base;
            column += glyph.columns;
        }
    }
    let lines = screen.into_iter().enumerate();
    lines
        .map(|(row, line)| {
            (
                row,
                line.into_iter().collect::<String>().trim_end().to_owned(),
            )
        })
        .filter(|(_, line)| !line.is_empty())
        .collect()
}

#[test]
fn the_pointer_chooses_the_item_under_it() {
    let mut menu = open(cell(19, 7), &pick());
    assert_eq!(item(&menu), Some((0, 0)));
    for (at, expected) in [
        (cell(19, 8), Some((0, 1))),
        (cell(19, 9), Some((0, 2))),
        (cell(19, 10), None),
        (cell(19, 6), None),
        (cell(18, 7), Some((0, 0))),
        (cell(17, 7), None),
        (cell(25, 7), Some((0, 0))),
        (cell(26, 7), None),
    ] {
        menu.move_to(at);
        assert_eq!(item(&menu), expected, "{at:?}");
    }
}

#[test]
fn a_menu_near_the_edges_moves_inside_the_frame() {
    let anchor = |at| {
        let contents = TtyMenuContents::new(&pick(), &char_columns).expect("a menu with panes");
        contents.anchor(at, FRAME)
    };
    assert_eq!(anchor(cell(19, 20)), cell(19, 18));
    assert_eq!(anchor(cell(97, 7)), cell(91, 7));
    assert_eq!(anchor(cell(0, 0)), cell(1, 1));
}

#[test]
fn the_arrows_wrap_and_scroll() {
    let mut menu = open(cell(19, 7), &pick());
    menu.previous_item();
    assert_eq!(item(&menu), Some((0, 2)));
    menu.next_item();
    assert_eq!(item(&menu), Some((0, 0)));

    let mut menu = open(cell(19, 7), &long());
    menu.previous_item();
    assert_eq!(item(&menu), Some((0, 39)));
    menu.next_item();
    assert_eq!((item(&menu), menu.view.first_item), (Some((0, 0)), 0));
    for _ in 0..25 {
        menu.next_item();
    }
    assert_eq!(item(&menu), Some((0, 25)));
    assert!(menu.view.first_item > 0, "a long menu scrolls");
}

#[test]
fn an_arrow_keeps_the_pointer_beside_the_menu() {
    let mut menu = open(cell(19, 7), &pick());
    menu.move_to(cell(59, 7));
    assert_eq!(menu.step(TtyMenu::next_item), MenuChange::Same);
    assert_eq!(item(&menu), None);
}

#[test]
fn the_pane_under_the_pointer_is_open_beside_the_names() {
    let mut menu = open(cell(2, 4), &three());
    let line = |row, text: &str| (row, text.to_owned());
    assert_eq!(
        shown(&menu),
        [
            line(3, "  First >"),
            line(4, "  First >      aa"),
            line(5, "  Second pane  text"),
            line(6, "  Third >      bbb"),
        ]
    );
    assert_eq!(item(&menu), None, "a name cannot be chosen");

    menu.next_item();
    assert_eq!(
        shown(&menu),
        [
            line(3, "  First >"),
            line(4, "  First >"),
            line(5, "  Second pane  c"),
            line(6, "  Third >      a long item"),
        ]
    );

    menu.move_to(cell(16, 6));
    assert_eq!(item(&menu), Some((1, 1)));
    assert_eq!(menu.help(), Some("Help a long item"));
    // The pane stays open while the pointer is on nothing.
    menu.move_to(cell(60, 6));
    assert_eq!((item(&menu), menu.help()), (None, None));
    menu.move_to(cell(2, 5));
    assert_eq!(shown(&menu)[3], line(6, "  Third >      a long item"));
}

#[test]
fn a_name_stays_highlighted_while_its_pane_is_open() {
    let mut menu = open(cell(2, 4), &three());
    menu.move_to(cell(15, 5));
    assert_eq!(item(&menu), Some((0, 1)));
    let picture = menu.picture();
    let pointed: Vec<_> = picture
        .rows
        .iter()
        .filter(|row| row.attrs == FACES.pointed_enabled)
        .map(|row| (row.start.row, row.start.column))
        .collect();
    // The title's three rows, the open pane's name and the item.
    assert_eq!(pointed, [(3, 1), (4, 1), (5, 1), (4, 1), (5, 14)]);
    assert_eq!(picture.cursor, TerminalMenuCell { row: 5, column: 14 });
}

#[test]
fn key_descriptions_start_after_the_widest_name_so_far() {
    let panes = [
        pane("A", &["x|K"]),
        pane("B", &["wider|K"]),
        pane("C", &["y|K"]),
    ];
    let contents = TtyMenuContents::new(&panes, &char_columns).expect("a menu with panes");
    let widths: Vec<_> = contents.panes.iter().map(|pane| pane.width).collect();
    assert_eq!(widths, [4, 8, 8]);
}

#[test]
fn text_is_measured_in_columns() {
    let text = TtyText::new("字e\u{301}\n", &char_columns);
    assert_eq!(text.columns, 5);
    let glyphs: Vec<_> = text
        .glyphs
        .iter()
        .map(|g| (g.base, g.marks.as_str()))
        .collect();
    assert_eq!(glyphs, [('字', ""), ('e', "\u{301}"), ('^', ""), ('J', "")]);
}

#[test]
fn a_mark_ends_text_that_reaches_the_last_column() {
    let row = |label: &str, room| {
        let pane = pane("", &[label]);
        let row = TtyMenuRow::item(&pane.entries()[0], 0, &char_columns);
        match row.show(6, NonZeroUsize::new(room).expect("room")) {
            ShownRow::Whole(text) => (false, text.columns),
            ShownRow::Cut(text) => (true, text.columns),
        }
    };
    assert_eq!(row("abc", 3), (true, 3));
    assert_eq!(
        row("abc", 4),
        (true, 4),
        "the text fits, but reaches the end"
    );
    assert_eq!(row("abc", 5), (false, 5), "only blanks are missing");
    assert_eq!(row("abc", 50), (false, 8));
    assert_eq!(row("ab字", 4), (true, 3), "half a character is not shown");

    let mut menu = open(cell(85, 3), &three());
    menu.next_item();
    let picture = menu.picture();
    let marks: Vec<_> = picture
        .rows
        .iter()
        .filter(|row| row.attrs == FACES.truncation)
        .map(|row| (row.start.row, row.start.column, row.glyphs.len()))
        .collect();
    assert_eq!(marks, [(4, 99, 1), (5, 99, 1)]);
}
