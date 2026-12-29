//! GNU Emacs 31.1 parity for runtime divergences, round 30.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-324`) returns
/// the number of unused input bytes when ALLOW-PARTIAL is non-nil.
/// Invalid input `xxxx` leaves two unused bytes and replaces the
/// region with the empty successful prefix.
#[test]
fn oracle_zlib_decompress_region_partial_invalid_returns_unused_count() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert "xxxx")
  (list (zlib-decompress-region 1 5 t) (buffer-string)))"#;
    let expect = expect_test::expect![[r#""OK (2 \"\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `inflate` stops at `Z_STREAM_END` (`src/decompress.c:315-318`).
/// Trailing bytes after a complete gzip member do not make the call
/// fail, so the region is replaced by the decompressed payload.
#[test]
fn oracle_zlib_decompress_region_gzip_trailing_bytes_succeeds() {
    let form = r#"(let ((gz (with-temp-buffer
             (set-buffer-multibyte nil)
             (call-process-region "hello" nil "gzip" nil t)
             (buffer-string))))
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert gz "TRAIL")
    (list (zlib-decompress-region (point-min) (point-max))
          (equal (buffer-string) "hello"))))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a truncated
/// gzip header consumes the whole region without reaching
/// `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_truncated_gzip_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 31 139 8 0 0 0 0 0 0 3))
  (list (zlib-decompress-region 1 (point-max) t)
        (equal (buffer-string) "")))"#;
    let expect = expect_test::expect![[r#""OK (0 t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:2110-2121`) prints a SQLite
/// statement with `stmt=%p`.  `Fsqlite_select` (`src/sqlite.c:630-632`)
/// returns that statement object when RETURN-TYPE is `set`.
#[test]
fn oracle_sqlite_select_set_prints_statement_pointer() {
    let form = r#"(and (string-match-p
      " stmt="
      (prin1-to-string
       (sqlite-select (sqlite-open) "select 1" nil 'set)))
     t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftry_completion` (`src/minibuf.c:1654-1655`) passes a vector
/// COLLECTION through `check_obarray`.  `check_obarray_slow`
/// (`src/lread.c:4648-4665`) signals `obarrayp` for `[]`.
#[test]
fn oracle_try_completion_empty_vector_signals_obarrayp() {
    let form = r#"(condition-case err
    (try-completion "x" [])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument obarrayp [])""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fall_completions` (`src/minibuf.c:1873-1874`) uses the same
/// `check_obarray` path, so `[]` signals `obarrayp`.
#[test]
fn oracle_all_completions_empty_vector_signals_obarrayp() {
    let form = r#"(condition-case err
    (all-completions "" [])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument obarrayp [])""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftest_completion` (`src/minibuf.c:2072-2074`) also calls
/// `check_obarray` for a vector COLLECTION, so `[]` signals
/// `obarrayp`.
#[test]
fn oracle_test_completion_empty_vector_signals_obarrayp() {
    let form = r#"(condition-case err
    (test-completion "x" [])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument obarrayp [])""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fstring_width` (`src/character.c:470-472`) takes character
/// compositions into account.  `compose-string` (`lisp/composite.el:252`)
/// with rule `(Br . Bl)` composes `e` and `'`, and GNU reports width 2.
#[test]
fn oracle_string_width_of_composed_e_acute_rule_is_two() {
    let form = r#"(string-width (compose-string "e" 0 1 [?e (Br . Bl) ?']))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}
