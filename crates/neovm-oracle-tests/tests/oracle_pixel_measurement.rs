//! Initial-frame measurement keeps GNU's absolute-pixel stretch contract.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn initial_frame_absolute_pixel_stretch() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(progn (erase-buffer)
             (insert (propertize " " 'display '(space :width (50))))
             (list (car (window-text-pixel-size nil 1 2 t))
                   (car (buffer-text-pixel-size nil nil t))))"#,
        expect_test::expect![[r#""OK (50 50)""#]],
    );
}

#[test]
fn stretch_width_precedes_alignment() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(progn (erase-buffer)
             (insert (propertize " " 'display '(space :width 2 :align-to (50))))
             (list (car (window-text-pixel-size nil 1 2 t))
                   (car (buffer-text-pixel-size nil nil t))))"#,
        expect_test::expect![[r#""OK (2 2)""#]],
    );
}

#[test]
fn min_width_display_property_measurement() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(list
             ;; Basic single-char min-width with following char
             (with-temp-buffer
               (insert (propertize "A" 'display '(min-width (10))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             ;; Shared eq min-width cons across multiple chars vs two distinct conses
             (with-temp-buffer
               (let ((shared (list 'min-width (list 10))))
                 (insert (propertize "AB" 'display shared) "C\n"))
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             (with-temp-buffer
               (insert (propertize "A" 'display (list 'min-width (list 10)))
                       (propertize "B" 'display (list 'min-width (list 10)))
                       "C\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             ;; Wider than min-width (no shrink)
             (with-temp-buffer
               (insert (propertize "123456789012" 'display '(min-width (5))) "Z\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             ;; Pixel form ((20)) and list-form ((min-width (10)) (raise 0.2))
             (with-temp-buffer
               (insert (propertize "A" 'display '(min-width ((20)))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             (with-temp-buffer
               (insert (propertize "A" 'display '((min-width (10)) (raise 0.2))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             ;; Trailing newline flushes min-width; bare EOB does not
             (with-temp-buffer
               (insert (propertize "AB" 'display '(min-width (10))) "\n")
               (set-window-buffer (selected-window) (current-buffer))
               (buffer-text-pixel-size nil nil t))
             (with-temp-buffer
               (insert (propertize "AB" 'display '(min-width (10))))
               (set-window-buffer (selected-window) (current-buffer))
               (buffer-text-pixel-size nil nil t))
             ;; Overlay display, overlay before-string, display replacement string
             (with-temp-buffer
               (insert "YZ\n")
               (let ((ov (make-overlay 1 2)))
                 (overlay-put ov 'display '(min-width (12))))
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             (with-temp-buffer
               (insert "B\n")
               (let ((ov (make-overlay 1 1)))
                 (overlay-put ov 'before-string (propertize "A" 'display '(min-width (10)))))
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             (with-temp-buffer
               (insert (propertize "X" 'display (propertize "A" 'display '(min-width (10)))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t))
             ;; Truncate-lines fits vs exceeds x-limit; wrapped exceeds x-limit
             (with-temp-buffer
               (setq-local truncate-lines t)
               (insert (propertize "A" 'display '(min-width (10))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil 20))
             (with-temp-buffer
               (setq-local truncate-lines t)
               (insert (propertize "A" 'display '(min-width (30))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil 20))
             (with-temp-buffer
               (setq-local truncate-lines nil)
               (insert (propertize "A" 'display '(min-width (25))) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil 20))
             ;; Invalid non-cons width spec is ignored
             (with-temp-buffer
               (insert (propertize "A" 'display '(min-width 10)) "B\n")
               (set-window-buffer (selected-window) (current-buffer))
               (window-text-pixel-size nil nil nil t)))"#,
        expect_test::expect![[
            r#""OK ((11 . 1) (11 . 1) (21 . 1) (13 . 1) (21 . 1) (11 . 1) (10 . 1) (2 . 1) (13 . 1) (11 . 1) (11 . 1) (11 . 1) (2 . 1) (20 . 2) (2 . 1))""#
        ]],
    );
}
