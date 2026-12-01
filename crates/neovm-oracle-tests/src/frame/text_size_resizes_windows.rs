//! Oracle parity: set-frame-height and set-frame-width lay out the windows
//! to the new text size on a non-displayed (batch) frame, as set-frame-size
//! does.  GNU src/frame.c: Fset_frame_height, Fset_frame_width and
//! Fset_frame_size all call adjust_frame_size with inhibit 1; the batch
//! initial frame keeps its delayed 80x25 frame size while its windows follow
//! the requested text size.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_set_frame_height_and_width_resize_the_windows_like_set_frame_size() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK ((47 46 180) (31 30 180) (31 30 100) (19 18 100) (399 398 100))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((f (selected-frame))
      (shape (lambda ()
               (list (window-total-height) (window-body-height) (window-body-width)))))
  (switch-to-buffer (get-buffer-create "*frame-text-size*"))
  (erase-buffer)
  (dotimes (i 60) (insert (format "line %02d\n" i)))
  (list (progn (set-frame-size f 180 48) (funcall shape))
        (progn (set-frame-height f 32) (funcall shape))
        (progn (set-frame-width f 100) (funcall shape))
        (progn (set-frame-height f 20 t) (funcall shape))
        (progn (set-frame-height f 400 nil t) (funcall shape))))"#,
        expect,
    );
}
