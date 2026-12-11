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

#[test]
fn before_change_hook_error_leaves_range_markers_chained() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // A hook that deletes over the range and then signals: GNU leaves the three markers chained
    // (insdel.c 2363-2368), so a caught error still sees `marker-buffer` non-nil.
    common::assert_oracle_parity_expect(
        r#"(let (results)
 (with-temp-buffer
   (insert "1234567890")
   (setq buffer-undo-list nil)
   (let ((before-change-functions
          (list (lambda (_b _e) (delete-region 1 6) (error "boom")))))
     (condition-case nil (delete-region 2 5) (error nil)))
   (mapcar (lambda (e)
             (if (markerp (car-safe e)) (list 'marker (cdr e) (and (marker-buffer (car e)) t)) e))
           buffer-undo-list)))"#,
        expect_test::expect![[
            r#""OK ((\"12345\" . 1) (marker -1 t) (marker -1 t) (marker -4 t))""#
        ]],
    );
}

#[test]
fn before_change_functions_receives_marker_positions_after_first_change_hook() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GNU passes FETCH_START/FETCH_END to before-change-functions: first-change-hook inserted "ab"
    // at 1, so (2 5) arrives as (4 7).
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
   (insert "1234567890")
   (set-buffer-modified-p nil)
   (setq buffer-undo-list nil)
   (let* (args
          (first-change-hook (list (lambda () (goto-char 1) (insert "ab"))))
          (before-change-functions (list (lambda (b e) (push (list b e) args)))))
     (delete-region 2 5)
     (list args (buffer-string) buffer-undo-list)))"#,
        expect_test::expect![[r#""OK (((4 7)) \"ab1567890\" ((\"234\" . 4) (1 . 3) (t . 0)))""#]],
    );
}

#[test]
fn first_change_hook_alone_records_range_markers_in_an_unmodified_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // Unmodified buffer, first-change-hook deletes over the range, before-change-functions nil or
    // set: the start/end markers are made on the first-change path.
    common::assert_oracle_parity_expect(
        r#"(let (results)
 (dolist (bcf '(nil t))
   (with-temp-buffer
     (insert "1234567890")
     (set-buffer-modified-p nil)
     (setq buffer-undo-list nil)
     (let ((first-change-hook (list (lambda () (delete-region 1 6))))
           (before-change-functions (and bcf (list #'ignore))))
       (delete-region 2 5)
       (push (list (buffer-string)
                   (mapcar (lambda (e)
                             (if (markerp (car-safe e)) (list 'marker (cdr e) (and (marker-buffer (car e)) t)) e))
                           buffer-undo-list))
             results))))
 (nreverse results))"#,
        expect_test::expect![[
            r#""OK ((\"90\" ((\"678\" . 1) (\"12345\" . 1) (marker -1 nil) (marker -1 nil) (marker -4 nil) (t . 0))) (\"90\" ((\"678\" . 1) (\"12345\" . 1) (marker -1 nil) (marker -1 nil) (marker -4 nil) (t . 0))))""#
        ]],
    );
}

#[test]
fn before_change_functions_gets_nil_for_markers_of_a_buffer_first_change_hook_killed() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // FETCH_START/FETCH_END are `Fmarker_position` of the start/end markers, so
    // when `first-change-hook` kills the buffer the hook gets nil, not the old
    // numbers; GNU then signals "Marker does not point anywhere".
    common::assert_oracle_parity_expect(
        r#"(let (got err)
 (let ((b (generate-new-buffer "fetch-killed")))
   (with-current-buffer b
     (insert "1234567890")
     (set-buffer-modified-p nil)
     (setq buffer-undo-list nil)
     (let ((first-change-hook (list (lambda () (kill-buffer b))))
           (before-change-functions
            (list (lambda (s e) (setq got (list s e (buffer-live-p b)))))))
       (setq err (condition-case nil (progn (delete-region 2 5) nil) (error t))))))
 (list got err))"#,
        expect_test::expect![[r#""OK ((nil nil nil) t)""#]],
    );
}

#[test]
fn before_change_functions_gets_nil_for_an_end_marker_first_change_hook_detached() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // first-change-hook finds the end marker through its undo entry and detaches
    // it, so FETCH_END is nil while FETCH_START is still a position.
    common::assert_oracle_parity_expect(
        r#"(with-temp-buffer
 (insert "1234567890")
 (set-buffer-modified-p nil)
 (setq buffer-undo-list nil)
 (let* (args
        (first-change-hook
         (list (lambda ()
                 (delete-region 1 6)
                 (dolist (e buffer-undo-list)
                   (when (and (markerp (car-safe e)) (eql (cdr e) -4))
                     (set-marker (car e) nil))))))
        (before-change-functions (list (lambda (b e) (push (list b e) args)))))
   (list (condition-case err (progn (delete-region 2 5) 'ok) (error err))
         args (buffer-string))))"#,
        expect_test::expect![[r#""OK (ok ((1 nil)) \"90\")""#]],
    );
}
