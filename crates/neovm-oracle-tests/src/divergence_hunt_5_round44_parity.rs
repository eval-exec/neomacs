//! GNU Emacs 31.1 parity for runtime divergences, round 44.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps
/// `treesit-pattern-expand` over QUERY with `mapconcat`.  `Fmapconcat`
/// (`src/fns.c:3493-3496`) takes `Flength` of SEQUENCE, and `Flength`
/// (`src/fns.c:154-155`) signals `sequencep` for a character.
#[test]
fn oracle_treesit_query_expand_character_signals_sequencep() {
    let form = r#"(condition-case err
    (treesit-query-expand ?x)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument sequencep 120)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) accepts a
/// vector QUERY.  `treesit-pattern-expand` of a vector concatenates the
/// expanded elements (`src/treesit.c:3532-3537`), so `[x]` expands to
/// `"x"`.
#[test]
fn oracle_treesit_query_expand_vector_prints_symbol_name() {
    let form = r#"(condition-case err
    (treesit-query-expand [x])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"x\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_display_color_p` (`src/xfns.c:5613-5617`) calls
/// `check_x_display_info`.  A string argument is passed to
/// `x_display_info_for_name` (`src/xfns.c:196-197`), which opens the
/// display through `x_term_init`.  On this GTK build `x_display_ok`
/// fails and GNU signals `"Display tty can't be opened"`
/// (`src/xterm.c:30668-30669`).
#[test]
fn oracle_xw_display_color_p_tty_signals_display_cannot_be_opened() {
    let form = r#"(condition-case err
    (xw-display-color-p "tty")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Display tty can’t be opened\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffont_spec` (`src/font.c:4104-4115`) walks ARGS in KEY VALUE
/// pairs.  A trailing KEY with no VALUE signals `"No value for key"`.
#[test]
fn oracle_font_spec_trailing_key_signals_no_value() {
    let form = r#"(condition-case err
    (font-spec t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"No value for key ‘t’\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_syntax_entry` (`src/syntax.c:1270-1278`) requires CHAR
/// to be a character or a cons of characters.  `t` signals
/// `wrong-type-argument` with `characterp`.
#[test]
fn oracle_modify_syntax_entry_t_signals_characterp() {
    let form = r#"(condition-case err
    (modify-syntax-entry t "w")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument characterp t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcategory_docstring` (`src/category.c:126-135`) calls
/// `CHECK_CATEGORY`.  `CHECK_CATEGORY` (`src/category.h:64-65`) signals
/// `categoryp` unless the value is in `0x20..0x7E`.
#[test]
fn oracle_category_docstring_t_signals_categoryp() {
    let form = r#"(condition-case err
    (category-docstring t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  The numeric entity
/// `&#x20;` is recovered as a paragraph whose text child is a space.
#[test]
fn oracle_libxml_parse_html_hex_space_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&#x20;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \" \")))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`.  The form reads that type character from
/// `/dev/pts/0`, or from the `file-truename` of `/dev/ptmx` when the
/// slave's attributes are missing.
#[test]
fn oracle_file_attribute_modes_dev_pts_0_is_character_device() {
    if !std::path::Path::new("/dev/pts/0").exists() && !std::path::Path::new("/dev/ptmx").exists() {
        eprintln!("skipping pty mode check: /dev/pts/0 and /dev/ptmx are absent");
        return;
    }
    let form = r#"(let ((modes (file-attribute-modes (file-attributes "/dev/pts/0"))))
  (if modes
      (aref modes 0)
    (let ((fallback (and (file-exists-p "/dev/ptmx")
                         (file-attribute-modes
                          (file-attributes (file-truename "/dev/ptmx"))))))
      (and fallback (aref fallback 0)))))"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}
