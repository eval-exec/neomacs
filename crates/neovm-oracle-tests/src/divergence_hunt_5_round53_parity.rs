//! GNU Emacs 31.1 parity for runtime divergences, round 53.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fx_menu_bar_open_internal` (`src/xmenu.c:579-592`) decodes FRAME
/// with `decode_window_system_frame`.  Batch `-Q` therefore signals
/// `"Window system frame should be used"`.
#[test]
fn oracle_x_menu_bar_open_internal_requires_window_system_frame() {
    let form = r#"(condition-case err
    (x-menu-bar-open-internal)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fscroll_up` (`src/window.c:7026-7036`) calls `scroll_command`,
/// which on a tty frame uses `window_scroll_line_based`.  After a
/// 0-line motion the resulting position is not before ZV, so GNU
/// signals `end-of-buffer` (`src/window.c:6862-6956`).
#[test]
fn oracle_scroll_up_zero_signals_end_of_buffer() {
    let form = r#"(condition-case err
    (scroll-up 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (end-of-buffer)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fscroll_down` (`src/window.c:7039-7049`) calls `scroll_command`
/// with the opposite direction.  On the empty `*scratch*` buffer that
/// 0-line path still signals `end-of-buffer`
/// (`src/window.c:6862-6956`).
#[test]
fn oracle_scroll_down_zero_signals_end_of_buffer() {
    let form = r#"(condition-case err
    (scroll-down 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (end-of-buffer)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fbidi_find_overridden_directionality` (`src/xdisp.c:27073-27074`)
/// validates the buffer region with `validate_region`.  FROM 1 and TO 2
/// are outside the empty `*scratch*` buffer, so GNU signals
/// `args-out-of-range`.
#[test]
fn oracle_bidi_find_overridden_directionality_invalid_region() {
    let form = r#"(condition-case err
    (bidi-find-overridden-directionality 1 2 nil)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (args-out-of-range #<buffer *scratch*> 1 2)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_create_frame` (`src/xfns.c:4916-4954`) copies PARMS and then
/// needs an X display.  Batch `-Q` therefore signals
/// `"X windows are not in use or not initialized"`.
#[test]
fn oracle_x_create_frame_alist_signals_x_windows_not_in_use() {
    let form = r#"(condition-case err
    (x-create-frame '((name . "hunt53")))
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmake_terminal_frame` (`src/frame.c:1796-1811`) calls `init_tty`.
/// Batch `-Q` has no terminal type, so `init_tty` reports
/// `"Unknown terminal type"` (`src/term.c:4399-4402`).
#[test]
fn oracle_make_terminal_frame_unknown_terminal_type() {
    let form = r#"(condition-case err
    (make-terminal-frame '((tty . "/dev/tty") (name . "hunt53")))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Unknown terminal type\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `add_text_properties_1` (`src/textprop.c:1192-1194`) validates
/// PROPERTIES first and returns nil when that plist is nil, without
/// checking START or END.  `(add-text-properties t t nil)` therefore
/// returns nil.
#[test]
fn oracle_add_text_properties_nil_plist_returns_nil() {
    let form = r#"(condition-case err
    (add-text-properties t t nil)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finnermost_minibuffer_p` (`src/minibuf.c:424-435`) compares
/// BUFFER with the innermost minibuffer by identity.  A non-buffer
/// such as `t` is not that minibuffer, so GNU returns nil.
#[test]
fn oracle_innermost_minibuffer_p_t_returns_nil() {
    let form = r#"(condition-case err
    (innermost-minibuffer-p t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
