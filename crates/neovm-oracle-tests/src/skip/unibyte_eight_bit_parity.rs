//! GNU Emacs 31.1 parity for `skip-chars-forward` across unibyte buffers.
//!
//! Source contract (`src/syntax.c`, `skip_chars`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! when STRING is multibyte and the buffer range is unibyte, eight-bit
//! characters in STRING are mapped back to the corresponding unibyte bytes
//! (`syntax.c:1897-1916`, `CHAR_TO_BYTE_SAFE`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_skip_chars_forward_maps_eight_bit_onto_unibyte_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert (unibyte-string 200 201 65 233))
  (list (progn (goto-char 1)
               (list (skip-chars-forward (string 4194248 4194249)) (point) (char-after)))
        (progn (goto-char 4)
               (list (skip-chars-forward (string 233)) (point)))
        (progn (goto-char 1)
               (list (skip-chars-forward (string ?A ?- 4194249)) (point)))
        (progn (goto-char 2)
               (list (skip-chars-forward (concat "^" (string 4194248))) (point)))))"#;

    let expect = expect_test::expect![[r#""OK ((2 3 65) (0 4) (3 4) (3 5))""#]];
    assert_oracle_parity_expect(form, expect);
}
