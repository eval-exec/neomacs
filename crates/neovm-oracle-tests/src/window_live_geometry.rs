//! Live window geometry against GNU Emacs 31.1.
//!
//! `window-body-width` is `window_body_width` (`src/window.c:1096`).
//! `window-text-width` is `window_box_width` of `TEXT_AREA` (`src/xdisp.c:1279`),
//! which does not subtract the TTY separator. `set-window-margins` refuses a
//! pair that does not fit (`src/window.c:8447`) and leaves the old margins.
//! Scroll-bar width and height are the live area fields (`src/window.c:1260`).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_tty_split_body_text_width_and_margin_fit() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(progn
  (set-frame-width nil 80)
  (set-frame-height nil 24)
  (let* ((w (selected-window))
         (sib (split-window w nil t)))
    (list
      (list (window-body-width w) (window-text-width w)
            (window-body-width w t) (window-text-width w t)
            (window-total-width w))
      (list (window-body-width sib) (window-text-width sib))
      (window-scroll-bar-width w)
      (window-scroll-bar-height w)
      (set-window-margins w 1 1)
      (window-margins w)
      (window-body-width w)
      (window-text-width w)
      (set-window-margins w 10000 10000)
      (window-margins w))))
"#;
    let expect = expect_test::expect![[
        r#""OK ((39 40 39 40 40) (40 40) 0 0 t (1 . 1) 37 38 nil (1 . 1))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// Batch cannot see the GUI fit (`display-graphic-p` is nil). On a TTY,
/// `set-window-fringes` and `set-window-scroll-bars` return nil before that
/// check (`window.c` early returns). The margin boundary is the same fit:
/// 20/20 on this 40-column window fails and 19/19 leaves one body column.
#[test]
fn oracle_tty_fringe_and_scroll_bar_setters_are_nops_and_margin_boundary() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(progn
  (set-frame-width nil 80)
  (set-frame-height nil 24)
  (let* ((w (selected-window))
         (sib (split-window w nil t)))
    (list
      (list
        (list (window-body-width w) (window-text-width w)
              (window-body-width w t) (window-text-width w t)
              (window-total-width w))
        (list (window-body-width sib) (window-text-width sib))
        (window-scroll-bar-width w)
        (window-scroll-bar-height w)
        (set-window-margins w 1 1)
        (window-margins w)
        (window-body-width w)
        (window-text-width w)
        (set-window-margins w 10000 10000)
        (window-margins w))
      (set-window-fringes w 20 24)
      (window-fringes w)
      (set-window-scroll-bars w 20 'left)
      (window-scroll-bars w)
      (set-window-margins w 20 20)
      (window-margins w)
      (set-window-margins w 19 19)
      (window-margins w)
      (window-body-width w))))
"#;
    let expect = expect_test::expect![[
        r#""OK (((39 40 39 40 40) (40 40) 0 0 t (1 . 1) 37 38 nil (1 . 1)) nil (0 0 nil nil) nil (nil 0 t nil 0 t nil) nil (1 . 1) t (19 . 19) 1)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
