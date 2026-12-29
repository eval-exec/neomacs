//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fccl_execute` (`src/ccl.c:2071-2072`) calls `setup_ccl_program`
/// before `CHECK_VECTOR` of REGISTERS.  A non-vector, non-symbol
/// CCL-PROGRAM therefore signals `Invalid CCL program`.
#[test]
fn oracle_ccl_execute_string_signals_invalid_ccl_program() {
    let form = r#"(condition-case err (ccl-execute "a" "a") (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid CCL program\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fencode_char` (`src/charset.c:1866-1867`) checks CHARSET with
/// `CHECK_CHARSET_GET_ID` before `CHECK_CHARACTER`.  `nil` therefore
/// signals `charsetp`.
#[test]
fn oracle_encode_char_nil_signals_charsetp() {
    let form = r#"(condition-case err (encode-char nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument charsetp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Feval_region` (`src/lread.c:2451-2457`) reads through
/// `readevalloop`, which calls `Fnarrow_to_region` (`src/editfns.c:2971-2972`).
/// Position 0 is outside the buffer, so the signal data is `(1 0)`.
#[test]
fn oracle_eval_region_zero_signals_args_out_of_range_from_point_min() {
    let form = r#"(condition-case err (eval-region 0 0) (error err))"#;
    let expect = expect_test::expect![[r#""OK (args-out-of-range 1 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffontset_font` (`src/fontset.c:2033-2035`) calls
/// `check_fontset_name` before `CHECK_CHARACTER`.  On a tty frame,
/// `check_fontset_name` (`src/fontset.c:1373-1376`) signals
/// `Can't use fontsets in non-GUI frames`, and C `error` quoting
/// curves the apostrophe.
#[test]
fn oracle_fontset_font_nil_signals_non_gui_frames() {
    let form = r#"(condition-case err (fontset-font nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Can’t use fontsets in non-GUI frames\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fget_variable_watchers` (`src/data.c:1909-1911`) returns nil
/// unless SYMBOL is trapped for writing.  A non-symbol is not trapped,
/// so the attested oracle returns nil.
#[test]
fn oracle_get_variable_watchers_string_returns_nil() {
    let form = r#"(condition-case err (get-variable-watchers "a") (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_hash_digest` (`src/gnutls.c:2879-2882`) wraps a
/// non-buffer, non-string INPUT as a list and then `CHECK_CONS`.
/// `nil` therefore signals `consp` before the digest method is resolved.
#[test]
fn oracle_gnutls_hash_digest_nil_signals_consp() {
    let form = r#"(condition-case err (gnutls-hash-digest nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdefalias` (`src/data.c:1015-1026`) calls `defalias`, which
/// uses `Ffset`.  `Ffset` (`src/data.c:905-908`) signals
/// `setting-constant` only when SYMBOL is nil and DEFINITION is
/// non-nil.  `(defalias nil nil)` therefore returns nil.
#[test]
fn oracle_defalias_nil_nil_returns_nil() {
    let form = r#"(condition-case err (defalias nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `replace-buffer-contents` (`lisp/subr.el:4961-4972`) calls
/// `replace-region-contents`.  `Freplace_region_contents`
/// (`src/editfns.c:2038-2039`) returns t when both accessible
/// portions are empty, before the same-buffer check at
/// `src/editfns.c:2049-2050`.
#[test]
fn oracle_replace_buffer_contents_empty_current_buffer_returns_t() {
    let form = r#"(condition-case err
    (with-temp-buffer (replace-buffer-contents (current-buffer)))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
