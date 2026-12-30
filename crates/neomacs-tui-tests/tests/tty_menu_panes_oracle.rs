#![cfg(unix)]
//! Terminal menus of several panes. GNU `tty_menu_show` (src/term.c) makes
//! each pane an item of one menu, and `tty_menu_activate` opens the pane under
//! the pointer beside it.

use crate::support::*;
use neomacs_tui_tests::{TuiSession, TuiTerminalConfig};
use std::time::Duration;

const FIXTURE: &str = r#";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t)
(xterm-mouse-mode 1)
(defun pick-it () (interactive))
(defun pane (name &rest items)
  (let ((map (if name (make-sparse-keymap name) (make-sparse-keymap))))
    (dolist (item items map)
      (define-key-after map (vector (car item)) (cdr item)))))
(defvar one '("Title" ("Pane" ("a" . 1) "text" ("b" . 2))))
(defvar three
  '("Title" ("First" ("aa" . 1) "text" ("bbb" . 2))
    ("Second pane" ("c" . 3) ("a long item" . 4)) ("Third" ("z" . 5))))
(defvar maps
  (list (pane "Map one" '(a menu-item "Item a" pick-it :help "Help a")
              '(b menu-item "Item b" pick-it :keys "K"))
        (pane nil '(c menu-item "Item c" pick-it))
        (pane "Map three" '(d menu-item "Item d" pick-it :enable nil :help "Help d")
              '(e menu-item "Item e" pick-it :button (:toggle . t)))))
(defvar at
  (pane "Root" '(a menu-item "Item a" pick-it)
        `(p menu-item "@Pane p" ,(pane "P" '(b menu-item "Item b" pick-it)
                                       `(q menu-item "@Pane q" ,(pane "Q" '(c menu-item "Item c" pick-it)))))
        `(r menu-item "@Pane r" ,(pane "R" '(d menu-item "Item d" pick-it)))
        `(n menu-item "@Never" ,(pane "N" '(x menu-item "Item x" pick-it)) :enable nil)
        '(z menu-item "Item z" pick-it)))
(defvar only-panes
  (pane "Empty" `(p menu-item "@Pane p" ,(pane "P" '(b menu-item "Item b" pick-it)))))
(defvar unnamed (pane nil '(a menu-item "Item a" pick-it)))
(defvar long
  (list "Title" (cons "Many" (mapcar (lambda (n) (cons (format "item %d" n) n)) (number-sequence 1 40)))
        '("Few" ("only" . x))))
(defun show (column menu)
  (lambda ()
    (interactive)
    (message "chose %S"
             (condition-case nil
                 (x-popup-menu (list (list column 3) (selected-window)) menu)
               (quit 'quit)))))
(global-set-key "\C-c1" (show 10 one))
(global-set-key "\C-c3" (show 10 three))
(global-set-key "\C-cm" (show 10 maps))
(global-set-key "\C-ca" (show 10 at))
(global-set-key "\C-co" (show 10 only-panes))
(global-set-key "\C-cu" (show 10 unnamed))
(global-set-key "\C-cl" (show 10 long))
(global-set-key "\C-cr" (show 85 three))
(global-set-key "\C-ce"
  (lambda ()
    (interactive)
    (message "said %S"
             (condition-case error
                 (x-popup-menu (list (list 10 3) (selected-window)) (pane "Nothing"))
               (error error)))))
"#;

const DOWN: &[u8] = b"\x0e";
const UP: &[u8] = b"\x10";
const RETURN: &[u8] = b"\r";
const QUIT: &[u8] = b"\x07";

/// The mouse moves to the zero-based cell.
fn hover(row: usize, column: usize) -> Vec<u8> {
    format!("\x1b[<35;{};{}M", column + 1, row + 1).into_bytes()
}

/// The mouse moves to the zero-based cell, and its left button goes down and
/// up there. A menu chooses the item the mouse last moved to.
fn click(row: usize, column: usize) -> Vec<u8> {
    let mut input = hover(row, column);
    let (column, row) = (column + 1, row + 1);
    input.extend(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").into_bytes());
    input
}

fn look(screen: &vt100::Screen, row: u16, column: u16) -> impl PartialEq + std::fmt::Debug {
    screen.cell(row, column).map(|cell| {
        (
            // An erased cell and a written blank look the same.
            cell.contents().trim_end().to_owned(),
            cell.fgcolor(),
            cell.bgcolor(),
            [cell.bold(), cell.italic(), cell.underline(), cell.inverse()],
        )
    })
}

/// The first cell that does not look alike. The menu bars depend on the window
/// system an editor was built for.
fn first_difference(gnu: &vt100::Screen, neo: &vt100::Screen) -> Option<(u16, u16)> {
    (1..24)
        .flat_map(|row| (0..100).map(move |column| (row, column)))
        .find(|&(row, column)| look(gnu, row, column) != look(neo, row, column))
}

fn cursor(screen: &vt100::Screen) -> ((u16, u16), bool) {
    (screen.cursor_position(), screen.hide_cursor())
}

/// Send each input and compare the whole screen after it.
fn assert_same_steps(steps: &[(&str, &[u8])]) {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("menu-panes.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(&fixture, FIXTURE).expect("write the fixture");
    let arguments = format!("-l {}", fixture.display());
    let terminal = TuiTerminalConfig::new("xterm-256color", 24, 100);
    let mut gnu = TuiSession::gnu_emacs_on_terminal(&arguments, terminal.clone());
    let mut neo = TuiSession::neomacs_on_terminal(&arguments, terminal);
    // The mode line shows before the buffer has its text.
    let ready = |grid: &[String]| {
        grid.iter()
            .any(|row| row.contains("This buffer is for text"))
    };
    gnu.read_until(Duration::from_secs(20), ready);
    neo.read_until(Duration::from_secs(20), ready);
    read_both(&mut gnu, &mut neo, Duration::from_secs(1));
    let mut failures = Vec::new();
    for (step, input) in steps {
        send_both_raw(&mut gnu, &mut neo, input);
        read_answers(&mut gnu, &mut neo, |gnu, neo| {
            let (gnu, neo) = (gnu.screen(), neo.screen());
            cursor(gnu) == cursor(neo) && first_difference(gnu, neo).is_none()
        });
        let (gnu, neo) = (gnu.screen(), neo.screen());
        let different = first_difference(gnu, neo);
        if different.is_some() || cursor(gnu) != cursor(neo) {
            failures.push(format!(
                "== {step}: first different cell {different:?}, cursor GNU {:?} Neomacs {:?}\nGNU:\n{}\nNeomacs:\n{}",
                cursor(gnu),
                cursor(neo),
                gnu.contents(),
                neo.contents(),
            ));
        }
        if std::env::var_os("SHOW_GNU_MENUS").is_some() {
            println!("== {step}\n{}", gnu.contents());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_single_pane_shows_its_name_and_not_the_title() {
    assert_same_steps(&[
        ("one pane", b"\x03\x31"),
        ("its last item", &DOWN.repeat(2)),
        ("chosen", RETURN),
        ("a pane without a name", b"\x03u"),
        ("quit", QUIT),
    ]);
}

#[test]
fn a_menu_of_panes_opens_the_pane_under_the_pointer() {
    assert_same_steps(&[
        ("three panes", b"\x033"),
        ("the second", DOWN),
        ("the third", DOWN),
        ("back to the first", DOWN),
        ("up to the third", UP),
        ("a pane cannot be chosen", RETURN),
        ("again", b"\x033"),
        ("quit", QUIT),
    ]);
}

#[test]
fn the_mouse_chooses_from_a_side_pane() {
    assert_same_steps(&[
        ("three panes", b"\x033"),
        ("the second", &hover(5, 12)),
        ("into the side pane", &hover(6, 27)),
        ("beside it", &hover(12, 60)),
        ("the first pane", &hover(4, 12)),
        ("the disabled text", &hover(5, 26)),
        ("an item", &hover(6, 26)),
        ("back on its pane", &hover(4, 12)),
        ("chosen from the first pane", &click(6, 26)),
        ("once more", b"\x033"),
        ("the second pane again", &hover(5, 12)),
        ("chosen from the second pane", &click(6, 27)),
        ("again", b"\x033"),
        ("a click outside", &click(15, 60)),
    ]);
}

#[test]
fn keymaps_are_panes() {
    assert_same_steps(&[
        ("a list of keymaps", b"\x03m"),
        ("into the first", &hover(4, 25)),
        ("the unnamed pane", &hover(5, 12)),
        ("the last pane", &hover(6, 12)),
        ("a disabled item with help", &hover(6, 25)),
        ("chosen", &click(7, 25)),
        ("no items", b"\x03e"),
    ]);
}

#[test]
fn submenus_named_with_an_at_sign_are_panes() {
    assert_same_steps(&[
        ("submenus named @", b"\x03a"),
        ("the second pane", DOWN),
        ("the third pane", DOWN),
        ("the fourth pane", DOWN),
        ("chosen from it", &click(7, 21)),
        ("only such submenus", b"\x03o"),
        ("the other pane", DOWN),
        ("quit", QUIT),
    ]);
}

#[test]
fn panes_scroll_and_stay_on_the_screen() {
    assert_same_steps(&[
        ("a long pane", b"\x03l"),
        ("the other pane", DOWN),
        ("back", UP),
        ("its fourth item", &hover(5, 20)),
        ("chosen", RETURN),
        ("at the right edge", b"\x03r"),
        ("the second pane", DOWN),
        ("quit", QUIT),
    ]);
}
