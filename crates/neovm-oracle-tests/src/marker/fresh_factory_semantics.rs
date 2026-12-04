//! Fresh point/min/max markers preserve paired anchors, affinity and weak GC.
//!
//! GNU emacs-31.1 a360712c9d272d950d8d8255ef74570f7e90b7d9:
//! editfns.c point/min/max constructors use build_marker with paired bounds;
//! alloc.c removes unmarked weak chain nodes before vector sweep. Canonical
//! GNU and the frozen main baseline printed this same form/result. This is a
//! preservation row; the absent-node scan cost regression is tested separately.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_fresh_marker_factories_preserve_semantics_and_weak_gc() {
    let form = r#"(progn
  (defun pb-fresh-marker-state (marker)
    (list (marker-position marker)
          (position-bytes (marker-position marker))
          (marker-insertion-type marker)
          (eq (marker-buffer marker) (current-buffer))))
  (defun pb-fresh-marker-ephemerals (table)
    ;; The helper's frame has returned before collection. No marker result
    ;; escapes except through weak keys; values never reference their keys.
    (dotimes (_ 16)
      (puthash (point-marker) 'point table)
      (puthash (point-min-marker) 'min table)
      (puthash (point-max-marker) 'max table))
    nil)
  (list
   (cons 'narrowed-multibyte-constructors
         (with-temp-buffer
           (setq buffer-undo-list t)
           (insert "aあbc")
           (narrow-to-region 2 4)
           (goto-char 3)
           (let ((point (point-marker))
                 (min (point-min-marker))
                 (max (point-max-marker)))
             (let ((before (mapcar #'pb-fresh-marker-state (list point min max))))
               (insert "é")
               (let ((inserted (mapcar #'pb-fresh-marker-state (list point min max))))
                 (delete-region 2 4)
                 (list before inserted
                       (mapcar #'pb-fresh-marker-state (list point min max))
                       (point-min) (point-max)))))))
   (cons 'insert-delete-affinity
         (with-temp-buffer
           (setq buffer-undo-list t)
           (insert "abcd")
           (goto-char 3)
           (let ((before (point-marker)) (after (point-marker)))
             (set-marker-insertion-type after 'truthy)
             (insert "XY")
             (let ((inserted (list (marker-position before) (marker-position after)
                                   (marker-insertion-type before)
                                   (marker-insertion-type after))))
               (delete-region 2 5)
               (list inserted (marker-position before) (marker-position after)
                     (buffer-string))))))
   (cons 'set-marker-cross-buffer-and-copy
         (let ((source (generate-new-buffer " *pb-fresh-source*"))
               (target (generate-new-buffer " *pb-fresh-target*")))
           (unwind-protect
               (progn
                 (with-current-buffer source
                   (setq buffer-undo-list t)
                   (insert "aあbc"))
                 (with-current-buffer target
                   (setq buffer-undo-list t)
                   (insert "wxyz"))
                 (with-current-buffer source
                   (goto-char 3)
                   (let ((marker (point-marker)))
                     (let ((same (eq (set-marker marker 2 source) marker))
                           (cross (eq (set-marker marker 3 target) marker)))
                       (with-current-buffer target
                         (goto-char 1)
                         (insert "é")
                         (let ((copy (copy-marker marker '(non-nil)))
                               (empty (copy-marker nil '(non-nil))))
                           (list same cross
                                 (pb-fresh-marker-state marker)
                                 (pb-fresh-marker-state copy)
                                 (not (eq marker copy))
                                 (marker-position empty) (marker-buffer empty)
                                 (marker-insertion-type empty)
                                 (condition-case error
                                     (copy-marker 'bad-source)
                                   (error error)))))))))
             (kill-buffer source)
             (kill-buffer target))))
   (cons 'unreachable-fresh-weak-keys
         (with-temp-buffer
           ;; Correctness-only GC control, never part of the measured row.
           (let ((gc-cons-threshold most-positive-fixnum))
             (setq buffer-undo-list t)
             (insert "aあbc")
             (narrow-to-region 2 4)
             (goto-char 3)
             (let ((table (make-hash-table :test 'eq :weakness 'key))
                   (point (point-marker))
                   (min (point-min-marker))
                   (max (point-max-marker)))
               (puthash point 'keep-point table)
               (puthash min 'keep-min table)
               (puthash max 'keep-max table)
               (pb-fresh-marker-ephemerals table)
               (let ((before (hash-table-count table)))
                 (garbage-collect)
                 (garbage-collect)
                 (let ((after (hash-table-count table))
                       (kept (list (gethash point table) (gethash min table)
                                   (gethash max table))))
                   ;; Exercise the live chain after the weak nodes disappear.
                   (goto-char 3)
                   (insert "é")
                   (delete-region 2 4)
                   (let ((positions
                          (mapcar #'pb-fresh-marker-state (list point min max))))
                     ;; Another batch may reuse freed storage, but no address
                     ;; identity/reuse timing is asserted through Lisp.
                     (pb-fresh-marker-ephemerals table)
                     (let ((second-before (hash-table-count table)))
                       (garbage-collect)
                       (garbage-collect)
                       (list before after kept positions second-before
                             (hash-table-count table)
                             (mapcar #'pb-fresh-marker-state
                                     (list point min max)))))))))))
   (cons 'constructor-arity-controls
         (list (condition-case error (point-marker nil) (error error))
               (condition-case error (point-min-marker nil) (error error))
               (condition-case error (point-max-marker nil) (error error))))))
"#;
    assert_oracle_parity_expect(
        form,
        expect![[
            r#""OK ((narrowed-multibyte-constructors ((3 5 nil t) (2 2 nil t) (4 6 nil t)) ((3 5 nil t) (2 2 nil t) (5 8 nil t)) ((2 2 nil t) (2 2 nil t) (3 3 nil t)) 2 3) (insert-delete-affinity (3 5 nil t) 2 2 \"acd\") (set-marker-cross-buffer-and-copy t t (4 5 nil t) (4 5 t t) t nil nil t (wrong-type-argument integer-or-marker-p bad-source)) (unreachable-fresh-weak-keys 51 3 (keep-point keep-min keep-max) ((2 2 nil t) (2 2 nil t) (3 3 nil t)) 51 3 ((2 2 nil t) (2 2 nil t) (3 3 nil t))) (constructor-arity-controls (wrong-number-of-arguments point-marker 1) (wrong-number-of-arguments point-min-marker 1) (wrong-number-of-arguments point-max-marker 1)))""#
        ]],
    );
}
