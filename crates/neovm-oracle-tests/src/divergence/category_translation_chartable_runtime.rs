//! Category table (define-category, modify-category-entry, char-category-set,
//! category-set-mnemonics), translation tables (make-translation-table /
//! -from-alist + translate-region), and char-table parent chains + range
//! inheritance + subtype parity.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn category_define_modify() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (\"my test category\" t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (let ((tbl (copy-category-table)))
    (define-category ?z "my test category" tbl)
    (with-current-buffer (current-buffer)
      (set-category-table tbl)
      (modify-category-entry ?a ?z)
      (list (category-docstring ?z)
            (aref (char-category-set ?a) ?z)))))"##,
        expect,
    );
}

#[test]
fn category_set_ops() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (\".Lalr\" \".HLchj|\")""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (list (category-set-mnemonics (char-category-set ?A))
        (category-set-mnemonics (char-category-set ?あ))))"##,
        expect,
    );
}

#[test]
fn char_table_parent_chain() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (grandparent parent nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((gp (make-char-table 'test)) (p (make-char-table 'test)) (c (make-char-table 'test)))
  (aset gp ?a 'grandparent)
  (set-char-table-parent p gp)
  (set-char-table-parent c p)
  (aset p ?b 'parent)
  (list (aref c ?a) (aref c ?b) (aref c ?c)))"##,
        expect,
    );
}

#[test]
fn char_table_range_inherit() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (lower def lower)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((p (make-char-table 'test 'def)) (c (make-char-table 'test)))
  (set-char-table-range p '(?a . ?z) 'lower)
  (set-char-table-parent c p)
  (list (aref c ?m) (aref c ?A) (char-table-range c ?m)))"##,
        expect,
    );
}

#[test]
fn make_char_table_subtype() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (case-table t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((ct (make-char-table 'case-table)))
  (list (char-table-subtype ct) (char-table-p ct)))"##,
        expect,
    );
}

#[test]
fn standard_category_table() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (void-function current-category-table)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(list (category-table-p (standard-category-table))
        (category-table-p (current-category-table))
        (char-table-p (make-category-table)))"##,
        expect,
    );
}

#[test]
fn translation_from_alist() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK \"XYcXYc\"""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((tt (make-translation-table-from-alist '((?a . ?X) (?b . ?Y)))))
  (with-temp-buffer
    (insert "abcabc")
    (translate-region (point-min) (point-max) tt)
    (buffer-string)))"##,
        expect,
    );
}

#[test]
fn translation_from_vector() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (wrong-type-argument listp [65 66 67])""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((tt (make-translation-table (vector ?A ?B ?C))))
  (with-temp-buffer
    (insert (string 0 1 2 3))
    (translate-region (point-min) (point-max) tt)
    (mapcar #'identity (buffer-string))))"##,
        expect,
    );
}

#[test]
fn copy_category_table_coalesces_eq_runs_and_isolates_source() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t nil 19238 19238 nil t nil t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let* ((std (standard-category-table))
       (ct (copy-category-table))
       (ranges 0)
       (uniq (make-hash-table :test 'eq)))
  (map-char-table (lambda (_k v)
                    (setq ranges (1+ ranges))
                    (puthash v t uniq))
                  ct)
  (list (eq (aref ct ?a) (aref ct ?b))
        (eq (aref ct ?A) (aref ct ?B))
        (eq (aref ct ?a) (aref std ?a))
        ranges
        (hash-table-count uniq)
        (eq (char-table-range ct nil) (char-table-range std nil))
        (equal (char-table-range ct nil) (char-table-range std nil))
        (eq (char-table-extra-slot ct 0) (char-table-extra-slot std 0))
        (equal (char-table-extra-slot ct 0) (char-table-extra-slot std 0))
        (eq (char-table-extra-slot ct 1) (char-table-extra-slot std 1))))"##,
        expect,
    );
}

#[test]
fn copy_category_table_preserves_parent_and_copies_inherited_runs() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil t t nil t nil t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let* ((std (standard-category-table))
       (parent (make-category-table))
       (child1 (make-category-table))
       (child2 (make-category-table)))
  (set-char-table-range parent ?d (aref std ?0))
  (set-char-table-parent child1 parent)
  (set-char-table-range child1 nil nil)
  (set-char-table-range child1 (cons ?a ?c) (aref std ?a))
  (set-char-table-range child1 ?d nil)
  (set-char-table-parent child2 parent)
  (set-char-table-range child2 ?d nil)
  (let ((copy1 (copy-category-table child1))
        (copy2 (copy-category-table child2)))
    (list (eq (char-table-parent copy1) parent)
          (char-table-range copy1 nil)
          (eq (aref copy1 ?a) (aref copy1 ?b))
          (eq (aref copy1 ?a) (aref copy1 ?c))
          (eq (aref copy1 ?a) (aref child1 ?a))
          (equal (char-table-range copy1 ?d) (aref parent ?d))
          (eq (aref copy1 ?d) (aref parent ?d))
          (eq (char-table-parent copy2) parent)
          (equal (char-table-range copy2 ?d) (char-table-range child2 nil))
          (eq (char-table-range copy2 ?d) (char-table-range child2 nil)))))"##,
        expect,
    );
}

#[test]
fn copy_category_table_copies_non_boolvec_sequences_and_rejects_non_sequences() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK ((t nil) (wrong-type-argument sequencep 42) nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((ct1 (make-category-table))
      (ct2 (make-category-table))
      (ct3 (make-category-table)))
  (set-char-table-range ct1 ?x (vector 1 2))
  (set-char-table-range ct2 ?x 42)
  (set-char-table-extra-slot ct3 0 nil)
  (list
   (let ((c1 (copy-category-table ct1)))
     (list (equal (aref c1 ?x) [1 2])
           (eq (aref c1 ?x) (aref ct1 ?x))))
   (condition-case err
       (copy-category-table ct2)
     (error err))
   (char-table-extra-slot (copy-category-table ct3) 0)))"##,
        expect,
    );
}
