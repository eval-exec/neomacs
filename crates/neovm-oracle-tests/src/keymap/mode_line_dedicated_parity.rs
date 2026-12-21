//! GNU Emacs 31.1 parity for `mode-line-window-dedicated-keymap`.
//!
//! Source contract (`lisp/bindings.el:303-305`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! the keymap binds `<mode-line> <mouse-1>` to `toggle-window-dedicated`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_mode_line_dedicated_keymap_binds_mouse_1() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = "(lookup-key mode-line-window-dedicated-keymap [mode-line mouse-1])";

    let expect = expect_test::expect![[r#""OK toggle-window-dedicated""#]];
    assert_oracle_parity_expect(form, expect);
}
