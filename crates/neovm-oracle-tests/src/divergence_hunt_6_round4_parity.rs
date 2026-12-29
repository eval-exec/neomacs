//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fregister_ccl_program` (`src/ccl.c:2257-2301`) accepts NAME
/// with `CHECK_SYMBOL`.  `nil` is a symbol, and a nil CCL-PROG just
/// reserves that name.  The first unused `ccl-program-table` slot on
/// this attested dump is 0.
#[test]
fn oracle_register_ccl_program_nil_returns_zero() {
    let form = r#"(condition-case err (register-ccl-program nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fget_unicode_property_internal` (`src/chartab.c:1321-1322`)
/// checks CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_CHARACTER`.
#[test]
fn oracle_get_unicode_property_internal_nil_signals_char_table_p() {
    let form = r#"(condition-case err (get-unicode-property-internal nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcategory_docstring` (`src/category.c:132-133`) checks CATEGORY
/// with `CHECK_CATEGORY` before it inspects TABLE.  `CHECK_CATEGORY`
/// (`src/category.h:64-65`) signals `categoryp`.
#[test]
fn oracle_category_docstring_nil_signals_categoryp() {
    let form = r#"(condition-case err (category-docstring nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument categoryp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_category_entry` (`src/category.c:332-339`) accepts a
/// character or a cons range.  A nil CHARACTER is not a fixnum, so the
/// function signals `consp` before it inspects CATEGORY.
#[test]
fn oracle_modify_category_entry_nil_signals_consp() {
    let form = r#"(condition-case err (modify-category-entry nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument consp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fmodify_syntax_entry` (`src/syntax.c:1272-1278`) checks CHAR
/// with `CHECK_CHARACTER` before it inspects NEWENTRY.
#[test]
fn oracle_modify_syntax_entry_nil_signals_characterp() {
    let form = r#"(condition-case err (modify-syntax-entry nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument characterp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `add_text_properties_1` (`src/textprop.c:1192-1194`) validates
/// PROPERTIES first.  `validate_plist` (`src/textprop.c:195-196`)
/// accepts nil, and a nil property list returns nil before START and
/// END are inspected.
#[test]
fn oracle_add_text_properties_nil_returns_nil() {
    let form = r#"(condition-case err (add-text-properties nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__init_bus` (`src/dbusbind.c:1211`) validates BUS with
/// `XD_DBUS_VALIDATE_BUS_ADDRESS`.  A non-string BUS is checked with
/// `CHECK_SYMBOL` (`src/dbusbind.c:307-311`).  `nil` is a symbol that
/// is not a known bus keyword, so the attested oracle signals
/// `dbus-error` `"Wrong bus name"`.
#[test]
fn oracle_dbus_init_bus_nil_signals_wrong_bus_name() {
    let form = r#"(condition-case err (dbus--init-bus nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"Wrong bus name\" nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsubr_type` (`src/data.c:1094`) checks SUBR with `CHECK_SUBR`
/// before it reports a native-compilation type.  The attested oracle
/// is built without native compilation, but the type check still runs.
#[test]
fn oracle_subr_type_nil_signals_subrp() {
    let form = r#"(condition-case err (subr-type nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument subrp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
