#![cfg(unix)]
//! What the mouse and the arrow keys do in a terminal menu: GNU
//! `tty_menu_show`, `tty_menu_activate` and `read_menu_input` (src/term.c)
//! under `tty-menu-navigation-map` (lisp/menu-bar.el).

use crate::support::*;
use std::time::Duration;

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

/// Send every scenario's input a step at a time, compare the whole screen
/// after each step, and check the item GNU says was chosen. The terminal has
/// 160 columns and 50 rows.
fn assert_same_choices(scenarios: &[(&str, &[Vec<u8>], &str)]) {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("menu-mouse.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(&fixture, FIXTURE).expect("write the fixture");
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", fixture.display()));
    for (name, steps, chosen) in scenarios {
        for (index, input) in steps.iter().enumerate() {
            send_both_raw(&mut gnu, &mut neo, input);
            std::thread::sleep(Duration::from_millis(400));
            read_both(&mut gnu, &mut neo, Duration::from_millis(200));
            assert_eq!(
                neo.text_grid(),
                gnu.text_grid(),
                "{name}: after step {index}"
            );
        }
        let chosen = format!("chose {chosen}");
        assert!(
            gnu.text_grid()
                .last()
                .is_some_and(|row| row.trim_end() == chosen),
            "{name}: GNU must say {chosen:?}: {:?}",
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
        std::thread::sleep(Duration::from_millis(500));
        read_both(&mut gnu, &mut neo, Duration::from_millis(300));
        let gnu_bar = gnu.text_grid().swap_remove(0);
        assert!(gnu_bar.contains(heading), "GNU after {keys}: {gnu_bar:?}");
        assert_eq!(neo.text_grid()[0], gnu_bar, "after {keys}");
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
