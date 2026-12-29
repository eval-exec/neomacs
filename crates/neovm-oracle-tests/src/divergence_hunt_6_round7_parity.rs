//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Flcms_jab_to_jch` (`src/lcms.c:457-458`) rejects a non-list
/// COLOR.  `signal_error` (`src/eval.c:2107-2110`) treats nil as a
/// proper list, so the attested oracle printed `(error "Invalid color")`.
#[test]
fn oracle_lcms_jab_to_jch_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-jab->jch nil nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Flcms_cie_de2000` (`src/lcms.c:135-136`) rejects a non-list
/// COLOR1.  `signal_error` (`src/eval.c:2107-2110`) treats nil as a
/// proper list, so the attested oracle printed `(error "Invalid color")`.
#[test]
fn oracle_lcms_cie_de2000_nil_signals_invalid_color() {
    let form = r#"(condition-case err (lcms-cie-de2000 nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid color\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus__fd_close` (`src/dbusbind.c:1693`) checks FD with
/// `CHECK_FIXNUM`.  `CHECK_FIXNUM` (`src/lisp.h:390`) signals `fixnump`.
#[test]
fn oracle_dbus_fd_close_nil_signals_fixnump() {
    let form = r#"(condition-case err (dbus--fd-close nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument fixnump nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fadd_variable_watcher` (`src/data.c:1873-1875`) resolves SYMBOL
/// and then calls `set_symbol_trapped_write`.  `nil` is a constant, so
/// `set_symbol_trapped_write` (`src/data.c:1837-1838`) signals
/// `trapping-constant`.
#[test]
fn oracle_add_variable_watcher_nil_signals_trapping_constant() {
    let form = r#"(condition-case err (add-variable-watcher nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (trapping-constant nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsubr_native_lambda_list` (`src/data.c:1080`) checks SUBR with
/// `CHECK_SUBR` before it reports a native lambda list.
#[test]
fn oracle_subr_native_lambda_list_nil_signals_subrp() {
    let form = r#"(condition-case err (subr-native-lambda-list nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument subrp nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fremove_variable_watcher` (`src/data.c:1892-1898`) resolves
/// SYMBOL and, when no watchers remain, calls
/// `set_symbol_trapped_write`.  `nil` is a constant, so that helper
/// (`src/data.c:1837-1838`) signals `trapping-constant`.
#[test]
fn oracle_remove_variable_watcher_nil_signals_trapping_constant() {
    let form = r#"(condition-case err (remove-variable-watcher nil nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (trapping-constant nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ftty__set_output_buffer_size` (`src/term.c:2616-2617`) rejects
/// SIZE unless `TYPE_RANGED_FIXNUMP` accepts it.  A nil SIZE therefore
/// signals `Invalid output buffer size`.
#[test]
fn oracle_tty_set_output_buffer_size_nil_signals_invalid_size() {
    let form = r#"(condition-case err (tty--set-output-buffer-size nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid output buffer size\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Finternal_handle_focus_in` (`src/keyboard.c:7895-7898`) signals
/// `Invalid focus-in event` unless EVENT is a `focus-in` list whose
/// cadr is a frame.
#[test]
fn oracle_internal_handle_focus_in_nil_signals_invalid_event() {
    let form = r#"(condition-case err (internal-handle-focus-in nil) (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid focus-in event\")""#]];
    assert_oracle_parity_expect(form, expect);
}
