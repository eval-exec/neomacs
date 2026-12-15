//! Oracle parity tests for GNU labeled restriction semantics.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_prop_with_restriction_label_restores_stack_and_widen_behavior() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(with-temp-buffer
                    (insert "abcdef")
                    (with-restriction 2 5 :label 'tag
                      (list (point-min) (point-max)
                            (save-restriction
                              (without-restriction :label 'tag
                                (list (point-min) (point-max))))
                            (point-min) (point-max)
                            (progn (widen) (list (point-min) (point-max)))
                            (progn (without-restriction :label 'tag
                                     (list (point-min) (point-max)))))))"#;
    let expect = expect_test::expect![[r#""OK (2 5 (1 7) 2 5 (2 5) (1 7))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_save_restriction_shares_labeled_markers_across_edits() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // `labeled_restrictions_save` copies the restriction list while sharing
    // its bound markers (editfns.c). Widening inside save-restriction and
    // inserting text must move the saved marker bounds by the insertion, so
    // the restored labeled restriction is (3 6), not stale (2 5).
    let form = r#"(with-temp-buffer
  (insert "abcdef")
  (let (after-edit after-save)
    (with-restriction 2 5 :label 'tag
      (save-restriction
        (internal--labeled-widen 'tag)
        (goto-char (point-min))
        (insert "X")
        (setq after-edit (list (point-min) (point-max))))
      (setq after-save (list (point-min) (point-max))))
    (list after-edit after-save (buffer-string))))"#;
    let expect = expect_test::expect![[r#""OK ((1 8) (3 6) \"Xabcdef\")""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
