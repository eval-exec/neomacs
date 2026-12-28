//! GNU Emacs 31.1 parity for runtime divergences, round 24.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `internalize_parse_state` (`src/syntax.c:3521-3524`) treats a
/// non-nil, non-character string element as a generic string fence.
#[test]
fn oracle_parse_partial_sexp_oldstate_string_x_is_generic_fence() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil "x")))"#;
    let expect =
        expect_test::expect![[r#""OK (0 nil nil t nil nil 0 nil -1 nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3523-3524`) treats any
/// non-nil, non-character string element as `ST_STRING_STYLE`.
#[test]
fn oracle_parse_partial_sexp_oldstate_string_symbol_is_generic_fence() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil foo)))"#;
    let expect =
        expect_test::expect![[r#""OK (0 nil nil t nil nil 0 nil -1 nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3535`) sets `quoted` when
/// OLDSTATE element 5 is non-nil, including a non-`t` symbol.
#[test]
fn oracle_parse_partial_sexp_oldstate_quoted_symbol_consumes_open() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil foo)))"#;
    let expect =
        expect_test::expect![[r#""OK (-1 nil nil nil nil nil -1 nil nil nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3535`) sets `quoted` from
/// a `t` element 5.  Scanning `"(a)"` from that state leaves element 2 nil.
#[test]
fn oracle_parse_partial_sexp_oldstate_quoted_t_clears_thislevelstart() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil t)))"#;
    let expect =
        expect_test::expect![[r#""OK (-1 nil nil nil nil nil -1 nil nil nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3542-3546`) maps a
/// non-fixnum comment style to `ST_COMMENT_STYLE`, which
/// `Fparse_partial_sexp` reports as `syntax-table` (`src/syntax.c:3642-3645`).
#[test]
fn oracle_parse_partial_sexp_oldstate_comment_style_string_is_syntax_table() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil nil nil "b")))"#;
    let expect = expect_test::expect![[
        r#""OK (0 nil 1 nil nil nil 0 syntax-table nil nil nil)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3543-3545`) keeps a
/// ranged fixnum comment style, and `Fparse_partial_sexp` reports it
/// (`src/syntax.c:3642-3646`).
#[test]
fn oracle_parse_partial_sexp_oldstate_comment_style_one_is_reported() {
    let form = r#"(with-temp-buffer
  (insert "(a)")
  (parse-partial-sexp 1 4 nil nil '(0 nil nil nil nil nil nil 1)))"#;
    let expect =
        expect_test::expect![[r#""OK (0 nil 1 nil nil nil 0 1 nil nil nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefine_key` (`src/keymap.c:1124-1126`) returns nil when KEY is
/// empty.
#[test]
fn oracle_define_key_empty_string_returns_nil() {
    let form = r#"(define-key (make-sparse-keymap) "" 'x)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefine_key` (`src/keymap.c:1124-1126`) returns nil when KEY is
/// an empty vector.
#[test]
fn oracle_define_key_empty_vector_returns_nil() {
    let form = r#"(define-key (make-sparse-keymap) [] 'x)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
