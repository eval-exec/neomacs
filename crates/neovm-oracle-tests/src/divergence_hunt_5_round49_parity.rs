//! GNU Emacs 31.1 parity for runtime divergences, round 49.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fforward_word` (`src/syntax.c:1597-1598`) requires ARG to be a
/// fixnum.  `CHECK_FIXNUM` (`src/lisp.h:390`) signals `fixnump` for `t`.
#[test]
fn oracle_forward_word_t_signals_fixnump() {
    let form = r#"(condition-case err
    (forward-word t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finternal_make_lisp_face` (`src/xfaces.c:3042-3043`) accepts any
/// symbol FACE, including `t`.  It returns a face-attribute vector whose
/// first element is `face` and whose remaining slots are `unspecified`.
#[test]
fn oracle_internal_make_lisp_face_t_returns_unspecified_vector() {
    let form = r#"(condition-case err
    (internal-make-lisp-face t)
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK [face unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified]""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fclear_image_cache` (`src/image.c:2463-2466`) treats a non-frame
/// FILTER other than nil as a cache key.  `t` therefore walks window
/// frames through `clear_image_caches` (`src/image.c:2424-2433`) and
/// returns nil on this batch tty session.
#[test]
fn oracle_clear_image_cache_t_returns_nil() {
    let form = r#"(condition-case err
    (clear-image-cache t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fuser_full_name` (`src/editfns.c:1230-1245`) accepts a number or
/// a string UID.  Any other value, including `t`, signals
/// `"Invalid UID specification"`.
#[test]
fn oracle_user_full_name_t_signals_invalid_uid() {
    let form = r#"(condition-case err
    (user-full-name t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid UID specification\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_double_buffered_p` (`src/xfns.c:9383-9384`) decodes FRAME
/// with `decode_live_frame`.  The symbol `t` is not a live frame, so
/// GNU signals `frame-live-p`.
#[test]
fn oracle_x_double_buffered_p_t_signals_frame_live_p() {
    let form = r#"(condition-case err
    (x-double-buffered-p t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument frame-live-p t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_select_font` (`src/xfns.c:9742`) decodes FRAME with
/// `decode_window_system_frame`.  Batch `-Q` therefore signals
/// `"Window system frame should be used"`.
#[test]
fn oracle_x_select_font_signals_window_system_frame() {
    let form = r#"(condition-case err
    (x-select-font)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `play-sound` (`lisp/subr.el:4677-4679`) signals
/// `"This Emacs binary lacks sound support"` when
/// `play-sound-internal` is unbound.  The attested linux-gtk3 oracle
/// was configured `--with-sound=no`.
#[test]
fn oracle_play_sound_integer_reports_missing_sound_support() {
    let form = r#"(condition-case err
    (play-sound 1)
  (error err))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"This Emacs binary lacks sound support\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fx_begin_drag` (`src/xfns.c:7333`) decodes FRAME with
/// `decode_window_system_frame`.  With FRAME omitted, batch `-Q`
/// signals `"Window system frame should be used"`.
#[test]
fn oracle_x_begin_drag_t_requires_window_system_frame() {
    let form = r#"(condition-case err
    (x-begin-drag t)
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Window system frame should be used\")""#]];
    assert_oracle_parity_expect(form, expect);
}
