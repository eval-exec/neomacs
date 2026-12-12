//! The expander receives raw arguments and runs on each call, per GNU
//! byte-run.el's `defmacro` and the Qmacro branch in eval.c's `eval_sub`.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn interpreted_macro_body_keeps_raw_arguments_and_observes_redefinition() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::common::assert_oracle_parity_under_envs_expect(
        r#"
(progn
  (defvar itu-macro-body-seen nil)
  (setq itu-macro-body-seen nil)
  (eval '(defmacro itu-macro-body-public (form)
           (setq itu-macro-body-seen (cons form itu-macro-body-seen))
           (list 'quote form))
        nil)
  (let* ((first (eval '(itu-macro-body-public (itu-macro-body-unevaluated 1))))
         (hot (eval '(itu-macro-body-public (itu-macro-body-unevaluated 2)))))
    (fset 'itu-macro-body-public
          '(macro lambda (form)
             (setq itu-macro-body-seen (cons form itu-macro-body-seen))
             (list 'quote (cons 'redefined form))))
    (let ((replacement
           (eval '(itu-macro-body-public (itu-macro-body-unevaluated 3)))))
      (list first hot replacement (reverse itu-macro-body-seen)))))
"#,
        &[
            &[("NEOVM_ITU", "off")],
            &[("NEOVM_ITU", "on"), ("NEOVM_ITU_TRIGGER", "call1")],
            &[("NEOVM_ITU", "verify"), ("NEOVM_ITU_TRIGGER", "call1")],
        ],
        expect_test::expect![[
            r#""OK ((itu-macro-body-unevaluated 1) (itu-macro-body-unevaluated 2) (redefined itu-macro-body-unevaluated 3) ((itu-macro-body-unevaluated 1) (itu-macro-body-unevaluated 2) (itu-macro-body-unevaluated 3)))""#
        ]],
    );
}
