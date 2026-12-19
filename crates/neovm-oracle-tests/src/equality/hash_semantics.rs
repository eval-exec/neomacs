//! Oracle parity tests for GNU equality and sxhash edge semantics.
//!
//! GNU implements `eql`, `equal`, `equal-including-properties`, and the sxhash
//! family in `src/fns.c`.  The sxhash tests assert documented equality
//! invariants rather than concrete hash numbers, because GNU does not preserve
//! hash codes across Emacs sessions.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_equal_ignores_string_properties_but_including_properties_checks_them() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let ((plain "abc")
      (bold (propertize "abc" 'face 'bold))
      (tagged (propertize "abc" 'tag 'source)))
  (list
   (equal plain bold)
   (equal bold tagged)
   (equal-including-properties plain bold)
   (equal-including-properties bold tagged)
   (equal-including-properties
    (propertize "abc" 'face 'bold)
    (propertize "abc" 'face 'bold))
   (equal-including-properties
    (propertize "abc" 'face 'bold 'tag 'source)
    (propertize "abc" 'tag 'source 'face 'bold))))
"#;

    let expect = expect_test::expect![[r#""OK (t t nil nil t t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_equal_numeric_and_bool_vector_edges() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(list
 (eql 0.0 -0.0)
 (equal 0.0 -0.0)
 (eql (/ 0.0 0.0) (/ 0.0 0.0))
 (equal (/ 0.0 0.0) (/ 0.0 0.0))
 (let ((a (make-bool-vector 3 nil))
       (b (make-bool-vector 3 nil)))
   (aset a 1 t)
   (aset b 1 t)
   (equal a b))
 (let ((a (make-bool-vector 3 nil))
       (b (make-bool-vector 3 nil)))
   (aset a 1 t)
   (aset b 1 t)
   (aset b 2 t)
   (equal a b))
 (let ((a (make-bool-vector 4 nil))
       (b (make-bool-vector 3 nil)))
   (aset a 1 t)
   (aset b 1 t)
   (equal a b)))
"#;

    let expect = expect_test::expect![[r#""OK (nil nil t t t nil nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_equal_handles_circular_lists_and_vectors() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((a (list 'x))
       (b (list 'x))
       (v1 (vector 'x nil))
       (v2 (vector 'x nil)))
  (setcdr a a)
  (setcdr b b)
  (aset v1 1 v1)
  (aset v2 1 v2)
  (list
   (equal a b)
   (equal a (let ((c (list 'y))) (setcdr c c) c))
   (equal v1 v2)
   (equal v1 (let ((v (vector 'y nil))) (aset v 1 v) v))))
"#;

    let expect = expect_test::expect![[r#""OK (t nil t nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_equal_including_properties_recurses_through_cycles() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((left-string (propertize "abc" 'face 'bold))
       (same-string (propertize "abc" 'face 'bold))
       (different-string (propertize "abc" 'face 'italic))
       (left-list (list left-string))
       (same-list (list same-string))
       (different-list (list different-string))
       (left-vector (vector left-string nil))
       (same-vector (vector same-string nil))
       (different-vector (vector different-string nil)))
  (setcdr left-list left-list)
  (setcdr same-list same-list)
  (setcdr different-list different-list)
  (aset left-vector 1 left-vector)
  (aset same-vector 1 same-vector)
  (aset different-vector 1 different-vector)
  (list
   (equal left-list different-list)
   (equal-including-properties left-list same-list)
   (equal-including-properties left-list different-list)
   (equal left-vector different-vector)
   (equal-including-properties left-vector same-vector)
   (equal-including-properties left-vector different-vector)))
"#;

    let expect = expect_test::expect![[r#""OK (t t nil t t nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_equal_compares_char_table_pseudovector_slots() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((a (make-char-table 'neomacs-equal nil))
       (b (make-char-table 'neomacs-equal nil))
       (different (make-char-table 'neomacs-equal nil))
       (parent-a (make-char-table 'neomacs-equal-parent nil))
       (parent-b (make-char-table 'neomacs-equal-parent nil))
       (child-a (make-char-table 'neomacs-equal nil))
       (child-b (make-char-table 'neomacs-equal nil))
       (props-a (make-char-table 'neomacs-equal nil))
       (props-b (make-char-table 'neomacs-equal nil))
       (cycle-a (make-char-table 'neomacs-equal nil))
       (cycle-b (make-char-table 'neomacs-equal nil)))
  (set-char-table-range a #x1f600 'same)
  (set-char-table-range b #x1f600 'same)
  (set-char-table-range different #x1f600 'different)
  (set-char-table-range parent-a ?a 'parent)
  (set-char-table-range parent-b ?a 'parent)
  (set-char-table-parent child-a parent-a)
  (set-char-table-parent child-b parent-b)
  (set-char-table-range props-a ?x (propertize "v" 'face 'bold))
  (set-char-table-range props-b ?x (propertize "v" 'face 'italic))
  (set-char-table-range cycle-a nil cycle-a)
  (set-char-table-range cycle-b nil cycle-b)
  (list
   (equal (make-char-table 'neomacs-equal nil)
          (make-char-table 'neomacs-equal nil))
   (equal (make-char-table 'one nil)
          (make-char-table 'two nil))
   (equal a b)
   (equal a different)
   (equal child-a child-b)
   (equal props-a props-b)
   (equal-including-properties props-a props-b)
   (equal cycle-a cycle-b)))
"#;

    let expect = expect_test::expect![[r#""OK (t nil t nil t t nil t)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_equal_char_tables_obey_structural_hash_contract() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let ((left (make-char-table 'neomacs-equal-hash nil))
      (right (make-char-table 'neomacs-equal-hash nil))
      (table (make-hash-table :test 'equal)))
  (set-char-table-range left #x1f600 'same)
  (set-char-table-range right #x1f600 'same)
  (puthash left 'found table)
  (list
   (equal left right)
   (= (sxhash-equal left) (sxhash-equal right))
   (gethash right table 'missing)))
"#;

    let expect = expect_test::expect![[r#""OK (t t found)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_byte_code_closures_obey_structural_equal_and_hash_contracts() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((a (make-byte-code 257 "\300\207" [42] 2))
       (b (make-byte-code 257 "\300\207" [42] 2))
       (different (make-byte-code 257 "\300\207" [43] 2))
       (proto (make-byte-code 257 "\300\207" [placeholder] 2))
       (closure-a (make-closure proto 'captured))
       (closure-b (make-closure proto 'captured))
       (table (make-hash-table :test 'equal)))
  (puthash a 'byte-code-found table)
  (puthash closure-a 'closure-found table)
  (list
   (equal a b)
   (equal a different)
   (equal closure-a closure-b)
   (= (sxhash-equal a) (sxhash-equal b))
   (= (sxhash-equal closure-a) (sxhash-equal closure-b))
   (gethash b table 'missing)
   (gethash closure-b table 'missing)
   (length (delete b (list a 1)))))
"#;

    let expect = expect_test::expect![[r#""OK (t nil t t t byte-code-found closure-found 1)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_sxhash_equal_invariants_for_properties_and_structures() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let ((a (propertize "abc" 'face 'bold))
      (b (propertize "abc" 'face 'bold))
      (c (propertize "abc" 'face 'italic))
      (x '(1 (2 . 3) [4 5]))
      (y '(1 (2 . 3) [4 5])))
  (list
   (= (sxhash-equal a) (sxhash-equal c))
   (= (sxhash-equal-including-properties a)
      (sxhash-equal-including-properties b))
   (equal-including-properties a b)
   (equal-including-properties a c)
   (= (sxhash-equal x) (sxhash-equal y))
   (= (sxhash-eql 0.0) (sxhash-eql -0.0))
   (= (sxhash-equal 0.0) (sxhash-equal -0.0))))
"#;

    let expect = expect_test::expect![[r#""OK (t t t nil t nil nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_hash_table_equal_including_properties_test_respects_string_properties() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU Emacs lisp/emacs-lisp/comp.el registers this test pair with
    // `define-hash-table-test`; src/fns.c then uses
    // `equal-including-properties` for key comparison and
    // `sxhash-equal-including-properties` for bucket selection.
    let form = r#"
(progn
  (define-hash-table-test
   'neomacs-oracle-eip-test
   'equal-including-properties
   'sxhash-equal-including-properties)
  (let* ((table (make-hash-table :test 'neomacs-oracle-eip-test))
         (bold-key (propertize "k" 'face 'bold))
         (same-bold (propertize "k" 'face 'bold))
         (italic-key (propertize "k" 'face 'italic)))
    (puthash bold-key 'bold table)
    (list
     (hash-table-test table)
     (gethash same-bold table 'missing)
     (gethash italic-key table 'missing)
     (hash-table-count table))))
"#;

    let expect = expect_test::expect![[r#""OK (neomacs-oracle-eip-test bold missing 1)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_hash_table_tests_follow_eq_eql_equal_keys() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let ((eqh (make-hash-table :test 'eq))
      (eqlh (make-hash-table :test 'eql))
      (equalh (make-hash-table :test 'equal))
      (s1 (copy-sequence "key"))
      (s2 (copy-sequence "key")))
  (puthash s1 'eq-string eqh)
  (puthash 1.0 'eql-float eqlh)
  (puthash s1 'equal-string equalh)
  (list
   (gethash s2 eqh 'missing)
   (gethash 1.0 eqlh 'missing)
   (gethash (+ 0.5 0.5) eqlh 'missing)
   (gethash s2 equalh 'missing)
   (hash-table-test eqh)
   (hash-table-test eqlh)
   (hash-table-test equalh)))
"#;

    let expect =
        expect_test::expect![[r#""OK (missing eql-float eql-float equal-string eq eql equal)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_hash_table_literal_user_test_and_mutated_key_buckets_590() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r##"
(progn
  (let ((calls 0)
        (sym-calls 0))
    (define-hash-table-test
     'neovm-oracle-lit-590
     (lambda (a b) (equal a b))
     (lambda (_x) (setq calls (1+ calls)) 77))
    (define-hash-table-test
     'neovm-oracle-sym-lit-590
     (lambda (a b) (eq a b))
     (lambda (_x) (setq sym-calls (1+ sym-calls)) 55))
    (let* ((lit (read "#s(hash-table test neovm-oracle-lit-590 data (\"a\" 1 \"b\" 2 \"a\" 3))"))
           (read-calls calls)
           (sym-lit (read "#s(hash-table test neovm-oracle-sym-lit-590 data (a 1 b 2 a 3))"))
           (sym-read-calls sym-calls)
           (lit-buckets-before
            (mapcar (lambda (b)
                      (sort (copy-sequence b) (lambda (x y) (string< (car x) (car y)))))
                    (internal--hash-table-buckets lit)))
           (before (list (gethash "a" lit) (gethash "b" lit) (hash-table-count lit)))
           (_ (remhash "a" lit))
           (after (list (gethash "a" lit 'gone) (gethash "b" lit) (hash-table-count lit)))
           (he (make-hash-table :test 'equal))
           (k (copy-sequence "a")))
      (puthash k 1 he)
      (let ((b1 (internal--hash-table-buckets he)))
        (aset k 0 ?b)
        (let ((b2 (internal--hash-table-buckets he)))
          (list read-calls sym-read-calls (gethash 'a sym-lit) lit-buckets-before before after b1 b2))))))
"##;

    let expect = expect_test::expect![[
        r#""OK (3 3 3 (((\"a\" . 77) (\"b\" . 77))) (3 2 2) (gone 2 1) (((\"b\" . 113))) (((\"b\" . 113))))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_hash_table_overlay_endpoints_diagnostic_buckets_590() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(with-temp-buffer
  (insert "abcdef")
  (let ((o1 (make-overlay 1 3))
        (o2 (make-overlay 1 5))
        (h (make-hash-table :test 'equal)))
    (puthash o1 1 h)
    (puthash o2 2 h)
    (let* ((find-hash (lambda (ov)
                        (catch 'found
                          (dolist (bucket (internal--hash-table-buckets h))
                            (dolist (pair bucket)
                              (when (eq (car pair) ov)
                                (throw 'found (cdr pair))))))))
           (h1-before (funcall find-hash o1))
           (h2-before (funcall find-hash o2)))
      (move-overlay o1 2 6)
      (let ((h1-after (funcall find-hash o1))
            (h2-after (funcall find-hash o2)))
        (list (not (= h1-before h2-before))
              (= h1-before h1-after)
              (= h2-before h2-after)
              (overlay-start o1)
              (overlay-end o1))))))
"#;

    let expect = expect_test::expect![[r#""OK (t t t 2 6)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_hash_table_user_literal_callable_gc_and_load_cursor_590() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r##"
(let ((cb-calls 0)
      (cb-interned nil)
      (src "[#(\"x\" 0 1 (p #s(hash-table test neovm-cb-590 data (neovm-fresh-cb-sym-590 1 \"a\" 2 \"a\" 3))) 0 1 nil) nil]")
      (idx 0)
      (nested nil)
      (weak-calls 0))
  (define-hash-table-test
   'neovm-cb-590
   (lambda (a b) (equal a b))
   (lambda (k)
     (setq cb-calls (1+ cb-calls))
     (when (symbolp k)
       (setq cb-interned (eq k (intern-soft (symbol-name k)))))
     55))
  (define-hash-table-test
   'neovm-weak-gc-590
   (lambda (a b) (equal a b))
   (lambda (k)
     (setq weak-calls (1+ weak-calls))
     (when (eq k 'trigger-gc)
       (garbage-collect))
     88))
  (let ((cb-val (read (lambda (&optional ch)
                        (if ch
                            (setq idx (1- idx))
                          (when (= idx (- (length src) 4))
                            (garbage-collect))
                          (when (< idx (length src))
                            (prog1 (aref src idx)
                              (setq idx (1+ idx))))))))
        (pair (read "(#s(hash-table test neovm-weak-gc-590 data (trigger-gc 1)) #s(hash-table test neovm-weak-gc-590 weakness key data ((1 . 2) 99)))")))
    (let ((weak-count (hash-table-count (cadr pair)))
          (f (make-temp-file "neovm-590-" nil ".el")))
      (unwind-protect
          (progn
            (with-temp-file f
              (insert ";; -*- lexical-binding: t -*-\n#s(hash-table test neovm-load-590 data (\"a\" 1))\n42\n"))
            (define-hash-table-test
             'neovm-load-590
             (lambda (a b) (equal a b))
             (lambda (_x) (setq nested (read)) 99))
            (load f nil t t)
            (list cb-calls cb-interned cb-val weak-calls weak-count nested))
        (ignore-errors (delete-file f))))))
"##;

    let expect = expect_test::expect![[r#""OK (3 t [\"x\" nil] 2 1 42)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_print_number_table_equal_overflow_signals_590() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(let* ((deep 0)
       (i 0))
  (while (< i 210)
    (setq deep (vector 0 deep))
    (setq i (1+ i)))
  (let ((cyc (vector 0 nil))
        (h (make-hash-table :test 'equal)))
    (aset cyc 1 cyc)
    (puthash deep 1 h)
    (let ((print-circle t)
          (print-continuous-numbering t)
          (print-number-table h))
      (list
       (condition-case err (prin1-to-string cyc) (error err))
       (condition-case err (print--preprocess cyc) (error err))
       (hash-table-count h)))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((error \"Stack overflow in equal\") (error \"Stack overflow in equal\") 1)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_hash_table_user_literal_live_marker_and_buffer_hops_590() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r##"
(let ((results nil))
  ;; 1a. Narrowed-buffer hop (top-level): marker stays at 9 in narrowed buf-b (1..5)
  (let* ((a (generate-new-buffer " *m1a*"))
         (b (generate-new-buffer " *m1b*"))
         (m (with-current-buffer a
              (insert "#s(hash-table test m590-n1 data (0 0))")
              (copy-marker (point-min)))))
    (with-current-buffer b
      (insert "1234567890")
      (narrow-to-region 1 5))
    (define-hash-table-test 'm590-n1 #'equal
      (lambda (x) (set-marker m 9 b) (sxhash x)))
    (let ((res (read m)))
      (push (list :n1 (hash-table-p res) (eq (marker-buffer m) b) (marker-position m)) results)))

  ;; 1b. Narrowed-buffer hop (mid-vector EOF): marker stays at 9
  (let* ((a (generate-new-buffer " *m2a*"))
         (b (generate-new-buffer " *m2b*"))
         (m (with-current-buffer a
              (insert "[#s(hash-table test m590-n2 data (0 0)) 1]")
              (copy-marker (point-min)))))
    (with-current-buffer b
      (insert "1234567890")
      (narrow-to-region 1 5))
    (define-hash-table-test 'm590-n2 #'equal
      (lambda (x) (set-marker m 9 b) (sxhash x)))
    (let ((res (condition-case err (list :ok (read m)) (error err))))
      (push (list :n2 res (eq (marker-buffer m) b) (marker-position m)) results)))

  ;; 2a & 2b. Mid-read marker detach (top-level ok, mid-vector marker error)
  (let* ((a (generate-new-buffer " *m3a*"))
         (m (with-current-buffer a
              (insert "#s(hash-table test m590-d1 data (0 0))")
              (copy-marker (point-min)))))
    (define-hash-table-test 'm590-d1 #'equal
      (lambda (x) (set-marker m nil) (sxhash x)))
    (push (list :d1 (hash-table-p (read m)) (marker-buffer m)) results))

  (let* ((a (generate-new-buffer " *m3b*"))
         (m (with-current-buffer a
              (insert "[#s(hash-table test m590-d2 data (0 0)) 1]")
              (copy-marker (point-min)))))
    (define-hash-table-test 'm590-d2 #'equal
      (lambda (x) (set-marker m nil) (sxhash x)))
    (push (list :d2 (condition-case err (read m) (error err))) results))

  ;; 3a & 3b. read-positioning-symbols across cross-buffer and same-buffer hops
  (let* ((a (generate-new-buffer " *m4a*"))
         (b (generate-new-buffer " *m4b*"))
         (m (with-current-buffer a
              (insert "[foo #s(hash-table test m590-p1 data (0 0)) x]")
              (copy-marker (point-min)))))
    (with-current-buffer b (insert "   bar]"))
    (define-hash-table-test 'm590-p1 #'equal
      (lambda (x) (set-marker m 1 b) (sxhash x)))
    (let ((res (read-positioning-symbols m)))
      (push (list :p1 (symbol-with-pos-pos (aref res 0))
                  (symbol-with-pos-pos (aref res 2))) results)))

  (let* ((a (generate-new-buffer " *m4c*"))
         (m (with-current-buffer a
              (insert "bar] [foo #s(hash-table test m590-p2 data (0 0)) x]")
              (copy-marker 6)))
         (jumped nil))
    (define-hash-table-test 'm590-p2 #'equal
      (lambda (x) (unless jumped (setq jumped t) (set-marker m 1 a)) (sxhash x)))
    (let ((res (read-positioning-symbols m)))
      (push (list :p2 (symbol-with-pos-pos (aref res 0))
                  (symbol-with-pos-pos (aref res 2))) results)))

  (let* ((a (generate-new-buffer " *m4d*"))
         (b (generate-new-buffer " *m4e*"))
         (m (with-current-buffer a
              (insert "[foo #s(myrec #s(hash-table test m590-p3 data (0 0)) a) bar]")
              (copy-marker (point-min)))))
    (with-current-buffer b (insert " a)   baz]"))
    (define-hash-table-test 'm590-p3 #'equal
      (lambda (x) (set-marker m 1 b) (sxhash x)))
    (let ((res (read-positioning-symbols m)))
      (push (list :p3 (symbol-with-pos-pos (aref res 0))
                  (symbol-with-pos-p (aref (aref res 1) 2))
                  (bare-symbol (aref res 2))
                  (symbol-with-pos-pos (aref res 2))) results)))

  ;; 4a, 4b, 4c. Cross-encoding marker hops preserve initial encoding and both marker coords
  (let* ((a (generate-new-buffer " *m5a*"))
         (b (generate-new-buffer " *m5b*"))
         (m (with-current-buffer a
              (set-buffer-multibyte nil)
              (insert "[#s(hash-table test m590-u1 data (0 0)) x]")
              (copy-marker (point-min)))))
    (with-current-buffer b (set-buffer-multibyte t) (insert "\"λ\"] pad"))
    (define-hash-table-test 'm590-u1 #'equal
      (lambda (x) (set-marker m 1 b) (sxhash x)))
    (let* ((res (read m)) (s (aref res 1)))
      (push (list :u1 (multibyte-string-p s) (length s) (marker-position m)) results)))

  (let* ((a (generate-new-buffer " *m5c*"))
         (b (generate-new-buffer " *m5d*"))
         (m (with-current-buffer a
              (set-buffer-multibyte nil)
              (insert "[#s(hash-table test m590-u2 data (0 0)) x]")
              (copy-marker (point-min)))))
    (with-current-buffer b (set-buffer-multibyte t) (insert "\"λ\") pad"))
    (define-hash-table-test 'm590-u2 #'equal
      (lambda (x) (set-marker m 1 b) (sxhash x)))
    (let ((res (condition-case err (read m) (error err))))
      (push (list :u2 res (marker-position m)) results)))

  (let* ((a (generate-new-buffer " *m5e*"))
         (b (generate-new-buffer " *m5f*"))
         (m (with-current-buffer a
              (set-buffer-multibyte t)
              (insert "[#s(hash-table test m590-m1 data (0 0)) x]")
              (copy-marker (point-min)))))
    (with-current-buffer b
      (set-buffer-multibyte nil)
      (insert (unibyte-string ?\" #xce #xbb ?\" ?\] ?\s ?p ?a ?d)))
    (define-hash-table-test 'm590-m1 #'equal
      (lambda (x) (set-marker m 1 b) (sxhash x)))
    (let* ((res (read m)) (s (aref res 1)))
      (push (list :m1 (multibyte-string-p s) (length s) (marker-position m)) results)))

  ;; 5. Buffer read keeps initial decoding mode across set-buffer-multibyte
  (let ((buf (generate-new-buffer " *m6*")))
    (with-current-buffer buf
      (set-buffer-multibyte t)
      (insert "[#s(hash-table test m590-b1 data (0 0)) \"é\"]")
      (goto-char (point-min)))
    (define-hash-table-test 'm590-b1 #'equal
      (lambda (x)
        (with-current-buffer buf
          (let ((p (point))) (set-buffer-multibyte nil) (goto-char p)))
        (sxhash x)))
    (let* ((res (read buf)) (s (aref res 1)))
      (push (list :b1 (multibyte-string-p s) (length s)) results)))

  ;; 6. Buffer read with read-positioning-symbols keeps monotonic readchar_count across goto-char
  (let ((buf (generate-new-buffer " *m6b*"))
        (jumped nil))
    (with-current-buffer buf
      (insert "bar] [foo #s(hash-table test m590-b2 data (0 0)) x]")
      (goto-char 6))
    (define-hash-table-test 'm590-b2 #'equal
      (lambda (x)
        (unless jumped
          (setq jumped t)
          (with-current-buffer buf (goto-char 1)))
        (sxhash x)))
    (let ((res (read-positioning-symbols buf)))
      (push (list :b2 (symbol-with-pos-pos (aref res 0))
                  (bare-symbol (aref res 2))
                  (symbol-with-pos-pos (aref res 2))) results)))

  (nreverse results))
"##;

    let expect = expect_test::expect![[
        r#""OK ((:n1 t t 9) (:n2 (end-of-file) t 9) (:d1 t nil) (:d2 (error \"Marker does not point anywhere\")) (:p1 1 46) (:p2 1 43) (:p3 1 nil baz 58) (:u1 nil 2 6) (:u2 (invalid-read-syntax \")\") 6) (:m1 t 1 5) (:b1 t 1) (:b2 7 bar 49))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
