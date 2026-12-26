//! Oracle parity tests for GNU `merge_face_ref` (`src/xfaces.c:2700-3026`)
//! as exposed through `face-attributes-as-vector` (`src/xfaces.c:5363-5373`).
//!
//! Regression coverage for Issue #1318 (`magit-branch-remote-head` passes
//! `'((:box t))` from `(((supports (:box t))) ...)` to
//! `display-supports-face-attributes-p`, which shares GNU `merge_face_ref`
//! with `face-attributes-as-vector`).

#[test]
fn oracle_face_attributes_as_vector_nested_lists_and_named_faces() {
    let form = r#"(list
  (face-attributes-as-vector '(:box t))
  (face-attributes-as-vector '((:box t)))
  (face-attributes-as-vector 'bold)
  (face-attributes-as-vector "bold")
  (face-attributes-as-vector '(bold (:box t)))
  (face-attributes-as-vector '(((:box t)) ((:underline t)))))"#;
    let expect = expect_test::expect![[
        r#""OK ([unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified 1 unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified 1 unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified bold unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified bold unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified bold unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified 1 unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified t unspecified unspecified unspecified unspecified unspecified unspecified 1 unspecified unspecified unspecified unspecified unspecified])""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_attributes_as_vector_precedence_legacy_cons_and_filtered() {
    let form = r#"(list
  (face-attributes-as-vector '((:foreground "red") (:foreground "blue")))
  (face-attributes-as-vector '(:foreground "red" :foreground "blue"))
  (face-attributes-as-vector '(foreground-color . "red"))
  (face-attributes-as-vector '((foreground-color . "red")))
  (face-attributes-as-vector '(background-color . "blue"))
  (face-attributes-as-vector '((:foreground unspecified) (:foreground "red")))
  (face-attributes-as-vector '(:filtered nil (:foreground "red")))
  (face-attributes-as-vector '(:filtered (:window foo bar) (:foreground "red"))))"#;
    let expect = expect_test::expect![[
        r#""OK ([unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"blue\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"blue\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified])""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_attributes_as_vector_inherit_reset_alias_and_remapping() {
    let form = r#"(progn
  (defface oracle-fr-parent '((t :foreground "green" :weight bold)) "doc")
  (defface oracle-fr-child '((t :inherit oracle-fr-parent :box t)) "doc")
  (defface oracle-fr-reset '((t :weight reset :box reset)) "doc")
  (put 'oracle-fr-alias 'face-alias 'oracle-fr-parent)
  (put 'oracle-fr-cyc-a 'face-alias 'oracle-fr-cyc-b)
  (put 'oracle-fr-cyc-b 'face-alias 'oracle-fr-cyc-a)
  (list
    (face-attributes-as-vector '(:inherit bold :box t))
    (face-attributes-as-vector '(:inherit (bold italic) :foreground "red"))
    (face-attributes-as-vector 'oracle-fr-child)
    (face-attributes-as-vector 'oracle-fr-reset)
    (face-attributes-as-vector 'oracle-fr-alias)
    (equal (face-attributes-as-vector 'oracle-fr-cyc-a)
           (face-attributes-as-vector 'default))
    (let ((face-remapping-alist '((bold :foreground "magenta"))))
      (face-attributes-as-vector 'bold))))"#;
    let expect = expect_test::expect![[
        r#""OK ([unspecified unspecified unspecified unspecified unspecified bold unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified 1 unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified bold italic unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified bold unspecified unspecified unspecified \"green\" unspecified unspecified unspecified unspecified 1 unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified normal unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified nil unspecified nil unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified bold unspecified unspecified unspecified \"green\" unspecified unspecified unspecified unspecified unspecified unspecified nil unspecified unspecified unspecified] t [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"magenta\" unspecified unspecified unspecified unspecified unspecified unspecified nil unspecified unspecified unspecified])""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_attributes_as_vector_heights_validation_and_font_clear() {
    let form = r#"(list
  (face-attributes-as-vector '((:height 1.5) (:height 120)))
  (face-attributes-as-vector '((:height 1.5) (:height 2.0)))
  (face-attributes-as-vector '((:height (lambda (h) (+ h 10))) (:height 120)))
  (face-attributes-as-vector '((:height (lambda (h) "bad")) (:height 120)))
  (face-attributes-as-vector '((:height (lambda (h) (error "boom"))) (:height 120)))
  (face-attributes-as-vector '(:box -1))
  (face-attributes-as-vector '(:box 0))
  (face-attributes-as-vector '(:weight bogus :slant bogus :width bogus :inverse-video foo :extend foo :foreground 123 :weight reset))
  (face-attributes-as-vector '(:foreground "red" :background))
  (face-attributes-as-vector (cons :foreground (cons "red" "tail")))
  (let ((v (face-attributes-as-vector (list :font (font-spec :family "Monospace" :weight 'bold) :family "Serif"))))
    (list (font-get (aref v 15) :family) (font-get (aref v 15) :weight) (aref v 1))))"#;
    let expect = expect_test::expect![[
        r#""OK ([unspecified unspecified unspecified unspecified 180 unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified 3.0 unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified 130 unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified 120 unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified 120 unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified -1 unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] [unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified \"red\" unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] (nil bold \"Serif\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_attributes_as_vector_safe_call_eq_filters_cycles_and_long_lists() {
    let form = r#"(list
  (catch 'done
    (face-attributes-as-vector (list :height (lambda (_) (throw 'done 42)))))
  (let ((seen nil))
    (face-attributes-as-vector (list :height (lambda (_) (setq seen inhibit-redisplay) 120)))
    seen)
  (progn
    (defface oracle-fr-err-h (list (list t :height (lambda (h) (if (eq h 10) 10 (error "boom"))))) "doc")
    (list
      (aref (face-attributes-as-vector 'oracle-fr-err-h) 4)
      (aref (face-attributes-as-vector '(oracle-fr-err-h (:height 2.0))) 4)
      (aref (face-attributes-as-vector '(oracle-fr-err-h (:height 120))) 4)))
  (aref (face-attributes-as-vector (list (make-symbol ":foreground") "red")) 9)
  (let ((symbols-with-pos-enabled t))
    (list
      (aref (face-attributes-as-vector (list (position-symbol :foreground 1) "red")) 9)
      (aref (face-attributes-as-vector (list :box (position-symbol t 1))) 14)))
  (let ((face-filters-always-match t))
    (list
      (aref (face-attributes-as-vector '(:filtered (:window foo bar) (:foreground "red"))) 9)
      (aref (face-attributes-as-vector '(:filtered bogus (:foreground "blue"))) 9)))
  (progn
    (put 'oracle-fr-wparam :filtered nil)
    (face-attributes-as-vector '(:filtered (:window oracle-fr-wparam t) (:foreground "red")))
    (get 'oracle-fr-wparam :filtered))
  (condition-case e
      (face-attributes-as-vector '(:filtered (:window 123 t) (:foreground "red")))
    (error e))
  (progn
    (put 'oracle-fr-al 'face-alias 'bold)
    (let ((face-remapping-alist '((bold (:foreground "red") oracle-fr-al))))
      (let ((v (face-attributes-as-vector 'oracle-fr-al)))
        (list (aref v 5) (aref v 9)))))
  (aref (face-attributes-as-vector (make-list 150 '(:foreground "red"))) 9)
  (let ((ran nil))
    (display-supports-face-attributes-p (list :height (lambda (_) (setq ran t) 120)))
    ran))"#;
    let expect = expect_test::expect![[
        r#""OK (42 t (nil nil 120) unspecified (\"red\" 1) (\"red\" \"blue\") t (wrong-type-argument symbolp 123) (unspecified unspecified) \"red\" nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_attributes_as_vector_font_spec_merge_and_gc_during_height_callback() {
    let form = r#"(list
  (let ((face-remapping-alist
         (list
          (list 'oracle-fr-fs1 :font (font-spec :family "Monospace" :dpi 96 :script 'latin))
          (list 'oracle-fr-fs2 :font (font-spec :weight 'ultrabold :slant 'i :width 'narrow :adstyle "sans" :spacing 100 :size 12)))))
    (let* ((v (face-attributes-as-vector '(oracle-fr-fs2 oracle-fr-fs1)))
           (f (aref v 15)))
      (list
        (aref v 5)
        (aref v 6)
        (aref v 3)
        (font-get f :family)
        (font-get f :dpi)
        (font-get f :script)
        (font-get f :adstyle)
        (font-get f :spacing)
        (font-get f :size))))
  (let ((face-remapping-alist
         (list
          (list 'oracle-fr-fs3 :font (font-spec :weight 'ultrabold :spacing 100 :size 12)))))
    (let* ((v (face-attributes-as-vector 'oracle-fr-fs3))
           (f (aref v 15)))
      (list (aref v 5) (font-get f :spacing) (font-get f :size))))
  (let ((plist nil))
    (setq plist (list :height (lambda (_) (setcdr (cdr plist) nil) (garbage-collect) 120) :foreground "red"))
    (let* ((cell (list (list :background (copy-sequence "blue")) plist))
           (v (face-attributes-as-vector cell)))
      (list (aref v 4) (aref v 9) (aref v 10)))))"#;
    let expect = expect_test::expect![[
        r#""OK ((extra-bold italic condensed nil nil latin sans 100 12) (extra-bold 100 nil) (120 unspecified \"blue\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_attributes_as_vector_list_with_plist_legacy_and_filtered_tails() {
    let form = r#"(list
  (let ((v (face-attributes-as-vector '(bold :foreground "blue"))))
    (list (aref v 5) (aref v 9)))
  (let ((v (face-attributes-as-vector '((:box t) :foreground "blue"))))
    (list (aref v 14) (aref v 9)))
  (let ((v (face-attributes-as-vector '((:box t) foreground-color . "red"))))
    (list (aref v 14) (aref v 9)))
  (let ((v (face-attributes-as-vector '((:box t) :filtered nil (:foreground "red")))))
    (list (aref v 14) (aref v 9)))
  (let ((v (face-attributes-as-vector '((:foreground "green") bold :foreground "blue"))))
    (list (aref v 5) (aref v 9))))"#;
    let expect = expect_test::expect![[
        r#""OK ((bold \"blue\") (1 \"blue\") (1 \"red\") (1 \"red\") (bold \"green\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_make_face_and_copy_face_preserve_uninterned_symbol_identity() {
    let form = r#"(let ((f (make-symbol "neomacs-oracle-uninterned-face-1442"))
      (g (make-symbol "neomacs-oracle-uninterned-copy-1442"))
      (u-bold (make-symbol "bold")))
  (make-face f)
  (set-face-attribute f nil :weight 'bold :foreground "red")
  (copy-face f g)
  (list
   :facep-f (and (facep f) t)
   :facep-g (and (facep g) t)
   :facep-uninterned-bold (and (facep u-bold) t)
   :intern-soft-f (intern-soft "neomacs-oracle-uninterned-face-1442")
   :intern-soft-g (intern-soft "neomacs-oracle-uninterned-copy-1442")
   :facep-interned-f (and (facep (intern "neomacs-oracle-uninterned-face-1442")) t)
   :weight-f (face-attribute f :weight)
   :weight-g (face-attribute g :weight)
   :fg-g (face-attribute g :foreground)
   :id-f (integerp (face-id f))
   :id-g (integerp (face-id g))
   :eq-p (internal-lisp-face-equal-p f g)
   :empty-p (internal-lisp-face-empty-p f)))"#;
    let expect = expect_test::expect![[
        r#""OK (:facep-f t :facep-g t :facep-uninterned-bold nil :intern-soft-f nil :intern-soft-g nil :facep-interned-f nil :weight-f bold :weight-g bold :fg-g \"red\" :id-f t :id-g t :eq-p t :empty-p nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
