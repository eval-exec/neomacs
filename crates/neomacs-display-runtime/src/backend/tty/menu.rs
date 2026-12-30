//! A menu over the screen.
//!
//! GNU `tty_menu_activate` (src/term.c) saves the frame's matrix before it
//! draws a menu, and puts the saved rows back when a part of the menu closes.
//! Here `TtyRif::current` stays the screen behind the menu, and a second grid
//! remembers what the terminal really shows. Each picture of the menu is
//! composed over the screen behind it, and only the cells that differ from the
//! terminal are written. So a pane that closes uncovers what was behind it.
use super::{TtyCell, TtyGrid, TtyRif};
use neomacs_display_protocol::menu::{TerminalMenuPicture, TerminalMenuRow};
use std::io;

/// Cells to write next to each other.
#[derive(Clone, Debug)]
pub struct TtyCellRun {
    pub row: usize,
    pub col: usize,
    pub cells: Vec<TtyCell>,
}

/// What the terminal shows while a menu is open. Nil for a cell nobody knows.
#[derive(Clone, Debug)]
pub(super) struct MenuGlass(Vec<Option<TtyCell>>);

impl MenuGlass {
    fn of(grid: &TtyGrid) -> Self {
        Self(grid.cells.iter().cloned().map(Some).collect())
    }

    /// The runs that make the terminal show GRID.
    fn runs_to(&self, grid: &TtyGrid) -> Vec<TtyCellRun> {
        let mut runs: Vec<TtyCellRun> = Vec::new();
        if grid.width == 0 {
            return runs;
        }
        let rows = grid.cells.chunks(grid.width);
        for (row, (cells, shown)) in rows.zip(self.0.chunks(grid.width)).enumerate() {
            let mut col = 0;
            while col < cells.len() {
                // A character and the cells it pads are written together.
                let end = (col + 1..cells.len())
                    .find(|&next| !cells[next].padding())
                    .unwrap_or(cells.len());
                let same = cells[col..end]
                    .iter()
                    .zip(&shown[col..end])
                    .all(|(cell, shown)| {
                        shown
                            .as_ref()
                            .is_some_and(|shown| shown.same_painter_visible(cell))
                    });
                if !same {
                    match runs.last_mut() {
                        Some(run) if run.row == row && run.col + run.cells.len() == col => {
                            run.cells.extend_from_slice(&cells[col..end]);
                        }
                        _ => runs.push(TtyCellRun {
                            row,
                            col,
                            cells: cells[col..end].to_vec(),
                        }),
                    }
                }
                col = end;
            }
        }
        runs
    }
}

fn draw(grid: &mut TtyGrid, row: &TerminalMenuRow) {
    let mut col = row.start.column;
    for glyph in &row.glyphs {
        if glyph.marks.is_empty() {
            grid.set(row.start.row, col, glyph.base, row.attrs, false);
        } else {
            let marks = &glyph.marks;
            grid.set_cluster(row.start.row, col, glyph.base, marks, row.attrs, false);
        }
        for padding in col + 1..col + glyph.columns {
            grid.set(row.start.row, padding, ' ', row.attrs, true);
        }
        col += glyph.columns;
    }
}

impl TtyRif {
    /// Show PICTURE over the screen. WRITE gets the cells that change.
    pub fn show_menu(
        &mut self,
        picture: &TerminalMenuPicture,
        write: impl FnOnce(&[TtyCellRun]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut next = self.current.clone();
        for row in &picture.rows {
            draw(&mut next, row);
        }
        let glass = self
            .menu
            .take()
            .unwrap_or_else(|| MenuGlass::of(&self.current));
        let written = write(&glass.runs_to(&next));
        self.menu = Some(match written {
            Ok(()) => MenuGlass::of(&next),
            // Some of the cells may have reached the terminal.
            Err(_) => MenuGlass(vec![None; next.cells.len()]),
        });
        written
    }

    /// The menu is gone. The next frame writes every cell, which also puts the
    /// cursor back.
    pub fn close_menu(&mut self) {
        self.menu = None;
        self.force_redraw();
    }

    /// The planned frame is about to write to the terminal, past an open menu.
    /// A row it changes may show either.
    pub(super) fn note_frame_behind_menu(&mut self) {
        let Some(mut glass) = self.menu.take() else {
            return;
        };
        let width = self.desired.width;
        if self.force_full_render || glass.0.len() != self.desired.cells.len() {
            glass = MenuGlass(vec![None; self.desired.cells.len()]);
        } else {
            for row in 0..self.desired.height {
                let range = row * width..(row + 1) * width;
                let changes = self.row_planned(row)
                    && self.desired.cells[range.clone()]
                        .iter()
                        .zip(&self.current.cells[range.clone()])
                        .any(|(next, shown)| !next.same_painter_visible(shown));
                if changes {
                    glass.0[range].fill(None);
                }
            }
        }
        self.menu = Some(glass);
    }
}

#[cfg(test)]
#[path = "menu/tests/menu_test.rs"]
mod tests;
