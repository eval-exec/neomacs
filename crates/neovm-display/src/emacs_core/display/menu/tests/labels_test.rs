use super::*;
use neomacs_display_protocol::menu::{MenuAvailability, MenuItemKind};

const OFF: MenuCheckState = MenuCheckState::Off;
const ON: MenuCheckState = MenuCheckState::On;

/// The texts of one pane, composed after an item of another pane.
fn compose(surface: MenuSurface, pane: &[(&str, MenuIndicator, bool)]) -> Vec<String> {
    let entry = |label: String| PopupMenuEntry {
        kind: MenuItemKind::Label {
            availability: MenuAvailability::Enabled,
        },
        help: None,
        label,
        shortcut: String::new(),
        depth: 0,
    };
    let mut items = vec![entry("Other pane".to_owned())];
    let mut labels = PaneLabels::new(surface, items.len());
    for (name, button, opens_submenu) in pane {
        let label = labels.compose((*name).to_owned(), *button, *opens_submenu, &mut items);
        items.push(entry(label));
    }
    assert_eq!(items.remove(0).label, "Other pane");
    items.into_iter().map(|item| item.label).collect()
}

const PANE: &[(&str, MenuIndicator, bool)] = &[
    ("Early", MenuIndicator::None, false),
    ("--", MenuIndicator::None, false),
    ("", MenuIndicator::None, false),
    ("Open", MenuIndicator::None, true),
    ("Toggle", MenuIndicator::Toggle(ON), false),
    ("Toggle", MenuIndicator::Toggle(OFF), false),
    ("Radio", MenuIndicator::Radio(ON), false),
    ("Radio", MenuIndicator::Radio(OFF), true),
    ("Late", MenuIndicator::None, true),
    ("-dash", MenuIndicator::None, false),
    ("--", MenuIndicator::Toggle(ON), false),
];

#[test]
fn a_terminal_pane_lines_up_with_its_buttons() {
    assert_eq!(
        compose(MenuSurface::Terminal, PANE),
        [
            "    Early",
            "--",
            "",
            "    Open >",
            "[X] Toggle",
            "[ ] Toggle",
            "(*) Radio",
            "( ) Radio >",
            "    Late >",
            "-dash",
            "[X] --",
        ]
    );
}

#[test]
fn a_terminal_pane_without_buttons_has_no_mark_column() {
    assert_eq!(
        compose(MenuSurface::Terminal, &PANE[..4]),
        ["Early", "--", "", "Open >"]
    );
}

#[test]
fn a_toolkit_draws_the_marks_itself() {
    let names: Vec<_> = PANE.iter().map(|(name, ..)| (*name).to_owned()).collect();
    assert_eq!(compose(MenuSurface::Toolkit, PANE), names);
}

#[test]
fn a_key_description_makes_a_terminal_separator_an_item() {
    for (surface, with_key) in [(MenuSurface::Terminal, false), (MenuSurface::Toolkit, true)] {
        let labels = PaneLabels::new(surface, 0);
        assert!(labels.is_separator("--", ""));
        assert_eq!(labels.is_separator("--", "C-c"), with_key);
    }
}
