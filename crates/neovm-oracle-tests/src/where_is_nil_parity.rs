//! GNU Emacs 31.1 parity for `(where-is-internal nil)`.
//!
//! Source contract (`src/keymap.c:2805-2808`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `where_is_internal_1` records a binding when `EQ (binding, definition)`.
//! A nil definition therefore matches keys whose command is nil, including
//! menu separators.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_where_is_internal_nil_finds_nil_bindings() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((keys (where-is-internal nil))
      (m (make-sparse-keymap))
      (m1 (make-sparse-keymap))
      (m2 (make-sparse-keymap)))
  (define-key m "a" nil)
  (define-key m "b" '(menu-item "--" nil))
  (define-key m1 "a" 'foo)
  (define-key m2 "ab" nil)
  (list (null keys)
        (length keys)
        (car-safe keys)
        (where-is-internal nil (list m))
        (where-is-internal nil (list m) t)
        (where-is-internal nil (list m) nil t)
        (where-is-internal nil (list m1 m2))))"#;

    let expect = expect_test::expect![[
        r#""OK (nil 64 [menu-bar help-menu sep1] ([98] [97]) [98] ([97]) ([97 98]))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
