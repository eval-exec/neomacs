//! A terminal menu's place on the screen and its pointer.
//!
//! GNU `tty_menu_show` places the menu and `tty_menu_activate` runs it
//! (src/term.c). The pointer is one screen cell. The mouse moves it, and so do
//! the arrow keys, so "which item is chosen" has a single answer: the item
//! under the pointer, or none.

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

/// How many cells the menu's text takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TtyMenuExtent {
    pub(super) title_width: usize,
    pub(super) pane_width: usize,
    pub(super) items: usize,
}

/// Where GNU `tty_menu_show` puts a menu asked for at `requested`: the cell
/// right of the pane's left column, on the first item's row.
pub(super) fn tty_menu_anchor(
    requested: TtyCell,
    extent: TtyMenuExtent,
    frame: TtyMenuFrame,
) -> TtyCell {
    let mut column = requested.column.min(frame.text_columns).max(1);
    let mut row = requested.row.min(frame.text_lines).max(1);
    let width = extent.title_width.max(extent.pane_width) as i64 + 2;
    let height = extent.items as i64;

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

/// The running menu: GNU `tty_menu_activate`'s `x`, `y` and `first_item`.
#[derive(Clone, Debug)]
pub(super) struct TtyMenuPointer {
    /// The pane's left column and the first item's row.
    pane: TtyCell,
    width: i64,
    items: i64,
    /// The last row that shows an item.
    last_row: i64,
    pointer: TtyCell,
    first_item: i64,
    item: Option<usize>,
}

impl TtyMenuPointer {
    pub(super) fn new(anchor: TtyCell, extent: TtyMenuExtent, frame: TtyMenuFrame) -> Self {
        let pane = TtyCell {
            column: anchor.column - 1,
            row: anchor.row,
        };
        let items = extent.items as i64;
        let mut menu = Self {
            pane,
            // One blank on each side of the text.
            width: extent.pane_width as i64 + 2,
            items,
            last_row: (pane.row + items).min(frame.total_lines - 1) - 1,
            pointer: pane,
            first_item: 0,
            item: None,
        };
        menu.find_item();
        menu
    }

    /// The item under the pointer.
    pub(super) fn item(&self) -> Option<usize> {
        self.item
    }

    /// The item on the pane's first row.
    pub(super) fn first_item(&self) -> usize {
        self.first_item.max(0) as usize
    }

    pub(super) fn move_to(&mut self, cell: TtyCell) {
        self.pointer = cell;
        self.find_item();
    }

    pub(super) fn next_item(&mut self) {
        if self.pointer.row < self.last_row {
            self.pointer.row += 1;
        } else if self.pointer.row - self.pane.row == self.items - 1 - self.first_item {
            self.pointer.row = self.pane.row;
            self.first_item = 0;
        } else {
            self.first_item += 1;
        }
        self.find_item();
    }

    pub(super) fn previous_item(&mut self) {
        if self.pointer.row > self.pane.row {
            self.pointer.row -= 1;
        } else if self.first_item == 0 {
            self.pointer.row = self.last_row;
            self.first_item = self.items - 1 - (self.last_row - self.pane.row);
        } else {
            self.first_item -= 1;
        }
        self.find_item();
    }

    fn find_item(&mut self) {
        let columns = self.pane.column..self.pane.column + self.width;
        let item = self.pointer.row - self.pane.row + self.first_item;
        self.item = (columns.contains(&self.pointer.column) && (0..self.items).contains(&item))
            .then_some(item as usize);
    }
}

#[cfg(test)]
#[path = "tests/tty_menu_test.rs"]
mod tests;
