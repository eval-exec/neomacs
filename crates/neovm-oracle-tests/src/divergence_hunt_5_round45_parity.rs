//! GNU Emacs 31.1 parity for runtime divergences, round 45.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps
/// `treesit-pattern-expand` over QUERY.  An empty vector yields the
/// empty string.
#[test]
fn oracle_treesit_query_expand_empty_vector_is_empty_string() {
    let form = r#"(condition-case err
    (treesit-query-expand [])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps over
/// QUERY with `mapconcat`.  `Fmapconcat` (`src/fns.c:3493-3496`) takes
/// `Flength` of SEQUENCE, and `Flength` (`src/fns.c:154-155`) signals
/// `sequencep` for a symbol.
#[test]
fn oracle_treesit_query_expand_symbol_signals_sequencep() {
    let form = r#"(condition-case err
    (treesit-query-expand 'x)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument sequencep x)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps over a
/// string QUERY one character at a time.  A non-string pattern falls
/// through to `prin1-to-string` (`src/treesit.c:3541`), so `"()"`
/// expands to the character codes `"40 41"`.
#[test]
fn oracle_treesit_query_expand_parens_prints_character_codes() {
    let form = r#"(treesit-query-expand "()")"#;
    let expect = expect_test::expect![[r#""OK \"40 41\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_category_entry` (`src/category.c:332-339`) requires
/// CHARACTER to be a character or a cons.  `t` signals
/// `wrong-type-argument` with `consp`.
#[test]
fn oracle_modify_category_entry_t_signals_consp() {
    let form = r#"(condition-case err
    (modify-category-entry t ?a)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_defined_p` (`src/xfns.c:5581-5588`) decodes FRAME
/// before checking COLOR.  A nil FRAME selects the batch tty frame, and
/// `check_window_system` (`src/frame.c:133-140`) signals
/// `"Window system frame should be used"`.
#[test]
fn oracle_xw_color_defined_p_integer_signals_on_tty_frame() {
    let form = r#"(condition-case err
    (xw-color-defined-p 1)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_values` (`src/xfns.c:5597-5604`) likewise decodes
/// FRAME before checking COLOR, so the integer `1` on the batch tty
/// frame signals `"Window system frame should be used"`.
#[test]
fn oracle_xw_color_values_integer_signals_on_tty_frame() {
    let form = r#"(condition-case err
    (xw-color-values 1)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  The named entity
/// `&copy;` is recovered as a paragraph whose text child is `©`.
#[test]
fn oracle_libxml_parse_html_copy_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&copy;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \"©\")))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsqlite_open` (`src/sqlite.c:309-315`) names a nil FILE
/// `:memory:N`.  `print_object` (`src/print.c:2110-2121`) prints that
/// name after `name=`.  The pointer field is process-local, so this
/// form checks only the printed name suffix.
#[test]
fn oracle_sqlite_open_nil_prints_memory_name() {
    let form = r#"(and (string-match-p " name=:memory:1>\\'"
                         (prin1-to-string (sqlite-open nil)))
     t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
