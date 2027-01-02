//! GNU Emacs 31.1 parity for Round 1 valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `xfns.c` binds `cairo-version-string` when Cairo is enabled
/// (`src/xfns.c:10552-10563`).
#[test]
fn oracle_cairo_version_string_is_bound_and_a_string() {
    let form = r#"(list (boundp 'cairo-version-string)
      (and (boundp 'cairo-version-string)
           (stringp cairo-version-string)))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xfns.c` binds `gtk-version-string` in a GTK build
/// (`src/xfns.c:10542-10548`).
#[test]
fn oracle_gtk_version_string_is_bound_and_a_string() {
    let form = r#"(list (boundp 'gtk-version-string)
      (and (boundp 'gtk-version-string)
           (stringp gtk-version-string)))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libgnutls-version` is the compiled GnuTLS version, or -1
/// without GnuTLS (`src/gnutls.c:3021-3033`).  The linux-gtk3 oracle
/// is built with GnuTLS, so the value is a positive integer.
#[test]
fn oracle_libgnutls_version_is_positive_when_gnutls_is_linked() {
    let form = r#"(list (integerp libgnutls-version)
      (> libgnutls-version 0))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1347` adds the X display-name pattern to
/// `display-format-alist`.
#[test]
fn oracle_display_format_alist_includes_x_display_pattern() {
    let form = r#"display-format-alist"#;
    let expect =
        expect_test::expect![[r#""OK ((\"\\\\`.*:[0-9]+\\\\(\\\\.[0-9]+\\\\)?\\\\'\" . x))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xterm.c` initializes `x-keysym-table` as a populated hash
/// table (`src/xterm.c:32796-32798`).
#[test]
fn oracle_x_keysym_table_is_a_nonempty_hash_table() {
    let form = r#"(and (boundp 'x-keysym-table)
      (> (hash-table-count x-keysym-table) 0))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `keyboard.c` binds `sleep-event` in `special-event-map` to
/// `ignore` (`src/keyboard.c:14607-14608`).
#[test]
fn oracle_special_event_map_binds_sleep_event_to_ignore() {
    let form = r#"(lookup-key special-event-map [sleep-event])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/term/x-win.el:1375` binds `drag-n-drop` in
/// `special-event-map` to `x-dnd-handle-drag-n-drop-event`.
#[test]
fn oracle_special_event_map_binds_drag_n_drop() {
    let form = r#"(lookup-key special-event-map [drag-n-drop])"#;
    let expect = expect_test::expect![[r#""OK x-dnd-handle-drag-n-drop-event""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-macs` returns the library MAC list
/// (`src/gnutls.c:2697-2708`).  The attested linux-gtk3 oracle
/// includes `OMAC-MAGMA` and more than the five SHA algorithms.
#[test]
fn oracle_gnutls_macs_includes_library_omac_magma() {
    let form = r#"(list (> (length (gnutls-macs)) 5)
      (and (assq 'OMAC-MAGMA (gnutls-macs)) t))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
