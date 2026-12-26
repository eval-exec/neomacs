//! Oracle parity tests for `window-text-pixel-size` over `(space ...)` display specs.
//!
//! Covers `:height` forms (`(N)`, `N`, float, `0`), `:width 0`, and `:align-to 0`
//! against attested GNU Emacs 31.1 (`src/xdisp.c:produce_stretch_glyph`,
//! `calc_pixel_width_or_height`).

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_window_text_pixel_size_display_space_height_and_zero_width_specs() {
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

#[test]
fn oracle_text_pixel_size_display_tables() {
    let form = r#"
(list
 ;; 1. buffer-display-table multi-glyph expansion (#1443 reproducer)
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt ?a [?x ?x ?x ?x ?x])
     (setq-local buffer-display-table dt)
     (insert "a b")
     (buffer-text-pixel-size nil nil t)))
 ;; 2. empty vector [] skips character (both with neighbors and alone)
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt ?a [])
     (setq-local buffer-display-table dt)
     (insert "a b")
     (buffer-text-pixel-size nil nil t)))
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt ?a [])
     (setq-local buffer-display-table dt)
     (insert "a")
     (buffer-text-pixel-size nil nil t)))
 ;; 3. window-display-table overrides buffer-display-table for both builtins
 (with-temp-buffer
   (let ((bdt (make-display-table))
         (wdt (make-display-table)))
     (aset bdt ?a [?x ?x ?x ?x ?x])
     (aset wdt ?a [?y ?y])
     (setq-local buffer-display-table bdt)
     (insert "a b")
     (let ((win (selected-window)))
       (set-window-buffer win (current-buffer))
       (unwind-protect
           (progn
             (set-window-display-table win wdt)
             (list (window-text-pixel-size win nil nil t)
                   (buffer-text-pixel-size nil nil t)))
         (set-window-display-table win nil)))))
 ;; 4. standard-display-table fallback (including when buffer-display-table is not DISP_TABLE_P)
 (let ((standard-display-table (make-display-table)))
   (aset standard-display-table ?a [?z ?z ?z ?z])
   (list
    (with-temp-buffer
      (insert "a b")
      (buffer-text-pixel-size nil nil t))
    (with-temp-buffer
      (setq-local buffer-display-table (make-char-table 'syntax-table))
      (insert "a b")
      (buffer-text-pixel-size nil nil t))))
 ;; 5. glyph codes with face and invalid vector entries fall back to space
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt ?a (vector (make-glyph-code ?x 'bold) 'foo -1 ?z))
     (setq-local buffer-display-table dt)
     (insert "a")
     (buffer-text-pixel-size nil nil t)))
 ;; 6. newline remapping: with \n, without \n, and empty []
 (list
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?\n [?$ ?\n])
      (setq-local buffer-display-table dt)
      (insert "ab\ncd")
      (buffer-text-pixel-size nil nil t)))
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?\n [?$ ?#])
      (setq-local buffer-display-table dt)
      (insert "ab\ncd")
      (buffer-text-pixel-size nil nil t)))
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?\n [])
      (setq-local buffer-display-table dt)
      (insert "ab\n")
      (buffer-text-pixel-size nil nil t))))
 ;; 7. tab remapping and tab inside display-table vector
 (list
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?\t [?> ?-])
      (setq-local buffer-display-table dt)
      (insert "a\tb")
      (buffer-text-pixel-size nil nil t)))
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?a [?x ?\t ?y])
      (setq-local buffer-display-table dt)
      (insert "a")
      (buffer-text-pixel-size nil nil t))))
 ;; 8. wide CJK glyphs in display table for both window-text-pixel-size and buffer-text-pixel-size
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt ?a [?中 ?文])
     (setq-local buffer-display-table dt)
     (insert "a b")
     (let ((win (selected-window)))
       (set-window-buffer win (current-buffer))
       (list (window-text-pixel-size win nil nil t)
             (buffer-text-pixel-size nil nil t)))))
 ;; 9. display property beats display table on covered text, while display table applies to display/overlay strings
 (list
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?a [?x ?x ?x ?x ?x])
      (setq-local buffer-display-table dt)
      (insert (propertize "a" 'display "ZZ") "b")
      (buffer-text-pixel-size nil nil t)))
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?a [?x ?x ?x ?x ?x])
      (setq-local buffer-display-table dt)
      (insert (propertize "z" 'display "a"))
      (buffer-text-pixel-size nil nil t)))
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (aset dt ?a [?x ?x ?x ?x ?x])
      (setq-local buffer-display-table dt)
      (insert "z")
      (let ((ov (make-overlay 1 2)))
        (overlay-put ov 'before-string "a"))
      (buffer-text-pixel-size nil nil t))))
 ;; 10. default slot and ASCII vs non-ASCII parent behavior (DISP_CHAR_VECTOR)
 (list
  (with-temp-buffer
    (let ((dt (make-display-table)))
      (set-char-table-range dt t [?D ?D])
      (aset dt ?a [?x])
      (setq-local buffer-display-table dt)
      (insert "ab")
      (buffer-text-pixel-size nil nil t)))
  (with-temp-buffer
    (let ((parent (make-display-table))
          (child (make-display-table)))
      (aset parent ?a [?p ?p ?p ?p])
      (aset parent ?é [?E ?E ?E])
      (set-char-table-parent child parent)
      (setq-local buffer-display-table child)
      (insert "aé")
      (buffer-text-pixel-size nil nil t))))
 ;; 11. mid-line FROM after a display-table-expanded character
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt ?a [?x ?x ?x ?x ?x])
     (setq-local buffer-display-table dt)
     (insert "a b")
     (let ((win (selected-window)))
       (set-window-buffer win (current-buffer))
       (list (window-text-pixel-size win 2 4 t)
             (window-text-pixel-size win 1 2 t))))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((7 . 1) (2 . 1) (0 . 0) ((4 . 1) (4 . 1)) ((6 . 1) (6 . 1)) (4 . 1) ((3 . 2) (6 . 1) (2 . 1)) ((4 . 1) (9 . 1)) ((6 . 1) (6 . 1)) ((3 . 1) (5 . 1) (6 . 1)) ((3 . 1) (4 . 1)) ((2 . 1) (5 . 1)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_window_text_pixel_size_unibyte_display_table_and_overlay_when() {
    let form = r#"
(list
 ;; 1. Unibyte buffer byte #xe5 promotes via BYTE8_TO_CHAR (#x3fffe5)
 (with-temp-buffer
   (set-buffer-multibyte nil)
   (insert (unibyte-string #xe5))
   (let ((dt (make-display-table)))
     (aset dt #x3fffe5 [?A ?B ?C ?D ?E])
     (setq-local buffer-display-table dt)
     (buffer-text-pixel-size nil nil t)))
 ;; 2. Unibyte display string and overlay before-string promote #xe5 -> #x3fffe5
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt #x3fffe5 [?A ?B ?C ?D ?E])
     (setq-local buffer-display-table dt)
     (insert (propertize "z" 'display (unibyte-string #xe5)))
     (buffer-text-pixel-size nil nil t)))
 (with-temp-buffer
   (let ((dt (make-display-table)))
     (aset dt #x3fffe5 [?A ?B ?C ?D ?E])
     (setq-local buffer-display-table dt)
     (insert "z")
     (let ((ov (make-overlay 1 2)))
       (overlay-put ov 'before-string (unibyte-string #xe5)))
     (buffer-text-pixel-size nil nil t)))
 ;; 3. GNU init_iterator captures `it->dp` once: rebinding `buffer-display-table`
 ;;    inside a `when` clause takes effect on the NEXT scan, not mid-scan.
 (with-temp-buffer
   (insert "x")
   (let ((ov (make-overlay 1 2)))
     (overlay-put
      ov 'before-string
      (propertize
       "p" 'display
       '((when (progn
                 (let ((d (make-display-table)))
                   (aset d ?x [?1 ?2 ?3 ?4 ?5 ?6])
                   (setq buffer-display-table d))
                 t)
           "P")))))
   (set-window-buffer (selected-window) (current-buffer))
   (list (window-text-pixel-size (selected-window) (point-min) (point-max) t)
         (window-text-pixel-size (selected-window) (point-min) (point-max) t)))
 ;; 4. In-place `aset` mutation of the active display-table IS visible mid-scan,
 ;;    and clearing `buffer-display-table` + GC keeps the captured table alive.
 (with-temp-buffer
   (let ((d (make-display-table)))
     (setq buffer-display-table d)
     (insert (propertize
              "p" 'display
              `((when (progn
                        (aset ,d ?x [?1 ?2 ?3 ?4 ?5 ?6])
                        (setq buffer-display-table nil)
                        (garbage-collect)
                        t)
                  "P")))
             "x")
     (set-window-buffer (selected-window) (current-buffer))
     (list (window-text-pixel-size (selected-window) (point-min) (point-max) t)
           (window-text-pixel-size (selected-window) (point-min) (point-max) t))))
 ;; 5. Sole reference to buffer-display-table is cleared + GC'd inside `when`:
 ;;    neither a Lisp local nor the text property retains the table, so only
 ;;    the iterator's own root keeps the captured table alive for "x".
 (with-temp-buffer
   (setq-local buffer-display-table
               (let ((dt (make-display-table)))
                 (aset dt ?x [?1 ?2 ?3 ?4 ?5 ?6])
                 dt))
   (insert (propertize
            "p" 'display
            '((when (progn
                      (setq buffer-display-table nil)
                      (garbage-collect)
                      t)
                "P")))
           "x")
   (set-window-buffer (selected-window) (current-buffer))
   (list (window-text-pixel-size (selected-window) (point-min) (point-max) t)
         (window-text-pixel-size (selected-window) (point-min) (point-max) t))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((5 . 1) (5 . 1) (6 . 1) ((2 . 1) (7 . 1)) ((7 . 1) (2 . 1)) ((7 . 1) (2 . 1)))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_uninterned_face_named_default_accepts_relative_height() {
    let form = r#"
(let ((f (make-symbol "default")))
  (make-face f)
  (set-face-attribute f nil :height 1.5 :foreground "red")
  (list (face-attribute f :height)
        (face-attribute f :foreground)
        (numberp (face-attribute 'default :height))
        (not (equal (face-attribute 'default :foreground) "red"))))
"#;

    let expect = expect_test::expect![[r#""OK (1.5 \"red\" t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
