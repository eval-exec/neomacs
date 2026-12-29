//! GNU Emacs 31.1 parity for runtime divergences, round 51.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fset_mouse_pixel_position` (`src/frame.c:3457-3469`) requires
/// FRAME to be a live frame.  `CHECK_LIVE_FRAME` signals `frame-live-p`
/// for nil.
#[test]
fn oracle_set_mouse_pixel_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err
    (set-mouse-pixel-position nil 0 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__init_bus` (`src/dbusbind.c:1206-1211`) validates BUS with
/// `XD_DBUS_VALIDATE_BUS_ADDRESS`.  A symbol other than the known bus
/// keywords signals `dbus-error` `"Wrong bus name"` and includes that
/// symbol (`src/dbusbind.c:305-311`).
#[test]
fn oracle_dbus_init_bus_t_signals_wrong_bus_name() {
    let form = r#"(condition-case err
    (dbus--init-bus t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"Wrong bus name\" t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__init_bus` (`src/dbusbind.c:1288-1292`) returns the D-Bus
/// connection reference counter.  On this linux-gtk3 batch session the
/// system bus counter is 2.
#[test]
fn oracle_dbus_init_bus_system_returns_two() {
    let form = r#"(condition-case err
    (dbus--init-bus :system)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funencodable_char_position` (`src/coding.c:9245-9249`) validates
/// the buffer region before it inspects COUNT.  START 0 is outside the
/// current buffer, so GNU signals `args-out-of-range`.
#[test]
fn oracle_unencodable_char_position_zero_signals_args_out_of_range() {
    let form = r#"(condition-case err
    (unencodable-char-position 0 3 'ascii "abc")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (args-out-of-range #<buffer *scratch*> 0 3)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `check_x_display_info` (`src/xfns.c:176-185`) errors when the
/// selected frame is not an X frame and no X display is open.  Batch
/// `-Q` therefore signals `"X windows are not in use or not initialized"`.
#[test]
fn oracle_x_create_frame_nil_signals_x_windows_not_in_use() {
    let form = r#"(condition-case err
    (x-create-frame nil)
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"X windows are not in use or not initialized\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_frame_restack` (`src/xfns.c:7195-7196`) decodes both frames
/// with `decode_live_frame`.  The symbol `t` is not a live frame, so
/// GNU signals `frame-live-p`.
#[test]
fn oracle_x_frame_restack_t_signals_frame_live_p() {
    let form = r#"(condition-case err
    (x-frame-restack t t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4151`) always stores
/// `unsplittable` from `FRAME_NO_SPLIT_P`.  A batch tty frame therefore
/// includes `(unsplittable)`.
#[test]
fn oracle_frame_parameters_include_unsplittable() {
    let form = r#"(condition-case err
    (assq 'unsplittable (frame-parameters))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (unsplittable)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_print_frames_dialog` (`src/xfns.c:10014-10020`) wraps a
/// non-cons FRAMES argument and then calls `decode_window_system_frame`.
/// Batch `-Q` therefore signals `"Window system frame should be used"`.
#[test]
fn oracle_x_print_frames_dialog_requires_window_system_frame() {
    let form = r#"(condition-case err
    (x-print-frames-dialog)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}
