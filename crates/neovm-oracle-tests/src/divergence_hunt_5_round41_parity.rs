//! GNU Emacs 31.1 parity for runtime divergences, round 41.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fkeyboard_coding_system` (`src/coding.c:10757-10763`) resolves
/// TERMINAL with `decode_live_terminal` (`src/terminal.c:238-243`).  The
/// string `"tty"` is not a live terminal, so GNU signals
/// `wrong-type-argument` with `terminal-live-p`.
#[test]
fn oracle_keyboard_coding_system_string_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (keyboard-coding-system "tty")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p \"tty\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `set-terminal-coding-system` (`lisp/international/mule.el:1410`)
/// calls `set-terminal-coding-system-internal`, which resolves TERMINAL
/// with `decode_live_terminal` (`src/coding.c:10691`).  The symbol `t`
/// is not a live terminal.
#[test]
fn oracle_set_terminal_coding_system_t_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (set-terminal-coding-system 'utf-8 t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_display_color_p` (`src/xfns.c:5613-5617`) calls
/// `check_x_display_info`.  A frame argument is decoded with
/// `decode_live_frame`, and `check_window_system`
/// (`src/frame.c:133-140`) signals `"Window system frame should be used"`
/// on the batch tty frame.
#[test]
fn oracle_xw_display_color_p_selected_frame_signals_on_tty_frame() {
    let form = r#"(condition-case err
    (xw-display-color-p (selected-frame))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`, so `/dev/ptmx` reports `crw-rw-rw-`.
#[test]
fn oracle_file_attribute_modes_dev_ptmx_is_character_device() {
    if !std::path::Path::new("/dev/ptmx").exists() {
        eprintln!("skipping /dev/ptmx mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes
                    (file-attributes (file-truename "/dev/ptmx")))
                  0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1946`) treats a
/// non-font FONT-OBJECT as a terminal.  `decode_live_terminal`
/// (`src/terminal.c:238-243`) signals `wrong-type-argument` with
/// `terminal-live-p` when that argument is the symbol `tty`.
#[test]
fn oracle_composition_get_gstring_symbol_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 0 1 'tty "a")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p tty)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1183-1185` binds `showhide-tool-bar-left` to
/// `menu-bar-showhide-tool-bar-menu-customize-enable-left`.
/// `Flookup_key` (`src/keymap.c:1291`) returns that command for the
/// full menu path.
#[test]
fn oracle_lookup_key_showhide_tool_bar_left_is_customize_enable_left() {
    let form = r#"(lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar showhide-tool-bar-left])"#;
    let expect =
        expect_test::expect![[r#""OK menu-bar-showhide-tool-bar-menu-customize-enable-left""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a three-byte gzip
/// prefix consumes the whole region without reaching `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_three_byte_gzip_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 31 139 8))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (buffer-size)))"#;
    let expect = expect_test::expect![[r#""OK (0 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:2103-2106`) prints a compiled
/// Tree-sitter query as `#<treesit-compiled-query>`.
#[test]
fn oracle_treesit_query_compile_python_prints_compiled_query() {
    let form = r#"(prin1-to-string (treesit-query-compile 'python "x"))"#;
    let expect = expect_test::expect![[r##""OK \"#<treesit-compiled-query>\"""##]];
    assert_oracle_parity_expect(form, expect);
}
