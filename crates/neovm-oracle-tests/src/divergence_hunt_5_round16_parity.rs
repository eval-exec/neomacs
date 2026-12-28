//! GNU Emacs 31.1 parity for valid-input divergences, round 16.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `decode_coding_sjis` (`src/coding.c:4746-4749`) rejects a trail
/// byte of `0x7F` and falls through to `invalid_code`
/// (`src/coding.c:4779-4783`), which emits the lead byte as an
/// eight-bit character and then the trail byte.  `Fdecode_coding_string`
/// (`src/coding.c:10491-10501`) returns that decoded string.
#[test]
fn oracle_sjis_decode_rejects_trail_7f() {
    let form = r#"(string-to-list (decode-coding-string "\201\177" 'sjis))"#;
    let expect = expect_test::expect![[r#""OK (4194177 127)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_sjis` (`src/coding.c:4746-4749`) applies the same
/// trail-byte check to every SJIS lead.  Lead `0x82` with trail `0x7F`
/// therefore also recovers the two raw bytes.
#[test]
fn oracle_sjis_decode_second_lead_rejects_trail_7f() {
    let form = r#"(string-to-list (decode-coding-string "\202\177" 'sjis))"#;
    let expect = expect_test::expect![[r#""OK (4194178 127)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdecode_coding_region` (`src/coding.c:9505-9522`) decodes the
/// current region.  In a unibyte buffer the recovered SJIS bytes stay
/// as the octets 129 and 127.
#[test]
fn oracle_sjis_decode_region_rejects_trail_7f() {
    let form = r#"(with-temp-buffer (set-buffer-multibyte nil) (insert "\201\177") (decode-coding-region (point-min) (point-max) 'sjis) (string-to-list (buffer-string)))"#;
    let expect = expect_test::expect![[r#""OK (129 127)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `chinese-hz` uses `post-read-decode-hz`
/// (`lisp/language/chinese.el:94-104`).  `decode-hz-region`
/// (`lisp/language/china-util.el:96-117`) treats `~}` as the ASCII
/// designator only after a `~{` GB run.  A bare `"~}a"` therefore
/// stays the three characters `~`, `}`, and `a`.
#[test]
fn oracle_hz_decode_keeps_ascii_mode_escape() {
    let form = r#"(string-to-list (decode-coding-string "~}a" 'hz))"#;
    let expect = expect_test::expect![[r#""OK (126 125 97)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode-hz-region` (`lisp/language/china-util.el:96-117`) leaves
/// a lone `"~}"` unchanged when the text never entered GB mode.
#[test]
fn oracle_hz_decode_bare_ascii_escape_is_literal() {
    let form = r#"(string-to-list (decode-coding-string "~}" 'hz))"#;
    let expect = expect_test::expect![[r#""OK (126 125)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode-hz-region` (`lisp/language/china-util.el:116-117`)
/// advances past a `~` whose following character is neither `{`, `~`,
/// nor a handled newline.  `"a~}b"` therefore keeps the escape.
#[test]
fn oracle_hz_decode_keeps_escape_between_ascii() {
    let form = r#"(string-to-list (decode-coding-string "a~}b" 'hz))"#;
    let expect = expect_test::expect![[r#""OK (97 126 125 98)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode-hz-region` (`lisp/language/china-util.el:96-97`) reads
/// `following-char` after a trailing `~`.  At the end of that text the
/// attested oracle signals `wrong-type-argument`.
#[test]
fn oracle_hz_decode_incomplete_tilde_signals() {
    let form = r#"(condition-case err (decode-coding-string "~" 'hz) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument wholenump nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
