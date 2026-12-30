//! How a menu drawn on a terminal looks.
use super::MenuAvailability;
use crate::terminal_attributes::CellAttrs;

/// Whether the menu's pointer is on an item: GNU `mousehere` in
/// `tty_menu_display` (src/term.c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalMenuHighlight {
    Plain,
    Pointed,
}

/// The faces of a menu: the four GNU `tty_menu_activate` (src/term.c) derives,
/// and the one of the mark where the screen cuts a row off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalMenuFaces {
    /// `tty-menu-disabled-face` over `default`.
    pub disabled: CellAttrs,
    /// `tty-menu-enabled-face` over `default`.
    pub enabled: CellAttrs,
    /// `tty-menu-selected-face` over [`Self::disabled`].
    pub pointed_disabled: CellAttrs,
    /// `tty-menu-selected-face` over [`Self::enabled`].
    pub pointed_enabled: CellAttrs,
    /// `default`, as for all marks of GNU `produce_special_glyphs`
    /// (src/xdisp.c).
    pub truncation: CellAttrs,
}

impl TerminalMenuFaces {
    #[must_use]
    pub const fn item(
        &self,
        availability: MenuAvailability,
        highlight: TerminalMenuHighlight,
    ) -> CellAttrs {
        match (availability, highlight) {
            (MenuAvailability::Disabled, TerminalMenuHighlight::Plain) => self.disabled,
            (MenuAvailability::Enabled, TerminalMenuHighlight::Plain) => self.enabled,
            (MenuAvailability::Disabled, TerminalMenuHighlight::Pointed) => self.pointed_disabled,
            (MenuAvailability::Enabled, TerminalMenuHighlight::Pointed) => self.pointed_enabled,
        }
    }

    /// The title looks the same wherever the pointer is.
    #[must_use]
    pub const fn title(&self) -> CellAttrs {
        self.pointed_enabled
    }
}

/// A character on a menu, with the marks that combine with it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalMenuGlyph {
    pub base: char,
    pub marks: String,
    pub columns: usize,
}

/// A cell of the terminal, counted from its top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalMenuCell {
    pub row: usize,
    pub column: usize,
}

/// Part of one screen row, in one face.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalMenuRow {
    pub start: TerminalMenuCell,
    pub glyphs: Vec<TerminalMenuGlyph>,
    pub attrs: CellAttrs,
}

/// Everything an open menu puts on a terminal. Later rows cover earlier ones,
/// and the screen behind the menu shows wherever there is no row.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TerminalMenuPicture {
    pub rows: Vec<TerminalMenuRow>,
    /// Where the hidden cursor is, for screen readers.
    pub cursor: TerminalMenuCell,
}
