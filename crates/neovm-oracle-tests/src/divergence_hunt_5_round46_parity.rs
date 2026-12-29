//! GNU Emacs 31.1 parity for runtime divergences, round 46.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps
/// `treesit-pattern-expand` over QUERY.  `:anchor` expands to `"."`
/// (`src/treesit.c:3512-3513`).
#[test]
fn oracle_treesit_query_expand_anchor_is_dot() {
    let form = r#"(condition-case err
    (treesit-query-expand [:anchor])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \".\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3514-3515`) expands
/// `:?` to `"?"`.
#[test]
fn oracle_treesit_query_expand_optional_is_question_mark() {
    let form = r#"(condition-case err
    (treesit-query-expand [:?])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"?\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3516-3517`) expands
/// `:*` to `"*"`.
#[test]
fn oracle_treesit_query_expand_star_is_asterisk() {
    let form = r#"(condition-case err
    (treesit-query-expand [:*])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"*\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fquery_font` (`src/font.c:5277`) requires a font object.
/// `CHECK_FONT_OBJECT` (`src/font.h:503-505`) signals `font-object` for a
/// font-spec, and the error data includes that printed font-spec.
#[test]
fn oracle_query_font_font_spec_signals_font_object() {
    let form = r#"(condition-case err
    (query-font (font-spec))
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument font-object #<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fclose_font` (`src/font.c:5268-5272`) likewise requires a font
/// object, so a font-spec signals `font-object`.
#[test]
fn oracle_close_font_font_spec_signals_font_object() {
    let form = r#"(condition-case err
    (close-font (font-spec))
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument font-object #<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffont_variation_glyphs` (`src/font.c:4692-4707`) requires a
/// font object, so a font-spec signals `font-object`.
#[test]
fn oracle_font_variation_glyphs_font_spec_signals_font_object() {
    let form = r#"(condition-case err
    (font-variation-glyphs (font-spec) ?a)
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument font-object #<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fopen_font` (`src/font.c:5242-5249`) requires a font entity.
/// `CHECK_FONT_ENTITY` (`src/font.h:497-499`) signals `font-entity` for
/// a font-spec.
#[test]
fn oracle_open_font_font_spec_signals_font_entity() {
    let form = r#"(condition-case err
    (open-font (font-spec) 0 (selected-frame))
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument font-entity #<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  The named entity
/// `&nbsp;` is recovered as a paragraph whose text child is U+00A0.
#[test]
fn oracle_libxml_parse_html_nbsp_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&nbsp;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \"\u{a0}\")))""#]];
    assert_oracle_parity_expect(form, expect);
}
