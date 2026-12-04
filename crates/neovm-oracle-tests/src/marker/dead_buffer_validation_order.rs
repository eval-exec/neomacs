//! GNU marker.c:510-524 decodes BUFFER before checking MARKER and detaches
//! dead targets before validating POSITION. Live targets still validate POSITION.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_marker_dead_buffer_validation_order() {
    let form = r#"(let ((dead (generate-new-buffer " *marker-dead-order*")))
  (kill-buffer dead)
  (with-temp-buffer
    (insert "abc")
    (mapcar
     (lambda (setter)
       (let ((m (copy-marker 2 t)) (detached (make-marker)))
         (list setter
               (condition-case err
                   (list (eq (funcall setter m '(invalid-position) dead) m)
                         (marker-position m) (marker-buffer m)
                         (marker-last-position m) (marker-insertion-type m))
                 (error err))
               (progn
                 (set-marker m 2)
                 (list (condition-case err (funcall setter m '(invalid-position)) (error err))
                       (marker-position m) (eq (marker-buffer m) (current-buffer))))
               (progn
                 (set-marker m 2)
                 (list (eq (funcall setter m nil) m) (marker-position m) (marker-last-position m)))
               (progn
                 (set-marker m 2)
                 (list (eq (funcall setter m detached) m) (marker-position m) (marker-last-position m)))
               (condition-case err (funcall setter 17 '(invalid-position) 23) (error err))
               (condition-case err (funcall setter 17 '(invalid-position) dead) (error err))
               (condition-case err (funcall setter 17 '(invalid-position)) (error err))
               (condition-case err (funcall setter m nil 23) (error err))
               (let ((c (copy-marker detached t)))
                 (list (marker-position c) (marker-buffer c) (marker-insertion-type c))))))
     '(set-marker move-marker))))"#;
    assert_oracle_parity_expect(
        form,
        expect![[
            r#""OK ((set-marker (t nil nil 2 t) ((wrong-type-argument integer-or-marker-p (invalid-position)) 2 t) (t nil 2) (t nil 2) (wrong-type-argument bufferp 23) (wrong-type-argument markerp 17) (wrong-type-argument markerp 17) (wrong-type-argument bufferp 23) (nil nil t)) (move-marker (t nil nil 2 t) ((wrong-type-argument integer-or-marker-p (invalid-position)) 2 t) (t nil 2) (t nil 2) (wrong-type-argument bufferp 23) (wrong-type-argument markerp 17) (wrong-type-argument markerp 17) (wrong-type-argument bufferp 23) (nil nil t)))""#
        ]],
    );
}
