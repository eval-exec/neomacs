//! Non-graphical error guards for GNU `font.c:Ffont_get_glyphs`.
//! Successful opened-font glyphs require the native GUI oracle.

use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

#[test]
fn oracle_font_get_glyphs_rejects_non_font_objects() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
 (condition-case err (font-get-glyphs nil 0 1 "x") (error err))
 (condition-case err (font-get-glyphs 3 0 1 "x") (error err)))"#;
    let expected = expect_test::expect![[
        r#""OK ((wrong-type-argument font-object nil) (wrong-type-argument font-object 3))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}

#[test]
fn oracle_font_get_glyphs_validates_font_before_region_or_object() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // The font check precedes substring bounds, OBJECT dispatch, empty-range
    // handling, and the current-buffer region path (GNU font.c:5390).
    let form = r#"(list
 (condition-case err (font-get-glyphs nil -10 99 "x") (error err))
 (condition-case err (font-get-glyphs nil 'bad nil 'bad) (error err))
 (condition-case err (font-get-glyphs nil 0 0 []) (error err))
 (condition-case err (font-get-glyphs nil 1 2 nil) (error err)))"#;
    let expected = expect_test::expect![[
        r#""OK ((wrong-type-argument font-object nil) (wrong-type-argument font-object nil) (wrong-type-argument font-object nil) (wrong-type-argument font-object nil))""#
    ]];
    assert_oracle_parity_expect(form, expected);
}
