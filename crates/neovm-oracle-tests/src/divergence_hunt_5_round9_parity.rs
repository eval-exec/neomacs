//! GNU Emacs 31.1 parity for valid-input divergences, round 9.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `cl-type-of` (`src/data.c:254-255`) reports `PVEC_OBARRAY` as
/// `obarray`.  `type-of` (`src/data.c:196-199`) returns that same symbol
/// for the standard `obarray`.
#[test]
fn oracle_standard_obarray_type_of_is_obarray() {
    let form = r#"(type-of obarray)"#;
    let expect = expect_test::expect![[r#""OK obarray""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsubr_native_lambda_list` (`src/data.c:1074-1086`) returns `t`
/// for a primitive subr that is not a native-compiled Lisp function.
#[test]
fn oracle_car_subr_native_lambda_list_is_t() {
    let form = r#"(subr-native-lambda-list (symbol-function 'car))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4181-4182`) records `underflow-error` as
/// a `range-error`, so `condition-case` with handler `range-error`
/// catches `(signal 'underflow-error nil)`.
#[test]
fn oracle_underflow_error_is_caught_by_range_error() {
    let form =
        r#"(condition-case err (signal 'underflow-error nil) (range-error 'range) (error err))"#;
    let expect = expect_test::expect![[r#""OK range""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4181-4182`) installs
/// `(underflow-error range-error arith-error error)` as
/// `underflow-error`'s `error-conditions`.
#[test]
fn oracle_underflow_error_conditions_include_range_error() {
    let form = r#"(get 'underflow-error 'error-conditions)"#;
    let expect = expect_test::expect![[r#""OK (underflow-error range-error arith-error error)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` (`src/print.c:1037-1061`) formats
/// `undefined-color` with the `error-message` `"Undefined color"`
/// (`src/xfns.c:10322-10325`).
#[test]
fn oracle_undefined_color_error_message_string() {
    let form = r#"(error-message-string '(undefined-color "nope"))"#;
    let expect = expect_test::expect![[r#""OK \"Undefined color: \\\"nope\\\"\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_search` (`src/search.c:3444-3447`) installs
/// `user-search-failed`'s `error-conditions`.
#[test]
fn oracle_user_search_failed_error_conditions() {
    let form = r#"(get 'user-search-failed 'error-conditions)"#;
    let expect =
        expect_test::expect![[r#""OK (user-search-failed user-error search-failed error)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4176-4177`) installs
/// `singularity-error`'s `error-conditions`.
#[test]
fn oracle_singularity_error_error_conditions() {
    let form = r#"(get 'singularity-error 'error-conditions)"#;
    let expect =
        expect_test::expect![[r#""OK (singularity-error domain-error arith-error error)""#]];
    assert_oracle_parity_expect(form, expect);
}
