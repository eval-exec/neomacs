//! GNU Emacs 31.1 parity for valid-input divergences, round 2.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fbuffer_file_name` (`src/buffer.c:1321-1323`) documents the
/// return value as the absolute name of the visited file.
#[test]
fn oracle_buffer_file_name_doc_says_absolute() {
    let form =
        r#"(and (string-match-p "absolute name of file" (documentation 'buffer-file-name t)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fformat_mode_line` (`src/xdisp.c:28997-29009`) documents FACE
/// value `t` as the window's current mode-line face, named
/// `mode-line-active` or `mode-line-inactive`.
#[test]
fn oracle_format_mode_line_doc_mentions_mode_line_active() {
    let form = r#"(and (string-match-p "mode-line-active" (documentation 'format-mode-line t)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmatch_end` (`src/search.c:2801-2804`) documents SUBEXP as
/// selecting the end position of the matched subexpression.
#[test]
fn oracle_match_end_doc_says_end_position() {
    let form = r#"(and (string-match-p "return the end position" (documentation 'match-end t)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fwindow_prev_buffers` (`src/window.c:2322-2333`) documents that
/// a previously shown buffer may already have been killed.
#[test]
fn oracle_window_prev_buffers_doc_warns_about_dead_buffers() {
    let form =
        r#"(and (string-match-p "already killed" (documentation 'window-prev-buffers t)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Vtext_quoting_style` (`src/doc.c:699-709`) documents the
/// `curve` style with curved single quotes.  Character 8216 is
/// U+2018 LEFT SINGLE QUOTATION MARK.
#[test]
fn oracle_text_quoting_style_doc_uses_curved_quotes() {
    let form = r#"(and (memq #x2018 (string-to-list (documentation-property 'text-quoting-style 'variable-documentation t))) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_file_dialog` (`src/xfns.c:9665-9667`) documents the
/// function as reading a file name by prompting with PROMPT in
/// directory DIR.
#[test]
fn oracle_x_file_dialog_doc_describes_toolkit_prompt() {
    let form = r#"(and (string-match-p "Read file name, prompting with PROMPT" (documentation 'x-file-dialog t)) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fngettext` (`src/editfns.c:3177-3183`) documents the catalog
/// lookup in ordinary English.  The stored docstring does not contain
/// a Rust `#[doc(hidden)]` attribute.
#[test]
fn oracle_ngettext_doc_has_no_rust_attribute() {
    let form = r##"(null (string-match-p "#\\[doc(hidden)\\]" (documentation 'ngettext t)))"##;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsave_restriction` (`src/editfns.c:3147-3163`) documents the
/// `save-excursion` ordering note in ordinary English.  The stored
/// docstring does not contain a Rust `#[doc(hidden)]` attribute.
#[test]
fn oracle_save_restriction_doc_has_no_rust_attribute() {
    let form =
        r##"(null (string-match-p "#\\[doc(hidden)\\]" (documentation 'save-restriction t)))"##;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
