//! GNU Emacs 31.1 parity for valid-input divergences, round 10.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `cl-type-of` (`src/data.c:243-246`) reports a subr whose
/// `max_args` is `UNEVALLED` as `special-form`.  `if` is such a special
/// form.
#[test]
fn oracle_if_cl_type_of_is_special_form() {
    let form = r#"(cl-type-of (symbol-function 'if))"#;
    let expect = expect_test::expect![[r#""OK special-form""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsqlite_version` (`src/sqlite.c:846-853`) returns
/// `sqlite3_libversion`.  On this attested linux-gtk3 host that string
/// is `"3.45.1"`.
#[test]
fn oracle_sqlite_version_is_host_libsqlite() {
    let form = r#"(sqlite-version)"#;
    let expect = expect_test::expect![[r#""OK \"3.45.1\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_xfns` (`src/xfns.c:10552-10563`) binds
/// `cairo-version-string` on a Cairo build.  On this attested
/// linux-gtk3 host that string is `"1.18.0"`.
#[test]
fn oracle_cairo_version_string_is_host_cairo() {
    let form = r#"(and (boundp 'cairo-version-string) cairo-version-string)"#;
    let expect = expect_test::expect![[r#""OK \"1.18.0\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syms_of_xfns` (`src/xfns.c:10542-10548`) binds
/// `gtk-version-string` on a GTK build.  On this attested linux-gtk3
/// host that string is `"3.24.41"`.
#[test]
fn oracle_gtk_version_string_is_host_gtk() {
    let form = r#"(and (boundp 'gtk-version-string) gtk-version-string)"#;
    let expect = expect_test::expect![[r#""OK \"3.24.41\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Emacs 31.1 does not bind `neovm--obarray-object`.  The name is
/// built with `concat` so the reader cannot intern it first.
#[test]
fn oracle_neovm_obarray_object_is_not_bound() {
    let form = r#"(let ((s (intern-soft (concat "neovm--obarray-" "object"))))
  (and s (boundp s)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
