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

#[test]
fn oracle_scroll_and_vertical_motion_across_hunk_overlays_914() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect =
        expect_test::expect![[r#""OK ((11601 101 59 nil 11601 t) (10 56 -6 50) (60 69 38 28))""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
  (set-frame-size (selected-frame) 80 24)
  (switch-to-buffer (current-buffer))
  (delete-other-windows)
  (setq-local truncate-lines t)
  (let ((sec (vector 'hunk 1))
        (km (make-sparse-keymap)))
    (dotimes (i 200)
      (let ((s (point)))
        (insert (format "+ line %03d: compute_diff_token(old_span, new_span, flags)\n" (1+ i)))
        (if (= (% i 2) 0)
            (add-text-properties s (point)
                                 (list 'a sec 'b km 'face 'bold))
          (add-text-properties s (point)
                               (list 'face 'bold 'b km 'a sec)))
        (when (and (>= i 40) (< i 160))
          (dolist (sp '((2 . 8) (10 . 18) (20 . 32) (34 . 45)))
            (let ((ov (make-overlay (+ s (car sp)) (+ s (cdr sp)))))
              (overlay-put ov 'evaporate t)
              (overlay-put ov 'diff-mode t)
              (when (= (% i 3) 0)
                (overlay-put ov 'face 'highlight)))))))
    (insert "plain tail\n")
    (let* ((p1 (point-min))
           (p-end-props (save-excursion (goto-char (point-min)) (forward-line 200) (point)))
           (r-props (list (next-property-change p1)
                          (next-property-change p1 nil (+ p1 100))
                          (next-property-change p1 nil t)
                          (previous-property-change p-end-props)
                          (previous-property-change (point-max))
                          (= (next-property-change p1) p-end-props)))
           (_ (progn (goto-char (point-min))
                     (forward-line 45)
                     (set-window-start (selected-window) (point) t)))
           (r-vm (list (vertical-motion 10)
                       (line-number-at-pos)
                       (vertical-motion -6)
                       (line-number-at-pos)))
           (r-scroll
            (progn
              (goto-char (point-min))
              (forward-line 50)
              (set-window-start (selected-window) (point) t)
              (scroll-up nil)
              (let ((u1 (line-number-at-pos (window-start))))
                (scroll-up nil)
                (let ((u2 (line-number-at-pos (window-start))))
                  (scroll-down nil)
                  (let ((d1 (line-number-at-pos (window-start))))
                    (scroll-down nil)
                    (let ((d2 (line-number-at-pos (window-start))))
                      (list u1 u2 d1 d2))))))))
      (list r-props r-vm r-scroll))))"#,
        expect,
    );
}

#[test]
fn oracle_fontified_property_with_unrelated_and_semantic_overlays_914() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK ((t nil t) (from-ov nil) (nil from-cat nil) (nil from-alias) (nil))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
  (insert "abcdefghij\n")
  (put-text-property 1 (point-max) 'fontified t)
  (put-text-property 4 7 'fontified nil)
  (let ((o-face (make-overlay 1 10))
        (o-evap (make-overlay 3 8)))
    (overlay-put o-face 'face 'bold)
    (overlay-put o-evap 'evaporate t)
    (let ((r1 (list (get-char-property 1 'fontified)
                    (get-char-property 4 'fontified)
                    (get-char-property 7 'fontified)))
          (o-font (make-overlay 4 5)))
      (overlay-put o-font 'fontified 'from-ov)
      (let ((r2 (list (get-char-property 4 'fontified)
                      (get-char-property 5 'fontified))))
        (delete-overlay o-font)
        (put 'cat-914 'fontified 'from-cat)
        (let ((o-cat (make-overlay 5 6)))
          (overlay-put o-cat 'category 'cat-914)
          (let ((r3 (list (get-char-property 4 'fontified)
                          (get-char-property 5 'fontified)
                          (get-char-property 6 'fontified))))
            (delete-overlay o-cat)
            (let ((o-alias (make-overlay 6 7)))
              (overlay-put o-alias 'my-font-914 'from-alias)
              (let ((r4 (let ((char-property-alias-alist '((fontified my-font-914))))
                          (list (get-char-property 5 'fontified)
                                (get-char-property 6 'fontified))))
                    (r5 (list (get-char-property 6 'fontified))))
                (list r1 r2 r3 r4 r5)))))))))"#,
        expect,
    );
}
