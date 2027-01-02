//! GNU Emacs 31.1 parity for Round 3 runtime behavioral divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU binds `iconify-frame` in `special-event-map` to `ignore`
/// (`src/keyboard.c:14562-14563`).
#[test]
fn oracle_special_event_map_binds_iconify_frame_to_ignore() {
    let form = r#"(lookup-key special-event-map [iconify-frame])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU binds `make-frame-visible` in `special-event-map` to `ignore`
/// (`src/keyboard.c:14564-14565`).
#[test]
fn oracle_special_event_map_binds_make_frame_visible_to_ignore() {
    let form = r#"(lookup-key special-event-map [make-frame-visible])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1570` binds `[preedit-text]` in
/// `special-event-map` to `x-preedit-text`.
#[test]
fn oracle_special_event_map_binds_preedit_text() {
    let form = r#"(lookup-key special-event-map [preedit-text])"#;
    let expect = expect_test::expect![[r#""OK x-preedit-text""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU binds `save-session` in `special-event-map` to
/// `handle-save-session` (`src/keyboard.c:14572-14573`).
#[test]
fn oracle_special_event_map_binds_save_session() {
    let form = r#"(lookup-key special-event-map [save-session])"#;
    let expect = expect_test::expect![[r#""OK handle-save-session""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1473` defines `icon-map-list` as a list of
/// icon-name maps.
#[test]
fn oracle_icon_map_list_is_a_list() {
    let form = r#"(and (boundp 'icon-map-list) (listp icon-map-list))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1506` defines `x-gtk-stock-cache` as a hash
/// table used by icon lookup.
#[test]
fn oracle_x_gtk_stock_cache_is_a_hash_table() {
    let form = r#"(and (boundp 'x-gtk-stock-cache) (hash-table-p x-gtk-stock-cache))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// An XInput2 build provides the `xinput2` feature
/// (`src/xfns.c:10517-10520`).
#[test]
fn oracle_featurep_xinput2_on_xinput2_build() {
    let form = r#"(featurep 'xinput2)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU provides `font-render-setting` when X settings are available
/// (`src/xsettings.c:1389-1407`).
#[test]
fn oracle_featurep_font_render_setting_on_x_build() {
    let form = r#"(featurep 'font-render-setting)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
