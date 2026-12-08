use super::*;

/// GH #948: `get-char-property-and-overlay` with a live window OBJECT must
/// resolve the text-property fallback against `(window-buffer object)` when no
/// overlay matches, matching GNU `get_char_property_and_overlay`
/// (`src/textprop.c:619-715`).
#[test]
fn oracle_prop_gde_overlay_get_char_property_and_overlay_window_fallback() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((safe (lambda (fn)
              (condition-case err
                  (list 'ok (funcall fn))
                (error (list 'err (car err) (if (consp (cdr err)) (cadr err) (cdr err))))))))
  (save-window-excursion
    (with-temp-buffer
      (insert "hello world")
      (let ((w1 (selected-window))
            (out nil))
        (set-window-buffer w1 (current-buffer))
        ;; 1. GH #948 repro 1: live window, no overlays, no text props.
        (push (cons 'plain (funcall safe (lambda () (get-char-property-and-overlay 1 'face w1)))) out)
        ;; 2. GH #948 repro 2: live window, no overlays, text property present.
        (put-text-property 1 6 'face 'bold)
        (push (cons 'textprop (funcall safe (lambda () (get-char-property-and-overlay 1 'face w1)))) out)
        ;; 3. At point-max and out-of-range.
        (push (cons 'eob (funcall safe (lambda () (get-char-property-and-overlay (point-max) 'face w1)))) out)
        (push (cons 'oor (funcall safe (lambda () (get-char-property-and-overlay (1+ (point-max)) 'face w1)))) out)
        ;; 4. Default text properties at plain char and point-max.
        (let ((default-text-properties '(probe fallback)))
          (push (cons 'default-prop
                      (funcall safe (lambda () (get-char-property-and-overlay 1 'probe w1))))
                out)
          (push (cons 'eob-default
                      (funcall safe (lambda () (get-char-property-and-overlay (point-max) 'probe w1))))
                out))
        ;; 5. Overlay present without matching property falls back to text property.
        (let ((ov0 (make-overlay 1 6)))
          (overlay-put ov0 'help-echo "hi")
          (push (cons 'ov-other-prop
                      (funcall safe (lambda () (get-char-property-and-overlay 1 'face w1))))
                out)
          (delete-overlay ov0))
        ;; 6. Window-specific overlay on w2: matches w2, falls back to w1's buffer text prop on w1,
        ;;    even when `current-buffer` is a different buffer.
        (let* ((w2 (split-window w1))
               (parent (window-parent w1))
               (ov (make-overlay 1 6)))
          (set-window-buffer w2 (current-buffer))
          (overlay-put ov 'face 'italic)
          (overlay-put ov 'window w2)
          (push (cons 'w2-match
                      (funcall safe (lambda ()
                                      (let ((p (get-char-property-and-overlay 1 'face w2)))
                                        (list (car p) (eq (cdr p) ov))))))
                out)
          (push (cons 'w1-fallback
                      (funcall safe (lambda () (get-char-property-and-overlay 1 'face w1))))
                out)
          (with-temp-buffer
            (insert "zzzzz")
            (put-text-property 1 6 'face 'underline)
            (push (cons 'w1-other-curbuf
                        (funcall safe (lambda () (get-char-property-and-overlay 1 'face w1))))
                  out))
          ;; 7. Narrowing in w1's buffer.
          (save-restriction
            (narrow-to-region 2 6)
            (push (cons 'narrow-oor
                        (funcall safe (lambda () (get-char-property-and-overlay 1 'face w1))))
                  out)
            (push (cons 'narrow-ok
                        (funcall safe (lambda () (get-char-property-and-overlay 3 'face w1))))
                  out))
          ;; 8. Non-leaf parent window and deleted window signal window-live-p.
          (push (cons 'parent-win
                      (funcall safe (lambda () (get-char-property-and-overlay 1 'face parent))))
                out)
          (delete-window w2)
          (push (cons 'dead-win
                      (funcall safe (lambda () (get-char-property-and-overlay 1 'face w2))))
                out)
          (delete-overlay ov))
        (nreverse out)))))"#;
    let expected = expect_test::expect![[
        r#""OK ((plain ok (nil)) (textprop ok (bold)) (eob ok (nil)) (oor err args-out-of-range 13) (default-prop ok (fallback)) (eob-default ok (fallback)) (ov-other-prop ok (bold)) (w2-match ok (italic t)) (w1-fallback ok (bold)) (w1-other-curbuf ok (bold)) (narrow-oor err args-out-of-range 1) (narrow-ok ok (bold)) (parent-win err wrong-type-argument window-live-p) (dead-win err wrong-type-argument window-live-p))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expected);
}
