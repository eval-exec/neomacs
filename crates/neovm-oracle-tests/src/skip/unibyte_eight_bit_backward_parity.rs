//! GNU Emacs 31.1 parity for `skip-chars-backward` across unibyte buffers.
//!
//! Source contract (`src/syntax.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! when STRING is multibyte and the buffer range is unibyte, eight-bit
//! characters in STRING are mapped back to the corresponding unibyte bytes
//! (`syntax.c:1897-1916`, `CHAR_TO_BYTE_SAFE`). `skip-chars-backward`
//! uses that same set (`syntax.c:1628-1634`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_skip_chars_backward_maps_eight_bit_onto_unibyte_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 65 200 201))
  (goto-char (point-max))
  (list (skip-chars-backward (string 4194248 4194249))
        (point)))"#;

    let expect = expect_test::expect![[r#""OK (-2 2)""#]];
    assert_oracle_parity_expect(form, expect);
}
