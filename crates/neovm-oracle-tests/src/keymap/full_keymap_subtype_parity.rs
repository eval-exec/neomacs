//! GNU Emacs 31.1 parity for the char-table inside `make-keymap`.
//!
//! Source contract (`src/keymap.c:93-107`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fmake_keymap` builds the character table with
//! `Fmake_char_table (Qkeymap, Qnil)`, so its subtype is `keymap`.

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_make_keymap_char_table_subtype_is_keymap() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((m (make-keymap "menu")))
  (list (char-table-subtype (cadr m))
        (char-table-subtype (cadr (copy-keymap m)))
        (char-table-subtype (make-char-table 'keymap))
        (keymap-prompt m)))"#;

    let expect = expect_test::expect![[r#""OK (keymap keymap keymap \"menu\")""#]];
    assert_oracle_parity_expect(form, expect);
}
