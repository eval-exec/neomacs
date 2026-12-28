//! GNU Emacs 31.1 parity for valid-input divergences, round 12.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fsxhash_eq` (`src/fns.c:5610-5617`) hashes object identity
/// through `sxhash_eq` (`src/fns.c:4766-4769`).  On this attested
/// linux-gtk3 dump, `(sxhash-eq 'car)` is 4460.
#[test]
fn oracle_sxhash_eq_of_car_is_4460() {
    let form = r#"(sxhash-eq 'car)"#;
    let expect = expect_test::expect![[r#""OK 4460""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Farrayp` (`src/data.c:463-469`) is true only for `ARRAYP`
/// objects: vectors, strings, char-tables, and bool-vectors
/// (`src/lisp.h:3320-3322`).  The standard `obarray` is an obarray
/// object, so `arrayp` returns nil.
#[test]
fn oracle_standard_obarray_is_not_an_array() {
    let form = r#"(arrayp obarray)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsequencep` (`src/data.c:472-478`) is true for conses, nil,
/// and arrays.  The standard `obarray` is none of those.
#[test]
fn oracle_standard_obarray_is_not_a_sequence() {
    let form = r#"(sequencep obarray)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flength` (`src/fns.c:125-157`) accepts strings, lists,
/// vectors, char-tables, bool-vectors, closures, and records.  Any
/// other object, including the standard `obarray`, signals
/// `wrong-type-argument` with predicate `sequencep`.
#[test]
fn oracle_length_of_standard_obarray_signals_sequencep() {
    let form = r#"(condition-case err (length obarray)
  (wrong-type-argument (list (nth 0 err) (nth 1 err))))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument sequencep)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Faref` (`src/data.c:2568-2616`) accepts strings, bool-vectors,
/// char-tables, vectors, closures, and records.  The standard
/// `obarray` signals `wrong-type-argument` with predicate `arrayp`.
#[test]
fn oracle_aref_of_standard_obarray_signals_arrayp() {
    let form = r#"(condition-case err (aref obarray 0)
  (wrong-type-argument (list (nth 0 err) (nth 1 err))))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument arrayp)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:2126-2133`) prints an obarray as
/// `#<obarray n=COUNT>`.
#[test]
fn oracle_standard_obarray_prints_obarray_notation() {
    let form = r##"(and (string-prefix-p "#<obarray n=" (prin1-to-string obarray)) t)"##;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `print_object` (`src/print.c:1969-1979`) prints an unnamed
/// thread with its core address.  The main thread is unnamed after
/// batch `-Q`.
#[test]
fn oracle_unnamed_current_thread_prints_core_address() {
    let form = r##"(and (string-match-p "\\`#<thread 0x" (prin1-to-string (current-thread))) t)"##;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
