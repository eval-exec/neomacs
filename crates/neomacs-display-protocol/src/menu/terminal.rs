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

/// The four faces GNU `tty_menu_activate` (src/term.c) derives for a menu.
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

/// Who paints a menu, and what it needs for that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MenuPaint {
    /// The window system's popup, in its own style.
    Toolkit,
    /// Cells of a terminal, in the faces the evaluator realized for it.
    Terminal(TerminalMenuFaces),
}
