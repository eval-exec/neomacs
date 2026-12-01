//! Oracle parity (#898): `recenter` clips its target line by
//! `window_scroll_margin` (GNU `Frecenter`, src/window.c:7288, 7324, 7396,
//! 7431), respecting both `scroll-margin` (including buffer-local bindings)
//! and `maximum-scroll-margin`.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_recenter_honors_scroll_margin_and_maximum_scroll_margin() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK ((40 171 171 176 192 192 192 171 171 181) (21 186 186 195 196 196 196 186 186 191) (21 190 190 192 192 192 192 190 190 191) (40 164 162 176 201 201 196 166 162 181) (168 195))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((f (selected-frame)))
  (switch-to-buffer (get-buffer-create "*recenter-margin*"))
  (erase-buffer)
  (dotimes (i 200) (insert (format "line %03d\n" (1+ i))))
  (let ((probe
         (lambda (height margin max-margin)
           (set-frame-size f 80 height)
           (let ((scroll-margin margin)
                 (maximum-scroll-margin max-margin)
                 (ht (window-body-height)))
             (goto-char (point-max))
             (cons ht
                   (mapcar (lambda (arg)
                             (recenter arg)
                             (line-number-at-pos (window-start)))
                           (list -3 -1 -15 -50 0 5 35 50 nil)))))))
    (list (funcall probe 42 9 0.25)
          (funcall probe 23 9 0.25)
          (funcall probe 23 9 0.5)
          (funcall probe 42 0 0.25)
          (progn
            (set-frame-size f 80 42)
            (setq-local scroll-margin 6)
            (goto-char (point-max))
            (recenter -1)
            (let ((loc-bot (line-number-at-pos (window-start))))
              (recenter 0)
              (list loc-bot (line-number-at-pos (window-start))))))))"#,
        expect,
    );
}
