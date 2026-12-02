//! `signal_before_change` keeps its change range in markers that show up in undo.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn before_change_functions_range_markers_are_recorded_by_a_nested_delete() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU's `delete-region-undo-markers-2` shape: the hook deletes over the
    // change range, so the PRESERVE_VALUE marker and the start/end markers
    // that `signal_before_change` makes each get an undo adjustment entry.
    // Markers print as their adjustment only, so the row compares structure.
    common::assert_oracle_parity_expect(
        r#"(let (results)
             (dolist (case '((delete 2 5 1 6) (delete 3 4 1 6) (insert 3 3 1 3)))
               (with-temp-buffer
                 (insert "1234567890")
                 (setq buffer-undo-list nil)
                 (let ((before-change-functions
                        (list (lambda (_b _e) (delete-region (nth 3 case) (nth 4 case))))))
                   (if (eq (car case) 'delete)
                       (delete-region (nth 1 case) (nth 2 case))
                     (goto-char (nth 1 case))
                     (insert "x")))
                 (push (mapcar (lambda (e)
                                 (if (markerp (car-safe e)) (list 'marker (cdr e) (and (marker-buffer (car e)) t)) e))
                               buffer-undo-list)
                       results)))
             (nreverse results))"#,
        expect_test::expect![[
            r#""OK (((\"678\" . 1) (\"12345\" . 1) (marker -1 nil) (marker -1 nil) (marker -4 nil)) ((\"6\" . 1) (\"12345\" . 1) (marker -2 nil) (marker -2 nil) (marker -3 nil)) ((1 . 2) (\"12\" . -1) (marker -2 nil) (marker -2 nil)))""#
        ]],
    );
}
