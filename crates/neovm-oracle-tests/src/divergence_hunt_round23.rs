//! GNU Emacs 31.1 parity for Round 23 functional behavioral divergences.
//!
//! Round 23 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `setup_ccl_program` accepts a nil CCL program and resets the
/// program state (`src/ccl.c:1995-2025`).  `ccl-execute` then checks
/// that REGISTERS is a vector (`src/ccl.c:2071-2074`), so a nil
/// program with nil registers signals `wrong-type-argument`.
#[test]
fn oracle_ccl_execute_checks_registers_after_accepting_a_nil_program() {
    let form = r#"(condition-case e (ccl-execute nil nil) (error e))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument vectorp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `[[:word:]]` follows the buffer syntax table: a character is a
/// word constituent when `BUFFER_SYNTAX` is `Sword`
/// (`src/regex-emacs.c:153`, `1625`).  Giving `0` symbol syntax
/// therefore makes `looking-at` return nil.
#[test]
fn oracle_word_class_rejects_a_digit_with_symbol_syntax() {
    let form = r#"(with-temp-buffer
  (set-syntax-table (make-syntax-table))
  (modify-syntax-entry ?0 "_")
  (insert "0")
  (goto-char 1)
  (looking-at "[[:word:]]"))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `treesit-pattern-expand` prints a non-pattern object with
/// `prin1-to-string` (`src/treesit.c:3541`).  A marker in a live
/// temporary buffer therefore expands to that marker's printed form.
#[test]
fn oracle_treesit_pattern_expand_prints_a_live_marker() {
    let form = r#"(with-temp-buffer
  (insert "a")
  (treesit-pattern-expand (copy-marker 1)))"#;
    let expect = expect_test::expect![[r##""OK \"#<marker at 1 in  *temp*>\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `open-dribble-file` reports a failed open with
/// `report_file_error ("Opening dribble", file)`
/// (`src/keyboard.c:12394-12400`).  Opening a directory signals
/// `file-error` with `"Is a directory"`.
#[test]
fn oracle_open_dribble_file_reports_a_directory_path() {
    let form = r#"(condition-case e (open-dribble-file "/tmp/") (error e))"#;
    let expect = expect_test::expect![[
        r#""OK (file-error \"Opening dribble\" \"Is a directory\" \"/tmp/\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `redirect-debugging-output` reports a failed open with
/// `report_file_error ("Cannot open debugging output stream", file)`
/// (`src/print.c:974-979`).  Redirecting to a directory signals
/// `file-error` with `"Is a directory"`.
#[test]
fn oracle_redirect_debugging_output_reports_a_directory_path() {
    let form = r#"(condition-case e (redirect-debugging-output "/tmp/") (error e))"#;
    let expect = expect_test::expect![[
        r#""OK (file-error \"Cannot open debugging output stream\" \"Is a directory\" \"/tmp/\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `condition-wait` signals when the current thread does not hold
/// the mutex (`src/thread.c:557-558`).  With the default curved quoting
/// style, the apostrophe in that message is printed as a curved quote.
#[test]
fn oracle_condition_wait_reports_an_unheld_mutex_with_curved_quoting() {
    let form = r#"(let* ((m (make-mutex)) (c (make-condition-variable m)))
  (condition-case e (condition-wait c) (error e)))"#;
    let expect = expect_test::expect![[
        r#""OK (error \"Condition variable’s mutex is not held by current thread\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
