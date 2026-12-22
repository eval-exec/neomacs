//! GNU Emacs 31.1 parity for `compute-motion` across invisible text.
//!
//! Source contract (`src/indent.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `compute_motion` skips invisible characters with `skip_invisible`
//! before it measures their columns (`indent.c:1405-1416`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_compute_motion_skips_invisible_characters() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(with-temp-buffer
  (insert "abcd")
  (put-text-property 2 3 'invisible t)
  (list (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 80 nil nil)
        (compute-motion 1 '(0 . 0) 3 '(80 . 5) 80 nil nil)
        (progn (goto-char 4) (current-column))))"#;

    let expect = expect_test::expect![[r#""OK ((5 3 0 2 nil) (3 1 0 0 nil) 2)""#]];
    assert_oracle_parity_expect(form, expect);
}
