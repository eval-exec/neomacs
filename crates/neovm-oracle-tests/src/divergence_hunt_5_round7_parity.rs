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
/// `src/font.h:444`), so `vectorp` is nil (`src/data.c:396-403`).
#[test]
fn oracle_font_spec_is_not_vectorp() {
    let form = r#"(vectorp (font-spec))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffont_put` (`src/font.c:4358-4391`) stores the validated property
/// and returns the original VAL.  A `:family` string is therefore returned
/// as that string.
#[test]
fn oracle_font_put_family_returns_the_string() {
    let form = r#"(font-put (font-spec) :family "Mono")"#;
    let expect = expect_test::expect![[r#""OK \"Mono\"""#]];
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

/// GNU `x-begin-drag` (`src/xfns.c:7270-7334`) calls
/// `decode_window_system_frame` on FRAME, which defaults to the selected
/// frame.  Batch `-Q` therefore signals
/// `"Window system frame should be used"` (`src/frame.c:123-141`).
#[test]
fn oracle_x_begin_drag_requires_window_system_frame() {
    let form = r#"(condition-case err (x-begin-drag nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}
