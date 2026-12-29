//! GNU Emacs 31.1 parity for runtime divergences, round 52.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fframe_parameters` (`src/frame.c:4083-4153`) reports the live
/// tty frame alist.  That alist does not include `icon-name`.
#[test]
fn oracle_frame_parameters_omit_icon_name() {
    let form = r#"(condition-case err
    (assq 'icon-name (frame-parameters))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4083-4153`) reports the live
/// tty frame alist.  That alist does not include `title`.
#[test]
fn oracle_frame_parameters_omit_title() {
    let form = r#"(condition-case err
    (assq 'title (frame-parameters))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_get_page_setup` (`src/xfns.c:9974-10000`) returns the current
/// GTK page-setup alist, including `orientation` `portrait`.
#[test]
fn oracle_x_get_page_setup_returns_portrait_alist() {
    let form = r#"(condition-case err
    (x-get-page-setup)
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK ((orientation . portrait) (width . 575.9999826986959) (height . 733.6799826986959) (left-margin . 18.0) (right-margin . 18.0) (top-margin . 18.0) (bottom-margin . 40.32000000000001))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_fontset_font` (`src/fontset.c:1583-1586`) rejects a single
/// ASCII character with `"Can't set a font for partial ASCII range"`.
/// The printed error uses the default curved apostrophe.
#[test]
fn oracle_set_fontset_font_ascii_signals_partial_range() {
    let form = r#"(condition-case err
    (set-fontset-font t ?A "Monospace")
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Can’t set a font for partial ASCII range\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdowncase_word` (`src/casefiddle.c:684-693`) calls `casify_word`,
/// which checks ARG with `CHECK_FIXNUM` (`src/casefiddle.c:661-663`).
/// `t` therefore signals `fixnump`.
#[test]
fn oracle_downcase_word_t_signals_fixnump() {
    let form = r#"(condition-case err
    (downcase-word t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__init_bus` (`src/dbusbind.c:1206-1211`) validates BUS with
/// `XD_DBUS_VALIDATE_BUS_ADDRESS`.  `:session` with no session address
/// signals `dbus-error` `"No connection to bus"` and includes `:session`
/// (`src/dbusbind.c:313-315`).
#[test]
fn oracle_dbus_init_bus_session_error_includes_bus() {
    let form = r#"(condition-case err
    (dbus--init-bus :session)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"No connection to bus\" :session)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funencodable_char_position` (`src/coding.c:9245-9253`) validates
/// the buffer region first.  An empty ASCII region returns nil before
/// COUNT is checked, even when COUNT is the string `"abc"`.
#[test]
fn oracle_unencodable_char_position_empty_region_returns_nil() {
    let form = r#"(condition-case err
    (unencodable-char-position 1 1 'ascii "abc")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `play-sound` (`lisp/subr.el:4677-4679`) signals
/// `"This Emacs binary lacks sound support"` when
/// `play-sound-internal` is unbound.
#[test]
fn oracle_play_sound_file_spec_reports_missing_sound_support() {
    let form = r#"(condition-case err
    (play-sound '(sound :file "/dev/null"))
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"This Emacs binary lacks sound support\")""#]];
    assert_oracle_parity_expect(form, expect);
}
