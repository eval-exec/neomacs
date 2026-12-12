//! Oracle parity tests for text properties.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_ok_eq, assert_oracle_parity, eval_oracle_and_neovm};

#[test]
fn oracle_prop_propertize_basic() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK bold""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(get-text-property 0 'face (propertize "hello" 'face 'bold))"#,
        expect,
    );
}

#[test]
fn oracle_prop_put_text_property_and_get() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(let ((s (copy-sequence "hello")))
                    (put-text-property 0 3 'face 'italic s)
                    (list (get-text-property 0 'face s)
                          (get-text-property 3 'face s)))"####;
    let expect = expect_test::expect![[r#""OK (italic nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_text_properties_at() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(text-properties-at 0 (propertize "hi" 'a 1 'b 2))"####;
    let expect = expect_test::expect![[r#""OK (a 1 b 2)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_text_properties_at_bignum_position_saturates_like_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU Emacs textprop.c:validate_interval_range uses
    // CHECK_FIXNUM_COERCE_MARKER, whose buffer.c:fix_position accepts bignums
    // and saturates them before the range check.
    let form =
        r####"(text-properties-at 1000000000000000000000000000000 (propertize "hi" 'a 1))"####;
    let expect = expect_test::expect![[
        r#""ERR (args-out-of-range 1000000000000000000000000000000 1000000000000000000000000000000)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_next_property_change() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(let ((s (concat (propertize "abc" 'face 'bold) "def")))
                    (next-property-change 0 s))"####;
    let expect = expect_test::expect![[r#""OK 3""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_next_property_change_bignum_position_saturates_like_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU Emacs textprop.c:Fnext_property_change also validates POSITION via
    // validate_interval_range, so bignums are saturated by buffer.c:fix_position
    // before the object range check.
    let form =
        r####"(next-property-change 1000000000000000000000000000000 (propertize "hi" 'a 1))"####;
    let expect = expect_test::expect![[
        r#""ERR (args-out-of-range 1000000000000000000000000000000 1000000000000000000000000000000)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_previous_property_change_bignum_position_saturates_like_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU Emacs textprop.c:Fprevious_property_change shares the same
    // validate_interval_range path for POSITION.
    let form = r####"(previous-property-change 1000000000000000000000000000000 (propertize "hi" 'a 1))"####;
    let expect = expect_test::expect![[
        r#""ERR (args-out-of-range 1000000000000000000000000000000 1000000000000000000000000000000)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_propertize_multiple_props() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(let ((s (propertize "test" 'face 'bold 'help-echo "tip")))
                    (list (get-text-property 0 'face s)
                          (get-text-property 0 'help-echo s)))"####;
    let expect = expect_test::expect![[r#""OK (bold \"tip\")""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_remove_text_properties() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(let ((s (propertize "hello" 'face 'bold)))
                    (remove-text-properties 0 5 '(face nil) s)
                    (get-text-property 0 'face s))"####;
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_buffer_text_properties() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(with-temp-buffer
                    (insert (propertize "hello" 'face 'bold))
                    (get-text-property 1 'face))"####;
    let expect = expect_test::expect![[r#""OK bold""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_erase_and_insert_reclaims_dead_intervals() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((before (nth 2 (assq 'intervals (garbage-collect))))
       (buffer (generate-new-buffer " *interval-reclamation-oracle*")))
  (unwind-protect
      (progn
        (with-current-buffer buffer
          (buffer-disable-undo)
          (dotimes (_ 10000)
            (erase-buffer)
            (insert (propertize "abc" 'face 'bold))))
        (garbage-collect)
        (- (nth 2 (assq 'intervals (garbage-collect))) before))
    (kill-buffer buffer)))
"#;
    let expect = expect_test::expect![[r#""OK 1""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_sparse_interval_delete_preserves_queries_and_anchors() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // The 512 alternating runs and deletion down to two survivors match
    // sparse_interval_arena_compacts_after_partial_delete.
    let form = r#"
(progn
  (require 'text-property-search)
  (with-temp-buffer
    (buffer-disable-undo)
    (let ((left-value (vector 'left))
          (right-value (list 'right))
          (inserted-value (vector 'inserted)))
      (insert (make-string 512 ?a))
      (dotimes (i 512)
        (put-text-property (1+ i) (+ i 2) 'token
                           (if (= (% i 2) 0) left-value right-value)))
      (let* ((left (copy-marker 1))
             (middle (copy-marker 256))
             (right (copy-marker 512 t))
             (tail (copy-marker (point-max)))
             (overlay (make-overlay left tail))
             (intervals (object-intervals (current-buffer)))
             (left-plist (text-properties-at left))
             (right-plist (text-properties-at right))
             (positions
              (lambda ()
                (list (marker-position left) (marker-position middle)
                      (marker-position right) (marker-position tail)
                      (overlay-start overlay) (overlay-end overlay))))
             (search
              (lambda (start value)
                (save-excursion
                  (goto-char start)
                  (let ((match (text-property-search-forward 'token value #'eq)))
                    (list (prop-match-beginning match) (prop-match-end match)
                          (eq (prop-match-value match) value) (point))))))
             (before
              (list (length intervals)
                    (funcall positions)
                    (next-single-property-change left 'token)
                    (funcall search left right-value)
                    (funcall search 511 right-value))))
        (delete-region 2 512)
        (let* ((survivors (object-intervals (current-buffer)))
               (after-delete
                (list (length survivors)
                      (funcall positions)
                      (eq (text-properties-at left) left-plist)
                      (eq (text-properties-at right) right-plist)
                      (next-single-property-change left 'token)
                      (next-single-property-change right 'token)
                      (funcall search left left-value)
                      (funcall search left right-value))))
          (goto-char middle)
          (insert (propertize "x" 'token inserted-value))
          (list :before before
                :after-delete after-delete
                :after-insert
                (list (length (object-intervals (current-buffer)))
                      (buffer-substring-no-properties (point-min) (point-max))
                      (funcall positions)
                      (next-single-property-change left 'token)
                      (next-single-property-change middle 'token)
                      (funcall search left inserted-value)
                      (funcall search middle right-value))))))))
"#;
    let expect = expect_test::expect![[
        r#""OK (:before (512 (1 256 512 513 1 513) 2 (2 3 t 3) (512 513 t 513)) :after-delete (2 (1 2 2 3 1 3) t t 2 nil (1 2 t 2) (2 3 t 3)) :after-insert (3 \"axa\" (1 2 3 4 1 4) 2 3 (2 3 t 3) (3 4 t 4)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_buffer_object_intervals_shares_live_plists() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(with-temp-buffer
  (let ((first-value (vector 'first))
        (last-value (list 'last))
        (replacement (vector 'replacement)))
    (insert "abc")
    (put-text-property 1 2 'token first-value)
    (put-text-property 3 4 'token last-value)
    (let* ((one (object-intervals (current-buffer)))
           (two (object-intervals (current-buffer)))
           (first-plist (nth 2 (nth 0 one)))
           (last-plist (nth 2 (nth 2 one)))
           (identity
            (list (eq one two)
                  (eq (car one) (car two))
                  (eq first-plist (nth 2 (nth 0 two)))
                  (eq last-plist (nth 2 (nth 2 two)))
                  (eq first-plist (text-properties-at 1))
                  (eq last-plist (text-properties-at 3))
                  (eq (plist-get last-plist 'token) last-value))))
      (put-text-property 1 2 'token replacement)
      (list (mapcar (lambda (run) (list (car run) (cadr run)
                                       (and (nth 2 run) t)))
                    one)
            identity
            (eq (plist-get first-plist 'token) replacement)
            (eq (get-text-property 1 'token) replacement)))))
"#;
    let expect =
        expect_test::expect![[r#""OK (((0 1 t) (1 2 nil) (2 3 t)) (nil nil t t t t t) t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_previous_property_change_compares_eq_values() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((left (list 'same))
       (right (list 'same))
       (text (concat (propertize "a" 'token left)
                     (propertize "b" 'token right))))
  (list
   (list (eq left right) (equal left right)
         (next-property-change 0 text)
         (previous-property-change 2 text)
         (previous-property-change 2 text -7)
         (previous-property-change 2 text 1)
         (next-single-property-change 0 'token text)
         (previous-single-property-change 2 'token text))
   (with-temp-buffer
     (insert text "cd")
     (let ((wide (list (next-property-change 1)
                       (previous-property-change 3)
                       (previous-property-change 3 nil 1)
                       (previous-property-change 3 nil 2)
                       (previous-single-property-change 3 'token))))
       (narrow-to-region 3 4)
       (let ((narrowed (list (previous-property-change 3)
                             (previous-property-change 3 nil 1))))
         (narrow-to-region 3 3)
         (list wide narrowed
               (list (previous-property-change 3)
                     (previous-property-change 3 nil 1))))))
   (with-temp-buffer
     (insert "ab")
     (set-text-properties 1 2 (list 'token 'same 'extra 'same))
     (set-text-properties 2 3 (list 'token 'same 'other 'value))
     (setcar (nthcdr 2 (text-properties-at 1)) 'token)
     (list (next-property-change 1) (previous-property-change 3)))))
"#;
    let expect = expect_test::expect![[
        r#""OK ((nil t 1 1 1 1 1 1) ((2 2 2 2 2) (nil 2) (nil 1)) (nil nil))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_plist_renames_and_splices_are_visible() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let ((exercise
       (lambda (object start end)
         (let ((replacement (vector 'replacement))
               (spliced (list 'new-value)))
           (put-text-property start end 'obsolete replacement object)
           (let ((live (text-properties-at start object)))
             (setcar live 'renamed)
             (setcdr (cdr live) (list 'spliced spliced))
             (list (eq live (text-properties-at start object))
                   (get-text-property start 'obsolete object)
                   (eq (get-text-property start 'renamed object) replacement)
                   (eq (get-text-property start 'spliced object) spliced)
                   (next-single-property-change (1- start) 'renamed object)
                   (previous-single-property-change (1+ end) 'spliced object)))))))
  (list (funcall exercise (copy-sequence "abcd") 1 3)
        (with-temp-buffer
          (insert "abcd")
          (funcall exercise (current-buffer) 2 4))))
"#;
    let expect = expect_test::expect![[r#""OK ((t nil t t 1 3) (t nil t t 2 4))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_renamed_front_sticky_changes_inheritance() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r##"
(with-temp-buffer
  (insert "ab")
  (set-text-properties 2 3 '(obsolete t p stored))
  (setcar (text-properties-at 2) 'front-sticky)
  (get-pos-property 2 'p))
"##;
    let expect = expect_test::expect![[r#""OK stored""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_renamed_rear_nonsticky_changes_inheritance() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r##"
(with-temp-buffer
  (insert "ab")
  (set-text-properties 1 2 '(obsolete t p stored))
  (setcar (text-properties-at 1) 'rear-nonsticky)
  (get-pos-property 2 'p))
"##;
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_renamed_read_only_blocks_edits() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r##"
(let ((exercise
       (lambda (operation)
         (with-temp-buffer
           (insert "ab")
           (set-text-properties 1 3 '(obsolete t))
           (setcar (text-properties-at 1) 'read-only)
           (list (condition-case error
                     (progn
                       (if (eq operation 'insert)
                           (progn (goto-char (point-max)) (insert "X"))
                         (delete-region 1 2))
                       'allowed)
                   (error (car error)))
                 (buffer-substring-no-properties (point-min) (point-max)))))))
  (list (funcall exercise 'delete) (funcall exercise 'insert)))
"##;
    let expect =
        expect_test::expect![[r#""OK ((text-read-only \"ab\") (text-read-only \"ab\"))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_renamed_invisibility_is_observed() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r##"
(with-temp-buffer
  (setq buffer-invisibility-spec t)
  (insert "ab")
  (put-text-property 1 2 'face t)
  (let ((before (invisible-p 1)))
    (setcar (text-properties-at 1) 'invisible)
    (list before (invisible-p 1) (get-text-property 1 'invisible))))
"##;
    let expect = expect_test::expect![[r#""OK (nil t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_syntax_table_plist_edits_change_scans() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r##"
(list
 (with-temp-buffer
   (let ((parse-sexp-lookup-properties t))
     (insert "aa")
     (put-text-property 2 3 'syntax-table (string-to-syntax "w"))
     (let ((before (scan-sexps 1 1)))
       (setcar (cdr (text-properties-at 2)) (string-to-syntax "."))
       (list before (syntax-class (syntax-after 2)) (scan-sexps 1 1)))))
 (with-temp-buffer
   (let ((parse-sexp-lookup-properties t))
     (insert "aaa")
     (put-text-property 2 3 'face (string-to-syntax "."))
     (put-text-property 3 4 'syntax-table (string-to-syntax "w"))
     (setcar (text-properties-at 2) 'syntax-table)
     (list (syntax-class (syntax-after 2)) (scan-sexps 1 1))))
 (with-temp-buffer
   (let ((parse-sexp-lookup-properties t))
     (insert "aaa")
     (put-text-property 1 2 'syntax-table (string-to-syntax "w"))
     (put-text-property 2 3 'face (string-to-syntax "."))
     (setcar (text-properties-at 2) 'syntax-table)
     (list (syntax-class (syntax-after 2)) (scan-sexps 4 -1))))
 (with-temp-buffer
   (let ((parse-sexp-lookup-properties t))
     (insert "x a b c d e f g h i j")
     (put-text-property 1 2 'face (string-to-syntax "("))
     (let* ((plist (text-properties-at 1))
            (warm (car (parse-partial-sexp 1 (point-max)))))
       (parse-partial-sexp 1 (point-max))
       (setcar plist 'syntax-table)
       (let ((changed (car (parse-partial-sexp 1 (point-max)))))
         (setcar plist 'face)
         (list warm changed (car (parse-partial-sexp 1 (point-max)))))))))
"##;
    let expect = expect_test::expect![[r#""OK ((3 1 2) (1 2) (1 3) (0 1 0))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_renamed_category_after_cached_prefix_is_rechecked() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r##"
(with-temp-buffer
  (insert "header\n")
  (let ((begin (point))
        (category (make-symbol "l1-scope-category")))
    (insert "(a)" (make-string 512 ?\s) "=b\n")
    (let ((end (point))
          (boundary (+ begin 515))
          (parse-sexp-lookup-properties t))
      (insert "footer")
      (narrow-to-region begin end)
      (put category 'syntax-table (string-to-syntax "("))
      (put-text-property (1+ begin) (+ begin 2) 'syntax-table (string-to-syntax "w"))
      (put-text-property boundary (1+ boundary) 'marker category)
      (let* ((live (text-properties-at boundary))
             (prefix (car (parse-partial-sexp begin boundary)))
             (first (car (parse-partial-sexp begin end))))
        (setcar live 'category)
        (let ((extended (car (parse-partial-sexp begin end))))
          (setcar live 'marker)
          (list first prefix extended (car (parse-partial-sexp begin end))))))))
"##;
    let expect = expect_test::expect![[r#""OK (0 0 1 0)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_propertize_preserves_string() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r####"(string-equal "hello" (propertize "hello" 'face 'bold))"####;
    let expect = expect_test::expect![[r#""OK t""#]];
    let (o, n) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("t", &o, &n);
}

#[test]
fn oracle_prop_live_object_intervals_buffer_publishes_the_plist() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (insert "abc")
  (put-text-property 2 3 'old 'buffer-value)
  (let ((plist (nth 2 (nth 1 (object-intervals (current-buffer))))))
    (setcar plist 'published)
    (let ((value (get-text-property 2 'published)))
      (list (eq plist (text-properties-at 2)) value))))
"#;
    let expect = expect_test::expect![[r#""OK (t buffer-value)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_object_intervals_string_publishes_the_plist() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(let ((string (copy-sequence "abc")))
  (put-text-property 1 2 'old 'string-value string)
  (let ((plist (nth 2 (nth 1 (object-intervals string)))))
    (setcar plist 'published)
    (let ((value (get-text-property 1 'published string)))
      (list (eq plist (text-properties-at 1 string)) value))))
"#;
    let expect = expect_test::expect![[r#""OK (t string-value)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_live_renamed_category_changes_inherited_syntax() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (insert "abc")
  (setq-local parse-sexp-lookup-properties t)
  (put 'oracle-live-category 'face 'inherited-face)
  (put 'oracle-live-category 'syntax-table (string-to-syntax "."))
  (put-text-property 2 3 'obsolete 'oracle-live-category)
  (let ((warm (scan-sexps 1 1)))
    (setcar (text-properties-at 2) 'category)
    (list warm (get-text-property 2 'category)
          (get-text-property 2 'face) (scan-sexps 1 1))))
"#;
    let expect = expect_test::expect![[r#""OK (4 oracle-live-category inherited-face 2)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
