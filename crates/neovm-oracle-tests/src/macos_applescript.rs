//! Batch behaviour of AppleScript (`src/nsfns.m:2454`).
//! `macos_applescript_oracle` in `neomacs-gui-tests` covers real windows.

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn functions_have_gnu_arities() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (f) (list f (func-arity f) (commandp f)))
                   '(ns-do-applescript do-applescript))"#,
        expect![[r#""OK ((ns-do-applescript (1 . 1) nil) (do-applescript (1 . 1) nil))""#]],
    );
}

#[test]
fn applescript_checks_its_argument_and_then_the_window_system() {
    assert_oracle_parity_expect(
        r#"(list (condition-case e (ns-do-applescript 1) (error e))
                 (condition-case e (ns-do-applescript "1") (error e)))"#,
        expect![[
            r#""OK ((wrong-type-argument stringp 1) (error \"Window system is not in use or not initialized\"))""#
        ]],
    );
}
