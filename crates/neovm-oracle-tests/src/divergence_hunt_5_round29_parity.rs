//! GNU Emacs 31.1 parity for runtime divergences, round 29.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `json_parse_number` (`src/json.c:1317-1325`) reads the byte after
/// `.` with `json_input_get` (`src/json.c:941-945`).  At end of input
/// that call signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_trailing_dot_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1.")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_number` (`src/json.c:1343-1346`) consumes a `+` after
/// `e`, then `json_input_get` (`src/json.c:941-945`) for the exponent
/// digit.  End of input signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_trailing_exponent_plus_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "1e+")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_number` (`src/json.c:1274-1278`) reads the byte after
/// a leading `-` with `json_input_get` (`src/json.c:941-945`).  End of
/// input signals `json-end-of-file` (`src/json.c:935-936`).
#[test]
fn oracle_json_parse_string_bare_minus_signals_end_of_file() {
    let form = r#"(condition-case err
    (json-parse-string "-")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_number` (`src/json.c:1322-1325`) consumes the byte
/// after `.` before rejecting a non-digit.  For `"1.e1"` that consumed
/// byte is `e`, so the error position is 3.
#[test]
fn oracle_json_parse_string_dot_then_e_reports_position_three() {
    let form = r#"(condition-case err
    (json-parse-string "1.e1")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-parse-error 1 nil 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_string` (`src/json.c:1084-1086`) returns
/// `make_multibyte_string` for a decoded JSON string value.
#[test]
fn oracle_json_parse_string_ascii_value_is_multibyte() {
    let form = r#"(multibyte-string-p (json-parse-string "\"abc\""))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json_parse_string` (`src/json.c:1084-1086`) still returns a
/// multibyte string when the decoded JSON string is empty.
#[test]
fn oracle_json_parse_string_empty_value_is_multibyte() {
    let form = r#"(multibyte-string-p (json-parse-string "\"\""))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json-parse-buffer` uses the same `json_parse_number` path as
/// `json-parse-string` (`src/json.c:1763-1775`).  `"1."` at end of
/// buffer therefore signals `json-end-of-file`.
#[test]
fn oracle_json_parse_buffer_trailing_dot_signals_end_of_file() {
    let form = r#"(with-temp-buffer
  (insert "1.")
  (goto-char 1)
  (condition-case err
      (json-parse-buffer)
    (error err)))"#;
    let expect = expect_test::expect![[r#""OK (json-end-of-file 1 nil 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json-parse-buffer` returns the same multibyte string values as
/// `json-parse-string` (`src/json.c:1084-1086`, `:1763-1775`).
#[test]
fn oracle_json_parse_buffer_ascii_value_is_multibyte() {
    let form = r#"(with-temp-buffer
  (insert "\"abc\"")
  (goto-char 1)
  (multibyte-string-p (json-parse-buffer)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
