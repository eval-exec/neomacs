//! Quote-alias arity against GNU Emacs 31.1.
//!
//! An alias of the quote subr signals the surface name below min_args
//! (`src/eval.c:2645-2652`) and `quote` for extra arguments
//! (`src/eval.c:520-522`).
use crate::common;

#[test]
fn quote_alias_arity_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (fset 'cf-qa (symbol-function 'quote))
  (defalias 'cf-qd 'quote)
  (list
   (condition-case err (eval '(cf-qa) t) (error err))
   (condition-case err (eval '(cf-qa a b) t) (error err))
   (condition-case err (eval '(cf-qa a b c) t) (error err))
   (condition-case err (eval '(cf-qa a . b) t) (error err))
   (eval '(cf-qa 7) t)
   (condition-case err (eval '(cf-qd) t) (error err))
   (condition-case err (eval '(cf-qd a b) t) (error err))
   (eval '(catch (cf-qd tg) (throw 'tg 5)) t)))"#;
    let expected = expect_test::expect![[
        r#""OK ((wrong-number-of-arguments cf-qa 0) (wrong-number-of-arguments quote 2) (wrong-number-of-arguments quote 3) (wrong-type-argument listp b) 7 (wrong-number-of-arguments cf-qd 0) (wrong-number-of-arguments quote 2) 5)""#
    ]];
    common::assert_oracle_parity_expect(form, expected);
}
