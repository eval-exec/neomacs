//! GNU Emacs 31.1 parity for valid-input divergences, round 5.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `lisp/cus-start.el:201` records `charset-map-path` as a
/// customizable installation variable.  After dump, the
/// `standard-value` property holds the dumped directory list.
#[test]
fn oracle_charset_map_path_standard_value_is_a_directory_list() {
    let form = r#"(consp (car (get 'charset-map-path 'standard-value)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `init_callproc` (`src/callproc.c:2038-2043`) sets
/// `shell-file-name` from `SHELL`, or to `/bin/sh` when `SHELL` is
/// unset.  The dumped `standard-value` matches that live value.
#[test]
fn oracle_shell_file_name_standard_value_matches_live_value() {
    let form = r#"(equal (get 'shell-file-name 'standard-value) (list shell-file-name))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/undo.c:459-474` initializes `undo-outer-limit` to
/// 24000000.  The dumped `standard-value` keeps that integer.
#[test]
fn oracle_undo_outer_limit_standard_value_is_24000000() {
    let form = r#"(get 'undo-outer-limit 'standard-value)"#;
    let expect = expect_test::expect![[r#""OK (24000000)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_frame` (`src/frame.c:7387-7392`) stores each frame
/// parameter's table index on the `x-frame-parameter` property.
/// `alpha` is index 36 in `frame_parms`.
#[test]
fn oracle_alpha_x_frame_parameter_index_is_36() {
    let form = r#"(get 'alpha 'x-frame-parameter)"#;
    let expect = expect_test::expect![[r#""OK 36""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_xterm` (`src/xterm.c:32721-32725`) stores the Alt
/// modifier bit on `alt`'s `modifier-value` property.
#[test]
fn oracle_alt_modifier_value_is_alt_modifier() {
    let form = r#"(get 'alt 'modifier-value)"#;
    let expect = expect_test::expect![[r#""OK 4194304""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4127`) stores the empty string as
/// `user-error`'s `error-message`.
#[test]
fn oracle_user_error_error_message_is_empty() {
    let form = r#"(get 'user-error 'error-message)"#;
    let expect = expect_test::expect![[r#""OK \"\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4192-4193`) records
/// `excessive-variable-binding` as a `recursion-error`.
#[test]
fn oracle_excessive_variable_binding_error_conditions() {
    let form = r#"(get 'excessive-variable-binding 'error-conditions)"#;
    let expect =
        expect_test::expect![[r#""OK (excessive-variable-binding recursion-error error)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU redisplay (`src/xdisp.c:17162-17166`) stores `t` on
/// `overlay-arrow-position`'s `last-arrow-string` property when the
/// arrow is not currently displayed.
#[test]
fn oracle_overlay_arrow_position_last_arrow_string_is_t() {
    let form = r#"(get 'overlay-arrow-position 'last-arrow-string)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
