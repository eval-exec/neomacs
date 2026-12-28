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

/// GNU `print_object` (`src/print.c:2110-2123`) prints a SQLite
/// database as `#<sqlite db=%p name=NAME>`.  `Fsqlite_open`
/// (`src/sqlite.c:280-314`) names an omitted FILE `:memory:%d`.
#[test]
fn oracle_sqlite_open_prints_memory_name() {
    let form = r#"(and (string-match-p "name=:memory:" (prin1-to-string (sqlite-open))) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:1969-1979`) prints a named thread
/// with that name rather than a pointer or serial number.
#[test]
fn oracle_named_thread_prints_its_name() {
    let form = r#"(prin1-to-string (make-thread (lambda () nil) "oracle-thread"))"#;
    let expect = expect_test::expect![[r##""OK \"#<thread oracle-thread>\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:1982-1992`) prints a named mutex
/// with that name rather than a pointer or serial number.
#[test]
fn oracle_named_mutex_prints_its_name() {
    let form = r#"(prin1-to-string (make-mutex "oracle-mutex"))"#;
    let expect = expect_test::expect![[r##""OK \"#<mutex oracle-mutex>\"""##]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:1995-2005`) prints a named
/// condition variable with that name rather than a pointer or serial
/// number.
#[test]
fn oracle_named_condvar_prints_its_name() {
    let form = r#"(prin1-to-string (make-condition-variable (make-mutex) "oracle-cv"))"#;
    let expect = expect_test::expect![[r##""OK \"#<condvar oracle-cv>\"""##]];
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
