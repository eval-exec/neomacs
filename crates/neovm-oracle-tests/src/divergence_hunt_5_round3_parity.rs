//! GNU Emacs 31.1 parity for valid-input divergences, round 3.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `lisp/ldefs-boot.el:35021` registers the `touch-screen-`
/// definition prefix for `touch-screen.el`.
#[test]
fn oracle_definition_prefixes_include_touch_screen() {
    let form = r#"(and (gethash "touch-screen-" definition-prefixes) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` records the `mouse` group's
/// `custom-loads` without `mwheel`.
#[test]
fn oracle_mouse_custom_loads_omit_mwheel() {
    let form = r#"(progn (load "cus-load") (and (member 'mwheel (get 'mouse 'custom-loads)) t))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` does not record a `touch-screen`
/// custom group.
#[test]
fn oracle_touch_screen_custom_loads_are_nil() {
    let form = r#"(progn (load "cus-load") (get 'touch-screen 'custom-loads))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` records the `convenience` group's
/// `custom-loads` without `files`.
#[test]
fn oracle_convenience_custom_loads_omit_files() {
    let form =
        r#"(progn (load "cus-load") (and (member 'files (get 'convenience 'custom-loads)) t))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` does not record a `tool-bar` custom
/// group.
#[test]
fn oracle_tool_bar_custom_loads_are_nil() {
    let form = r#"(progn (load "cus-load") (get 'tool-bar 'custom-loads))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` does not record a `fringe` custom
/// group.
#[test]
fn oracle_fringe_custom_loads_are_nil() {
    let form = r#"(progn (load "cus-load") (get 'fringe 'custom-loads))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` does not record a `tab-bar` custom
/// group.
#[test]
fn oracle_tab_bar_custom_loads_are_nil() {
    let form = r#"(progn (load "cus-load") (get 'tab-bar 'custom-loads))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The attested GNU `cus-load.el` does not record a `dnd` custom group.
#[test]
fn oracle_dnd_custom_loads_are_nil() {
    let form = r#"(progn (load "cus-load") (get 'dnd 'custom-loads))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
