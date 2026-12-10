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

#[test]
fn oracle_scroll_command_uninterned_minus_and_window_buffer_switch() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU `scroll_command` (`src/window.c:6992-7023`):
    // - N5: `EQ (n, Qminus)` classifies whole-window backward scroll; an
    //   uninterned `(make-symbol "-")` is non-whole (`prefix-numeric-value` = 1)
    //   and must match `(scroll-up 1)` under `scroll-preserve-screen-position = t`.
    // - N6: when the selected window's buffer differs from `current-buffer`,
    //   `scroll_command` unconditionally switches to `w->contents` under
    //   `record_unwind_protect_excursion`, restoring caller buffer & point on
    //   both normal return and error.
    let expect = expect_test::expect![[
        r#""OK (((1 6 6 2) (uninterned-minus 6 6 2)) ((beginning-of-buffer t 5) 2 (t 5) 21 (t 5)))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((n5
       (let ((scroll-preserve-screen-position t))
         (mapcar (lambda (arg)
                   (let ((buf (generate-new-buffer "*n5-psp*")))
                     (unwind-protect
                         (with-current-buffer buf
                           (dotimes (i 100) (insert (format "line-%03d\n" i)))
                           (goto-char (point-min))
                           (set-window-buffer (selected-window) buf)
                           (set-window-start (selected-window) 1)
                           (forward-line 5)
                           (let* ((pt-before (line-number-at-pos (point)))
                                  (_ (scroll-up arg))
                                  (pt-after (line-number-at-pos (point)))
                                  (ws-after (line-number-at-pos (window-start))))
                             (list (if (symbolp arg) 'uninterned-minus arg)
                                   pt-before pt-after ws-after)))
                       (kill-buffer buf))))
                 (list 1 (make-symbol "-")))))
      (n6
       (let ((buf-a (generate-new-buffer "*n6-a*"))
             (buf-b (generate-new-buffer "*n6-b*")))
         (unwind-protect
             (progn
               (with-current-buffer buf-a
                 (dotimes (i 100) (insert (format "line-%03d\n" i)))
                 (goto-char (point-min))
                 (setq-local next-screen-context-lines 0))
               (with-current-buffer buf-b
                 (insert "other-1\nother-2\nother-3\n")
                 (goto-char 5)
                 (setq-local next-screen-context-lines 15))
               (set-window-buffer (selected-window) buf-a)
               (set-window-start (selected-window) 1)
               (let* ((err-down
                       (with-current-buffer buf-b
                         (list (condition-case e (scroll-down nil) (error (car e)))
                               (eq (current-buffer) buf-b)
                               (point))))
                      (ws0 (with-current-buffer buf-a (line-number-at-pos (window-start))))
                      (after-up-2
                       (with-current-buffer buf-b
                         (scroll-up 2)
                         (list (eq (current-buffer) buf-b) (point))))
                      (ws1 (with-current-buffer buf-a (line-number-at-pos (window-start))))
                      (after-up-nil
                       (with-current-buffer buf-b
                         (scroll-up nil)
                         (list (eq (current-buffer) buf-b) (point))))
                      (ws2 (with-current-buffer buf-a (line-number-at-pos (window-start)))))
                 (list err-down (- ws1 ws0) after-up-2 (- ws2 ws1) after-up-nil)))
           (kill-buffer buf-a)
           (kill-buffer buf-b)))))
  (list n5 n6))"#,
        expect,
    );
}

#[test]
fn oracle_scroll_command_list_prefix_args_match_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU `scroll_command` (`src/window.c:7007-7015`) + `Fprefix_numeric_value`
    // (`src/callint.c:807-828`): raw list prefix args such as `'(4)` (interactive
    // `C-u C-v`) and `'(16)` scroll by 4 / 16 lines, `'(-4)` and `-4` scroll
    // backward 4 lines, `'-` scrolls a full page backward, and uninterned
    // `(make-symbol "-")` evaluates to 1 in both `prefix-numeric-value` and
    // `scroll-up`.
    let expect = expect_test::expect![[
        r#""OK ((-1 1 4 16 -4 1) ((scroll-up (4) 4) (scroll-up (16) 16) (scroll-up (-4) -4) (scroll-up -4 -4) (scroll-up (foo) 1) (scroll-up uninterned-minus 1) (scroll-up interned-minus -21) (scroll-down (4) -4) (scroll-down (16) -16) (scroll-down -4 4) (scroll-down interned-minus 21)))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (list (prefix-numeric-value '-)
        (prefix-numeric-value (make-symbol "-"))
        (prefix-numeric-value '(4))
        (prefix-numeric-value '(16))
        (prefix-numeric-value '(-4))
        (prefix-numeric-value '(foo)))
  (mapcar
   (lambda (spec)
     (let ((cmd (car spec))
           (arg (cdr spec))
           (buf (generate-new-buffer "*parg*")))
       (unwind-protect
           (with-current-buffer buf
             (dotimes (i 120) (insert (format "line-%03d\n" i)))
             (goto-char (point-min))
             (forward-line 40)
             (set-window-buffer (selected-window) buf)
             (set-window-start (selected-window) (point))
             (forward-line 11)
             (let* ((b-ws (line-number-at-pos (window-start)))
                    (_ (funcall cmd arg))
                    (a-ws (line-number-at-pos (window-start))))
               (list cmd
                     (cond ((null arg) 'nil-arg)
                           ((symbolp arg) (if (eq arg '-) 'interned-minus 'uninterned-minus))
                           (t arg))
                     (- a-ws b-ws))))
         (kill-buffer buf))))
   (list (cons 'scroll-up '(4))
         (cons 'scroll-up '(16))
         (cons 'scroll-up '(-4))
         (cons 'scroll-up -4)
         (cons 'scroll-up '(foo))
         (cons 'scroll-up (make-symbol "-"))
         (cons 'scroll-up '-)
         (cons 'scroll-down '(4))
         (cons 'scroll-down '(16))
         (cons 'scroll-down -4)
         (cons 'scroll-down '-))))"#,
        expect,
    );
}

#[test]
fn oracle_scroll_context_lines_clamped_like_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU `sanitize_next_screen_context_lines` (`src/window.c:6233-6235`):
    // clamps `next-screen-context-lines` to `0..=1_000_000`, so `-5` behaves
    // identically to `0` rather than scrolling 5 lines too far.
    let expect = expect_test::expect![[r#""OK ((-5 24) (0 24) (2 22) (1000000 2))""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(mapcar (lambda (ctx)
  (let ((buf (generate-new-buffer "*nscl*")))
    (unwind-protect
        (with-current-buffer buf
          (dotimes (i 100) (insert (format "line-%03d\n" i)))
          (goto-char (point-min))
          (set-window-buffer (selected-window) buf)
          (set-window-start (selected-window) 1)
          (let ((next-screen-context-lines ctx))
            (scroll-up nil)
            (list ctx (line-number-at-pos (window-start)))))
      (kill-buffer buf))))
  (list -5 0 2 1000000))"#,
        expect,
    );
}
