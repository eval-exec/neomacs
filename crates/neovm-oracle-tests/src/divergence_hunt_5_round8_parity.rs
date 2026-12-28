//! GNU Emacs 31.1 parity for valid-input divergences, round 8.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `syms_of_search` (`src/search.c:3434-3447`) installs
/// `error-conditions` on `user-search-failed`.  `signal_or_quit`
/// (`src/eval.c:1978-1980`) then accepts that symbol as a valid error.
#[test]
fn oracle_signal_user_search_failed_is_a_valid_error() {
    let form = r#"(condition-case err (signal 'user-search-failed '(foo)) (error err))"#;
    let expect = expect_test::expect![[r#""OK (user-search-failed foo)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4176-4177`) installs `error-conditions`
/// on `singularity-error`, so `signal` accepts that symbol.
#[test]
fn oracle_signal_singularity_error_is_a_valid_error() {
    let form = r#"(condition-case err (signal 'singularity-error nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (singularity-error)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4143-4144`) installs `error-conditions`
/// on `trapping-constant`, so `signal` accepts that symbol.
#[test]
fn oracle_signal_trapping_constant_is_a_valid_error() {
    let form = r#"(condition-case err (signal 'trapping-constant '(foo)) (error err))"#;
    let expect = expect_test::expect![[r#""OK (trapping-constant foo)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_xfns` (`src/xfns.c:10322-10325`) installs
/// `error-conditions` on `undefined-color`, so `signal` accepts that
/// symbol.
#[test]
fn oracle_signal_undefined_color_is_a_valid_error() {
    let form = r#"(condition-case err (signal 'undefined-color '("nope")) (error err))"#;
    let expect = expect_test::expect![[r#""OK (undefined-color \"nope\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` (`src/print.c:1037-1061`) formats
/// `user-search-failed` with the `error-message` `"Search failed"`.
#[test]
fn oracle_user_search_failed_error_message_string() {
    let form = r#"(error-message-string '(user-search-failed "foo"))"#;
    let expect = expect_test::expect![[r#""OK \"Search failed: \\\"foo\\\"\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` formats `singularity-error` with
/// `"Arithmetic singularity error"` (`src/data.c:4176-4177`).
#[test]
fn oracle_singularity_error_error_message_string() {
    let form = r#"(error-message-string '(singularity-error))"#;
    let expect = expect_test::expect![[r#""OK \"Arithmetic singularity error\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` formats `trapping-constant` with
/// `"Attempt to trap writes to a constant symbol"` (`src/data.c:4143-4144`).
#[test]
fn oracle_trapping_constant_error_message_string() {
    let form = r#"(error-message-string '(trapping-constant foo))"#;
    let expect =
        expect_test::expect![[r#""OK \"Attempt to trap writes to a constant symbol: foo\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4179-4180`) records `overflow-error` as
/// a `range-error`.
#[test]
fn oracle_overflow_error_conditions_include_range_error() {
    let form = r#"(get 'overflow-error 'error-conditions)"#;
    let expect = expect_test::expect![[r#""OK (overflow-error range-error arith-error error)""#]];
    assert_oracle_parity_expect(form, expect);
}
