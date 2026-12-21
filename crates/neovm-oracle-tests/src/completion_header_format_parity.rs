//! GNU Emacs 31.1 parity for `completions-header-format` text properties.
//!
//! Source contract (`lisp/minibuffer.el:2293-2294`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! the default is `(propertize "%s possible completions:\n" 'face 'shadow)`.
//!
//! Neomacs seeds the variable with a plain string
//! (`crates/neovm-eval/src/emacs_core/runtime/eval/construct.rs:1269-1271`),
//! so the later `defcustom` does not install the `shadow` face.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_completions_header_format_has_shadow_face() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (substring-no-properties completions-header-format)
  (text-properties-at 0 completions-header-format)
  (get-text-property 0 'face completions-header-format))"#;

    // GNU Emacs 31.1 keeps the shadow face.  Neomacs yields
    // ("%s possible completions:\n" nil nil).
    let expect =
        expect_test::expect![[r#""OK (\"%s possible completions:\\n\" (face shadow) shadow)""#]];
    assert_oracle_parity_expect(form, expect);
}
