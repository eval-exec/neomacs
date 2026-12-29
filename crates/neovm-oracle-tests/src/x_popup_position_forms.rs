//! Batch `x-popup-menu` / `x-popup-dialog` POSITION decoding, pinned to GNU
//! Emacs 31.1 `src/menu.c`.
//!
//! `x_popup_menu_1` (`src/menu.c:1129-1268`) and `Fx_popup_dialog`
//! (`src/menu.c:1543-1577`) decode POSITION before anything else, so in batch
//! (where no menu can display) every well-formed POSITION answers nil and
//! every malformed one signals. Each row covers one decoding branch:
//!
//! - the current-mouse sentinel: `t`, and the car / cadr tests for the frame
//!   bars (`src/menu.c:1132-1138`), where only `tab-bar` is accepted as cadr;
//! - `((X Y) WINDOW)` and an event's `EVENT_START` (`src/keyboard.h:417-421`,
//!   safe, with the touch-screen arm) followed by the signalling `POSN_*`
//!   reads (`src/menu.c:1154-1174`);
//! - `check_integer_range` (`src/menu.c:1261-1268`) and `CHECK_LIVE_WINDOW`
//!   (`src/menu.c:1239-1243`).
//!
//! Error data names frames and windows by unreadable representation, which
//! differ per build; the probe replaces them with symbols.

use crate::common::assert_oracle_parity_expect;

const PROBE: &str = r#"(progn
  (defvar probe-menu '("Title" ("Pane" ("item" . 1))))
  (defvar probe-dlg '("Confirm" ("Yes" . t)))
  (defun probe-norm (x)
    (cond ((framep x) 'FRAME) ((windowp x) 'WINDOW)
          ((consp x) (mapcar #'probe-norm x)) (t x)))
  (defun probe (label form)
    (princ (format "%s => %S\n" label
                   (condition-case e (eval form t)
                     (error (list 'ERR (probe-norm e)))))))
  (let* ((w (selected-window)) (f (selected-frame))
         (dead (let ((x (split-window))) (delete-window x) x))
         (ev (list 'down-mouse-3 (list w 1 '(5 . 7) 0)))
         (ev-fringe (list 'down-mouse-3 (list w 'left-fringe '(5 . 7) 0)))
         (ev-dead (list 'down-mouse-3 (list dead 1 '(5 . 7) 0))))
    (dolist (spec `(("menu t" (x-popup-menu t probe-menu))
                    ("menu nil" (x-popup-menu nil probe-menu))
                    ("menu event" (x-popup-menu ',ev probe-menu))
                    ("menu event fringe" (x-popup-menu ',ev-fringe probe-menu))
                    ("menu event dead" (x-popup-menu ',ev-dead probe-menu))
                    ("menu ((X Y) W)" (x-popup-menu (list '(5 7) ,w) probe-menu))
                    ("menu ((X Y) F)" (x-popup-menu (list '(5 7) ,f) probe-menu))
                    ("menu ((X Y) dead)" (x-popup-menu (list '(5 7) ,dead) probe-menu))
                    ("menu ((X . Y) W)" (x-popup-menu (list '(5 . 7) ,w) probe-menu))
                    ("menu ((1.5 2) F)" (x-popup-menu (list '(1.5 2) ,f) probe-menu))
                    ("menu (foo menu-bar)" (x-popup-menu '(foo menu-bar) probe-menu))
                    ("menu (foo tool-bar)" (x-popup-menu '(foo tool-bar) probe-menu))
                    ("menu (foo tab-bar)" (x-popup-menu '(foo tab-bar) probe-menu))
                    ("menu (menu-bar)" (x-popup-menu '(menu-bar) probe-menu))
                    ("menu (foo . 5)" (x-popup-menu '(foo . 5) probe-menu))
                    ("menu (foo 5)" (x-popup-menu '(foo 5) probe-menu))
                    ("menu (5)" (x-popup-menu '(5) probe-menu))
                    ("menu (5 6)" (x-popup-menu '(5 6) probe-menu))
                    ("menu (foo)" (x-popup-menu '(foo) probe-menu))
                    ("menu (foo) nil-menu" (x-popup-menu '(foo) nil))
                    ("menu 5" (x-popup-menu 5 probe-menu))
                    ("menu window" (x-popup-menu ,w probe-menu))
                    ("menu frame" (x-popup-menu ,f probe-menu))
                    ("menu (foo (W 1 (nil . nil)))"
                     (x-popup-menu (list 'foo (list ,w 1 '(nil . nil))) probe-menu))
                    ("menu (foo (W 1 (3 . nil)))"
                     (x-popup-menu (list 'foo (list ,w 1 '(3 . nil))) probe-menu))
                    ("menu (foo (W 1 5))" (x-popup-menu (list 'foo (list ,w 1 5)) probe-menu))
                    ("menu (foo (W 1 (a . 2)))"
                     (x-popup-menu (list 'foo (list ,w 1 '(a . 2))) probe-menu))
                    ("menu (foo (sym 1 (1 . 2)))"
                     (x-popup-menu (list 'foo (list 'sym 1 '(1 . 2))) probe-menu))
                    ("menu touchscreen-begin"
                     (x-popup-menu (list 'touchscreen-begin (cons 0 (list ,w 1 '(5 . 7) 0)))
                                   probe-menu))
                    ("menu touchscreen-end"
                     (x-popup-menu (list 'touchscreen-end (cons 0 (list ,w 'mode-line '(5 . 7) 0)))
                                   probe-menu))
                    ("dialog t" (x-popup-dialog t probe-dlg))
                    ("dialog nil" (x-popup-dialog nil probe-dlg))
                    ("dialog event" (x-popup-dialog ',ev probe-dlg))
                    ("dialog event dead" (x-popup-dialog ',ev-dead probe-dlg))
                    ("dialog ((X Y) W)" (x-popup-dialog (list '(5 7) ,w) probe-dlg))
                    ("dialog ((X Y) F)" (x-popup-dialog (list '(5 7) ,f) probe-dlg))
                    ("dialog ((X Y) dead)" (x-popup-dialog (list '(5 7) ,dead) probe-dlg))
                    ("dialog ((X Y) sym)" (x-popup-dialog (list '(5 7) 'sym) probe-dlg))
                    ("dialog window" (x-popup-dialog ,w probe-dlg))
                    ("dialog dead window" (x-popup-dialog ,dead probe-dlg))
                    ("dialog frame" (x-popup-dialog ,f probe-dlg))
                    ("dialog (menu-bar)" (x-popup-dialog '(menu-bar) probe-dlg))
                    ("dialog (foo tab-bar)" (x-popup-dialog '(foo tab-bar) probe-dlg))
                    ("dialog (foo . 5)" (x-popup-dialog '(foo . 5) probe-dlg))
                    ("dialog (foo 5)" (x-popup-dialog '(foo 5) probe-dlg))
                    ("dialog (foo)" (x-popup-dialog '(foo) probe-dlg))
                    ("dialog 5" (x-popup-dialog 5 probe-dlg))
                    ("dialog w nil-contents" (x-popup-dialog ,w nil))
                    ("dialog nil nil-contents" (x-popup-dialog nil nil))
                    ("dialog event nil-contents" (x-popup-dialog ',ev nil))
                    ("dialog event dead nil-contents" (x-popup-dialog ',ev-dead nil))))
      (probe (car spec) (cadr spec)))))"#;

/// Every POSITION shape the review probed, in one batch run: the well-formed
/// ones answer nil and each malformed one signals the error GNU's decoder
/// does. The expectation is GNU's own output for the same probe.
#[test]
fn x_popup_menu_and_dialog_decode_positions_like_gnu() {
    assert_oracle_parity_expect(
        PROBE,
        expect_test::expect![[
            r#""menu t => nil\nmenu nil => nil\nmenu event => nil\nmenu event fringe => nil\nmenu event dead => (ERR (wrong-type-argument window-live-p WINDOW))\nmenu ((X Y) W) => nil\nmenu ((X Y) F) => nil\nmenu ((X Y) dead) => (ERR (wrong-type-argument window-live-p WINDOW))\nmenu ((X . Y) W) => (ERR (wrong-type-argument listp 7))\nmenu ((1.5 2) F) => (ERR (wrong-type-argument integerp 1.5))\nmenu (foo menu-bar) => (ERR (wrong-type-argument listp menu-bar))\nmenu (foo tool-bar) => (ERR (wrong-type-argument listp tool-bar))\nmenu (foo tab-bar) => nil\nmenu (menu-bar) => nil\nmenu (foo . 5) => nil\nmenu (foo 5) => (ERR (wrong-type-argument listp 5))\nmenu (5) => nil\nmenu (5 6) => (ERR (wrong-type-argument listp 6))\nmenu (foo) => nil\nmenu (foo) nil-menu => (ERR (wrong-type-argument stringp nil))\nmenu 5 => (ERR (wrong-type-argument listp 5))\nmenu window => (ERR (wrong-type-argument listp WINDOW))\nmenu frame => (ERR (wrong-type-argument listp FRAME))\nmenu (foo (W 1 (nil . nil))) => nil\nmenu (foo (W 1 (3 . nil))) => (ERR (wrong-type-argument integerp nil))\nmenu (foo (W 1 5)) => (ERR (wrong-type-argument listp 5))\nmenu (foo (W 1 (a . 2))) => (ERR (wrong-type-argument integerp a))\nmenu (foo (sym 1 (1 . 2))) => (ERR (wrong-type-argument windowp sym))\nmenu touchscreen-begin => nil\nmenu touchscreen-end => nil\ndialog t => nil\ndialog nil => (ERR (wrong-type-argument windowp nil))\ndialog event => nil\ndialog event dead => (ERR (wrong-type-argument window-live-p WINDOW))\ndialog ((X Y) W) => nil\ndialog ((X Y) F) => nil\ndialog ((X Y) dead) => (ERR (wrong-type-argument window-live-p WINDOW))\ndialog ((X Y) sym) => (ERR (wrong-type-argument windowp sym))\ndialog window => nil\ndialog dead window => (ERR (wrong-type-argument window-live-p WINDOW))\ndialog frame => nil\ndialog (menu-bar) => nil\ndialog (foo tab-bar) => (ERR (wrong-type-argument listp tab-bar))\ndialog (foo . 5) => (ERR (wrong-type-argument listp 5))\ndialog (foo 5) => (ERR (wrong-type-argument listp 5))\ndialog (foo) => (ERR (wrong-type-argument windowp nil))\ndialog 5 => (ERR (wrong-type-argument windowp nil))\ndialog w nil-contents => (ERR (wrong-type-argument stringp nil))\ndialog nil nil-contents => (ERR (wrong-type-argument windowp nil))\ndialog event nil-contents => (ERR (wrong-type-argument stringp nil))\ndialog event dead nil-contents => (ERR (wrong-type-argument window-live-p WINDOW))\nOK nil""#
        ]],
    );
}

/// `x_popup_menu_1` runs `x-pre-popup-menu-hook` once POSITION and MENU are
/// decoded (`src/menu.c:1393`), whether or not the frame can show the menu.
#[test]
fn x_popup_menu_runs_the_pre_popup_hook_like_gnu() {
    assert_oracle_parity_expect(
        r#"(progn
  (defvar probe-log nil)
  (defun probe-popup (position menu)
    (setq probe-log nil)
    (let ((result (condition-case e (x-popup-menu position menu) (error (car e)))))
      (list result probe-log)))
  (let* ((at (list '(1 1) (selected-window)))
         (click (list 'down-mouse-1 (list (selected-window) 1 '(0 . 0) 0)))
         (full (make-sparse-keymap "Pick"))
         (x-pre-popup-menu-hook (list (lambda () (push 'hook probe-log)))))
    (define-key full [one] '(menu-item "First" ignore))
    (list (probe-popup at full)
          (probe-popup click full)
          (probe-popup at (make-sparse-keymap))
          (probe-popup at (list full full))
          (probe-popup at '("T" ("P" ("a" . 1))))
          (probe-popup at '(1 2))
          (probe-popup nil full)
          (probe-popup (list '(1 1) 5) full)
          (let ((x-pre-popup-menu-hook
                 (list (lambda () (error "Stop")) (lambda () (push 'late probe-log)))))
            (probe-popup at full)))))"#,
        expect_test::expect![[
            r#""OK ((nil (hook)) (nil (hook)) (nil (hook)) (nil (hook)) (nil (hook)) (wrong-type-argument nil) (nil nil) (wrong-type-argument nil) (error nil))""#
        ]],
    );
}
