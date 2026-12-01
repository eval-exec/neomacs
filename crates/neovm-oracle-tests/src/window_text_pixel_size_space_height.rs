//! Oracle parity tests for `window-text-pixel-size` over `(space ...)` display specs.
//!
//! Covers `:height` forms (`(N)`, `N`, float, `0`), `:width 0`, and `:align-to 0`
//! against attested GNU Emacs 31.1 (`src/xdisp.c:produce_stretch_glyph`,
//! `calc_pixel_width_or_height`).

use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

#[test]
fn oracle_window_text_pixel_size_display_space_height_and_zero_width_specs() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let ((measure
       (lambda (spec)
         (with-temp-buffer
           (insert (propertize " " 'display spec))
           (set-window-buffer (selected-window) (current-buffer))
           (list (window-text-pixel-size nil nil nil 10000 10000 nil)
                 (window-text-pixel-size nil nil nil 10000 10000 t))))))
  (list
   (funcall measure '(space :height (1)))
   (funcall measure '(space :height (30)))
   (funcall measure '(space :height 0))
   (funcall measure '(space :height 2))
   (funcall measure '(space :height 0.5))
   (funcall measure '(space :relative-height 0.5))
   (funcall measure '(space :width 0))
   (funcall measure '(space :width 0 :height (1)))
   (funcall measure '(space :width (10) :height (1)))
   (funcall measure '(space :align-to 0 :height (1)))
   (funcall measure '(space :align-to 5 :height (1)))))
"#;

    let expect = expect_test::expect![[
        r#""OK (((1 . 1) (1 . 2)) ((1 . 1) (1 . 2)) ((1 . 1) (1 . 2)) ((1 . 1) (1 . 2)) ((1 . 1) (1 . 2)) ((1 . 1) (1 . 2)) ((0 . 1) (0 . 2)) ((0 . 1) (0 . 2)) ((10 . 1) (10 . 2)) ((0 . 1) (0 . 2)) ((5 . 1) (5 . 2)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
