//! Batch behaviour of the Dock functions (`src/nsfns.m:3779-3903`).
//! `macos_dock_oracle` in `neomacs-gui-tests` covers real windows.

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn functions_have_gnu_arities() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (f) (list f (func-arity f) (commandp f)))
                   '(ns-badge ns-request-user-attention ns-progress-indicator))"#,
        expect![[
            r#""OK ((ns-badge (1 . 1) nil) (ns-request-user-attention (1 . 1) nil) (ns-progress-indicator (1 . 1) nil))""#
        ]],
    );
}

#[test]
fn dock_functions_have_no_effect_in_batch() {
    assert_oracle_parity_expect(
        r#"(list (ns-badge "3") (ns-badge nil)
                 (condition-case e (ns-badge 5) (error e))
                 (ns-request-user-attention 'critical)
                 (ns-request-user-attention 5)
                 (ns-progress-indicator 0.5)
                 (ns-progress-indicator "x"))"#,
        expect![[r#""OK (nil nil (wrong-type-argument stringp 5) nil nil nil nil)""#]],
    );
}
