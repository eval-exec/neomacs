//! GNU Emacs 31.1 parity for runtime divergences, round 35.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `libxml-parse-html-region` (`src/xml.c:217-221`) calls
/// `htmlReadMemory` with `HTML_PARSE_RECOVER`.  Entity text is recovered
/// as a paragraph inside `html`/`body`, and `make_dom`
/// (`src/xml.c:158-161`) keeps the decoded text child.
#[test]
fn oracle_libxml_parse_html_lt_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&lt;x&gt;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \"<x>\")))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same HTML recovery wraps a numeric character reference.  GNU
/// decodes `&#65;` to `A` and keeps that text in a paragraph.
#[test]
fn oracle_libxml_parse_html_numeric_entity_wraps_paragraph() {
    let form = r#"(with-temp-buffer
  (insert "&#65;")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK (html nil (body nil (p nil \"A\")))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1231-1236` binds `showhide-tool-bar-none` to
/// `menu-bar-showhide-tool-bar-menu-customize-disable`.  `Flookup_key`
/// (`src/keymap.c:1291`) returns that command for the full menu path.
#[test]
fn oracle_lookup_key_showhide_tool_bar_none_is_customize_disable() {
    let form = r#"(lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar showhide-tool-bar-none])"#;
    let expect =
        expect_test::expect![[r#""OK menu-bar-showhide-tool-bar-menu-customize-disable""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1219-1222` binds `showhide-tool-bar-top` to
/// `menu-bar-showhide-tool-bar-menu-customize-enable-top`.
#[test]
fn oracle_lookup_key_showhide_tool_bar_top_is_customize_enable_top() {
    let form = r#"(lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar showhide-tool-bar-top])"#;
    let expect =
        expect_test::expect![[r#""OK menu-bar-showhide-tool-bar-menu-customize-enable-top""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`, so `/dev/kmsg` reports `crw-r--r--`.
#[test]
fn oracle_file_attribute_modes_dev_kmsg_is_character_device() {
    if !std::path::Path::new("/dev/kmsg").exists() {
        eprintln!("skipping /dev/kmsg mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/kmsg")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// `/dev/console` is likewise a character device.  On this host GNU
/// reports `crw-------`.
#[test]
fn oracle_file_attribute_modes_dev_console_is_character_device() {
    if !std::path::Path::new("/dev/console").exists() {
        eprintln!("skipping /dev/console mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/console")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1946`) treats a
/// non-font FONT-OBJECT as a terminal.  `decode_live_terminal`
/// (`src/terminal.c:238-243`) signals `wrong-type-argument` with
/// `terminal-live-p` when that argument is a marker.  Batch `-Q` starts
/// at point 1 in `*scratch*`.
#[test]
fn oracle_composition_get_gstring_marker_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 (point-marker) "a")
  (error err))"#;
    let expect = expect_test::expect![[
        r##""OK (wrong-type-argument terminal-live-p #<marker at 1 in *scratch*>)""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// The same GNU terminal check rejects the integer `0`.
#[test]
fn oracle_composition_get_gstring_integer_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 0 "a")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p 0)""#]];
    assert_oracle_parity_expect(form, expect);
}
