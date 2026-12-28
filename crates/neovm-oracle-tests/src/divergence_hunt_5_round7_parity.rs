//! GNU Emacs 31.1 parity for valid-input divergences, round 7.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `print_object` (`src/print.c:1936-1957`) prints a font-spec as
/// `#<font-spec ...>`.  `font_make_spec` (`src/font.c:160-168`) allocates
/// a `PVEC_FONT` pseudovector of length `FONT_SPEC_MAX`.
#[test]
fn oracle_font_spec_prints_as_pseudovector() {
    let form = r#"(prin1-to-string (font-spec))"#;
    let expect = expect_test::expect![[
        r##""OK \"#<font-spec nil nil nil nil nil nil nil nil nil nil nil nil nil>\"""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU font-specs are `PVEC_FONT` objects (`src/font.c:160-168`,
/// `src/font.h:444`), so `vectorp` is nil.
#[test]
fn oracle_font_spec_is_not_vectorp() {
    let form = r#"(vectorp (font-spec))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `tty--output-buffer-size` (`src/term.c:2624-2637`) calls
/// `decode_tty_terminal` (`src/terminal.c:251-255`) and signals
/// `"Not a tty terminal"` when the selected frame's terminal is not a
/// termcap device.  Batch `-Q` uses the initial terminal.
#[test]
fn oracle_tty_output_buffer_size_errors_on_batch_terminal() {
    let form = r#"(condition-case err (tty--output-buffer-size) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Not a tty terminal\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xw-color-defined-p` (`src/xfns.c:5581-5594`) calls
/// `decode_window_system_frame`.  On a batch TTY frame that signals
/// `"Window system frame should be used"` (`src/frame.c:123-141`).
#[test]
fn oracle_xw_color_defined_p_requires_window_system_frame() {
    let form = r#"(condition-case err (xw-color-defined-p "red") (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xw-color-values` (`src/xfns.c:5597-5610`) uses the same
/// `decode_window_system_frame` check as `xw-color-defined-p`.
#[test]
fn oracle_xw_color_values_requires_window_system_frame() {
    let form = r#"(condition-case err (xw-color-values "red") (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xw-display-color-p` (`src/xfns.c:5613-5617`) calls
/// `check_x_display_info`.  With no X connection that signals
/// `"X windows are not in use or not initialized"` (`src/xfns.c:176-185`).
#[test]
fn oracle_xw_display_color_p_requires_x_display() {
    let form = r#"(condition-case err (xw-display-color-p) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `x-begin-drag` (`src/xfns.c:7270-7334`) calls
/// `decode_window_system_frame` on FRAME, which defaults to the selected
/// frame.  Batch `-Q` therefore signals
/// `"Window system frame should be used"`.
#[test]
fn oracle_x_begin_drag_requires_window_system_frame() {
    let form = r#"(condition-case err (x-begin-drag nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}
