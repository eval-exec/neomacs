//! GNU Emacs 31.1 parity for runtime divergences, round 48.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`.  The form reads that type character so
/// host permission bits do not change the result.
#[test]
fn oracle_file_attribute_modes_dev_urandom_is_character_device() {
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/urandom")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `filemodestring` uses `ftypelet` (`lib/filemode.c:52-53`) to mark
/// a block device with `b`.  The form reads that type character from the
/// first present loop device in `/dev/loop0` through `/dev/loop7`.
#[test]
fn oracle_file_attribute_modes_dev_loop0_is_block_device() {
    let loop_device_present =
        (0..8).any(|index| std::path::Path::new(&format!("/dev/loop{index}")).exists());
    if !loop_device_present {
        eprintln!("skipping loop-device mode check: /dev/loop0 through /dev/loop7 are absent");
        return;
    }
    let form = r#"(let ((modes (seq-some
               (lambda (path)
                 (file-attribute-modes (file-attributes path)))
               '("/dev/loop0" "/dev/loop1" "/dev/loop2" "/dev/loop3"
                 "/dev/loop4" "/dev/loop5" "/dev/loop6" "/dev/loop7"))))
  (and modes (aref modes 0)))"#;
    let expect = expect_test::expect![[r#""OK 98""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps
/// `treesit-pattern-expand` over QUERY.  A symbol pattern falls through
/// to `prin1-to-string` (`src/treesit.c:3541`), so `[identifier]`
/// expands to `"identifier"`.
#[test]
fn oracle_treesit_query_expand_identifier_vector_prints_symbol() {
    let form = r#"(condition-case err
    (treesit-query-expand [identifier])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"identifier\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3538-3539`) expands a
/// string pattern with `treesit_query_string_string`.  `["x"]` therefore
/// expands to the quoted type string `"\"x\""`.
#[test]
fn oracle_treesit_query_expand_quoted_type_vector_prints_string() {
    let form = r#"(condition-case err
    (treesit-query-expand ["x"])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"\\\"x\\\"\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps over
/// QUERY with `mapconcat`.  `Fmapconcat` (`src/fns.c:3493-3496`) takes
/// `Flength` of SEQUENCE, and `Flength` (`src/fns.c:154-155`) signals
/// `sequencep` for the integer `1`.
#[test]
fn oracle_treesit_query_expand_integer_signals_sequencep() {
    let form = r#"(condition-case err
    (treesit-query-expand 1)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument sequencep 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffont_get_glyphs` (`src/font.c:5387-5390`) requires a font
/// object.  `CHECK_FONT_OBJECT` (`src/font.h:503-505`) signals
/// `font-object` for a font-spec, and the error data includes that
/// printed font-spec.
#[test]
fn oracle_font_get_glyphs_font_spec_signals_font_object() {
    let form = r#"(condition-case err
    (font-get-glyphs (font-spec) 0 1)
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument font-object #<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  The numeric reference
/// `&#0;` does not produce a recovered document, so the parse returns
/// nil.
#[test]
fn oracle_libxml_parse_html_nul_entity_returns_nil() {
    let form = r#"(with-temp-buffer
  (insert "&#0;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) recovers the
/// named entity `&mdash;` as a paragraph whose text child is U+2014.
#[test]
fn oracle_libxml_parse_html_mdash_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&mdash;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \"—\")))""#]];
    assert_oracle_parity_expect(form, expect);
}
