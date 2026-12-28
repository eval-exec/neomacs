//! GNU Emacs 31.1 parity for runtime divergences, round 25.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `scan_lists` (`src/syntax.c:2674`, `:2696`) treats a multibyte
/// character as `Ssymbol` when `multibyte-syntax-as-symbol` is non-nil.
/// `。` is punctuation in the standard syntax table, so the flag makes
/// `scan-sexps` consume it as a one-character symbol.
#[test]
fn oracle_scan_sexps_multibyte_punct_as_symbol() {
    let form = r#"(with-temp-buffer
  (setq-local multibyte-syntax-as-symbol t)
  (insert "。")
  (scan-sexps 1 1))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_lists` (`src/syntax.c:2854-2863`) applies the same
/// multibyte-as-symbol rule while scanning backward.
#[test]
fn oracle_scan_sexps_backward_multibyte_punct_as_symbol() {
    let form = r#"(with-temp-buffer
  (setq-local multibyte-syntax-as-symbol t)
  (insert "。")
  (scan-sexps 2 -1))"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp-mode-variables` (`lisp/emacs-lisp/lisp-mode.el:710`) sets
/// `multibyte-syntax-as-symbol` buffer-locally, so `emacs-lisp-mode`
/// makes `scan-sexps` consume `。`.
#[test]
fn oracle_emacs_lisp_mode_scan_sexps_treats_ideographic_stop_as_symbol() {
    let form = r#"(with-temp-buffer
  (emacs-lisp-mode)
  (insert "。")
  (scan-sexps 1 1))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_lists` (`src/syntax.c:2739-2758`) continues a symbol sexp
/// across following word and symbol characters.  With the flag set,
/// `中。` is one symbol sexp.
#[test]
fn oracle_scan_sexps_multibyte_word_then_punct_as_one_symbol() {
    let form = r#"(with-temp-buffer
  (setq-local multibyte-syntax-as-symbol t)
  (insert "中。")
  (scan-sexps 1 1))"#;
    let expect = expect_test::expect![[r#""OK 3""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_words` (`src/syntax.c:1480-1483`, `:1507-1511`) treats
/// escape and character-quote syntax as word constituents when
/// `words-include-escapes` is non-nil.  In `emacs-lisp-mode`, `\` has
/// escape syntax, so `forward-word` crosses `a\b`.
#[test]
fn oracle_forward_word_includes_escape_when_words_include_escapes() {
    let form = r#"(let ((words-include-escapes t))
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "a\\b")
    (goto-char 1)
    (forward-word)
    (point)))"#;
    let expect = expect_test::expect![[r#""OK 4""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `scan_words` (`src/syntax.c:1529-1533`, `:1558-1562`) applies
/// the same escape rule while scanning backward.
#[test]
fn oracle_backward_word_includes_escape_when_words_include_escapes() {
    let form = r#"(let ((words-include-escapes t))
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "a\\b")
    (goto-char 4)
    (backward-word)
    (point)))"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `bounds-of-thing-at-point` uses word motion, so
/// `words-include-escapes` widens the word around point to `a\b`.
#[test]
fn oracle_bounds_of_word_includes_escape_when_words_include_escapes() {
    let form = r#"(let ((words-include-escapes t))
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "a\\b")
    (bounds-of-thing-at-point 'word)))"#;
    let expect = expect_test::expect![[r#""OK (1 . 4)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kill-word` uses `forward-word`, so `words-include-escapes`
/// makes it kill the whole `a\b` word.
#[test]
fn oracle_kill_word_includes_escape_when_words_include_escapes() {
    let form = r#"(let ((words-include-escapes t))
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "a\\b")
    (goto-char 1)
    (kill-word 1)
    (buffer-string)))"#;
    let expect = expect_test::expect![[r#""OK \"\"""#]];
    assert_oracle_parity_expect(form, expect);
}
