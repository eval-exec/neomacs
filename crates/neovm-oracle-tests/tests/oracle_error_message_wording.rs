//! GNU `print_error_message` / `Ferror_message_string` (print.c:1046-1166).
//!
//! The command-loop log uses the same walk with a bounded sink. These rows
//! are the Lisp-visible half: `error-message-string` and the `user-error`
//! `error-message` property (`data.c` `PUT_ERROR (Quser_error, ..., "")`).
use crate::common;

fn row(form: &str, expected: expect_test::Expect) {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(form, expected);
}

#[test]
fn error_message_string_of_error_with_extra_datum() {
    row(
        r#"(error-message-string '(error "boom" 1))"#,
        expect_test::expect![[r#""OK \"boom: 1\"""#]],
    );
}

#[test]
fn error_message_string_of_user_error_is_the_data() {
    row(
        r#"(error-message-string '(user-error "Foo bar"))"#,
        expect_test::expect![[r#""OK \"Foo bar\"""#]],
    );
}

#[test]
fn user_error_message_property_is_empty() {
    row(
        r#"(get 'user-error 'error-message)"#,
        expect_test::expect![[r#""OK \"\"""#]],
    );
}

#[test]
fn error_message_string_of_file_missing_princs_the_data() {
    row(
        r#"(error-message-string '(file-missing "Opening input file" "No such file or directory" "/nonexistent"))"#,
        expect_test::expect![[
            r#""OK \"Opening input file: No such file or directory, /nonexistent\"""#
        ]],
    );
}

#[test]
fn error_message_string_of_an_empty_error_message_has_no_colon() {
    row(
        r#"(progn (define-error 'probe-empty-msg "") (error-message-string '(probe-empty-msg "a" 1)))"#,
        expect_test::expect![[r#""OK \"\\\"a\\\", 1\"""#]],
    );
}

#[test]
fn error_message_string_of_end_of_file_princs_the_string() {
    row(
        r#"(error-message-string '(end-of-file "x"))"#,
        expect_test::expect![[r#""OK \"End of file during parsing: x\"""#]],
    );
}

#[test]
fn error_message_string_of_dotted_arith_error_omits_the_atom() {
    row(
        r#"(error-message-string '(arith-error . 42))"#,
        expect_test::expect![[r#""OK \"Arithmetic error\"""#]],
    );
}
