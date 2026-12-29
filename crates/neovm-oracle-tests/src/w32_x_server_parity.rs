//! GNU Emacs 31.1 parity for `x-server-*` / `x-display-*` queries and Gnus
//! `nnimap-map-port` across platforms (issue #1552).
//!
//! Source contract (mirror `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! - `src/w32fns.c:6806-6903`: `x-server-version`, `x-server-vendor`,
//!   `x-server-max-request-size`, `x-display-screens`,
//!   `x-display-backing-store`, and `x-display-save-under` return directly
//!   without calling `check_x_display_info`, so they succeed in batch, TUI,
//!   and GUI sessions on Windows.
//! - `lisp/gnus/nnimap.el:469-475`: `nnimap-map-port` calls `(x-server-version)`
//!   unconditionally when `(eq system-type 'windows-nt)`.

use std::cfg_select;

#[cfg(windows)]
use crate::common::assert_oracle_parity;
use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_w32_x_server_and_nnimap_map_port_parity() {
    let form = r#"(progn
  (require 'nnimap)
  (list
    (nnimap-map-port "imaps")
    (nnimap-map-port "imap")
    (condition-case err
        (let ((v (x-server-version)))
          (and (listp v) (= (length v) 3)
               (integerp (nth 0 v)) (>= (nth 0 v) 6)
               (integerp (nth 1 v)) (>= (nth 1 v) 0)
               (integerp (nth 2 v)) (> (nth 2 v) 0)))
      (error (car err)))
    (condition-case err (x-server-vendor) (error (car err)))
    (condition-case err (x-server-vendor 42) (error (car err)))
    (condition-case err (x-server-max-request-size) (error (car err)))
    (condition-case err (x-display-screens) (error (car err)))
    (condition-case err (x-display-backing-store) (error (car err)))
    (condition-case err (x-display-save-under) (error (car err)))))"#;

    let expect = cfg_select! {
        windows => expect_test::expect![[r#""OK (\"imaps\" \"imap\" t \"Microsoft Corp.\" \"Microsoft Corp.\" 1 1 not-useful nil)""#]],
        _ => expect_test::expect![[r#""OK (\"imaps\" \"imap\" error error wrong-type-argument error error error error)""#]],
    };
    assert_oracle_parity_expect(form, expect);
}

#[cfg(windows)]
#[test]
fn oracle_w32_x_server_version_matches_host_os_exactly() {
    assert_oracle_parity("(list (x-server-version) (x-server-version 42))");
}

#[cfg(windows)]
#[test]
fn oracle_w32_check_display_info_stable_results_match_expectation() {
    assert_oracle_parity_expect(
        r#"(list
             (x-display-grayscale-p)
             (x-display-planes)
             (x-display-color-cells)
             (x-display-visual-class)
             (mapcar (lambda (fn)
                       (list fn
                             (condition-case e (funcall fn 42) (error (cons 'err e)))
                             (condition-case e (funcall fn (selected-frame)) (error (cons 'err e)))
                             (condition-case e (funcall fn (frame-terminal)) (error (cons 'err e)))))
                     '(x-display-grayscale-p
                       x-display-pixel-width
                       x-display-pixel-height
                       x-display-planes
                       x-display-color-cells
                       x-display-visual-class
                       x-display-mm-width
                       x-display-mm-height)))"#,
        expect_test::expect![[
            r#""OK (nil 0 1 nil ((x-display-grayscale-p (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-pixel-width (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-pixel-height (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-planes (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-color-cells (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-visual-class (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-mm-width (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\")) (x-display-mm-height (err wrong-type-argument frame-live-p 42) (err error \"Non-W32 frame used\") (err error \"Terminal 0 is not a W32 display\"))))""#
        ]],
    );
}

#[cfg(windows)]
#[test]
fn oracle_w32_frame_stacking_batch_parity() {
    assert_oracle_parity_expect(
        r#"(list
             (list 'arity
                   (func-arity 'w32-frame-list-z-order)
                   (func-arity 'w32-frame-restack))
             (list 'z-nil (condition-case e (w32-frame-list-z-order) (error (cons 'err e))))
             (list 'z-42 (condition-case e (w32-frame-list-z-order 42) (error (cons 'err e))))
             (list 'z-frame (condition-case e (w32-frame-list-z-order (selected-frame)) (error (cons 'err e))))
             (list 'z-term (condition-case e (w32-frame-list-z-order (frame-terminal)) (error (cons 'err e))))
             (list 'r-nil (condition-case e (w32-frame-restack nil nil) (error (cons 'err e))))
             (list 'r-42 (condition-case e (w32-frame-restack 42 nil) (error (cons 'err e)))))"#,
        expect_test::expect![[
            r#""OK ((arity (0 . 1) (2 . 3)) (z-nil nil) (z-42 (err wrong-type-argument frame-live-p 42)) (z-frame (err error \"Non-W32 frame used\")) (z-term (err error \"Terminal 0 is not a W32 display\")) (r-nil (err error \"Cannot restack frames\")) (r-42 (err wrong-type-argument frame-live-p 42)))""#
        ]],
    );
}

#[cfg(windows)]
#[test]
fn oracle_w32_check_display_info_queries_match_gnu_w32fns() {
    assert_oracle_parity(
        r#"(let ((fns '(x-display-grayscale-p
                        x-display-pixel-width
                        x-display-pixel-height
                        x-display-planes
                        x-display-color-cells
                        x-display-visual-class
                        x-display-mm-width
                        x-display-mm-height)))
             (mapcar (lambda (fn)
                       (list fn
                             (condition-case e (funcall fn) (error (cons 'err e)))
                             (condition-case e (funcall fn 42) (error (cons 'err e)))
                             (condition-case e (funcall fn (selected-frame)) (error (cons 'err e)))
                             (condition-case e (funcall fn (frame-terminal)) (error (cons 'err e)))))
                     fns))"#,
    );
}

/// Every symbol is accepted and returned; only another type is an error.
#[cfg(windows)]
#[test]
fn oracle_w32_set_message_beep_returns_its_argument() {
    assert_oracle_parity_expect(
        r#"(unwind-protect
             (list (func-arity 'set-message-beep)
                   (mapcar #'set-message-beep
                           '(asterisk exclamation hand question ok silent tone nil t :ok))
                   (mapcar (lambda (sound)
                             (condition-case e (set-message-beep sound) (error e)))
                           '(1 "ok" (ok)))
                   (condition-case e (set-message-beep) (error (car e))))
             (set-message-beep nil))"#,
        expect_test::expect![[
            r#""OK ((1 . 1) (asterisk exclamation hand question ok silent tone nil t :ok) ((wrong-type-argument symbolp 1) (wrong-type-argument symbolp \"ok\") (wrong-type-argument symbolp (ok))) wrong-number-of-arguments)""#
        ]],
    );
}
