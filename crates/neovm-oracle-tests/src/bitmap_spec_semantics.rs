//! Oracle parity tests for GNU `bitmap-spec-p` and the `:stipple` face
//! attribute check that calls it (`src/xfaces.c`).

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_prop_bitmap_spec_p_checks_file_names_and_bitmap_sizes() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // `Fbitmap_spec_p`: any string is a file name.  A list needs WIDTH and
    // HEIGHT fixnums in 1..INT_MAX and a DATA string whose SBYTES hold
    // HEIGHT rows of (WIDTH + 7) / 8 bytes; later elements are ignored.
    let form = r#"(list (bitmap-spec-p "gray3") (bitmap-spec-p "") (bitmap-spec-p nil)
      (bitmap-spec-p 'gray3) (bitmap-spec-p 1)
      (bitmap-spec-p '(8 2 "ab")) (bitmap-spec-p '(8 2 "a"))
      (bitmap-spec-p '(8 2 "abc")) (bitmap-spec-p '(9 1 "ab"))
      (bitmap-spec-p '(9 1 "a")) (bitmap-spec-p '(16 1 "ab"))
      (bitmap-spec-p (list 8 2 (string #xe9)))
      (bitmap-spec-p (list 8 2 (string-to-multibyte (unibyte-string 255))))
      (bitmap-spec-p (list 8 2 (unibyte-string 0 255)))
      (bitmap-spec-p '(0 1 "a")) (bitmap-spec-p '(8 0 "a"))
      (bitmap-spec-p '(-8 2 "ab")) (bitmap-spec-p '(8.0 2 "ab"))
      (bitmap-spec-p (list (expt 2 70) 1 "a"))
      (bitmap-spec-p '(8 2 [1 2]))
      (bitmap-spec-p (list 8 2 (make-bool-vector 16 t)))
      (bitmap-spec-p '(8 2 "ab" extra)) (bitmap-spec-p '(8 2))
      (bitmap-spec-p '(8 2 . "ab")) (bitmap-spec-p '(8 . 2)))"#;
    let expect = expect_test::expect![[
        r#""OK (t t nil nil nil t nil t t nil t t t t nil nil nil nil nil nil nil t nil nil nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_bitmap_spec_p_pins_the_int_max_bound_on_width() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // `RANGED_FIXNUMP (1, width, INT_MAX)`: a 2^28-byte DATA holds one row of
    // INT_MAX columns ((2^31 - 1 + 7) / 8 bytes) and of 2^31 columns (2^28
    // bytes), so only the range check rejects a fixnum just above INT_MAX.
    let form = r#"(let ((data (make-string (ash 1 28) ?a)))
      (list (bitmap-spec-p (list #x7fffffff 1 data))
            (bitmap-spec-p (list #x80000000 1 data))
            (bitmap-spec-p (list #xffffffff 1 data))))"#;
    let expect = expect_test::expect![[r#""OK (t nil nil)""#]];
    // DATA alone is 256 MiB, so GNU signals `memory-full' under the shared
    // 500 MiB address-space cap; 1 GiB leaves room for its heap and mappings.
    crate::common::assert_oracle_parity_expect_with_oracle_address_space_floor_mb(
        form, expect, 1024,
    );
}

#[test]
fn oracle_prop_set_face_attribute_rejects_invalid_stipple() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // `internal-set-lisp-face-attribute`, QCstipple arm: a value that is not
    // nil, a reset value or `bitmap-spec-p` signals through `signal_error`,
    // which spreads a proper list into the error data, and is not stored.
    let form = r#"(progn
  (make-face 'stip-face)
  (let ((try (lambda (value)
               (condition-case err
                   (progn (set-face-attribute 'stip-face nil :stipple value)
                          (list 'ok (face-attribute 'stip-face :stipple)))
                 (error err)))))
    (list (funcall try "gray3")
          (funcall try '(8 2 "ab"))
          (funcall try nil)
          (funcall try 'unspecified)
          (funcall try 42)
          (funcall try 'gray3)
          (funcall try '(8 2 "a"))
          (funcall try '(8 . 2))
          (face-attribute 'stip-face :stipple)
          (funcall try 'reset)
          (condition-case err
              (progn (set-face-attribute 'stip-face nil :stipple :ignore-defface) 'ok)
            (error err))
          (condition-case err (set-face-attribute 'stip-face t :stipple 7) (error err))
          (condition-case err (internal-set-lisp-face-attribute 'stip-face :stipple [1] 0)
            (error err))
          (condition-case err (set-face-stipple 'stip-face 7) (error err))
          (progn (set-face-stipple 'stip-face '(16 1 "ab"))
                 (face-stipple 'stip-face)))))"#;
    let expect = expect_test::expect![[
        r#""OK ((ok \"gray3\") (ok (8 2 \"ab\")) (ok nil) (ok unspecified) (error \"Invalid stipple attribute\" 42) (error \"Invalid stipple attribute\" gray3) (error \"Invalid stipple attribute\" 8 2 \"a\") (error \"Invalid stipple attribute\" (8 . 2)) unspecified (ok reset) ok (error \"Invalid stipple attribute\" 7) (error \"Invalid stipple attribute\" [1]) (error \"Invalid stipple attribute\" 7) (16 1 \"ab\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_inline_face_plist_ignores_invalid_stipple() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // `merge_face_ref`, QCstipple arm: an inline plist keeps a `:stipple` that
    // is nil or `bitmap-spec-p` (elements after DATA included) and ignores any
    // other value without signalling.  `face-attributes-as-vector` runs
    // `merge_face_ref` on the plist; slot 11 is `:stipple`, slot 5 `:weight`.
    let form = r#"(let ((slot (lambda (plist) (aref (face-attributes-as-vector plist) 11))))
      (list (funcall slot '(:stipple qux))
            (funcall slot '(:stipple 5))
            (funcall slot '(:stipple "gray3"))
            (funcall slot '(:stipple (8 2 "ab")))
            (funcall slot '(:stipple (8 2 "ab" extra)))
            (funcall slot '(:stipple (8 2 "ab" . 7)))
            (funcall slot '(:stipple (8 4 "ab")))
            (funcall slot '(:stipple (8 2 "a")))
            (funcall slot '(:stipple nil))
            (funcall slot '(:weight bold))
            (let ((v (face-attributes-as-vector '(:stipple (8 2 "a") :weight bold))))
              (list (aref v 11) (aref v 5)))))"#;
    let expect = expect_test::expect![[
        r#""OK (unspecified unspecified \"gray3\" (8 2 \"ab\") (8 2 \"ab\" extra) (8 2 \"ab\" . 7) unspecified unspecified nil unspecified (unspecified bold))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_face_fontset_attribute_tty_and_inline_plist() {
    // GNU `Finternal_set_lisp_face_attribute` QCfontset arm (src/xfaces.c:3698-3715),
    // `realize_default_face` TTY branch (src/xfaces.c:6045-6046), and
    // `merge_face_ref` anonymous plist (src/xfaces.c:2804-2995).
    let form = r#"(progn
      (make-face 'fs-oracle-face)
      (list
       (face-attribute 'default :fontset)
       (face-attribute 'fs-oracle-face :fontset)
       (progn
         (internal-set-lisp-face-attribute 'fs-oracle-face :fontset "no-such" (selected-frame))
         (face-attribute 'fs-oracle-face :fontset))
       (condition-case e (set-face-attribute 'fs-oracle-face nil :fontset "no-such") (error e))
       (condition-case e (set-face-attribute 'fs-oracle-face t :fontset "fontset-default") (error e))
       (condition-case e (set-face-attribute 'fs-oracle-face t :fontset nil) (error e))
       (condition-case e (set-face-attribute 'fs-oracle-face t :fontset 'unspecified) (error e))
       (progn
         (set-face-attribute 'fs-oracle-face t :fontset 'reset)
         (face-attribute 'fs-oracle-face :fontset t))
       (aref (face-attributes-as-vector '(:fontset "fontset-default")) 17)))"#;
    let expect = expect_test::expect![[
        r#""OK (nil unspecified unspecified (error \"Window system is not in use or not initialized\") (error \"Window system is not in use or not initialized\") (error \"Window system is not in use or not initialized\") (error \"Window system is not in use or not initialized\") reset unspecified)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
