#![cfg(unix)]
//! Which string each character of a mode, header or tab line belongs to, and
//! how those strings look: GNU `display_mode_element`, `display_min_width` and
//! `mode_line_string` (src/xdisp.c, src/dispnew.c).

use crate::support::*;
use neomacs_tui_tests::TuiSession;
use std::time::Duration;

/// `f5` shows the next format on all three lines. `f6` writes what
/// `posn-at-x-y` says about every column of every format.
const FIXTURE: &str = r#";;; -*- lexical-binding: t -*-
(setq inhibit-startup-screen t)
(xterm-mouse-mode 1)
(defvar risky (concat "risky " (propertize "%b" 'k 1)))
(put 'risky 'risky-local-variable t)
(defvar plain (propertize "plain" 'face 'underline 'k 2))
(defvar plain-list
  (list (propertize "list" 'face 'underline) '(:propertize "gone" k 3) '(:eval "gone")))
(setq global-mode-string (list (propertize "gm" 'face 'underline 'k 4)))
(defun wide (text columns &rest properties)
  (apply #'propertize text 'display `(min-width (,columns)) properties))
(defvar formats
  (list
   (list "lists" (list "ab" "%b" (propertize "XY" 'help-echo "h")))
   (list "wide characters" (list "a" "漢字" "b"))
   (list "a composed character" (list "ae\u0301b" "c"))
   (list "a tab and a control character" (list "a\tb" "c\C-ad" "e"))
   (list "a stretch" (list "a" (propertize " " 'display '(space :align-to 10)) "b"))
   (list "display strings"
         (list "a" (propertize "Q" 'display "sh") "b" (propertize "R" 'display "ow") "c"))
   (list "a display property on a construct"
         (list (propertize "%b" 'display "foo") (propertize "%l" 'display "bar") "z"))
   (list "equal texts" (list (propertize "A" 'k 1) (propertize "A" 'k 2) "A"))
   (list "propertized elements" (list '(:propertize ("p" "%b") help-echo "h" face underline) "z"))
   (list "nested properties" (list '(:propertize ("a" (:propertize "b%b" k 1)) face underline) "z"))
   (list "evaluated elements" (list '(:eval (propertize "ev%b" 'k 3)) "z"))
   (list "symbols" (list "" 'risky 'plain 'plain-list "z"))
   (list "numbers" (list '(6 "ab") '(-2 "wxyz") '(12 "%b") "z"))
   (list "field widths" (list (propertize "%14b" 'k 4) "%[%]%p" "z"))
   (list "the ends of strings" (list "x%" "y%5" "z\0w" "v"))
   (list "the global mode string" (list "%M" '(:propertize "a%5Mb" face bold) "z"))
   (list "dashes" "x%-")
   (list "minimum width" (list (wide "abc" 8.0) (propertize "zz" 'face 'underline)))
   (list "minimum width of constructs"
         (list '(:propertize "%p" display (min-width (8.0)) face underline)
               '(:propertize "%l" display (min-width (6.0))) "z"))
   (list "minimum width of a list"
         (list '(:propertize ("%e" "a") display (min-width (8.0)))
               '(4 "")
               '(:propertize "bc" display (min-width (6.0)) face underline) "z"))
   (list "minimum width inside a string"
         (list (concat "a" (wide "bc" 6.0) "d") (concat (wide "ef" 6.0) "g") "z"))
   (list "minimum width under a number" (list (list 7 (wide "ab" 5.0) "c") "z"))
   (list "a fraction as minimum width" (list (wide "ab" 6.5) "z"))
   (list "the default" (default-value 'mode-line-format))))
(defun show (format)
  (setq mode-line-format format header-line-format format tab-line-format format)
  (redisplay t))
(defvar rest formats)
(defun show-next ()
  (interactive)
  (show (cadar rest))
  (message "showing %s." (car (pop rest))))
(defun write-positions ()
  (interactive)
  (let ((lines nil) (print-escape-control-characters t))
    (pcase-dolist (`(,name ,format) formats)
      (show format)
      (dolist (y (list 0 1 (1- (window-total-height))))
        (dotimes (x 40)
          (let ((posn (posn-at-x-y x y nil t)))
            (push (format "%s, row %d column %d: %S\n" name y x (cdr posn)) lines)))))
    (write-region (apply #'concat (nreverse lines)) nil "~/positions" nil 'quiet))
  (message "wrote the positions"))
(global-set-key [f5] #'show-next)
(global-set-key [f6] #'write-positions)
"#;

const F5: &[u8] = b"\x1b[15~";
const F6: &[u8] = b"\x1b[17~";

fn boot_with_formats() -> (TuiSession, TuiSession, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("mode-line-strings.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(&fixture, FIXTURE).expect("write the fixture");
    let (gnu, neo) = boot_pair(&format!("-l {}", fixture.display()));
    (gnu, neo, directory)
}

/// Wait until a row of both terminals has TEXT, and fail when one never does.
fn wait_for_text(gnu: &mut TuiSession, neo: &mut TuiSession, text: &str) {
    let shown = |grid: &[String]| grid.iter().any(|row| row.contains(text));
    wait_for_both(gnu, neo, Duration::from_secs(20), shown);
    for (editor, session) in [("GNU", gnu), ("Neomacs", neo)] {
        let grid = session.text_grid();
        assert!(
            shown(&grid),
            "{editor} never shows {text:?}:\n{}",
            grid.join("\n")
        );
    }
}

#[test]
fn every_character_belongs_to_the_string_that_gnu_names() {
    let (mut gnu, mut neo, _directory) = boot_with_formats();
    send_both_raw(&mut gnu, &mut neo, F6);
    wait_for_text(&mut gnu, &mut neo, "wrote the positions");
    let positions = |session: &TuiSession| {
        std::fs::read_to_string(session.home_dir().join("positions")).expect("the positions")
    };
    let (gnu, neo) = (positions(&gnu), positions(&neo));
    assert_eq!(gnu.lines().count(), 24 * 3 * 40, "{gnu}");
    let different: Vec<String> = gnu
        .lines()
        .zip(neo.lines())
        .filter(|(gnu, neo)| gnu != neo)
        .map(|(gnu, neo)| format!("GNU {gnu}\nNeo {neo}"))
        .collect();
    assert!(
        different.is_empty(),
        "{} positions differ:\n{}",
        different.len(),
        different.join("\n")
    );
    assert_eq!(neo.lines().count(), gnu.lines().count());
}

#[test]
fn every_string_looks_as_in_gnu() {
    let (mut gnu, mut neo, _directory) = boot_with_formats();
    let names = FIXTURE
        .lines()
        .filter_map(|line| line.strip_prefix("   (list \""))
        .filter_map(|line| line.split_once('"').map(|(name, _)| name));
    let mut shown = 0;
    // The last one is the default mode line, which every other test shows.
    for name in names.filter(|name| *name != "the default") {
        send_both_raw(&mut gnu, &mut neo, F5);
        wait_for_text(&mut gnu, &mut neo, &format!("showing {name}."));
        read_both(&mut gnu, &mut neo, Duration::from_millis(200));
        assert_pair_exact_display(name, &gnu, &neo);
        shown += 1;
    }
    assert_eq!(shown, 23);
}

const MODE_LINE: usize = 48;

/// The two halves of a click, as an SGR mouse report ends.
#[derive(Clone, Copy)]
enum Button {
    Press,
    Release,
}

/// Press or release the left button on the second character of TEXT in the
/// mode line, whose column is AT.
fn send_button(gnu: &mut TuiSession, neo: &mut TuiSession, at: usize, button: Button) {
    let end = match button {
        Button::Press => 'M',
        Button::Release => 'm',
    };
    let event = format!("\x1b[<0;{};{}{end}", at + 1, MODE_LINE + 1);
    send_both_raw(gnu, neo, event.as_bytes());
}

/// The one-based column of TEXT in the mode line of both terminals.
fn mode_line_column(gnu: &TuiSession, neo: &TuiSession, text: &str) -> usize {
    let [gnu, neo] = [gnu, neo].map(|session| {
        let row = session.text_grid().swap_remove(MODE_LINE);
        row.find(text)
            .map(|start| row[..start].chars().count() + 1)
            .unwrap_or_else(|| panic!("{text:?} is not in {row:?}"))
    });
    assert_eq!(neo, gnu, "{text}");
    gnu
}

fn assert_same_text(gnu: &mut TuiSession, neo: &mut TuiSession, step: &str) {
    read_both(gnu, neo, Duration::from_millis(300));
    assert_eq!(neo.text_grid(), gnu.text_grid(), "{step}");
}

/// A button runs what the string under the mouse binds: the menu of a major
/// mode for its name, another buffer for the name of the buffer.
#[test]
fn a_click_runs_the_binding_of_the_string_under_the_mouse() {
    let (mut gnu, mut neo) = boot_pair("--eval=(xterm-mouse-mode)");
    let mode = mode_line_column(&gnu, &neo, "Interaction");
    send_button(&mut gnu, &mut neo, mode, Button::Press);
    wait_for_text(&mut gnu, &mut neo, "Evaluate and Print");
    assert_same_text(&mut gnu, &mut neo, "the menu of the major mode");
    send_both_raw(&mut gnu, &mut neo, b"\x07");
    send_button(&mut gnu, &mut neo, mode, Button::Release);
    read_both(&mut gnu, &mut neo, Duration::from_millis(500));

    let name = mode_line_column(&gnu, &neo, "*scratch*");
    send_button(&mut gnu, &mut neo, name, Button::Press);
    send_button(&mut gnu, &mut neo, name, Button::Release);
    wait_for_text(&mut gnu, &mut neo, "*Messages*");
    assert_same_text(&mut gnu, &mut neo, "another buffer");
}
