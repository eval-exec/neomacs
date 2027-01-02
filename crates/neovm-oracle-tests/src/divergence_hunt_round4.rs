//! GNU Emacs 31.1 parity for Round 4 runtime behavioral divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// An X build provides the `x` feature (`src/xfns.c:10497-10498`).
#[test]
fn oracle_featurep_x_on_x_build() {
    let form = r#"(featurep 'x)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A GTK build provides the `gtk` feature (`src/xfns.c:10538-10540`).
#[test]
fn oracle_featurep_gtk_on_gtk_build() {
    let form = r#"(featurep 'gtk)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A Cairo build provides the `cairo` feature (`src/xfns.c:10552-10553`).
#[test]
fn oracle_featurep_cairo_on_cairo_build() {
    let form = r#"(featurep 'cairo)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// A GTK window-system build provides `move-toolbar` (`src/frame.c:7889-7891`).
#[test]
fn oracle_featurep_move_toolbar_on_gtk_build() {
    let form = r#"(featurep 'move-toolbar)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1377-1380` defines `x-gtk-stock-map`, whose
/// first entry maps `etc/images/new` to the GTK stock names.
#[test]
fn oracle_x_gtk_stock_map_first_entry() {
    let form = r#"(car x-gtk-stock-map)"#;
    let expect =
        expect_test::expect![[r#""OK (\"etc/images/new\" \"document-new\" \"gtk-new\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1506` creates `x-gtk-stock-cache` with
/// `:weakness t`, so `hash-table-weakness` returns `key-and-value`.
#[test]
fn oracle_x_gtk_stock_cache_weakness_is_key_and_value() {
    let form = r#"(hash-table-weakness x-gtk-stock-cache)"#;
    let expect = expect_test::expect![[r#""OK key-and-value""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:81` loads `x-dnd`, and
/// `lisp/x-dnd.el:39` sets `x-dnd-test-function` to
/// `x-dnd-default-test-function`.
#[test]
fn oracle_x_dnd_test_function_is_default() {
    let form = r#"x-dnd-test-function"#;
    let expect = expect_test::expect![[r#""OK x-dnd-default-test-function""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1374` adds `x-dnd-init-frame` to
/// `after-make-frame-functions`.
#[test]
fn oracle_after_make_frame_functions_includes_x_dnd_init_frame() {
    let form = r#"(and (memq 'x-dnd-init-frame after-make-frame-functions) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
