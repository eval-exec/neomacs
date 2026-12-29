//! GNU Emacs 31.1 parity for runtime divergences, round 40.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`.  On this host `/dev/pts/ptmx` reports
/// `c---------`.
#[test]
fn oracle_file_attribute_modes_dev_pts_ptmx_is_character_device() {
    if !std::path::Path::new("/dev/pts/ptmx").exists() {
        eprintln!("skipping /dev/pts/ptmx mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/pts/ptmx")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1946`) treats a
/// non-font FONT-OBJECT as a terminal.  `decode_live_terminal`
/// (`src/terminal.c:238-243`) signals `wrong-type-argument` with
/// `terminal-live-p` when that argument is the string `"tty"`.
#[test]
fn oracle_composition_get_gstring_string_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 "tty" "a")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p \"tty\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same GNU terminal check rejects the symbol `t`.
#[test]
fn oracle_composition_get_gstring_t_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 t "a")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1207-1209` binds `showhide-tool-bar-bottom` to
/// `menu-bar-showhide-tool-bar-menu-customize-enable-bottom`.
/// `Flookup_key` (`src/keymap.c:1291`) returns that command for the
/// full menu path.
#[test]
fn oracle_lookup_key_showhide_tool_bar_bottom_is_customize_enable_bottom() {
    let form = r#"(lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar showhide-tool-bar-bottom])"#;
    let expect =
        expect_test::expect![[r#""OK menu-bar-showhide-tool-bar-menu-customize-enable-bottom""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcategory_docstring` (`src/category.c:126-135`) calls
/// `CHECK_CATEGORY`.  `CHECK_CATEGORY` (`src/category.h:64-65`) signals
/// `wrong-type-argument` with `categoryp` unless the value is in
/// `0x20..0x7E`.  Newline is outside that range.
#[test]
fn oracle_category_docstring_newline_signals_categoryp() {
    let form = r#"(condition-case err
    (category-docstring ?\n)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 10)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_category_entry` (`src/category.c:346`) likewise calls
/// `CHECK_CATEGORY` before changing the table.
#[test]
fn oracle_modify_category_entry_newline_signals_categoryp() {
    let form = r#"(condition-case err
    (modify-category-entry ?a ?\n)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 10)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `help-map` binds `"f"` to `describe-function` (`lisp/help.el:99`).
/// `lisp/help.el:124-126` binds `C-h`, `[help]`, and `[f1]` to
/// `help-command`.  `lisp/menu-bar.el:2004-2005` adds the Describe menu
/// item.  `Fwhere_is_internal` (`src/keymap.c:2686`) reverses the
/// collected sequences so the keyboard prefixes come first.
#[test]
fn oracle_where_is_internal_describe_function_lists_help_keys_first() {
    let form = r#"(where-is-internal 'describe-function (current-global-map))"#;
    let expect = expect_test::expect![[
        r#""OK ([8 102] [f1 102] [help 102] [menu-bar help-menu describe describe-function])""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a one-byte zlib
/// prefix consumes the whole region without reaching `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_one_byte_zlib_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 120))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (equal (buffer-string) "")))"#;
    let expect = expect_test::expect![[r#""OK (0 t)""#]];
    assert_oracle_parity_expect(form, expect);
}
