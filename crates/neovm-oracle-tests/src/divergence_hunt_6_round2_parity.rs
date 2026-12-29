//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Finternal_default_signal_process` (`src/process.c:7369-7370`)
/// resolves a non-numeric PROCESS with `get_process`.  `get_process`
/// (`src/process.c:1039-1051`) treats nil as the current buffer and
/// signals when that buffer has no process.
#[test]
fn oracle_internal_default_signal_process_nil_reports_scratch_has_no_process() {
    let form = r#"(condition-case err (internal-default-signal-process nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Buffer *scratch* has no process\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_cam02_ucs` (`src/lcms.c:512-513`) rejects a non-list
/// COLOR1.  On this attested oracle the printed error is
/// `(error "Invalid color")`.
#[test]
fn oracle_lcms_cam02_ucs_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-cam02-ucs nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fput_unicode_property_internal` (`src/chartab.c:1336-1337`)
/// checks CHAR-TABLE with `CHECK_CHAR_TABLE` before `CHECK_CHARACTER`.
#[test]
fn oracle_put_unicode_property_internal_nil_signals_char_table_p() {
    let form = r#"(condition-case err (put-unicode-property-internal nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument char-table-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fset_quit_char` (`src/keyboard.c:12923-12927`) returns nil when
/// there is no controlling tty, before it inspects QUIT.
#[test]
fn oracle_set_quit_char_nil_returns_nil_without_controlling_tty() {
    let form = r#"(condition-case err (set-quit-char nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftranslate_region_internal` (`src/editfns.c:2519`) calls
/// `validate_region` before it inspects TABLE, so a nil START signals
/// `integer-or-marker-p`.
#[test]
fn oracle_translate_region_internal_nil_start_signals_integer_or_marker_p() {
    let form = r#"(condition-case err (translate-region-internal nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument integer-or-marker-p nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funify_charset` (`src/charset.c:1349-1353`) rejects a charset
/// whose method is not OFFSET or whose code offset is below `#x110000`
/// before it inspects UNIFY-MAP.  `ascii` therefore signals
/// `Can't unify charset: ascii`, and C `error` quoting curves the
/// apostrophe.
#[test]
fn oracle_unify_charset_ascii_unicode_signals_cant_unify() {
    let form = r#"(condition-case err (unify-charset 'ascii 'unicode) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Can’t unify charset: ascii\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Funify_charset` (`src/charset.c:1349-1353`) likewise rejects
/// `iso-8859-1` before it inspects a non-string, non-vector UNIFY-MAP.
#[test]
fn oracle_unify_charset_iso_8859_1_unicode_signals_cant_unify() {
    let form = r#"(condition-case err (unify-charset 'iso-8859-1 'unicode) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Can’t unify charset: iso-8859-1\")""#]];
    assert_oracle_parity_expect(form, expect);
}
