//! GNU Emacs 31.1 parity for runtime divergences, round 42.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fterminal_coding_system` (`src/coding.c:10724-10732`) resolves
/// TERMINAL with `decode_live_terminal` (`src/terminal.c:238-243`).  The
/// string `"tty"` is not a live terminal, so GNU signals
/// `wrong-type-argument` with `terminal-live-p`.
#[test]
fn oracle_terminal_coding_system_string_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (terminal-coding-system "tty")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p \"tty\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fkeyboard_coding_system` (`src/coding.c:10757-10763`) likewise
/// resolves TERMINAL with `decode_live_terminal`.  The integer `0` is
/// not a live terminal.
#[test]
fn oracle_keyboard_coding_system_integer_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (keyboard-coding-system 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `set-keyboard-coding-system-internal` (`src/coding.c:10739-10744`)
/// resolves TERMINAL with `decode_live_terminal`.  The string `"tty"`
/// is not a live terminal.
#[test]
fn oracle_set_keyboard_coding_system_internal_string_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (set-keyboard-coding-system-internal 'utf-8 "tty")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument terminal-live-p \"tty\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_defined_p` (`src/xfns.c:5581-5587`) calls
/// `decode_window_system_frame`.  `check_window_system`
/// (`src/frame.c:133-140`) signals `"Window system frame should be used"`
/// on the batch tty frame.
#[test]
fn oracle_xw_color_defined_p_selected_frame_signals_on_tty_frame() {
    let form = r#"(condition-case err
    (xw-color-defined-p "red" (selected-frame))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_values` (`src/xfns.c:5597-5603`) likewise calls
/// `decode_window_system_frame` before looking up the color.
#[test]
fn oracle_xw_color_values_selected_frame_signals_on_tty_frame() {
    let form = r#"(condition-case err
    (xw-color-values "red" (selected-frame))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attributes` (`src/dired.c:1108`) formats the mode string
/// with `filemodestring`.  `ftypelet` (`lib/filemode.c:54-55`) marks a
/// character device with `c`, so `/dev/random` reports `crw-rw-rw-`.
#[test]
fn oracle_file_attribute_modes_dev_random_is_character_device() {
    if !std::path::Path::new("/dev/random").exists() {
        eprintln!("skipping /dev/random mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/random")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/menu-bar.el:1195-1197` binds `showhide-tool-bar-right` to
/// `menu-bar-showhide-tool-bar-menu-customize-enable-right`.
/// `Flookup_key` (`src/keymap.c:1291`) returns that command for the
/// full menu path.
#[test]
fn oracle_lookup_key_showhide_tool_bar_right_is_customize_enable_right() {
    let form = r#"(lookup-key (current-global-map)
                    [menu-bar options showhide showhide-tool-bar showhide-tool-bar-right])"#;
    let expect =
        expect_test::expect![[r#""OK menu-bar-showhide-tool-bar-menu-customize-enable-right""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fzlib_decompress_region` (`src/decompress.c:318-321`) reports
/// zero unused bytes when ALLOW-PARTIAL is non-nil and a three-byte zlib
/// prefix consumes the whole region without reaching `Z_STREAM_END`.
#[test]
fn oracle_zlib_decompress_region_three_byte_zlib_partial_returns_zero() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 120 156 1))
  (list (zlib-decompress-region (point-min) (point-max) t)
        (buffer-size)))"#;
    let expect = expect_test::expect![[r#""OK (0 0)""#]];
    assert_oracle_parity_expect(form, expect);
}
