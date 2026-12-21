//! GNU Emacs 31.1 parity for `compute-motion` PREVHPOS, CONTIN, and
//! `SANE_TAB_WIDTH`.
//!
//! Source contract (`src/indent.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `compute_motion` stops at TO by stepping onto the character at TO and
//! then rewinding, which leaves `prev_hpos` equal to the column at TO
//! (`indent.c:1531-1539`, `1584`). A scan that reaches ZV breaks before
//! that update (`indent.c:1581-1582`) and returns the earlier `prev_hpos`
//! (`indent.c:1835-1838`). `contin` is non-nil only when the scan just
//! continued a line (`indent.c:1841`). `tab-width` outside `1..=1000`
//! falls back to `8` (`indent.c:1265`, `SANE_TAB_WIDTH`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_compute_motion_prevhpos_stops_at_to_before_zv() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((truncate-partial-width-windows nil))
  (list
    (with-temp-buffer
      (insert "abcdef")
      (list (compute-motion 1 '(0 . 0) 4 '(80 . 5) 80 nil nil)
            (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 80 nil nil)
            (compute-motion 1 '(0 . 0) 1 '(80 . 5) 80 nil nil)
            (compute-motion 1 '(0 . 0) 5 '(80 . 5) 4 nil nil)
            (compute-motion 1 '(0 . 0) 6 '(80 . 5) 4 nil nil)
            (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 4 nil nil)))
    (with-temp-buffer
      (insert "\ta")
      (setq tab-width 2000)
      (compute-motion 1 '(0 . 0) (point-max) '(80 . 5) 80 nil nil))))"#;

    let expect = expect_test::expect![[
        r#""OK (((4 3 0 3 nil) (7 6 0 5 nil) (1 0 0 0 nil) (5 0 1 4 t) (6 1 1 1 nil) (7 2 1 1 nil)) (3 9 0 8 nil))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
