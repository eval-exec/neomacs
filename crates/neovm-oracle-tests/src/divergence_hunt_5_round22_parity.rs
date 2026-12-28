//! GNU Emacs 31.1 parity for valid-input divergences, round 22.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fadd_variable_watcher` (`src/data.c:1878-1881`) stores the new
/// watcher on the symbol's `watchers` property.
#[test]
fn oracle_add_variable_watcher_records_watchers_property() {
    let form = r#"(progn
  (defvar hunt-w 0)
  (add-variable-watcher 'hunt-w #'ignore)
  (get 'hunt-w 'watchers))"#;
    let expect = expect_test::expect![[r#""OK (ignore)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fchar_charset` (`src/charset.c:2061-2063`) treats a non-list
/// RESTRICTION as a coding system and searches that system's charset
/// list.  `utf-8` lists `unicode` (`lisp/international/mule-conf.el:1381-1386`),
/// so ASCII `?A` reports `unicode` rather than the unrestricted `ascii`.
#[test]
fn oracle_char_charset_ascii_restricted_to_utf8_is_unicode() {
    let form = r#"(char-charset ?A 'utf-8)"#;
    let expect = expect_test::expect![[r#""OK unicode""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `chinese-iso-8bit` lists `ascii` and `chinese-gb2312`
/// (`lisp/language/chinese.el:80-86`).  `Fchar_charset`
/// (`src/charset.c:2061-2063`) therefore reports `chinese-gb2312` for
/// `?中`.
#[test]
fn oracle_char_charset_cjk_restricted_to_chinese_iso_8bit_is_gb2312() {
    let form = r#"(char-charset ?中 'chinese-iso-8bit)"#;
    let expect = expect_test::expect![[r#""OK chinese-gb2312""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fchar_charset` (`src/charset.c:2061-2062`) passes a non-list
/// RESTRICTION to `coding_system_charset_list`, which calls
/// `CHECK_CODING_SYSTEM_GET_ID` (`src/coding.c:5905`,
/// `src/coding.h:235-246`).  `unicode` is a charset, not a coding
/// system, so `Fcheck_coding_system` (`src/coding.c:8651-8669`) signals
/// `coding-system-error`.
#[test]
fn oracle_char_charset_unicode_restriction_signals_coding_system_error() {
    let form = r#"(condition-case err (char-charset ?中 'unicode) (error err))"#;
    let expect = expect_test::expect![[r#""OK (coding-system-error unicode)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fchar_charset` (`src/charset.c:2061-2066`) returns nil when the
/// character is absent from the restriction coding system's charset
/// list.  `ascii` does not contain `?中`.
#[test]
fn oracle_char_charset_cjk_restricted_to_ascii_is_nil() {
    let form = r#"(char-charset ?中 'ascii)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fre__describe_compiled` (`src/search.c:3394-3395`) signals
/// `"Not available: rebuild with --enable-checking"` when RAW is nil
/// and the binary was built without `ENABLE_CHECKING`.  The attested
/// linux-gtk3 oracle is such a build.
#[test]
fn oracle_re_describe_compiled_requires_enable_checking() {
    let form = r#"(condition-case err (re--describe-compiled "a") (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Not available: rebuild with --enable-checking\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fre__describe_compiled` (`src/search.c:3389-3391`) returns the
/// compiled pattern bytecode when RAW is non-nil, even without
/// `ENABLE_CHECKING`.  For `"a"` that unibyte string is the four bytes
/// `2 1 97 1`.
#[test]
fn oracle_re_describe_compiled_raw_a_is_start_exact_end() {
    let form = r#"(string-to-list (re--describe-compiled "a" t))"#;
    let expect = expect_test::expect![[r#""OK (2 1 97 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fre__describe_compiled` (`src/search.c:3381`) calls
/// `CHECK_STRING` before compiling, so a non-string REGEXP signals
/// `wrong-type-argument`.
#[test]
fn oracle_re_describe_compiled_rejects_non_string() {
    let form = r#"(condition-case err (re--describe-compiled 0) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument stringp 0)""#]];
    assert_oracle_parity_expect(form, expect);
}
