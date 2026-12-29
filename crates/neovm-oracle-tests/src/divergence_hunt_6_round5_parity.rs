//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fchar_table_extra_slot` (`src/chartab.c:552-553`) checks
/// CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_FIXNUM`.
#[test]
fn oracle_char_table_extra_slot_nil_signals_char_table_p() {
    let form = r#"(condition-case err (char-table-extra-slot nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fwindow_at` (`src/window.c:1759-1762`) decodes FRAME, then
/// checks X with `CHECK_INTEGER`.  A nil X therefore signals
/// `integerp`.
#[test]
fn oracle_window_at_nil_signals_integerp() {
    let form = r#"(condition-case err (window-at nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument integerp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_window_start` (`src/window.c:1962-1974`) stores POS with
/// `set_marker_restricted`.  `set_marker_internal`
/// (`src/marker.c:521-524`) treats a nil POSITION as unchaining the
/// marker, and the function returns POS.
#[test]
fn oracle_set_window_start_nil_returns_nil() {
    let form = r#"(condition-case err (set-window-start nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_mouse_position` (`src/frame.c:3424-3426`) checks FRAME
/// with `CHECK_LIVE_FRAME` before it inspects X and Y.  `nil` is not
/// a live frame, so the attested oracle signals `frame-live-p`.
#[test]
fn oracle_set_mouse_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err (set-mouse-position nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fxw_color_defined_p` (`src/xfns.c:5587-5589`) calls
/// `decode_window_system_frame` before `CHECK_STRING`.  On a tty
/// frame, `check_window_system` (`src/frame.c:140-141`) signals
/// `Window system frame should be used`.
#[test]
fn oracle_xw_color_defined_p_nil_signals_window_system_frame() {
    let form = r#"(condition-case err (xw-color-defined-p nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgnutls_hash_mac` (`src/gnutls.c:2784-2787`) wraps a
/// non-buffer, non-string INPUT as a list and then `CHECK_CONS`.
/// `nil` therefore signals `consp` before the MAC method is resolved.
#[test]
fn oracle_gnutls_hash_mac_nil_signals_consp() {
    let form = r#"(condition-case err (gnutls-hash-mac nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_get_unique_name` (`src/dbusbind.c:1304`) validates BUS
/// with `XD_DBUS_VALIDATE_BUS_ADDRESS`.  A non-string BUS is checked
/// with `CHECK_SYMBOL` (`src/dbusbind.c:307-311`).  `nil` is a symbol
/// that is not a known bus keyword, so the attested oracle signals
/// `dbus-error` `"Wrong bus name"`.
#[test]
fn oracle_dbus_get_unique_name_nil_signals_wrong_bus_name() {
    let form = r#"(condition-case err (dbus-get-unique-name nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"Wrong bus name\" nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_xyz_to_jch` (`src/lcms.c:339-340`) rejects a non-list
/// COLOR.  `signal_error` (`src/eval.c:2107-2110`) treats nil as a
/// proper list, so the attested oracle printed `(error "Invalid color")`.
#[test]
fn oracle_lcms_xyz_to_jch_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-xyz->jch nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}
