//! GNU Emacs 31.1 parity for valid-input divergences, round 15.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fmove_point_visually` (`src/xdisp.c:27120-27126`) moves point
/// in visual order and returns the new character position.
/// `doc/lispref/display.texi:9573-9585` records the same contract.
/// In a displayed left-to-right buffer whose text is `"abc"`, a
/// positive direction from the beginning of the line lands on 2.
#[test]
fn oracle_move_point_visually_from_bol_returns_two() {
    let form = r#"(progn (erase-buffer) (insert "abc") (goto-char 1) (move-point-visually 1))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmove_point_visually` (`src/xdisp.c:27567`) sets point to the
/// visually adjacent position and returns that position.
/// After a rightward move from the beginning of `"abc"`, point is 2.
#[test]
fn oracle_move_point_visually_from_bol_sets_point() {
    let form =
        r#"(progn (erase-buffer) (insert "abc") (goto-char 1) (move-point-visually 1) (point))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmove_point_visually` (`src/xdisp.c:27120-27126`) moves one
/// screen position to the right when DIRECTION is positive.  From
/// position 2 of displayed `"abc"`, that move lands on 3.
#[test]
fn oracle_move_point_visually_from_two_returns_three() {
    let form = r#"(progn (erase-buffer) (insert "abc") (goto-char 2) (move-point-visually 1))"#;
    let expect = expect_test::expect![[r#""OK 3""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_iso_2022` (`src/coding.c:3895-3901`) rejects a
/// second EUC byte that is not a valid position code and falls through
/// to `invalid_code` (`src/coding.c:3946-3951`).  The decoder still
/// records the invoked charset (`src/coding.c:3882-3888`,
/// `src/coding.c:3979-3980`), and `produce_charset`
/// (`src/coding.c:7253-7260`) stores that charset as a text property.
/// `Fdecode_coding_string` (`src/coding.c:10491-10510`) and
/// `doc/lispref/nonascii.texi:2007-2010` put that `charset` property on
/// the decoded string.  `euc-jp` is an alias of `japanese-iso-8bit`
/// (`lisp/language/japanese.el:125-138`), whose GR charset is
/// `japanese-jisx0208`.
#[test]
fn oracle_euc_jp_invalid_pair_keeps_jisx0208_charset() {
    let form = r#"(get-text-property 0 'charset (decode-coding-string "\300B" 'euc-jp))"#;
    let expect = expect_test::expect![[r#""OK japanese-jisx0208""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `euc-kr` is an alias of `korean-iso-8bit`
/// (`lisp/language/korean.el:35-43`), whose GR charset is
/// `korean-ksc5601`.  An invalid second EUC byte still leaves that
/// charset on the decoded string (`src/coding.c:3895-3901`,
/// `src/coding.c:7253-7260`).
#[test]
fn oracle_euc_kr_invalid_pair_keeps_ksc5601_charset() {
    let form = r#"(get-text-property 0 'charset (decode-coding-string "\300B" 'euc-kr))"#;
    let expect = expect_test::expect![[r#""OK korean-ksc5601""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `decode_coding_iso_2022` (`src/coding.c:3898-3901`) treats a C0
/// second byte as `invalid_code`.  The recovered raw bytes still carry
/// the invoked `japanese-jisx0208` charset
/// (`src/coding.c:3979-3980`, `src/coding.c:7253-7260`).
#[test]
fn oracle_euc_jp_c0_second_byte_keeps_jisx0208_charset() {
    let form = r#"(get-text-property 0 'charset (decode-coding-string "\241\040" 'euc-jp))"#;
    let expect = expect_test::expect![[r#""OK japanese-jisx0208""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdecode_coding_region` (`src/coding.c:9505-9522`) decodes the
/// current region.  `doc/lispref/nonascii.texi:1968-1971` records that
/// the command puts a `charset` text property on the decoded text.
/// After decoding an invalid EUC-JP pair, that property is
/// `japanese-jisx0208`.
#[test]
fn oracle_decode_coding_region_invalid_euc_jp_keeps_charset() {
    let form = r#"(with-temp-buffer (insert "\300B") (decode-coding-region 1 3 'euc-jp) (get-text-property 1 'charset))"#;
    let expect = expect_test::expect![[r#""OK japanese-jisx0208""#]];
    assert_oracle_parity_expect(form, expect);
}
