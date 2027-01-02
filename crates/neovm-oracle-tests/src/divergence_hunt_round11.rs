//! GNU Emacs 31.1 parity for Round 11 functional behavioral divergences.
//!
//! Round 11 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `lambda` is a macro that expands to `(function (lambda . CDR))`
/// (`lisp/subr.el:110-134`).  Evaluating `(lambda)` therefore yields an
/// anonymous function.  The oracle harness prints that function as
/// `(closure (t) nil nil)`.
#[test]
fn oracle_eval_empty_lambda_returns_anonymous_function() {
    let form = r#"(eval '(lambda) t)"#;
    let expect = expect_test::expect![[r#""OK (closure (t) nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `funcall` keeps the original function argument and signals
/// `invalid-function` with that original value (`src/eval.c:3150-3181`).
/// Calling the macro symbol `lambda` therefore reports `lambda`, not the
/// macro cons cell stored in the symbol's function slot.
#[test]
fn oracle_funcall_lambda_macro_reports_original_symbol() {
    let form = r#"(condition-case err
         (funcall 'lambda)
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (invalid-function lambda)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `json-parse-string` parses the Lisp string's raw bytes as UTF-8
/// (`src/json.c:1732-1736`, `src/json.c:1091-1096`).  A unibyte JSON
/// string containing raw byte 200 signals `json-utf8-decode-error`.
/// `json_signal_error` reports a 1-based line and a string position
/// (`src/json.c:727-735`, `src/json.c:1680-1685`).  For this unibyte
/// input the attested oracle reports line 1 and position 4.
#[test]
fn oracle_json_parse_string_utf8_error_reports_gnu_line_and_position() {
    let form = r#"(condition-case err
         (json-parse-string (unibyte-string 34 65 200 34))
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (json-utf8-decode-error 1 nil 4)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `tzlookup` accepts a zone list when the car is a fixnum and the
/// cdr is a cons (`src/timefns.c:263-270`).  Extra cdr elements are
/// ignored, so `(decode-time 0 '(0 "GMT" extra))` decodes the epoch in
/// that zone.
#[test]
fn oracle_decode_time_accepts_zone_list_with_extra_cdr() {
    let form = r#"(decode-time 0 '(0 "GMT" extra))"#;
    let expect = expect_test::expect![[r#""OK (0 0 0 1 1 1970 4 nil 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// After accepting a zone list, GNU encodes the abbreviation with
/// `ENCODE_SYSTEM` (`src/timefns.c:299`).  A non-string abbreviation
/// such as 2 signals `wrong-type-argument` from the string check.
#[test]
fn oracle_set_time_zone_rule_rejects_non_string_zone_abbreviation() {
    let form = r#"(condition-case err
         (set-time-zone-rule '(0 2))
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument stringp 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `secure-hash` extracts string bytes through
/// `extract_data_from_object` (`src/fns.c:6117-6142`, `src/fns.c:6295`).
/// A multibyte string is encoded with `preferred-coding-system` when
/// CODING-SYSTEM is nil.  Hashing the eight-bit character 4194248 with
/// `sha1` therefore matches hashing the unibyte byte 200 on this oracle.
#[test]
fn oracle_secure_hash_sha1_encodes_eight_bit_character_string() {
    let form = r#"(secure-hash 'sha1 (string 4194248))"#;
    let expect = expect_test::expect![[r#""OK \"8c1e6ab4270792c51304ea06f47dc20ce51ba57b\"""#]];
    assert_oracle_parity_expect(form, expect);
}
