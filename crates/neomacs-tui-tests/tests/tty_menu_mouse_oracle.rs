#![cfg(unix)]
//! What the mouse and the arrow keys do in a terminal menu: GNU
//! `tty_menu_show`, `tty_menu_activate` and `read_menu_input` (src/term.c)
//! under `tty-menu-navigation-map` (lisp/menu-bar.el).

use crate::support::*;
use neomacs_tui_tests::TuiSession;

const FIXTURE: &str = r#";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t)
(xterm-mouse-mode 1)
(defun pick-it () (interactive))
(defvar pick (make-sparse-keymap "Pick"))
(define-key pick [three] '(menu-item "Third" pick-it))
(define-key pick [two] '(menu-item "Second" pick-it :enable nil))
(define-key pick [one] '(menu-item "First" pick-it))
(defvar long (make-sparse-keymap "Long"))
(dotimes (i 60)
  (define-key-after long (vector (intern (format "item%d" i)))
    (list 'menu-item (format "Item %d" i) 'pick-it)))
(defvar lines (make-sparse-keymap "Lines"))
(define-key lines [off] '(menu-item "--" nil :enable nil))
(define-key lines [line] '(menu-item "--"))
(define-key lines [label] '(menu-item "Label"))
(define-key lines [first] '(menu-item "First" pick-it))
(defun choose (menu)
  (lambda (event)
    (interactive "e")
    (message nil)
    (message "chose %S" (x-popup-menu event menu))))
(define-key global-map [down-mouse-3] (choose pick))
(define-key global-map [down-mouse-2] (choose long))
(define-key global-map [C-down-mouse-3] (choose lines))
(defun key-heads (keys)
  (mapcar (lambda (key) (if (consp key) (car key) key)) (append keys nil)))
(defun say-keys ()
  (interactive)
  (message nil)
  (message "keys %S" (list (key-heads (this-command-keys-vector))
                           (key-heads (this-single-command-keys))
                           (key-heads (this-single-command-raw-keys)))))
(defvar say (make-sparse-keymap "Say"))
(define-key say [other] '(menu-item "Other" say-keys))
(define-key say [keys] '(menu-item "Keys" say-keys))
(define-key global-map [C-down-mouse-1] 'say-keys)
(define-key global-map [C-mouse-1] 'ignore)
(define-key global-map [M-down-mouse-1] say)
(define-key global-map [M-down-mouse-3]
  (lambda (event) (interactive "e") (x-popup-menu event pick) (say-keys)))
(global-set-key [mode-line mouse-1]
  (lambda (event) (interactive "e") (message "mode line of %s" (posn-window (event-end event)))))
"#;

/// Bytes an xterm sends for the mouse at a one-based column and row.
fn press(button: u8, column: u16, row: u16) -> Vec<u8> {
    format!("\x1b[<{button};{column};{row}M").into_bytes()
}

fn release(button: u8, column: u16, row: u16) -> Vec<u8> {
    format!("\x1b[<{button};{column};{row}m").into_bytes()
}

fn hover(column: u16, row: u16) -> Vec<u8> {
    press(35, column, row)
}

const WHEEL_DOWN: u8 = 65;
const DOWN: &[u8] = b"\x1b[B";
const UP: &[u8] = b"\x1b[A";
const RET: &[u8] = b"\r";

/// Both editors with the fixture loaded, and the directory that holds it.
fn boot_with_menus() -> (TuiSession, TuiSession, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("menu-mouse.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(&fixture, FIXTURE).expect("write the fixture");
    let (gnu, neo) = boot_pair(&format!("-l {}", fixture.display()));
    (gnu, neo, directory)
}

/// Send every scenario's input a step at a time, compare the whole screen
/// after each step, and check the item GNU says was chosen. The terminal has
/// 160 columns and 50 rows.
fn assert_same_choices(scenarios: &[(&str, &[Vec<u8>], &str)]) {
    let said: Vec<String> = scenarios
        .iter()
        .map(|(_, _, chosen)| format!("chose {chosen}"))
        .collect();
    let scenarios: Vec<_> = scenarios
        .iter()
        .zip(&said)
        .map(|((name, steps, _), said)| (*name, *steps, said.as_str()))
        .collect();
    assert_same_choices_say(&scenarios);
}

/// Whether the echo area starts with SAID.
fn says(session: &TuiSession, said: &str) -> bool {
    session
        .text_grid()
        .last()
        .is_some_and(|row| row.starts_with(said))
}

/// Read until the menu bars show HEADING, and compare them. The items below
/// a heading depend on the window system that the editor was built for.
fn assert_same_menu_bar(gnu: &mut TuiSession, neo: &mut TuiSession, heading: &str, step: &str) {
    let bar = |session: &TuiSession| session.text_grid().swap_remove(0);
    read_answers(gnu, neo, |gnu, neo| {
        bar(gnu).contains(heading) && bar(gnu) == bar(neo)
    });
    let gnu_bar = bar(gnu);
    assert!(gnu_bar.contains(heading), "GNU, {step}: {gnu_bar:?}");
    assert_eq!(bar(neo), gnu_bar, "{step}");
}

/// Like [`assert_same_choices`], but check how the echo area starts.
fn assert_same_choices_say(scenarios: &[(&str, &[Vec<u8>], &str)]) {
    let (mut gnu, mut neo, _directory) = boot_with_menus();
    for (name, steps, said) in scenarios {
        for (index, input) in steps.iter().enumerate() {
            send_both_raw(&mut gnu, &mut neo, input);
            let is_last = index + 1 == steps.len();
            read_answers(&mut gnu, &mut neo, |gnu, neo| {
                (!is_last || says(gnu, said)) && gnu.text_grid() == neo.text_grid()
            });
            assert_eq!(
                neo.text_grid(),
                gnu.text_grid(),
                "{name}: after step {index}"
            );
        }
        assert!(
            says(&gnu, said),
            "{name}: GNU must say {said:?}: {:?}",
            gnu.text_grid()
        );
    }
}

#[test]
fn releasing_the_button_chooses_the_item_under_the_mouse() {
    assert_same_choices(&[
        (
            "on the first item",
            &[press(2, 20, 8), release(2, 20, 8)],
            "(one)",
        ),
        (
            "on the last item",
            &[press(2, 20, 8), hover(20, 10), release(2, 20, 10)],
            "(three)",
        ),
        (
            "on a disabled item",
            &[press(2, 20, 8), hover(20, 9), release(2, 20, 9)],
            "nil",
        ),
        (
            "beside the menu",
            &[press(2, 20, 8), hover(60, 20), release(2, 60, 20)],
            "nil",
        ),
    ]);
}

#[test]
fn a_label_and_a_separator_can_be_chosen() {
    const CONTROL: u8 = 16;
    assert_same_choices(&[
        (
            "a label",
            &[press(CONTROL + 2, 20, 8), DOWN.to_vec(), RET.to_vec()],
            "(label)",
        ),
        (
            "a separator",
            &[press(CONTROL + 2, 20, 8), DOWN.repeat(2), RET.to_vec()],
            "(line)",
        ),
        (
            "a disabled separator",
            &[press(CONTROL + 2, 20, 8), DOWN.repeat(3), RET.to_vec()],
            "nil",
        ),
    ]);
}

#[test]
fn the_arrows_go_around_the_menu_bar() {
    let (mut gnu, mut neo) = boot_pair("");
    for (keys, heading) in [
        ("F10", "File >"),
        ("LEFT", "Help >"),
        ("LEFT", "Lisp-Interaction >"),
        ("RIGHT", "Help >"),
        ("RIGHT", "File >"),
        ("RIGHT", "Edit >"),
    ] {
        send_both(&mut gnu, &mut neo, keys);
        assert_same_menu_bar(&mut gnu, &mut neo, heading, &format!("after {keys}"));
    }
}

#[test]
fn a_terminal_menu_stays_inside_the_frame() {
    assert_same_choices(&[
        (
            "at the bottom",
            &[press(2, 20, 47), release(2, 20, 47)],
            "(one)",
        ),
        (
            "at the right edge",
            &[press(2, 158, 8), release(2, 158, 8)],
            "(one)",
        ),
    ]);
}

#[test]
fn the_wheel_and_the_arrows_wrap_and_scroll() {
    assert_same_choices(&[
        (
            "the wheel",
            &[
                press(2, 20, 8),
                press(WHEEL_DOWN, 20, 8),
                press(WHEEL_DOWN, 20, 8),
                RET.to_vec(),
            ],
            "(three)",
        ),
        (
            "up from the first item",
            &[press(2, 20, 8), UP.to_vec(), RET.to_vec()],
            "(three)",
        ),
        (
            "down from the last item",
            &[press(2, 20, 8), DOWN.repeat(3), RET.to_vec()],
            "(one)",
        ),
        (
            "down a long menu",
            &[press(1, 20, 8), DOWN.repeat(55), RET.to_vec()],
            "(item55)",
        ),
        (
            "up from the top of a long menu",
            &[press(1, 20, 8), UP.to_vec(), RET.to_vec()],
            "(item59)",
        ),
    ]);
}

#[test]
fn a_click_on_the_menu_bar_opens_the_menu_under_the_mouse() {
    let (mut gnu, mut neo, _directory) = boot_with_menus();
    let bar = gnu.text_grid().swap_remove(0);
    let column = |heading: &str| {
        let start = bar.find(heading).expect("the heading is in the menu bar");
        u16::try_from(start + 1).expect("a column of the terminal")
    };
    for (name, column, heading) in [
        ("the first letter of a heading", column("Edit"), "Edit >"),
        (
            "the last letter of a heading",
            column("Options") + 6,
            "Options >",
        ),
        ("the first heading", column("File"), "File >"),
        ("the blank after a heading", column("Edit") + 4, "Edit >"),
        ("the last heading", column("Help"), "Help >"),
        ("beside the headings", 120, "File >"),
    ] {
        send_both_raw(&mut gnu, &mut neo, &press(0, column, 1));
        send_both_raw(&mut gnu, &mut neo, &release(0, column, 1));
        assert_same_menu_bar(&mut gnu, &mut neo, heading, name);
        send_both_raw(&mut gnu, &mut neo, b"\x07");
        read_answers(&mut gnu, &mut neo, |gnu, neo| {
            gnu.text_grid() == neo.text_grid()
        });
        assert_eq!(neo.text_grid(), gnu.text_grid(), "after closing: {name}");
    }
}

/// A terminal sends a click as bytes that `input-decode-map` makes an event
/// of. The event is on the mode line, not in the text, all the same. The click
/// is on the dashes, which have no keymap of their own.
#[test]
fn a_click_on_the_mode_line_is_not_a_click_in_the_text() {
    assert_same_choices_say(&[(
        "the mode line",
        &[press(0, 140, 49), release(0, 140, 49)],
        "mode line of #<window",
    )]);
}

/// The keys that a command can ask for (`this-command-keys-vector`,
/// `this-single-command-keys`, `this-single-command-raw-keys`). The raw keys
/// are the bytes that the terminal sent, and GNU reads the keys that move
/// through a terminal menu in the middle of the command's own sequence.
#[test]
fn a_command_can_ask_for_the_keys_of_a_click_and_of_a_menu() {
    const META: u8 = 8;
    const CONTROL: u8 = 16;
    assert_same_choices_say(&[
        (
            "a click",
            &[press(CONTROL, 20, 8)],
            "keys ((C-down-mouse-1)",
        ),
        (
            "an item of a menu that belongs to the click",
            &[press(META, 20, 8), DOWN.to_vec(), RET.to_vec()],
            "keys (",
        ),
        (
            "a menu that the command shows",
            &[press(META + 2, 20, 8), DOWN.repeat(2), RET.to_vec()],
            "keys (",
        ),
    ]);
}
