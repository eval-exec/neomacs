//! GNU Emacs 31.1 parity for valid-input divergences, round 13.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `PUT_ERROR` (`src/data.c:4120-4130`) stores `"Types do not match"`
/// as `type-mismatch`'s `error-message`.
#[test]
fn oracle_type_mismatch_error_message_is_types_do_not_match() {
    let form = r#"(get 'type-mismatch 'error-message)"#;
    let expect = expect_test::expect![[r#""OK \"Types do not match\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4140`) stores
/// `"Symbol's value as variable is void"` as `void-variable`'s
/// `error-message`.  `doc/lispref/errors.texi:230-231` records the
/// same ASCII apostrophe.
#[test]
fn oracle_void_variable_error_message_uses_ascii_apostrophe() {
    let form = r#"(get 'void-variable 'error-message)"#;
    let expect = expect_test::expect![[r#""OK \"Symbol's value as variable is void\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `PUT_ERROR` (`src/data.c:4132-4133`) stores
/// `"Symbol's function definition is void"` as `void-function`'s
/// `error-message`.  `doc/lispref/errors.texi:226-227` records the
/// same ASCII apostrophe.
#[test]
fn oracle_void_function_error_message_uses_ascii_apostrophe() {
    let form = r#"(get 'void-function 'error-message)"#;
    let expect = expect_test::expect![[r#""OK \"Symbol's function definition is void\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:1982-1992`) prints an unnamed
/// mutex with its core address.  `doc/lispref/objects.texi:1902-1912`
/// shows `(make-mutex)` printing that address.
#[test]
fn oracle_unnamed_mutex_prints_core_address() {
    let form = r##"(and (string-match-p "\\`#<mutex 0x" (prin1-to-string (make-mutex))) t)"##;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:1995-2005`) prints an unnamed
/// condition variable with its core address.
/// `doc/lispref/objects.texi:1923-1931` shows
/// `(make-condition-variable (make-mutex))` printing that address.
#[test]
fn oracle_unnamed_condvar_prints_core_address() {
    let form = r##"(and (string-match-p "\\`#<condvar 0x" (prin1-to-string (make-condition-variable (make-mutex)))) t)"##;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Felt` (`src/fns.c:1848-1857`) requires a sequence.  The
/// standard `obarray` is not a sequence, so `elt` signals
/// `wrong-type-argument` with predicate `sequencep`.
#[test]
fn oracle_elt_of_standard_obarray_signals_sequencep() {
    let form = r#"(condition-case err (elt obarray 0)
  (wrong-type-argument (list (nth 0 err) (nth 1 err))))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument sequencep)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `load-history` (`src/lread.c:5689-5705`,
/// `doc/lispref/loading.texi:1192-1199`) records every preloaded
/// library.  On this attested linux-gtk3 batch dump that alist has
/// 137 entries.
#[test]
fn oracle_load_history_length_is_137() {
    let form = r#"(= (length load-history) 137)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
