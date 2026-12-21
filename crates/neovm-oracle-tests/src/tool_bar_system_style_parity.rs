//! GNU Emacs 31.1 parity for `tool-bar-get-system-style`.
//!
//! Source contract (`src/xsettings.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! when `tool-bar-style` is unset and no system style is known, the
//! function returns `image` (`xsettings.c:1345-1360`).
//!
//! Neomacs `builtin_tool_bar_get_system_style` returns nil
//! (`crates/neovm-eval/src/emacs_core/lisp/native/builtins/symbols.rs:3668-3670`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_tool_bar_get_system_style_defaults_to_image() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(tool-bar-get-system-style)"#;

    // GNU Emacs 31.1 batch -Q returns image.
    // Neomacs yields nil.
    let expect = expect_test::expect![[r#""OK image""#]];
    assert_oracle_parity_expect(form, expect);
}
