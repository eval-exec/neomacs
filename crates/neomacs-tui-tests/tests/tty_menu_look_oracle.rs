#![cfg(unix)]
//! How a terminal menu looks: the four faces GNU `tty_menu_activate`
//! (src/term.c) derives, and the marks `single_menu_item` (src/menu.c) writes
//! before the names of buttons.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, TuiTerminalConfig};
use std::time::Duration;

const FIXTURE: &str = r#";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t)
(defun pick-it () (interactive))
(defvar on t)
(defun pane (name &rest items)
  (let ((map (make-sparse-keymap name)))
    (dolist (item items map)
      (define-key-after map (vector (car item)) (cdr item)))))
(defvar sub (pane "Sub" '(x menu-item "X" pick-it)))
(defvar marks
  (pane "Marks"
        '(early menu-item "Early" pick-it)
        '(line "--")
        '(label menu-item "Label")
        '(empty menu-item "" pick-it :keys "E")
        '(dash menu-item "-dash" pick-it)
        '(toggle-on menu-item "Toggle on" pick-it :button (:toggle . on))
        '(toggle-off menu-item "Toggle off" pick-it :button (:toggle . (not on)))
        '(radio-on menu-item "Radio on" pick-it :button (:radio . on) :keys "R")
        '(radio-off menu-item "Radio off" pick-it :button (:radio . nil) :enable nil)
        '(late menu-item "Late" pick-it)
        `(sub menu-item "Submenu" ,sub)
        `(sub-button menu-item "Submenu button" ,sub :button (:toggle . (not on)))
        '(label-button menu-item "Label button" nil :button (:radio . (not on)))
        '(line-button menu-item "--" pick-it :button (:toggle . on))
        '(disabled menu-item "Disabled" pick-it :enable nil)
        '(disabled-line menu-item "--" nil :enable nil)
        '(double "--double-line")
        '(line-key menu-item "--" pick-it :keys "L")))
(defvar plain
  (pane "Plain" '(one menu-item "One" pick-it) `(sub menu-item "Submenu" ,sub)))
(defun show (menu)
  (lambda ()
    (interactive)
    (x-popup-menu (list '(10 3) (selected-window)) menu)))
(global-set-key "\C-cm" (show marks))
(global-set-key "\C-cp" (show plain))
(global-set-key "\C-cf"
  (lambda ()
    (interactive)
    (set-face-attribute 'tty-menu-enabled-face nil :foreground "red"
                        :background 'unspecified :underline t :slant 'italic)
    (set-face-attribute 'tty-menu-disabled-face nil :foreground 'unspecified
                        :background 'unspecified :weight 'normal :strike-through t)
    (set-face-attribute 'tty-menu-selected-face nil :background 'unspecified
                        :inverse-video t)))
"#;

const DOWN: &[u8] = b"\x0e";
const QUIT: &[u8] = b"\x07";

/// The cells of the menu, its title included.
const ROWS: std::ops::Range<u16> = 3..22;
const COLUMNS: std::ops::Range<u16> = 9..60;

/// The cells of the menu that do not look alike.
fn menu_differences(gnu: &vt100::Screen, neo: &vt100::Screen) -> Vec<String> {
    let mut differences = Vec::new();
    for row in ROWS {
        for column in COLUMNS {
            let (gnu, neo) = (gnu.cell(row, column), neo.cell(row, column));
            // An erased cell and a written blank look the same.
            let contents =
                |cell: Option<&vt100::Cell>| cell.map(|cell| cell.contents().trim_end().to_owned());
            let look = |cell: Option<&vt100::Cell>| {
                cell.map(|cell| {
                    (
                        cell.fgcolor(),
                        cell.bgcolor(),
                        [cell.bold(), cell.italic(), cell.underline(), cell.inverse()],
                    )
                })
            };
            if (contents(gnu), look(gnu)) != (contents(neo), look(neo)) {
                differences.push(format!("({row}, {column}): GNU {gnu:?}, Neomacs {neo:?}"));
            }
        }
    }
    differences
}

fn shows(session: &TuiSession, shown: &str) -> bool {
    session.text_grid().iter().any(|row| row.contains(shown))
}

fn cursor(screen: &vt100::Screen) -> ((u16, u16), bool) {
    (screen.cursor_position(), screen.hide_cursor())
}

fn assert_same_menu(gnu: &TuiSession, neo: &TuiSession, step: &str, shown: &str) {
    assert!(
        shows(gnu, shown),
        "{step}: GNU must show {shown:?}: {:?}",
        gnu.text_grid()
    );
    let (gnu, neo) = (gnu.screen(), neo.screen());
    let differences = menu_differences(gnu, neo);
    assert!(
        differences.is_empty(),
        "{step}: {} cells differ, first {:#?}\nGNU:\n{}\nNeomacs:\n{}",
        differences.len(),
        &differences[..differences.len().min(4)],
        gnu.contents(),
        neo.contents(),
    );
    assert_eq!(
        neo.cursor_position(),
        gnu.cursor_position(),
        "{step}: the cursor is on the active item"
    );
    assert_same_cursor_visibility(gnu, neo, step);
}

fn assert_same_cursor_visibility(gnu: &vt100::Screen, neo: &vt100::Screen, step: &str) {
    assert_eq!(
        neo.hide_cursor(),
        gnu.hide_cursor(),
        "{step}: whether the cursor is hidden"
    );
}

/// Open menus on a terminal of type `term` and compare every cell with GNU.
fn assert_same_look(term: &str, steps: &[(&str, &[u8], &str)]) {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("menu-look.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(&fixture, FIXTURE).expect("write the fixture");
    let arguments = format!("-l {}", fixture.display());
    let terminal = TuiTerminalConfig::new(term, 30, 100);
    let mut gnu = TuiSession::gnu_emacs_on_terminal(&arguments, terminal.clone());
    let mut neo = TuiSession::neomacs_on_terminal(&arguments, terminal);
    let ready = |grid: &[String]| grid.iter().any(|row| row.contains("*scratch*"));
    gnu.read_until(Duration::from_secs(20), ready);
    neo.read_until(Duration::from_secs(20), ready);
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));
    for (step, input, shown) in steps {
        send_both_raw(&mut gnu, &mut neo, input);
        read_answers(&mut gnu, &mut neo, |gnu, neo| {
            shows(gnu, shown)
                && menu_differences(gnu.screen(), neo.screen()).is_empty()
                && cursor(gnu.screen()) == cursor(neo.screen())
        });
        assert_same_menu(&gnu, &neo, step, shown);
    }
    send_both_raw(&mut gnu, &mut neo, QUIT);
    read_answers(&mut gnu, &mut neo, |gnu, neo| {
        !gnu.screen().hide_cursor() && cursor(gnu.screen()) == cursor(neo.screen())
    });
    let (gnu, neo) = (gnu.screen(), neo.screen());
    assert!(!gnu.hide_cursor(), "GNU shows the cursor after the menu");
    assert_same_cursor_visibility(gnu, neo, "after the menu");
    assert_eq!(
        neo.cursor_position(),
        gnu.cursor_position(),
        "after the menu: the cursor is back in the window"
    );
}

#[test]
fn a_menu_has_gnus_faces_and_marks() {
    assert_same_look(
        "xterm-256color",
        &[
            ("the first item", b"\x03m", "[X] Toggle on"),
            ("a separator", DOWN, "(*) Radio on"),
            ("a disabled item", &DOWN.repeat(7), "( ) Radio off"),
        ],
    );
}

#[test]
fn a_menu_without_buttons_has_no_marks() {
    assert_same_look("xterm-256color", &[("the menu", b"\x03p", " Submenu >")]);
}

#[test]
fn a_menu_uses_the_users_faces() {
    assert_same_look(
        "xterm-256color",
        &[
            ("the first item", b"\x03f\x03m", "[X] Toggle on"),
            ("a disabled item", &DOWN.repeat(8), "( ) Radio off"),
        ],
    );
}

#[test]
fn a_menu_on_a_terminal_without_colors() {
    assert_same_look(
        "vt100",
        &[
            ("the first item", b"\x03m", "[X] Toggle on"),
            ("a disabled item", &DOWN.repeat(8), "( ) Radio off"),
        ],
    );
}
