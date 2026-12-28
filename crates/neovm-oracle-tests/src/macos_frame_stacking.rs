//! Batch behaviour of window stacking (`src/nsfns.m:1626-1690`).
//! `macos_frame_stacking_oracle` in `neomacs-gui-tests` covers real windows.

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn functions_have_gnu_arities() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (f) (list f (func-arity f) (commandp f)))
                   '(ns-frame-list-z-order ns-frame-restack))"#,
        expect![[r#""OK ((ns-frame-list-z-order (0 . 1) nil) (ns-frame-restack (2 . 3) nil))""#]],
    );
}

/// `(ns-frame-list-z-order (selected-frame))` and `(ns-frame-restack nil nil)`
/// crash GNU in batch, so only their other arguments are compared.
#[test]
fn frame_stacking_in_batch_has_no_frames() {
    assert_oracle_parity_expect(
        r#"(list (ns-frame-list-z-order) (ns-frame-list-z-order 5)
                 (ns-frame-list-z-order "display")
                 (condition-case e (ns-frame-restack 1 2) (error e))
                 (condition-case e (ns-frame-restack nil 2) (error e)))"#,
        expect![[
            r#""OK (nil nil nil (wrong-type-argument frame-live-p 1) (wrong-type-argument frame-live-p 2))""#
        ]],
    );
}
