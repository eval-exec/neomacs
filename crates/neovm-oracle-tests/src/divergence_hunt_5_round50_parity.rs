//! GNU Emacs 31.1 parity for runtime divergences, round 50.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `kill-word` (`lisp/simple.el:8953-8957`) calls `forward-word`.
/// `Fforward_word` (`src/syntax.c:1597-1598`) requires a fixnum ARG, so
/// `t` signals `fixnump`.
#[test]
fn oracle_kill_word_t_signals_fixnump() {
    let form = r#"(condition-case err
    (kill-word t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcapitalize_word` (`src/casefiddle.c:696-708`) calls
/// `casify_word`, which checks ARG with `CHECK_FIXNUM`
/// (`src/casefiddle.c:661-663`).  `t` therefore signals `fixnump`.
#[test]
fn oracle_capitalize_word_t_signals_fixnump() {
    let form = r#"(condition-case err
    (capitalize-word t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `forward-word-strictly` (`lisp/subr.el:6582-6596`) calls
/// `forward-word`.  A non-fixnum ARG such as `t` signals `fixnump`.
#[test]
fn oracle_forward_word_strictly_t_signals_fixnump() {
    let form = r#"(condition-case err
    (forward-word-strictly t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fclear_image_cache` (`src/image.c:2463-2466`) treats a non-frame
/// FILTER other than nil as a cache key.  The string `"x"` therefore
/// walks window frames and returns nil on this batch tty session.
#[test]
fn oracle_clear_image_cache_string_returns_nil() {
    let form = r#"(condition-case err
    (clear-image-cache "x")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `play-sound-file` (`lisp/simple.el:9791-9802`) calls `play-sound`.
/// `play-sound` (`lisp/subr.el:4677-4679`) signals
/// `"This Emacs binary lacks sound support"` when
/// `play-sound-internal` is unbound.
#[test]
fn oracle_play_sound_file_integer_reports_missing_sound_support() {
    let form = r#"(condition-case err
    (play-sound-file 1)
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"This Emacs binary lacks sound support\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_get_unique_name` (`src/dbusbind.c:1304`) validates BUS
/// with `XD_DBUS_VALIDATE_BUS_ADDRESS`.  A symbol other than the known
/// bus keywords signals `dbus-error` `"Wrong bus name"` and includes
/// that symbol (`src/dbusbind.c:305-311`).
#[test]
fn oracle_dbus_get_unique_name_t_signals_wrong_bus_name() {
    let form = r#"(condition-case err
    (dbus-get-unique-name t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"Wrong bus name\" t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_mouse_position` (`src/frame.c:3422-3424`) requires FRAME to
/// be a live frame.  `CHECK_LIVE_FRAME` signals `frame-live-p` for nil.
#[test]
fn oracle_set_mouse_position_nil_signals_frame_live_p() {
    let form = r#"(condition-case err
    (set-mouse-position nil 0 0)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fupcase_word` (`src/casefiddle.c:671-681`) calls `casify_word`,
/// which checks ARG with `CHECK_FIXNUM` (`src/casefiddle.c:661-663`).
/// `t` therefore signals `fixnump`.
#[test]
fn oracle_upcase_word_t_signals_fixnump() {
    let form = r#"(condition-case err
    (upcase-word t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump t)""#]];
    assert_oracle_parity_expect(form, expect);
}
