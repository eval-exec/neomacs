//! GNU Emacs 31.1 parity for `compute-motion` across a composition.
//!
//! Source contract (`src/indent.c`, `src/composite.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `compute_motion` advances a composition as one display element, adding
//! the composition width rather than each component character
//! (`indent.c:1646-1665`), requires starting at the composition's start
//! (`composite.c:1080-1084`), and rewinds if the composition extends past `to`
//! including under narrowing (`indent.c:1532-1560`, `1654`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_compute_motion_counts_composition_as_one_glyph() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (with-temp-buffer
    (insert "abc")
    (compose-region 1 3 ?X)
    (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 80 nil nil))
  (with-temp-buffer
    (insert "abcd")
    (compose-region 2 4 ?X)
    (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 80 nil nil))
  ;; Starting mid-composition must not compose.
  (with-temp-buffer
    (insert "abcd")
    (compose-region 1 4 ?X)
    (compute-motion 2 '(0 . 0) (point-max) '(80 . 5) 80 nil nil))
  ;; Narrowed composition extending past ZV rewinds past TO.
  (with-temp-buffer
    (insert "abcd")
    (compose-region 1 4 ?X)
    (narrow-to-region 1 3)
    (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 80 nil nil)))"#;

    let expect =
        expect_test::expect![[r#""OK ((4 2 0 1 nil) (5 3 0 2 nil) (5 3 0 2 nil) (1 0 0 0 nil))""#]];
    assert_oracle_parity_expect(form, expect);
}
