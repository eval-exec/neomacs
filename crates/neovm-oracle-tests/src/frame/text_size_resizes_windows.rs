//! Oracle parity: set-frame-height and set-frame-width lay out the windows
//! to the new text size on a non-displayed (batch) frame, as set-frame-size
//! does.  GNU src/frame.c: Fset_frame_height, Fset_frame_width and
//! Fset_frame_size all call adjust_frame_size with inhibit 1; the batch
//! initial frame keeps its delayed 80x25 frame size while its windows follow
//! the requested text size.

#[test]
fn oracle_set_frame_height_and_width_resize_the_windows_like_set_frame_size() {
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

#[test]
fn oracle_set_frame_size_clamps_zero_and_negative_dimensions_and_checks_int32_overflow() {
    let expect = expect_test::expect![[
        r#""OK (:zero (80 . 25) :neg (80 . 6) :minus1 (10 . 6) :w0 (10 . 6) :h0 (10 . 6) :spos-zero (10 . 6) :overflow (args-out-of-range 2147483648 -2147483648 2147483647) :neg-overflow (args-out-of-range -2147483649 -2147483648 2147483647) :bignum (args-out-of-range 2305843009213693952 -2147483648 2147483647))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  :zero (condition-case e
            (progn (set-frame-size nil 0 0)
                   (cons (frame-width) (frame-height)))
          (error e))
  :neg (condition-case e
           (progn (set-frame-size nil 80 -16 t)
                  (cons (frame-pixel-width) (frame-pixel-height)))
         (error e))
  :minus1 (condition-case e
              (progn (set-frame-size nil -1 -1 t)
                     (cons (frame-pixel-width) (frame-pixel-height)))
            (error e))
  :w0 (condition-case e
          (progn (set-frame-width nil 0)
                 (cons (frame-pixel-width) (frame-pixel-height)))
        (error e))
  :h0 (condition-case e
          (progn (set-frame-height nil 0)
                 (cons (frame-pixel-width) (frame-pixel-height)))
        (error e))
  :spos-zero (condition-case e
                 (progn (set-frame-size-and-position-pixelwise nil 0 0 5 5)
                        (cons (frame-pixel-width) (frame-pixel-height)))
               (error e))
  :overflow (condition-case e
                (set-frame-size nil 2147483648 10 t)
              (error e))
  :neg-overflow (condition-case e
                    (set-frame-size nil -2147483649 10 t)
                  (error e))
  :bignum (condition-case e
              (set-frame-size nil (1+ most-positive-fixnum) 10 t)
            (error e)))"#,
        expect,
    );
}
