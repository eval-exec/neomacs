//! GNU `internal-set-lisp-face-attribute` accepts a `:stipple` value only
//! when it is nil, a reset value, or `bitmap-spec-p` (src/xfaces.c,
//! QCstipple arm, and `Fbitmap_spec_p`).

/// The cases run in order on one face, so the read after the refused values
/// sees the last value that was stored.
#[test]
fn set_face_attribute_rejects_invalid_stipple_like_gnu() {
    let form = r#"(progn
      (make-face 'stip-face)
      (let ((try (lambda (value)
                   (condition-case err
                       (progn (set-face-attribute 'stip-face nil :stipple value)
                              (list 'ok (face-attribute 'stip-face :stipple)))
                     (error err)))))
        (list
         ;; A file name, a large enough bitmap, nil and the reset values.
         (funcall try "gray3")
         (funcall try '(8 2 "ab"))
         (funcall try nil)
         (funcall try 'unspecified)
         ;; `signal_error' spreads a proper list into the error data and
         ;; keeps any other value whole.
         (funcall try 42)
         (funcall try 'gray3)
         (funcall try '(8 2 "a"))
         (funcall try '(8 . 2))
         ;; The refused values were not stored.
         (face-attribute 'stip-face :stipple)
         (funcall try 'reset)
         (condition-case err
             (progn (set-face-attribute 'stip-face nil :stipple :ignore-defface) 'ok)
           (error err))
         ;; The new-frame defaults and `set-face-stipple' are checked too.
         (condition-case err (set-face-attribute 'stip-face t :stipple 7) (error err))
         (condition-case err (internal-set-lisp-face-attribute 'stip-face :stipple [1] 0)
           (error err))
         (condition-case err (set-face-stipple 'stip-face 7) (error err))
         (progn (set-face-stipple 'stip-face '(16 1 "ab"))
                (face-stipple 'stip-face)))))"#;
    assert_eq!(
        crate::test_utils::runtime_startup_eval_one(form),
        concat!(
            r#"OK ((ok "gray3")"#,
            r#" (ok (8 2 "ab"))"#,
            r#" (ok nil)"#,
            r#" (ok unspecified)"#,
            r#" (error "Invalid stipple attribute" 42)"#,
            r#" (error "Invalid stipple attribute" gray3)"#,
            r#" (error "Invalid stipple attribute" 8 2 "a")"#,
            r#" (error "Invalid stipple attribute" (8 . 2))"#,
            r#" unspecified"#,
            r#" (ok reset)"#,
            r#" ok"#,
            r#" (error "Invalid stipple attribute" 7)"#,
            r#" (error "Invalid stipple attribute" [1])"#,
            r#" (error "Invalid stipple attribute" 7)"#,
            r#" (16 1 "ab"))"#,
        )
    );
}

/// An inline face plist (`merge_face_ref`, QCstipple arm) stores a `:stipple`
/// that is nil or `bitmap-spec-p`, trailing elements included, and ignores any
/// other value: no signal, the attribute stays `unspecified`, and the other
/// attributes of the plist still apply.  Slot 11 is `:stipple`, slot 5 `:weight`.
#[test]
fn inline_face_plist_ignores_invalid_stipple_like_gnu() {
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
    assert_eq!(
        crate::test_utils::runtime_startup_eval_one(form),
        r#"OK (unspecified unspecified "gray3" (8 2 "ab") (8 2 "ab" extra) (8 2 "ab" . 7) unspecified unspecified nil unspecified (unspecified bold))"#
    );
}
