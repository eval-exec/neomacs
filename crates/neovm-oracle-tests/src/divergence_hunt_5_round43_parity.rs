//! GNU Emacs 31.1 parity for runtime divergences, round 43.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fxw_display_color_p` (`src/xfns.c:5613-5617`) calls
/// `check_x_display_info`.  A non-terminal, non-string argument is
/// decoded with `decode_window_system_frame` (`src/xfns.c:199-201`),
/// which calls `decode_live_frame` (`src/frame.c:98-103`).
/// `CHECK_LIVE_FRAME` (`src/frame.h:1390-1391`) signals
/// `wrong-type-argument` with `frame-live-p` for `t`.
#[test]
fn oracle_xw_display_color_p_t_signals_frame_live_p() {
    let form = r#"(condition-case err
    (xw-display-color-p t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_defined_p` (`src/xfns.c:5581-5587`) calls
/// `decode_window_system_frame`, which requires a live frame.
/// `t` is not a live frame, so GNU signals `frame-live-p`.
#[test]
fn oracle_xw_color_defined_p_t_signals_frame_live_p() {
    let form = r#"(condition-case err
    (xw-color-defined-p "red" t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_values` (`src/xfns.c:5597-5603`) likewise decodes
/// FRAME with `decode_window_system_frame` before looking up the color.
#[test]
fn oracle_xw_color_values_t_signals_frame_live_p() {
    let form = r#"(condition-case err
    (xw-color-values "red" t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftreesit_query_expand` (`src/treesit.c:3568-3570`) maps
/// `treesit-pattern-expand` over QUERY.  A string QUERY is a sequence of
/// characters, and a character pattern falls through to `prin1-to-string`
/// (`src/treesit.c:3541`).  Expanding `"x"` therefore yields `"120"`.
#[test]
fn oracle_treesit_query_expand_string_prints_character_code() {
    let form = r#"(treesit-query-expand "x")"#;
    let expect = expect_test::expect![[r#""OK \"120\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcategory_docstring` (`src/category.c:126-135`) calls
/// `CHECK_CATEGORY`.  `CHECK_CATEGORY` (`src/category.h:64-65`) signals
/// `categoryp` unless the value is in `0x20..0x7E`.
#[test]
fn oracle_category_docstring_31_signals_categoryp() {
    let form = r#"(condition-case err
    (category-docstring 31)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp 31)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`, so `/dev/tty` reports `crw-rw-rw-`.
#[test]
fn oracle_file_attribute_modes_dev_tty_is_character_device() {
    if !std::path::Path::new("/dev/tty").exists() {
        eprintln!("skipping /dev/tty mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/tty")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `help-map` binds `"C"` to `describe-coding-system`
/// (`lisp/help.el:87`).  `lisp/help.el:124-126` binds `C-h`, `[help]`,
/// and `[f1]` to `help-command`.  `lisp/menu-bar.el:1973-1974` adds the
/// Describe menu item, and `lisp/international/mule-cmds.el:125-126`
/// adds the Mule Options item.  `Fwhere_is_internal`
/// (`src/keymap.c:2686`) reverses the collected sequences so the
/// keyboard prefixes come first.
#[test]
fn oracle_where_is_internal_describe_coding_system_lists_help_keys_first() {
    let form = r#"(where-is-internal 'describe-coding-system (current-global-map))"#;
    let expect = expect_test::expect![[
        r#""OK ([8 67] [f1 67] [help 67] [menu-bar help-menu describe describe-coding-system] [menu-bar options mule describe-coding-system])""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a four-byte gzip
/// prefix consumes the whole region without reaching `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_four_byte_gzip_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 31 139 8 0))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (buffer-size)))"#;
    let expect = expect_test::expect![[r#""OK (0 0)""#]];
    assert_oracle_parity_expect(form, expect);
}
