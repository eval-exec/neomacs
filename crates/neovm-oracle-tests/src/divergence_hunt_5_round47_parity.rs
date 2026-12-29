//! GNU Emacs 31.1 parity for runtime divergences, round 47.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3518-3519`) expands
/// `:+` to `"+"`.
#[test]
fn oracle_treesit_query_expand_plus_is_plus_sign() {
    let form = r#"(condition-case err
    (treesit-query-expand [:+])
  (error err))"#;
    let expect = expect_test::expect![[r#""OK \"+\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3520-3521`) expands
/// `:equal` to `"#eq?"`.
#[test]
fn oracle_treesit_query_expand_equal_is_eq_predicate() {
    let form = r#"(condition-case err
    (treesit-query-expand [:equal])
  (error err))"#;
    let expect = expect_test::expect![[r##""OK \"#eq?\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3522-3523`) expands
/// `:match` to `"#match?"`.
#[test]
fn oracle_treesit_query_expand_match_is_match_predicate() {
    let form = r#"(condition-case err
    (treesit-query-expand [:match])
  (error err))"#;
    let expect = expect_test::expect![[r##""OK \"#match?\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_pattern_expand` (`src/treesit.c:3524-3525`) expands
/// `:pred` to `"#pred?"`.
#[test]
fn oracle_treesit_query_expand_pred_is_pred_predicate() {
    let form = r#"(condition-case err
    (treesit-query-expand [:pred])
  (error err))"#;
    let expect = expect_test::expect![[r##""OK \"#pred?\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU loads `term/x-win` on an X build (`lisp/loadup.el`).
/// `x-clipboard-yank` (`lisp/term/x-win.el:1176-1186`) is therefore
/// defined.  With an empty clipboard and kill ring it signals
/// `"Kill ring is empty"`.
#[test]
fn oracle_x_clipboard_yank_signals_empty_kill_ring() {
    let form = r#"(condition-case err
    (x-clipboard-yank)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Kill ring is empty\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_register_dnd_atom` (`src/xselect.c:3116-3124`) decodes FRAME
/// with `decode_window_system_frame`.  `decode_live_frame`
/// (`src/frame.c:98-103`) signals `frame-live-p` for the integer `0`.
#[test]
fn oracle_x_register_dnd_atom_integer_frame_signals_frame_live_p() {
    let form = r#"(condition-case err
    (x-register-dnd-atom 'hunt47 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fposn_at_x_y` (`src/keyboard.c:13014-13025`) returns a mouse-like
/// position list.  On this batch tty frame, pixel `(1 . 1)` reports
/// column/row `(1 . 0)` and object offsets `(1 . 1)`.
#[test]
fn oracle_posn_at_x_y_one_one_reports_column_row() {
    let form = r#"(posn-at-x-y 1 1)"#;
    let expect = expect_test::expect![[
        r#""OK (#<window 1 on *scratch*> 1 (1 . 1) 0 nil 1 (1 . 0) nil (1 . 1) (0 . 0))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  The numeric entity
/// `&#32;` is recovered as a paragraph whose text child is a space.
#[test]
fn oracle_libxml_parse_html_decimal_space_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&#32;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \" \")))""#]];
    assert_oracle_parity_expect(form, expect);
}
