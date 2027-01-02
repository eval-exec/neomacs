//! GNU Emacs 31.1 parity for Round 10 functional behavioral divergences.
//!
//! Round 10 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `upcase` maps a character through the current buffer's upcase
/// table and leaves the character unchanged when that table has no
/// mapping (`src/buffer.h:1658-1662`, `src/casefiddle.c:177`).  Emacs
/// 31.1's case tables do not map U+0277 or U+A7DD, so character upcase
/// of 631 stays 631 and character downcase of 42973 stays 42973.
/// String downcase of U+A7DD still uses the special-lowercase table.
#[test]
fn oracle_upcase_leaves_unmapped_latin_extended_e_chars_unchanged() {
    let form = r#"(list (upcase 631) (downcase 42973) (upcase "ɷ") (downcase "Ᵹ"))"#;
    let expect = expect_test::expect![[r#""OK (631 42973 \"ɷ\" \"ᵹ\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` passes the error object's car to `Fget`
/// (`src/print.c:1092-1105`).  `Fget` requires a symbol, so
/// `(error-message-string '(1 2 3))` signals `wrong-type-argument`.
#[test]
fn oracle_error_message_string_rejects_non_symbol_error_car() {
    let form = r#"(condition-case err
         (error-message-string '(1 2 3))
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument symbolp 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Snarf-documentation` accepts any string filename
/// (`src/doc.c:523`) and then tries to open it under `doc-directory`.
/// A unibyte name containing raw byte 200 is therefore a missing-file
/// error, not a type error.  The recorded result keeps only the
/// filename's nondirectory bytes so the oracle prefix is not part of
/// the expectation.
#[test]
fn oracle_snarf_documentation_accepts_unibyte_raw_byte_filename() {
    let form = r#"(condition-case err
         (Snarf-documentation (unibyte-string 65 200))
       (wrong-type-argument err)
       (file-missing
        (list (nth 0 err) (nth 1 err) (nth 2 err)
              (append (file-name-nondirectory (nth 3 err)) nil))))"#;
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Opening doc string file\" \"No such file or directory\" (65 200))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `format-time-string` decodes FORMAT-STRING with
/// `locale-coding-system` (`src/timefns.c:1498-1501`).  On this oracle
/// that coding system is `utf-8-unix`, so a unibyte format containing
/// raw byte 200 yields the eight-bit character 4194248 after the
/// literal `A`.
#[test]
fn oracle_format_time_string_decodes_unibyte_raw_bytes_as_eight_bit() {
    let form = r#"(append (format-time-string (unibyte-string 65 200) 0 0) nil)"#;
    let expect = expect_test::expect![[r#""OK (65 4194248)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// When RAW is nil, GNU `re--describe-compiled` is unavailable unless
/// Emacs was built with `--enable-checking` (`src/search.c:3392-3395`).
/// The attested linux-gtk3 oracle signals that error for `"a"`.
#[test]
fn oracle_re_describe_compiled_without_raw_requires_enable_checking() {
    let form = r#"(condition-case err
         (re--describe-compiled "a")
       (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Not available: rebuild with --enable-checking\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `treesit-pattern-expand` quotes a string pattern by copying each
/// byte and escaping only NUL, LF, CR, TAB, quote, and backslash
/// (`src/treesit.c:3448-3482`, `src/treesit.c:3538-3539`).  A unibyte
/// pattern containing raw byte 200 therefore keeps that byte between
/// the surrounding quotes.
#[test]
fn oracle_treesit_pattern_expand_preserves_unibyte_raw_bytes() {
    let form = r#"(append (treesit-pattern-expand (unibyte-string 65 200)) nil)"#;
    let expect = expect_test::expect![[r#""OK (34 65 200 34)""#]];
    assert_oracle_parity_expect(form, expect);
}
