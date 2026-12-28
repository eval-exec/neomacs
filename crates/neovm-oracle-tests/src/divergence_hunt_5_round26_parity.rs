//! GNU Emacs 31.1 parity for runtime divergences, round 26.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `internalize_parse_state` (`src/syntax.c:3528-3530`) stores a
/// fixnum comment element as-is.  `0` means outside a comment, so
/// scanning `"(a)"` reports a completed sexp.
#[test]
fn oracle_parse_partial_sexp_oldstate_comment_zero_is_outside() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil nil 0)))"#;
    let expect =
        expect_test::expect![[r#""OK (0 nil 1 nil nil nil 0 nil nil nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3528-3530`) keeps a
/// `-1` comment element, and `Fparse_partial_sexp` reports that
/// non-nestable comment as `t` (`src/syntax.c:3638-3639`).
#[test]
fn oracle_parse_partial_sexp_oldstate_comment_minus_one_reports_t() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil nil -1)))"#;
    let expect =
        expect_test::expect![[r#""OK (0 nil nil nil t nil 0 nil -1 nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3518-3520`) walks
/// OLDSTATE with `Fcdr`.  A dotted tail `(0 . 1)` makes the third
/// `Fcdr` call `CDR` on `1`, which signals `listp`.
#[test]
fn oracle_parse_partial_sexp_oldstate_dotted_depth_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil '(0 . 1)))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3518-3520`) still
/// walks past element 1.  `(0 nil . 1)` therefore signals `listp`.
#[test]
fn oracle_parse_partial_sexp_oldstate_dotted_after_start_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil '(0 nil . 1)))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3527`) takes `Fcdr` of
/// the string element.  A dotted tail `foo` signals `listp`.
#[test]
fn oracle_parse_partial_sexp_oldstate_dotted_after_string_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil '(0 nil nil . foo)))
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (wrong-type-argument listp foo)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3552-3553`) continues
/// the `Fcdr` walk through element 8.  A dotted tail there signals
/// `listp`.
#[test]
fn oracle_parse_partial_sexp_oldstate_dotted_after_comment_start_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil
                          '(0 nil nil nil nil nil nil nil . 1)))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_sexps_forward` (`src/syntax.c:3225-3235`) walks
/// `levelstarts` with `Fcar` and `Fcdr`.  A non-list element 9
/// signals `listp`.
#[test]
fn oracle_parse_partial_sexp_oldstate_levelstarts_symbol_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil
                          '(0 nil nil nil nil nil nil nil nil foo)))
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (wrong-type-argument listp foo)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_sexps_forward` (`src/syntax.c:3226-3235`) walks a dotted
/// `levelstarts` list and signals when `Fcdr` yields a non-list.
#[test]
fn oracle_parse_partial_sexp_oldstate_levelstarts_dotted_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil
                          '(0 nil nil nil nil nil nil nil nil (1 . 2))))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp 2)""#]];
    assert_oracle_parity_expect(form, expect);
}
