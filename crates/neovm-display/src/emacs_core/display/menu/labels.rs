//! The names of one pane's items: GNU `single_menu_item` (src/menu.c).
//!
//! A toolkit draws check marks and submenu arrows itself. A terminal menu has
//! only text, so GNU writes them into the item's name.
use super::MenuSurface;
use neomacs_display_protocol::menu::{MenuCheckState, MenuIndicator};
use neovm_eval::emacs_core::eval::PopupMenuEntry;

/// What lines up an item that is no button with the names of the buttons.
const NO_MARK: &str = "    ";
const SUBMENU_MARK: &str = " >";

/// How a terminal shows a button.
const fn mark(button: MenuIndicator) -> Option<&'static str> {
    match button {
        MenuIndicator::None => None,
        MenuIndicator::Toggle(MenuCheckState::Off) => Some("[ ] "),
        MenuIndicator::Toggle(MenuCheckState::On) => Some("[X] "),
        MenuIndicator::Radio(MenuCheckState::Off) => Some("( ) "),
        MenuIndicator::Radio(MenuCheckState::On) => Some("(*) "),
    }
}

/// GNU leaves empty names and names that start with a dash, such as those of
/// separators, where they are.
fn lines_up(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
}

/// GNU `skp->notbuttons`: a pane has room for marks from its first button on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkColumn {
    /// The index of the pane's first item, for the button still to come.
    Absent {
        pane: usize,
    },
    Present,
}

#[derive(Debug)]
enum Style {
    Toolkit,
    Terminal(MarkColumn),
}

/// Composes the names of one pane, item after item.
#[derive(Debug)]
pub(super) struct PaneLabels(Style);

impl PaneLabels {
    /// For a pane whose first item gets the index `pane`.
    pub(super) const fn new(surface: MenuSurface, pane: usize) -> Self {
        Self(match surface {
            MenuSurface::Toolkit => Style::Toolkit,
            MenuSurface::Terminal => Style::Terminal(MarkColumn::Absent { pane }),
        })
    }

    /// The text of the next item. The pane's first button also moves the
    /// names in `items` that come before it.
    pub(super) fn compose(
        &mut self,
        name: String,
        button: MenuIndicator,
        opens_submenu: bool,
        items: &mut [PopupMenuEntry],
    ) -> String {
        let Style::Terminal(column) = &mut self.0 else {
            return name;
        };
        let prefix = match (mark(button), *column) {
            (Some(mark), MarkColumn::Present) => mark,
            (Some(mark), MarkColumn::Absent { pane }) => {
                for item in items.iter_mut().skip(pane) {
                    if lines_up(&item.label) {
                        item.label.insert_str(0, NO_MARK);
                    }
                }
                *column = MarkColumn::Present;
                mark
            }
            (None, MarkColumn::Present) if lines_up(&name) => NO_MARK,
            (None, _) => "",
        };
        let suffix = if opens_submenu { SUBMENU_MARK } else { "" };
        format!("{prefix}{name}{suffix}")
    }

    /// Whether the item `text` is a separator. GNU asks a terminal menu's
    /// item only once its key description is part of the text.
    pub(super) fn is_separator(&self, text: &str, shortcut: &str) -> bool {
        match self.0 {
            Style::Toolkit => super::separators::is_separator(text),
            Style::Terminal(_) => shortcut.is_empty() && super::separators::is_separator(text),
        }
    }
}

#[cfg(test)]
#[path = "tests/labels_test.rs"]
mod tests;
