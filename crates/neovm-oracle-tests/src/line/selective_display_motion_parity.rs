//! GNU Emacs 31.1 parity for `vertical-motion` and `compute-motion` under
//! `selective-display`.
//!
//! Source contract (`src/indent.c`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! batch `vertical-motion` uses `vmotion` (`indent.c:2280-2284`), and
//! `compute_motion` hides lines indented by at least positive integer
//! `selective-display` (`indent.c:1737-1765`, `1097-1105`) as well as text
//! after `\r` when `selective-display` is non-nil non-integer / negative
//! (`indent.c:1780-1799`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_vertical_motion_skips_selective_display_lines() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  ;; Forward vertical-motion + compute-motion with positive selective-display
  (with-temp-buffer
    (insert "a\nb\n  c\nd")
    (setq selective-display 2)
    (goto-char 1)
    (list (vertical-motion 3) (point) (current-column)
          (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil)))
  ;; Backward vertical-motion and vertical-motion 0 inside hidden line
  (with-temp-buffer
    (insert "a\nb\n  c\nd")
    (setq selective-display 2)
    (goto-char (point-max))
    (list (vertical-motion -1) (point)
          (vertical-motion -1) (point)
          (vertical-motion -1) (point)
          (progn (goto-char 6) (list (vertical-motion 0) (point)))))
  ;; Blank lines inherit preceding line indentation; trailing hidden line with/without newline
  (with-temp-buffer
    (insert "a\n  b\n\n  c\nd")
    (setq selective-display 2)
    (goto-char 1)
    (list (vertical-motion 1) (point)
          (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil)))
  (with-temp-buffer
    (insert "a\nb\n  c")
    (setq selective-display 2)
    (goto-char 1)
    (list (vertical-motion 3) (point)
          (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil)))
  (with-temp-buffer
    (insert "a\n  b\n")
    (setq selective-display 2)
    (goto-char 1)
    (list (vertical-motion 3) (point)
          (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil)))
  ;; Selective-display t hides after CR until newline, including at exact screen width
  (with-temp-buffer
    (insert "ab\rcd\nef")
    (setq selective-display t)
    (list (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil)
          (progn (goto-char 1) (list (vertical-motion 1) (point)))))
  (with-temp-buffer
    (insert (make-string 79 ?a) "\rhidden\nx")
    (setq selective-display t)
    (goto-char 1)
    (list (vertical-motion 1) (point)))
  ;; Negative selective-display behaves like t; 0 disables selective-display
  (with-temp-buffer
    (insert "ab\rcd\nef")
    (setq selective-display -2)
    (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil))
  (with-temp-buffer
    (insert "a\n  b\nc")
    (setq selective-display 0)
    (compute-motion 1 '(0 . 0) (point-max) '(80 . 20) 80 nil nil)))"#;

    let expect = expect_test::expect![[
        r#""OK ((2 10 1 (10 1 2 0 nil)) (-1 3 -1 1 0 1 (0 3)) (1 12 (13 1 1 0 nil)) (1 8 (8 2 1 1 nil)) (1 7 (7 0 1 1 nil)) ((9 2 1 1 nil) (1 7)) (1 88) (9 2 1 1 nil) (8 1 2 0 nil))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
