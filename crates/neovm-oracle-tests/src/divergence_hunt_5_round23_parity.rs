//! GNU Emacs 31.1 parity for valid-input divergences, round 23.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fparse_partial_sexp` (`src/syntax.c:3619`) initializes OLDSTATE
/// through `internalize_parse_state`, which calls `Fcar` (`src/syntax.c:3515`).
/// A non-list OLDSTATE therefore signals `wrong-type-argument`.
#[test]
fn oracle_parse_partial_sexp_oldstate_zero_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil 0))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp 0)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `internalize_parse_state` (`src/syntax.c:3513-3515`) treats any
/// non-nil OLDSTATE as a list and reads its car.
#[test]
fn oracle_parse_partial_sexp_oldstate_t_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil t))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcar` (`src/data.c:659-667`) signals when OLDSTATE is a string.
#[test]
fn oracle_parse_partial_sexp_oldstate_string_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil "x"))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp \"x\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcar` (`src/data.c:659-667`) signals when OLDSTATE is a vector.
#[test]
fn oracle_parse_partial_sexp_oldstate_vector_signals_listp() {
    let form = r#"(condition-case err
    (with-temp-buffer
      (insert "(a)")
      (parse-partial-sexp 1 4 nil nil []))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument listp [])""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsxhash_equal` (`src/fns.c:5631-5639`) hashes OBJ with `sxhash`.
/// On this attested linux-gtk3 dump, `(sxhash-equal t)` is 15.
#[test]
fn oracle_sxhash_equal_of_t_is_15() {
    let form = r#"(sxhash-equal t)"#;
    let expect = expect_test::expect![[r#""OK 15""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU stores the standard case table in the C variable
/// `Vstandard_case_table` (`src/casetab.c:72`).  It does not bind a Lisp
/// symbol named `neovm--standard-case-table-object`.
#[test]
fn oracle_neovm_standard_case_table_object_is_unbound() {
    let form = r#"(boundp 'neovm--standard-case-table-object)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:304-308` loads `x-dnd` on an X build.
/// `lisp/x-dnd.el:265` defines `x-dnd-find-type`.
#[test]
fn oracle_x_dnd_find_type_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-find-type)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/loadup.el:304-308` loads `x-dnd` on an X build.
/// `lisp/x-dnd.el:424` defines `x-dnd-drop-data`.
#[test]
fn oracle_x_dnd_drop_data_is_fbound_at_startup() {
    let form = r#"(fboundp 'x-dnd-drop-data)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
