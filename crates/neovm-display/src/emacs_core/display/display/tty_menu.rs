//! A menu that is open on a terminal: what it shows and what its pointer is on.
//!
//! GNU `tty_menu_show` places the menu and `tty_menu_activate` runs it
//! (src/term.c). The pointer is one screen cell. The mouse moves it, and so do
//! the arrow keys, so "which item is chosen" has a single answer: the item
//! under the pointer, or none.
//!
//! A menu of several panes lists their names, and the pane under the pointer
//! is open beside them. Panes hold no further menus, so GNU's stack of open
//! menus never has more than these two.

use super::MenuChange;
use crate::emacs_core::menu::{MenuPane, separators};
use neomacs_display_protocol::menu::{
    MenuAvailability, TerminalMenuCell, TerminalMenuFaces, TerminalMenuGlyph,
    TerminalMenuHighlight, TerminalMenuPicture, TerminalMenuRow,
};
use neomacs_display_protocol::terminal_attributes::CellAttrs;
use neovm_eval::emacs_core::eval::PopupMenuEntry;
use std::num::NonZeroUsize;

/// One cell of the terminal, counted from the root frame's top left corner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TtyCell {
    pub(super) column: i64,
    pub(super) row: i64,
}

/// The size of the frame a menu is shown on, in cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TtyMenuFrame {
    /// GNU `f->text_cols`.
    pub(super) text_columns: i64,
    /// GNU `f->text_lines`: without the menu bar and the tab bar.
    pub(super) text_lines: i64,
    /// GNU `FRAME_TOTAL_LINES`.
    pub(super) total_lines: i64,
    pub(super) echo: TtyMenuEchoArea,
}

/// What a menu near the bottom of the frame has to stay clear of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TtyMenuEchoArea {
    /// The frame has no minibuffer window.
    Absent,
    /// Nothing is displayed in the echo area.
    Empty,
    /// A message is displayed in a mini-window this many lines high.
    Message { lines: i64 },
}

impl TtyMenuEchoArea {
    /// How far a menu that reaches the last lines moves up.
    fn clearance(self) -> i64 {
        match self {
            Self::Absent => 0,
            Self::Empty => 2,
            Self::Message { lines } => lines + 1,
        }
    }
}

/// How many columns a character takes: GNU `CHARACTER_WIDTH`.
pub(super) type CharColumns<'a> = &'a dyn Fn(char) -> usize;

/// The mark where the screen cuts text off.
const TRUNCATION: char = '$';

/// Text as a terminal shows it.
#[derive(Clone, Debug, Default)]
struct TtyText {
    glyphs: Vec<TerminalMenuGlyph>,
    columns: usize,
}

impl TtyText {
    fn new(text: &str, char_columns: CharColumns) -> Self {
        let mut shown = Self::default();
        for ch in text.chars() {
            match char_columns(ch) {
                _ if ch == '\t' => shown.pad_to(shown.columns + char_columns(ch)),
                // `^J`, never the control character itself.
                _ if ch.is_ascii_control() => {
                    shown.push('^', 1);
                    shown.push(char::from(ch as u8 ^ 0x40), 1);
                }
                0 => match shown.glyphs.last_mut() {
                    Some(glyph) => glyph.marks.push(ch),
                    None => shown.push(ch, 0),
                },
                columns => shown.push(ch, columns),
            }
        }
        shown
    }

    fn push(&mut self, base: char, columns: usize) {
        self.glyphs.push(TerminalMenuGlyph {
            base,
            marks: String::new(),
            columns,
        });
        self.columns += columns;
    }

    fn extend(&mut self, text: &Self) {
        self.glyphs.extend_from_slice(&text.glyphs);
        self.columns += text.columns;
    }

    fn pad_to(&mut self, columns: usize) {
        while self.columns < columns {
            self.push(' ', 1);
        }
    }

    /// Drop what does not fit in COLUMNS.
    fn truncate(&mut self, columns: usize) {
        while self.columns > columns {
            let Some(glyph) = self.glyphs.pop() else {
                return;
            };
            self.columns -= glyph.columns;
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowKind {
    /// The name of a pane.
    Pane,
    Item(MenuAvailability),
    /// A line of one character.
    Separator(char, MenuAvailability),
}

/// One line of a list. GNU `display_tty_menu_item` (src/xdisp.c).
#[derive(Clone, Debug)]
struct TtyMenuRow {
    text: TtyText,
    kind: RowKind,
    help: Option<String>,
}

impl TtyMenuRow {
    fn pane(name: &str, char_columns: CharColumns) -> Self {
        Self {
            text: TtyText::new(name, char_columns),
            kind: RowKind::Pane,
            help: None,
        }
    }

    /// KEY_COLUMN is where key descriptions start.
    fn item(entry: &PopupMenuEntry, key_column: usize, char_columns: CharColumns) -> Self {
        let availability = entry.kind.availability();
        let mut text = TtyText::new(&entry.label, char_columns);
        let kind = if !entry.shortcut.is_empty() {
            text.pad_to(key_column + 2);
            text.extend(&TtyText::new(&entry.shortcut, char_columns));
            RowKind::Item(availability)
        } else if separators::is_separator(&entry.label) {
            let line = match entry.label.as_str() {
                "--space" => ' ',
                "--double-line" => '=',
                _ => '-',
            };
            RowKind::Separator(line, availability)
        } else {
            RowKind::Item(availability)
        };
        Self {
            text,
            kind,
            help: entry.help.clone(),
        }
    }

    const fn availability(&self) -> MenuAvailability {
        match self.kind {
            RowKind::Pane => MenuAvailability::Enabled,
            RowKind::Item(availability) | RowKind::Separator(_, availability) => availability,
        }
    }

    /// The columns of the row in a list WIDTH wide: a blank on each side, and
    /// the arrow of a pane's name.
    const fn columns(&self, width: usize) -> usize {
        match self.kind {
            RowKind::Pane => width + 4,
            RowKind::Item(_) | RowKind::Separator(..) => width + 2,
        }
    }

    /// The row in a list WIDTH wide, with ROOM columns left on the screen.
    ///
    /// GNU `display_string` (src/xdisp.c) ends a row whose text reaches the
    /// last column with a mark there. Blanks that only fill the list up are
    /// cut off without one.
    fn show(&self, width: usize, room: NonZeroUsize) -> ShownRow {
        let mut shown = TtyText::default();
        shown.push(' ', 1);
        match self.kind {
            RowKind::Pane => {
                shown.extend(&self.text);
                shown.push(' ', 1);
                shown.push('>', 1);
            }
            RowKind::Item(_) => shown.extend(&self.text),
            RowKind::Separator(line, _) => {
                for _ in 0..width {
                    shown.push(line, 1);
                }
            }
        }
        let room = room.get();
        if shown.columns >= room {
            shown.truncate(room);
            return ShownRow::Cut(shown);
        }
        shown.pad_to(self.columns(width).min(room));
        ShownRow::Whole(shown)
    }
}

/// A row as far as the screen shows it.
#[derive(Debug)]
enum ShownRow {
    Whole(TtyText),
    /// The rest of the row, and the last column, show that text is missing.
    Cut(TtyText),
}

/// What the rows of a list look like.
#[derive(Clone, Copy)]
enum ListFaces {
    /// Above the menu, the same wherever the pointer is.
    Title,
    Pointer(TtyCell),
}

/// Rows below each other. GNU `tty_menu` (src/term.c).
#[derive(Clone, Debug, Default)]
struct TtyMenuList {
    rows: Vec<TtyMenuRow>,
    /// The widest text.
    width: usize,
}

impl TtyMenuList {
    fn push(&mut self, row: TtyMenuRow) {
        self.width = self.width.max(row.text.columns);
        self.rows.push(row);
    }

    fn len(&self) -> i64 {
        self.rows.len() as i64
    }

    /// Whether COLUMN is on the list, which starts at LEFT. The arrows of
    /// panes are beside it.
    fn has_column(&self, left: i64, column: i64) -> bool {
        (left..left + self.width as i64 + 2).contains(&column)
    }

    /// Draw the rows from FIRST on at AT. GNU `tty_menu_display`.
    fn draw(
        &self,
        at: TtyCell,
        first: i64,
        style: ListFaces,
        faces: &TerminalMenuFaces,
        frame: TtyMenuFrame,
        picture: &mut Vec<TerminalMenuRow>,
    ) {
        // The last line is left for the help in the echo area.
        let lines = usize::try_from(frame.total_lines - 1 - at.row).unwrap_or(0);
        let Ok(column) = usize::try_from(at.column) else {
            return;
        };
        // The last column is left for the mark of a row that is cut off.
        let room = usize::try_from(frame.text_columns - 1 - at.column);
        let Some(room) = room.ok().and_then(NonZeroUsize::new) else {
            return;
        };
        for (row, item) in (at.row..).zip(self.rows.iter().skip(first as usize).take(lines)) {
            let Ok(screen_row) = usize::try_from(row) else {
                continue;
            };
            let attrs: CellAttrs = match style {
                ListFaces::Title => faces.title(),
                ListFaces::Pointer(pointer) => {
                    let right = at.column + item.columns(self.width) as i64;
                    let pointed =
                        pointer.row == row && (at.column..right).contains(&pointer.column);
                    faces.item(
                        item.availability(),
                        if pointed {
                            TerminalMenuHighlight::Pointed
                        } else {
                            TerminalMenuHighlight::Plain
                        },
                    )
                }
            };
            let mut push = |column, text: TtyText, attrs| {
                picture.push(TerminalMenuRow {
                    start: TerminalMenuCell {
                        row: screen_row,
                        column,
                    },
                    glyphs: text.glyphs,
                    attrs,
                });
            };
            match item.show(self.width, room) {
                ShownRow::Whole(text) => push(column, text, attrs),
                ShownRow::Cut(text) => {
                    let mut marks = TtyText::default();
                    for _ in text.columns..=room.get() {
                        marks.push(TRUNCATION, 1);
                    }
                    let end = column + text.columns;
                    push(column, text, attrs);
                    push(end, marks, faces.truncation);
                }
            }
        }
    }
}

/// The text of a menu.
#[derive(Clone, Debug)]
pub(super) struct TtyMenuContents {
    names: TtyMenuList,
    panes: Vec<TtyMenuList>,
}

impl TtyMenuContents {
    /// Nil for a menu without panes, of which GNU shows nothing.
    pub(super) fn new(panes: &[MenuPane], char_columns: CharColumns) -> Option<Self> {
        let mut names = TtyMenuList::default();
        // Every pane starts its key descriptions after the widest name so far.
        let mut key_column = 0;
        let lists = panes
            .iter()
            .map(|pane| {
                names.push(TtyMenuRow::pane(pane.name(), char_columns));
                for entry in pane.entries() {
                    let name = TtyText::new(&entry.label, char_columns);
                    key_column = key_column.max(name.columns);
                }
                let mut list = TtyMenuList::default();
                for entry in pane.entries() {
                    list.push(TtyMenuRow::item(entry, key_column, char_columns));
                }
                list
            })
            .collect::<Vec<_>>();
        (!lists.is_empty()).then_some(Self {
            names,
            panes: lists,
        })
    }

    /// GNU `tty_menu_calc_size`: a side pane adds to the height, but not to
    /// the width.
    fn size(&self) -> (i64, i64) {
        let width = self.panes.iter().map(|pane| pane.width);
        let bottom = (0..).zip(&self.panes).map(|(row, pane)| row + pane.len());
        (
            width.fold(self.names.width, usize::max) as i64,
            bottom.fold(self.names.len(), i64::max),
        )
    }

    /// Where GNU `tty_menu_show` puts a menu asked for at `requested`: the cell
    /// right of the menu's left column, on the first row below the title.
    fn anchor(&self, requested: TtyCell, frame: TtyMenuFrame) -> TtyCell {
        let mut column = requested.column.min(frame.text_columns).max(1);
        let mut row = requested.row.min(frame.text_lines).max(1);
        let (width, height) = self.size();
        let width = width + 2;

        // GNU `tty_menu_locate`: the menu's upper left cell.
        let mut left = column + 1;
        let mut top = row;
        if left + width > frame.text_columns {
            column -= left + width - frame.text_columns;
            left = frame.text_columns - width;
        }
        if top + height > frame.text_lines {
            row -= top + height - frame.text_lines;
            top = frame.text_lines - height;
        }
        if top + height > frame.text_lines - 2 {
            let clearance = frame.echo.clearance();
            row -= clearance;
            top -= clearance;
        }
        if left < 0 {
            column -= left;
        }
        if top < 0 {
            row -= top;
        }
        // GNU `tty_menu_activate`.
        TtyCell {
            column: column.max(1),
            row: row.max(1),
        }
    }
}

/// An item of a menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TtyMenuItem {
    pub(super) pane: usize,
    pub(super) item: usize,
}

/// The lists on the screen: GNU's `state` stack.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpenLists {
    /// The items of the only pane.
    Single,
    /// The names of the panes, and one pane beside them.
    Side {
        pane: usize,
        /// The pane's first row, which is that of its name.
        row: i64,
        /// The names are not drawn again while their pane is open.
        names_pointer: TtyCell,
        names_first: i64,
    },
}

/// Everything that moves in a running menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TtyMenuView {
    pointer: TtyCell,
    first_item: i64,
    open: OpenLists,
    item: Option<TtyMenuItem>,
    cursor: TtyCell,
}

/// The running menu: GNU `tty_menu_activate`.
#[derive(Clone, Debug)]
pub(super) struct TtyMenu {
    contents: TtyMenuContents,
    faces: TerminalMenuFaces,
    frame: TtyMenuFrame,
    /// The upper left cell, below the title.
    origin: TtyCell,
    view: TtyMenuView,
}

impl TtyMenu {
    pub(super) fn new(
        contents: TtyMenuContents,
        faces: TerminalMenuFaces,
        requested: TtyCell,
        frame: TtyMenuFrame,
    ) -> Self {
        let anchor = contents.anchor(requested, frame);
        let origin = TtyCell {
            column: anchor.column - 1,
            row: anchor.row,
        };
        let open = if contents.panes.len() == 1 {
            OpenLists::Single
        } else {
            OpenLists::Side {
                pane: 0,
                row: origin.row,
                names_pointer: origin,
                names_first: 0,
            }
        };
        let mut menu = Self {
            contents,
            faces,
            frame,
            origin,
            view: TtyMenuView {
                pointer: origin,
                first_item: 0,
                open,
                item: None,
                cursor: origin,
            },
        };
        menu.find_item();
        menu
    }

    /// The item under the pointer.
    pub(super) fn item(&self) -> Option<TtyMenuItem> {
        self.view.item
    }

    /// The help of the item under the pointer.
    pub(super) fn help(&self) -> Option<&str> {
        let TtyMenuItem { pane, item } = self.view.item?;
        self.contents.panes[pane].rows[item].help.as_deref()
    }

    /// Run STEP, and compare what the menu shows before and after it.
    pub(super) fn step(&mut self, step: impl FnOnce(&mut Self)) -> MenuChange {
        let before = self.view;
        step(self);
        let after = TtyMenuView {
            pointer: before.pointer,
            ..self.view
        };
        if after == before {
            MenuChange::Same
        } else {
            MenuChange::Redraw
        }
    }

    pub(super) fn move_to(&mut self, cell: TtyCell) {
        self.view.pointer = cell;
        self.find_item();
    }

    pub(super) fn next_item(&mut self) {
        let (items, last_row) = (self.root().len(), self.last_row());
        let view = &mut self.view;
        if view.pointer.row < last_row {
            view.pointer.row += 1;
        } else if view.pointer.row - self.origin.row == items - 1 - view.first_item {
            view.pointer.row = self.origin.row;
            view.first_item = 0;
        } else {
            view.first_item += 1;
        }
        self.find_item();
    }

    pub(super) fn previous_item(&mut self) {
        let (items, last_row) = (self.root().len(), self.last_row());
        let view = &mut self.view;
        if view.pointer.row > self.origin.row {
            view.pointer.row -= 1;
        } else if view.first_item == 0 {
            view.pointer.row = last_row;
            view.first_item = items - 1 - (last_row - self.origin.row);
        } else {
            view.first_item -= 1;
        }
        self.find_item();
    }

    /// The list the arrow keys move in.
    fn root(&self) -> &TtyMenuList {
        match self.view.open {
            OpenLists::Single => &self.contents.panes[0],
            OpenLists::Side { .. } => &self.contents.names,
        }
    }

    /// The last row of the screen that shows a row of the root list.
    fn last_row(&self) -> i64 {
        (self.origin.row + self.root().len()).min(self.frame.total_lines - 1) - 1
    }

    fn side_column(&self) -> i64 {
        self.origin.column + self.contents.names.width as i64 + 2
    }

    fn find_item(&mut self) {
        let TtyMenuView {
            pointer,
            first_item,
            open,
            ..
        } = self.view;
        let at = |list: &TtyMenuList, corner: TtyCell| {
            let row = pointer.row - corner.row + first_item;
            (list.has_column(corner.column, pointer.column) && (0..list.len()).contains(&row))
                .then_some(row as usize)
        };
        let root = at(self.root(), self.origin);
        self.view.item = None;
        match open {
            OpenLists::Single => {
                if let Some(item) = root {
                    self.view.item = Some(TtyMenuItem { pane: 0, item });
                    self.view.cursor = TtyCell {
                        column: self.origin.column,
                        row: pointer.row,
                    };
                }
            }
            OpenLists::Side { pane, row, .. } => {
                let corner = TtyCell {
                    column: self.side_column(),
                    row,
                };
                if let Some(name) = root {
                    if name != pane {
                        self.view.open = OpenLists::Side {
                            pane: name,
                            row: pointer.row,
                            names_pointer: pointer,
                            names_first: first_item,
                        };
                        self.view.cursor = TtyCell {
                            column: self.origin.column,
                            row: pointer.row,
                        };
                    }
                } else if let Some(item) = at(&self.contents.panes[pane], corner) {
                    self.view.item = Some(TtyMenuItem { pane, item });
                    self.view.cursor = TtyCell {
                        column: corner.column,
                        row: pointer.row,
                    };
                }
            }
        }
    }

    pub(super) fn picture(&self) -> TerminalMenuPicture {
        let mut rows = Vec::new();
        let mut draw = |list: &TtyMenuList, at, first, style| {
            list.draw(at, first, style, &self.faces, self.frame, &mut rows);
        };
        // The title is the list of names one row higher, so its first row is
        // what stays visible above the menu.
        let title = TtyCell {
            row: self.origin.row - 1,
            ..self.origin
        };
        draw(&self.contents.names, title, 0, ListFaces::Title);
        let view = &self.view;
        match view.open {
            OpenLists::Single => draw(
                &self.contents.panes[0],
                self.origin,
                view.first_item,
                ListFaces::Pointer(view.pointer),
            ),
            OpenLists::Side {
                pane,
                row,
                names_pointer,
                names_first,
            } => {
                draw(
                    &self.contents.names,
                    self.origin,
                    names_first,
                    ListFaces::Pointer(names_pointer),
                );
                draw(
                    &self.contents.panes[pane],
                    TtyCell {
                        column: self.side_column(),
                        row,
                    },
                    view.first_item,
                    ListFaces::Pointer(view.pointer),
                );
            }
        }
        TerminalMenuPicture {
            rows,
            cursor: TerminalMenuCell {
                row: view.cursor.row.max(0) as usize,
                column: view.cursor.column.max(0) as usize,
            },
        }
    }
}

#[cfg(test)]
#[path = "tests/tty_menu_test.rs"]
mod tests;
