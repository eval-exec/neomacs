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

/// GH #948 follow-up:
/// - `get-pos-property` (`src/editfns.c:285-296`): reads `XWINDOW(object)->contents`
///   without `CHECK_LIVE_WINDOW`, so a dead window falls through to
///   `Fget_text_property(pos, prop, nil)` (current-buffer text properties only,
///   ignoring overlays and stickiness), an internal parent window passes its
///   first child window to `Fget_text_property` (`buffer-or-string-p`), and a
///   string OBJECT delegates to `Fget_text_property` (validating bounds and
///   honoring `default-text-properties`).
/// - `next-single-char-property-change` / `previous-single-char-property-change`
///   (`src/textprop.c:809-810, 896-897`): require a buffer when OBJECT is
///   non-nil and non-string (`CHECK_BUFFER`), signalling
///   `(wrong-type-argument bufferp OBJECT)` before validating POSITION.
#[test]
fn oracle_prop_gde_overlay_pos_property_and_single_char_property_change_window_objects() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((safe (lambda (fn)
              (condition-case err
                  (list 'ok (funcall fn))
                (error (list 'err (car err)
                             (if (consp (cdr err))
                                 (list (cadr err)
                                       (cond ((windowp (caddr err)) 'window)
                                             ((bufferp (caddr err)) 'buffer)
                                             (t (caddr err))))
                               (cdr err))))))))
  (save-window-excursion
    (with-temp-buffer
      (insert "hello world")
      (put-text-property 1 6 'face 'bold)
      (put-text-property 1 6 'rear-nonsticky t)
      (let* ((w1 (selected-window))
             (w2 (split-window w1))
             (parent (window-parent w1))
             (ov (make-overlay 1 6))
             (out nil))
        (set-window-buffer w1 (current-buffer))
        (set-window-buffer w2 (current-buffer))
        (overlay-put ov 'face 'italic)
        ;; Live leaf window vs internal parent window vs non-buffer vs string OOR/default.
        (push (cons 'gpp-live-pos3 (funcall safe (lambda () (get-pos-property 3 'face w1)))) out)
        (push (cons 'gpp-live-pos6 (funcall safe (lambda () (get-pos-property 6 'face w1)))) out)
        (push (cons 'gpp-parent (funcall safe (lambda () (get-pos-property 3 'face parent)))) out)
        (push (cons 'gpp-int (funcall safe (lambda () (get-pos-property 3 'face 42)))) out)
        (push (cons 'gpp-str-oor (funcall safe (lambda () (get-pos-property 99 'face "abc")))) out)
        (let ((default-text-properties '(probe fallback)))
          (push (cons 'gpp-str-default (funcall safe (lambda () (get-pos-property 0 'probe "abc")))) out))
        ;; Dead window falls through to current-buffer text properties (ignoring overlays/stickiness).
        (delete-window w2)
        (push (cons 'gpp-dead-pos3 (funcall safe (lambda () (get-pos-property 3 'face w2)))) out)
        (push (cons 'gpp-dead-pos6 (funcall safe (lambda () (get-pos-property 6 'face w2)))) out)
        (with-temp-buffer
          (insert "abcdef")
          (put-text-property 1 6 'face 'underline)
          (push (cons 'gpp-dead-other-curbuf (funcall safe (lambda () (get-pos-property 3 'face w2)))) out))
        ;; next/previous-single-char-property-change reject non-buffer non-string OBJECT with bufferp.
        (push (cons 'nscpc-live-win (funcall safe (lambda () (next-single-char-property-change 1 'face w1)))) out)
        (push (cons 'nscpc-dead-win (funcall safe (lambda () (next-single-char-property-change 1 'face w2)))) out)
        (push (cons 'nscpc-parent-win (funcall safe (lambda () (next-single-char-property-change 1 'face parent)))) out)
        (push (cons 'nscpc-int (funcall safe (lambda () (next-single-char-property-change 1 'face 42)))) out)
        (push (cons 'nscpc-badpos-win (funcall safe (lambda () (next-single-char-property-change 'bad 'face w1)))) out)
        (push (cons 'pscpc-live-win (funcall safe (lambda () (previous-single-char-property-change 11 'face w1)))) out)
        (push (cons 'pscpc-dead-win (funcall safe (lambda () (previous-single-char-property-change 11 'face w2)))) out)
        (push (cons 'pscpc-int (funcall safe (lambda () (previous-single-char-property-change 11 'face 42)))) out)
        (push (cons 'pscpc-badpos-win (funcall safe (lambda () (previous-single-char-property-change 'bad 'face w1)))) out)
        (delete-overlay ov)
        (nreverse out)))))"#;
    let expected = expect_test::expect![[
        r#""OK ((gpp-live-pos3 ok italic) (gpp-live-pos6 ok nil) (gpp-parent err wrong-type-argument (buffer-or-string-p window)) (gpp-int err wrong-type-argument (buffer-or-string-p 42)) (gpp-str-oor err args-out-of-range (99 99)) (gpp-str-default ok fallback) (gpp-dead-pos3 ok bold) (gpp-dead-pos6 ok nil) (gpp-dead-other-curbuf ok underline) (nscpc-live-win err wrong-type-argument (bufferp window)) (nscpc-dead-win err wrong-type-argument (bufferp window)) (nscpc-parent-win err wrong-type-argument (bufferp window)) (nscpc-int err wrong-type-argument (bufferp 42)) (nscpc-badpos-win err wrong-type-argument (bufferp window)) (pscpc-live-win err wrong-type-argument (bufferp window)) (pscpc-dead-win err wrong-type-argument (bufferp window)) (pscpc-int err wrong-type-argument (bufferp 42)) (pscpc-badpos-win err wrong-type-argument (bufferp window)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expected);
}
