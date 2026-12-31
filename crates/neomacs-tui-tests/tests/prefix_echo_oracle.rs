#![cfg(unix)]
//! The echo of a key sequence and of a prefix argument: GNU shows the prompt,
//! `internal-echo-keystrokes-prefix` and the keys (`echo_update` and
//! `echo_dash`, `src/keyboard.c:552-626`).

use crate::support::*;
use neomacs_tui_tests::{TuiSession, TuiTempFile, compare_session_displays};

/// A pause starts the echo of a key sequence. After that the pause is made too
/// long to happen again, so a later key shows only because the echo goes on.
/// `C-g` ends the sequence and brings the short pause back.
const ONE_PAUSE: &str = r#";;; -*- lexical-binding: t -*-
(setq echo-keystrokes 0.2)
(run-with-idle-timer
 0.6 t
 (lambda ()
   (when (or prefix-arg (length> (this-single-command-keys) 0))
     (setq echo-keystrokes 1000))))
(add-hook 'post-command-hook
          (lambda ()
            (when (eq this-command 'keyboard-quit)
              (setq echo-keystrokes 0.2))))
"#;

/// Type each of SEQUENCES and compare the whole display after every key.
fn assert_same_echo(sequences: &[&[&str]]) {
    let fixture = TuiTempFile::new("neomacs-echo-", "one-pause.el", ONE_PAUSE);
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", fixture.path().display()));
    let alike =
        |gnu: &TuiSession, neo: &TuiSession| compare_session_displays(gnu, neo).is_satisfied();
    for keys in sequences {
        let mut typed = Vec::new();
        for key in *keys {
            send_both(&mut gnu, &mut neo, key);
            typed.push(*key);
            read_answers(&mut gnu, &mut neo, alike);
            assert_pair_exact_display(&format!("{typed:?}"), &gnu, &neo);
        }
        // One at a time: a second `C-g` interrupts what the first one started,
        // such as the help on `C-g` itself after `C-h k`.
        for _ in 0..2 {
            send_both(&mut gnu, &mut neo, "C-g");
            read_answers(&mut gnu, &mut neo, alike);
        }
    }
}

#[test]
fn prefix_arguments_are_echoed() {
    assert_same_echo(&[
        &["C-u"],
        &["C-u", "C-u"],
        &["C-u", "4", "2"],
        &["C-u", "-"],
        &["M-5", "0"],
        &["M--"],
    ]);
}

#[test]
fn keys_after_a_prefix_argument_are_echoed() {
    assert_same_echo(&[
        &["C-u", "C-x"],
        &["C-u", "4", "C-x", "r"],
        &["C-u", "C-n"],
        &["C-u", "C-h"],
        &["C-u", "f1"],
    ]);
}

#[test]
fn pending_keys_are_echoed() {
    assert_same_echo(&[
        &["C-x"],
        &["C-x", "8"],
        &["C-x", "f5"],
        &["ESC"],
        &["C-h"],
        &["M-x", "C-u"],
    ]);
}

/// The prompt of `describe-key` ends when a key arrives, because
/// `tooltip-hide` showed an empty message before the command.
#[test]
fn keys_typed_at_a_key_prompt_are_echoed() {
    assert_same_echo(&[
        &["C-h", "k"],
        &["C-h", "k", "C-x"],
        &["C-h", "k", "C-x", "8"],
        &["C-h", "k", "C-u"],
    ]);
}

/// After a mouse event the echo does not wait for `echo-keystrokes`, because a
/// menu may be about to open (`src/keyboard.c:2874-2878`). Without
/// `menu-prompting` the read then returns nil instead of a key, which leaves
/// the sequence undefined (`src/keyboard.c:2909-2931`).
#[test]
fn keys_are_echoed_at_once_after_a_mouse_event() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let fixture = directory.path().join("mouse-echo.el");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    std::fs::write(
        &fixture,
        r#";;; -*- lexical-binding: t -*-
(setq echo-keystrokes 30)
(xterm-mouse-mode 1)
;; On X11/PGTK/W32 builds, `loadup.el:304-309,335,357-362` loads
;; `touch-screen.el`, which binds `[nil touchscreen-begin]` and
;; `[nil touchscreen-end]` in `function-key-map` (`touch-screen.el:1978-1981`).
;; Clear `[nil]` here so the `nil` returned by `read_char_x_menu_prompt`
;; terminates `read_key_sequence` uniformly on every platform oracle.
(define-key function-key-map [nil] nil)
(let ((plain (make-sparse-keymap)) (menu (make-sparse-keymap "Pick")))
  (define-key plain "a" 'ignore)
  (define-key menu [one] '(menu-item "First" pick-one))
  (define-key menu [two] '(menu-item "Second" pick-two))
  (define-key global-map [down-mouse-1] plain)
  (define-key global-map [down-mouse-3] menu)
  (define-key global-map [f7]
    (lambda ()
      (interactive)
      (message "A message")
      (x-popup-menu (list '(20 5) (selected-window)) menu))))
(defun pick-one () (interactive))
(defun pick-two () (interactive))
(add-hook 'emacs-startup-hook (lambda () (setq menu-prompting nil)))
(define-key global-map [f5] (lambda () (interactive) (setq menu-prompting t)))
(define-key global-map [f6]
  (lambda ()
    (interactive)
    (let ((keys (read-key-sequence nil)))
      (message "%S echoed as %S"
               (mapcar (lambda (key) (or (car-safe key) key)) keys)
               (current-message)))))
"#,
    )
    .expect("write the fixture");
    let (mut gnu, mut neo) = boot_pair(&format!("-l {}", fixture.display()));
    let mut compare = |input: &[u8], label: &str, shown: Option<&str>| {
        send_both_raw(&mut gnu, &mut neo, input);
        let shows =
            |grid: &[String]| shown.is_none_or(|shown| grid.iter().any(|row| row.contains(shown)));
        read_answers(&mut gnu, &mut neo, |gnu, neo| {
            let grid = gnu.text_grid();
            shows(&grid) && grid == neo.text_grid()
        });
        let gnu_grid = gnu.text_grid();
        if let Some(shown) = shown {
            assert!(
                shows(&gnu_grid),
                "GNU must show {shown:?} at once: {gnu_grid:?}"
            );
        }
        assert_eq!(neo.text_grid(), gnu_grid, "{label}");
    };
    compare(b"\x18", "C-x waits", None);
    compare(b"\x07", "C-g", None);
    let down_mouse_1 = b"\x1b[<0;20;8M";
    let undefined = Some("<down-mouse-1> is undefined");
    compare(down_mouse_1, "down-mouse-1 without menus", undefined);
    compare(b"a", "a key after down-mouse-1", None);
    compare(b"\x1b[17~", "f6 reads a key sequence", None);
    compare(
        down_mouse_1,
        "the sequence and its echo",
        Some(r#"(down-mouse-1 nil) echoed as "down-mouse-1""#),
    );
    // f5: let the next press open its menu. `x-pre-popup-menu-hook` clears the
    // echo before the menu opens, and so it does with any other message.
    compare(b"\x1b[15~", "menus on", None);
    compare(b"\x1b[<2;20;8M", "down-mouse-3", Some("Pick >"));
    compare(b"\x07", "C-g in the menu", None);
    compare(b"\x1b[18~", "a menu after a message", Some("Pick >"));
}
