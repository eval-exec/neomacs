//! Oracle parity for the text-property control variables the casing /
//! expansion inheritance path reads.
//!
//! GNU's C reads go through the DEFVAR C globals that
//! `set_buffer_internal_2` (src/buffer.c:2342ff) swaps for the current
//! buffer's forwarded binding and that `specbind` writes for a dynamic
//! `let` (src/eval.c:3674ff, src/data.c find_symbol_value):
//!   text-property-default-nonsticky  DEFVAR_LISP src/textprop.c:2417,
//!     Fmake_variable_buffer_local :2430, read `Vtext_property_default_-
//!     nonsticky` src/intervals.c:878/1064/1120;
//!   char-property-alias-alist        DEFVAR_LISP src/textprop.c:2403,
//!     read src/intervals.c:1733 (made buffer-local by font-core.el);
//!   default-text-properties          DEFVAR_LISP src/textprop.c:2397,
//!     read src/intervals.c:1741-1742 (local in enriched-mode).
//! Each class gets a setq-local case, a dynamic-let case that overrides a
//! local binding, and a default-read control. The expects are GNU 31.1
//! answers recorded with NEOVM_ORACLE_MODE=refresh UPDATE_EXPECT=1.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_prop_casing_textprop_default_nonsticky_setq_local() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq-local text-property-default-nonsticky '((syntax-table . nil)))
  (insert "ß")
  (put-text-property 1 2 'syntax-table (string-to-syntax "w"))
  (upcase-region 1 2)
  (list (buffer-string)
        (get-text-property 1 'syntax-table)
        (get-text-property 2 'syntax-table)))
"#;
    let expect = expect_test::expect![[r#""OK (#(\"SS\" 0 2 (syntax-table (2))) (2) (2))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_textprop_default_nonsticky_dynamic_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq-local text-property-default-nonsticky '((syntax-table . t)))
  (let ((text-property-default-nonsticky '((syntax-table . nil))))
    (insert "ß")
    (put-text-property 1 2 'syntax-table (string-to-syntax "w"))
    (upcase-region 1 2)
    (list (buffer-string)
          (get-text-property 1 'syntax-table)
          (get-text-property 2 'syntax-table))))
"#;
    let expect = expect_test::expect![[r#""OK (#(\"SS\" 0 2 (syntax-table (2))) (2) (2))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_textprop_default_nonsticky_default_control() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (insert "ß")
  (put-text-property 1 2 'syntax-table (string-to-syntax "w"))
  (upcase-region 1 2)
  (list (buffer-string)
        (get-text-property 1 'syntax-table)
        (get-text-property 2 'syntax-table)))
"#;
    let expect = expect_test::expect![[r#""OK (#(\"SS\" 1 2 (syntax-table (2))) nil (2))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_char_property_alias_alist_setq_local() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq-local char-property-alias-alist '((front-sticky my-front)))
  (insert "ßx")
  (put-text-property 1 2 'my-front t)
  (put-text-property 1 2 'my-prop 'val)
  (put-text-property 2 3 'my-prop 'right)
  (upcase-region 1 2)
  (list (buffer-string)
        (get-text-property 1 'my-prop)
        (get-text-property 2 'my-prop)
        (get-text-property 3 'my-prop)))
"#;
    let expect = expect_test::expect![[
        r#""OK (#(\"SSx\" 0 1 (front-sticky (my-prop my-front) my-prop val my-front t) 1 2 (my-prop val my-front t) 2 3 (my-prop right)) val val right)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_char_property_alias_alist_dynamic_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq-local char-property-alias-alist nil)
  (let ((char-property-alias-alist '((front-sticky my-front))))
    (insert "ßx")
    (put-text-property 1 2 'my-front t)
    (put-text-property 1 2 'my-prop 'val)
    (put-text-property 2 3 'my-prop 'right)
    (upcase-region 1 2)
    (list (buffer-string)
          (get-text-property 1 'my-prop)
          (get-text-property 2 'my-prop)
          (get-text-property 3 'my-prop))))
"#;
    let expect = expect_test::expect![[
        r#""OK (#(\"SSx\" 0 1 (front-sticky (my-prop my-front) my-prop val my-front t) 1 2 (my-prop val my-front t) 2 3 (my-prop right)) val val right)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_char_property_alias_alist_default_control() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (insert "ßx")
  (put-text-property 1 2 'my-front t)
  (put-text-property 1 2 'my-prop 'val)
  (put-text-property 2 3 'my-prop 'right)
  (upcase-region 1 2)
  (list (buffer-string)
        (get-text-property 1 'my-prop)
        (get-text-property 2 'my-prop)
        (get-text-property 3 'my-prop)))
"#;
    let expect = expect_test::expect![[
        r#""OK (#(\"SSx\" 1 2 (my-prop val my-front t) 2 3 (my-prop right)) nil val right)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_default_text_properties_setq_local() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq-local default-text-properties '(front-sticky t))
  (insert "ßx")
  (put-text-property 1 2 'my-prop 'val)
  (put-text-property 2 3 'my-prop 'right)
  (upcase-region 1 2)
  (list (buffer-string)
        (get-text-property 1 'my-prop)
        (get-text-property 2 'my-prop)
        (get-text-property 3 'my-prop)))
"#;
    let expect = expect_test::expect![[
        r#""OK (#(\"SSx\" 0 1 (front-sticky (my-prop) my-prop val) 1 2 (my-prop val) 2 3 (my-prop right)) val val right)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_casing_default_text_properties_dynamic_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq-local default-text-properties nil)
  (let ((default-text-properties '(front-sticky t)))
    (insert "ßx")
    (put-text-property 1 2 'my-prop 'val)
    (put-text-property 2 3 'my-prop 'right)
    (upcase-region 1 2)
    (list (buffer-string)
          (get-text-property 1 'my-prop)
          (get-text-property 2 'my-prop)
          (get-text-property 3 'my-prop))))
"#;
    let expect = expect_test::expect![[
        r#""OK (#(\"SSx\" 0 1 (front-sticky (my-prop) my-prop val) 1 2 (my-prop val) 2 3 (my-prop right)) val val right)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// defvaralias reads the base's boundness and the alias's value the way GNU
// does (`Fboundp` / `find_symbol_value`, src/eval.c:679-690): a base with a
// buffer-local binding but a void default is BOUND, so the migration into
// its default must not run.

#[test]
fn oracle_prop_defvaralias_base_buffer_local_void_default() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (setq gdm-alias-new 'v)
  (setq-local gdm-alias-base 'local)
  (defvaralias 'gdm-alias-new 'gdm-alias-base)
  (list (boundp 'gdm-alias-base)
        (condition-case e (default-value 'gdm-alias-base) (error (car e)))
        (symbol-value 'gdm-alias-base)
        (symbol-value 'gdm-alias-new)
        (condition-case e (default-value 'gdm-alias-new) (error (car e)))))
"#;
    let expect = expect_test::expect![[r#""OK (t void-variable local local void-variable)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_defvaralias_base_let_over_buffer_local() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (defvar gdm-alias2-base)
  (setq gdm-alias2-new 'v)
  (setq-local gdm-alias2-base 'local)
  (let ((gdm-alias2-base 'letval))
    (defvaralias 'gdm-alias2-new 'gdm-alias2-base)
    (list (boundp 'gdm-alias2-base)
          (condition-case e (default-value 'gdm-alias2-base) (error (car e)))
          (symbol-value 'gdm-alias2-base)
          (symbol-value 'gdm-alias2-new))))
"#;
    let expect = expect_test::expect![[r#""OK (t void-variable letval letval)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_single_char_property_change_filtered_overlays_and_aliases() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(list
  ;; 1. Dense unrelated face overlays + text props, absent target prop
  (with-temp-buffer
    (insert "0123456789abcdefghij")
    (dotimes (i 10)
      (let ((ov (make-overlay (+ 1 (* i 2)) (+ 3 (* i 2)))))
        (overlay-put ov 'face 'bold))
      (put-text-property (+ 1 (* i 2)) (+ 2 (* i 2)) 'face 'italic))
    (list
      (next-single-char-property-change 1 'cursor-sensor-functions)
      (next-single-char-property-change 1 'cursor-sensor-functions nil 12)
      (previous-single-char-property-change 21 'cursor-sensor-functions)
      (previous-single-char-property-change 21 'cursor-sensor-functions nil 8)))
  ;; 2. Target overlay at byte 0 (pos 1) and mid-buffer amidst unrelated face overlays + zero-length overlay
  (with-temp-buffer
    (insert "αβγδεζηθικλμνξοπ")
    (let ((ov0 (make-overlay 1 4))
          (ov-face (make-overlay 2 12))
          (ov-zero (make-overlay 7 7))
          (ov-mid (make-overlay 10 13)))
      (overlay-put ov0 'cursor-sensor-functions 's0)
      (overlay-put ov-face 'face 'highlight)
      (overlay-put ov-zero 'cursor-sensor-functions 'zero)
      (overlay-put ov-mid 'cursor-sensor-functions 's1)
      (list
        (next-single-char-property-change 1 'cursor-sensor-functions)
        (next-single-char-property-change 4 'cursor-sensor-functions)
        (next-single-char-property-change 10 'cursor-sensor-functions)
        (previous-single-char-property-change 17 'cursor-sensor-functions)
        (previous-single-char-property-change 13 'cursor-sensor-functions)
        (previous-single-char-property-change 10 'cursor-sensor-functions)
        (previous-single-char-property-change 4 'cursor-sensor-functions))))
  ;; 3. Category indirection + char-property-alias-alist + default-text-properties + narrowing
  (with-temp-buffer
    (put 'b914-cat 'cursor-sensor-functions 'from-cat)
    (setq-local char-property-alias-alist '((cursor-sensor-functions my-sensor)))
    (setq-local default-text-properties '(cursor-sensor-functions from-default))
    (insert "0123456789abcdefghij")
    (let ((ov-cat (make-overlay 3 6))
          (ov-alias (make-overlay 11 14))
          (ov-face (make-overlay 1 20)))
      (overlay-put ov-cat 'category 'b914-cat)
      (overlay-put ov-alias 'my-sensor 'from-alias)
      (overlay-put ov-face 'face 'bold)
      (put-text-property 7 9 'my-sensor 'tp-alias)
      (list
        (next-single-char-property-change 1 'cursor-sensor-functions)
        (next-single-char-property-change 3 'cursor-sensor-functions)
        (next-single-char-property-change 6 'cursor-sensor-functions)
        (next-single-char-property-change 7 'cursor-sensor-functions)
        (next-single-char-property-change 9 'cursor-sensor-functions)
        (next-single-char-property-change 11 'cursor-sensor-functions)
        (previous-single-char-property-change 21 'cursor-sensor-functions)
        (previous-single-char-property-change 14 'cursor-sensor-functions)
        (previous-single-char-property-change 11 'cursor-sensor-functions)
        (previous-single-char-property-change 9 'cursor-sensor-functions)
        (previous-single-char-property-change 7 'cursor-sensor-functions)
        (previous-single-char-property-change 6 'cursor-sensor-functions)
        (previous-single-char-property-change 3 'cursor-sensor-functions)
        (save-restriction
          (narrow-to-region 4 13)
          (list
            (next-single-char-property-change 4 'cursor-sensor-functions)
            (next-single-char-property-change 9 'cursor-sensor-functions)
            (previous-single-char-property-change 13 'cursor-sensor-functions)
            (previous-single-char-property-change 11 'cursor-sensor-functions))))))
  ;; 4. Overlay masking a text-property boundary when stepping backward from the text-prop end
  (with-temp-buffer
    (insert "0123456789abcdefghij")
    (put-text-property 5 11 'cursor-sensor-functions 'tp-val)
    (let ((ov-mask (make-overlay 8 15)))
      (overlay-put ov-mask 'cursor-sensor-functions 'ov-val)
      (list
        (previous-single-char-property-change 15 'cursor-sensor-functions)
        (previous-single-char-property-change 11 'cursor-sensor-functions)
        (previous-single-char-property-change 8 'cursor-sensor-functions)
        (next-single-char-property-change 5 'cursor-sensor-functions)
        (next-single-char-property-change 8 'cursor-sensor-functions))))
  ;; 5. Adjacent 1-char text property [3, 4) searched backward from 4
  (with-temp-buffer
    (insert "abcdef")
    (put-text-property 3 4 'cursor-sensor-functions 'hit)
    (list
      (previous-single-char-property-change 4 'cursor-sensor-functions)
      (previous-single-char-property-change 5 'cursor-sensor-functions)
      (next-single-char-property-change 3 'cursor-sensor-functions)))
  ;; 6. Circular char-property-alias-alist tail with direct property hit
  (with-temp-buffer
    (insert "abcdef")
    (let ((ring (list 'my-alias)))
      (setcdr ring ring)
      (setq-local char-property-alias-alist (list (cons 'cursor-sensor-functions ring)))
      (let ((ov (make-overlay 2 5)))
        (overlay-put ov 'cursor-sensor-functions 'direct)
        (get-char-property 2 'cursor-sensor-functions))))
  ;; 7. Circular outer char-property-alias-alist with direct overlay/text hit
  (list
    (with-temp-buffer
      (insert "abcdef")
      (let ((ov (make-overlay 2 5)))
        (overlay-put ov 'priority 1)
        (overlay-put ov 'cursor-sensor-functions 'direct-outer)
        (let ((outer (list (cons 'other '(x)))))
          (setcdr outer outer)
          (setq-local char-property-alias-alist outer)
          (get-char-property 2 'cursor-sensor-functions))))
    (with-temp-buffer
      (insert "abcdef")
      (put-text-property 2 5 'cursor-sensor-functions 'direct-tp)
      (let ((outer (list (cons 'other '(x)))))
        (setcdr outer outer)
        (setq-local char-property-alias-alist outer)
        (get-char-property 2 'cursor-sensor-functions))))
  ;; 8. Cross-buffer OBJECT uses target buffer's local char-property-alias-alist
  (let ((buf-a (generate-new-buffer " *b914-a*"))
        (buf-b (generate-new-buffer " *b914-b*")))
    (unwind-protect
        (progn
          (with-current-buffer buf-b
            (insert "abcdef")
            (setq-local char-property-alias-alist '((cursor-sensor-functions b914-cross-alias)))
            (put-text-property 3 5 'b914-cross-alias 'cross-hit))
          (with-current-buffer buf-a
            (list
              (next-single-char-property-change 1 'cursor-sensor-functions buf-b)
              (previous-single-char-property-change 7 'cursor-sensor-functions buf-b))))
      (kill-buffer buf-a)
      (kill-buffer buf-b))))
"#;
    let expect = expect_test::expect![[
        r#""OK ((21 12 1 8) (4 10 13 13 10 4 1) (3 6 7 9 11 14 14 11 9 7 6 3 1 (6 11 11 9)) (8 8 5 8 15) (3 4 4) direct (direct-outer direct-tp) (3 5))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
