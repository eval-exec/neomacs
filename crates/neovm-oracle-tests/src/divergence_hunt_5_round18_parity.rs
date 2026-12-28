//! GNU Emacs 31.1 parity for valid-input divergences, round 18.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `utf-7-decode` (`lisp/international/utf-7.el:56-61`) base64-decodes
/// a shifted run and then decodes those bytes as `utf-16be`.  A two-character
/// run such as `2A` yields one leftover octet `0xD8`.  `decode_coding_utf_16`
/// (`src/coding.c:1647-1650`) emits that leftover octet as an eight-bit
/// character, so `+2A-` decodes to 4194264.
#[test]
fn oracle_utf7_decode_keeps_leftover_octet_d8() {
    let form = r#"(string-to-list (decode-coding-string "+2A-" 'utf-7))"#;
    let expect = expect_test::expect![[r#""OK (4194264)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-7-decode` (`lisp/international/utf-7.el:56-61`) likewise
/// hands a leftover octet after a complete UTF-16 unit to `utf-16be`.
/// `+IKwA-` therefore keeps euro and the trailing NUL
/// (`src/coding.c:1647-1650`).
#[test]
fn oracle_utf7_decode_keeps_leftover_nul_after_euro() {
    let form = r#"(string-to-list (decode-coding-string "+IKwA-" 'utf-7))"#;
    let expect = expect_test::expect![[r#""OK (8364 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-7-decode` (`lisp/international/utf-7.el:56-61`) pads `AA` to
/// one decoded octet `0x00`.  `decode_coding_utf_16`
/// (`src/coding.c:1647-1650`) emits that leftover octet as character 0.
#[test]
fn oracle_utf7_decode_keeps_leftover_nul_from_short_run() {
    let form = r#"(string-to-list (decode-coding-string "+AA-" 'utf-7))"#;
    let expect = expect_test::expect![[r#""OK (0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-7-decode` (`lisp/international/utf-7.el:46-61`) treats `+` as
/// a modified-base64 character.  The run `AGE+` therefore decodes to `a`
/// plus leftover octet `0x3E`, which `decode_coding_utf_16`
/// (`src/coding.c:1647-1650`) emits as `>`.
#[test]
fn oracle_utf7_decode_plus_in_run_emits_leftover_gt() {
    let form = r#"(string-to-list (decode-coding-string "+AGE+" 'utf-7))"#;
    let expect = expect_test::expect![[r#""OK (97 62)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-7-decode` (`lisp/international/utf-7.el:56-60`) pads the
/// incomplete run `A` and calls `base64-decode-region`, which signals
/// `Invalid base64 data`.  `decode_coding` then checks the conversion
/// result with `CHECK_FIXNAT` (`src/coding.c:8190-8193`,
/// `src/lisp.h:3364-3366`), so the attested oracle reports
/// `wrong-type-argument`.
#[test]
fn oracle_utf7_decode_incomplete_run_signals() {
    let form = r#"(condition-case err (decode-coding-string "+A" 'utf-7) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument wholenump nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-7-encode` (`lisp/international/utf-7.el:103-105`) encodes a
/// shifted run as `utf-16be`.  `encode_coding_utf_16`
/// (`src/coding.c:1728-1729`) replaces a character above
/// `MAX_UNICODE_CHAR` with the coding system's default character, which
/// `Fdefine_coding_system_internal` (`src/coding.c:11090-11092`) sets to
/// space.  An eight-bit character therefore encodes as `+ACA`.
#[test]
fn oracle_utf7_encode_eight_bit_uses_utf16_default_char() {
    let form = r#"(string-to-list (encode-coding-string (string 4194176) 'utf-7))"#;
    let expect = expect_test::expect![[r#""OK (43 65 67 65)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `utf-7-encode` (`lisp/international/utf-7.el:103-105`) encodes a
/// shifted run as `utf-16be`.  A lone high surrogate is a BMP code unit,
/// so `encode_coding_utf_16` (`src/coding.c:1731-1736`) emits `D800` and
/// the UTF-7 form is `+2AA`.
#[test]
fn oracle_utf7_encode_high_surrogate_keeps_utf16_unit() {
    let form = r#"(string-to-list (encode-coding-string (string 55296) 'utf-7))"#;
    let expect = expect_test::expect![[r#""OK (43 50 65 65)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `iso-2022-jp` is defined without the `locking-shift` flag
/// (`lisp/language/japanese.el:40-47`).  `decode_coding_iso_2022`
/// (`src/coding.c:3695-3698`) therefore treats `ESC n` as `invalid_code`
/// (`src/coding.c:3946-3951`) and emits the two raw bytes.
/// `Fdecode_coding_string` (`src/coding.c:10491-10501`) returns that
/// result.
#[test]
fn oracle_iso2022_jp_esc_n_is_replayed() {
    let form = r#"(string-to-list (decode-coding-string "\033n" 'iso-2022-jp))"#;
    let expect = expect_test::expect![[r#""OK (27 110)""#]];
    assert_oracle_parity_expect(form, expect);
}
