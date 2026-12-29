//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fset_char_table_extra_slot` (`src/chartab.c:567-568`) checks
/// CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_FIXNUM`.
#[test]
fn oracle_set_char_table_extra_slot_nil_signals_char_table_p() {
    let form = r#"(condition-case err (set-char-table-extra-slot nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_values` (`src/xfns.c:5603-5605`) calls
/// `decode_window_system_frame` before `CHECK_STRING`.  On a tty
/// frame, `check_window_system` (`src/frame.c:140-141`) signals
/// `Window system frame should be used`.
#[test]
fn oracle_xw_color_values_nil_signals_window_system_frame() {
    let form = r#"(condition-case err (xw-color-values nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_message_internal` (`src/dbusbind.c:1373`) checks the
/// message type with `CHECK_FIXNAT`.  `CHECK_FIXNAT` (`src/lisp.h:3364-3366`)
/// signals `wholenump`.
#[test]
fn oracle_dbus_message_internal_nil_signals_wholenump() {
    let form = r#"(condition-case err (dbus-message-internal nil nil nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument wholenump nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsignal_process` (`src/process.c:7417-7418`) runs
/// `signal-process-functions`, whose default last element is
/// `internal-default-signal-process`.  That function resolves a nil
/// PROCESS with `get_process` (`src/process.c:1039-1051`), which treats
/// nil as the current buffer and signals when that buffer has no
/// process.
#[test]
fn oracle_signal_process_nil_reports_scratch_has_no_process() {
    let form = r#"(condition-case err (signal-process nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Buffer *scratch* has no process\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_jch_to_xyz` (`src/lcms.c:376-377`) rejects a non-list
/// COLOR.  `signal_error` (`src/eval.c:2107-2110`) treats nil as a
/// proper list, so the attested oracle printed `(error "Invalid color")`.
#[test]
fn oracle_lcms_jch_to_xyz_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-jch->xyz nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_jch_to_jab` (`src/lcms.c:416-417`) likewise rejects a
/// non-list COLOR and prints `(error "Invalid color")`.
#[test]
fn oracle_lcms_jch_to_jab_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-jch->jab nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_display_color_p` (`src/xfns.c:5617`) calls
/// `check_x_display_info`.  A nil TERMINAL on a tty frame with no X
/// display signals `X windows are not in use or not initialized`
/// (`src/xfns.c:176-185`).
#[test]
fn oracle_xw_display_color_p_nil_signals_x_windows_not_in_use() {
    let form = r#"(condition-case err (xw-display-color-p nil) (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_mouse_pixel_position` (`src/frame.c:3469-3471`) checks
/// FRAME with `CHECK_LIVE_FRAME` before it inspects X and Y.  `nil` is
/// not a live frame, so the attested oracle signals `frame-live-p`.
#[test]
fn oracle_set_mouse_pixel_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err (set-mouse-pixel-position nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
