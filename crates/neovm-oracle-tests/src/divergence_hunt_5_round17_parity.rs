//! GNU Emacs 31.1 parity for valid-input divergences, round 17.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `decode_coding_utf_16` (`src/coding.c:1680-1681`) holds a high
/// surrogate until a following code unit arrives.  At end of source
/// (`src/coding.c:1694-1697`) that pending surrogate is dropped, so a
/// lone big-endian high surrogate decodes to the empty string.
/// `Fdecode_coding_string` (`src/coding.c:10491-10501`) returns that
/// result.
#[test]
fn oracle_utf16be_trailing_high_surrogate_is_dropped() {
    let form = r#"(string-to-list (decode-coding-string "\330\0" 'utf-16be))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_utf_16` (`src/coding.c:1653-1654`,
/// `src/coding.c:1680-1681`) applies the same pending-surrogate rule
/// to little-endian input.  A lone little-endian high surrogate at
/// end of source therefore also decodes to the empty string.
#[test]
fn oracle_utf16le_trailing_high_surrogate_is_dropped() {
    let form = r#"(string-to-list (decode-coding-string "\0\330" 'utf-16le))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_utf_16` (`src/coding.c:1680-1689`) emits a lone
/// low surrogate as that code unit.  Big-endian `DC00` therefore
/// decodes to character 56320.
#[test]
fn oracle_utf16be_lone_low_surrogate_is_kept() {
    let form = r#"(string-to-list (decode-coding-string "\334\0" 'utf-16be))"#;
    let expect = expect_test::expect![[r#""OK (56320)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_utf_16` (`src/coding.c:1657-1669`) recovers a
/// pending high surrogate as its two raw bytes when the next code
/// unit is not a low surrogate, then emits that next unit.
#[test]
fn oracle_utf16be_high_surrogate_before_bmp_emits_raw_bytes() {
    let form = r#"(string-to-list (decode-coding-string "\330\0a\0" 'utf-16be))"#;
    let expect = expect_test::expect![[r#""OK (216 0 24832)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_utf_16` (`src/coding.c:1657-1669`) likewise
/// recovers the pending high surrogate when the next unit is ASCII
/// `a`, then emits that character.
#[test]
fn oracle_utf16be_high_surrogate_before_ascii_emits_raw_bytes() {
    let form = r#"(string-to-list (decode-coding-string "\330\0\0a" 'utf-16be))"#;
    let expect = expect_test::expect![[r#""OK (216 0 97)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-16` detects a BOM (`src/coding.c:1595-1618`) and then
/// decodes the remaining units.  A trailing high surrogate after a
/// big-endian BOM is still dropped at end of source
/// (`src/coding.c:1680-1681`, `src/coding.c:1694-1697`).
#[test]
fn oracle_utf16_bom_trailing_high_surrogate_is_dropped() {
    let form = r#"(string-to-list (decode-coding-string "\376\377\330\0" 'utf-16))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdecode_coding_region` (`src/coding.c:9505-9522`) decodes the
/// current region.  A unibyte buffer whose only contents are a
/// trailing UTF-16BE high surrogate is left empty.
#[test]
fn oracle_utf16be_region_trailing_high_surrogate_is_dropped() {
    let form = r#"(with-temp-buffer (set-buffer-multibyte nil) (insert "\330\0") (decode-coding-region (point-min) (point-max) 'utf-16be) (string-to-list (buffer-string)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
