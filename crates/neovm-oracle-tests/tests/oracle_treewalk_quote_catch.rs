//! Quote-alias arity and the quoted catch fast path, against GNU Emacs 31.1.
//!
//! `src/eval.c:1362-1363` pops the quote frame before `Fprogn`. Quit still
//! runs at `eval_sub` entry (`src/eval.c:2600`), and the depth count is the
//! same one `Fprogn` of a quote pays (`src/eval.c:2604`). An alias of the
//! quote subr signals the surface name below min_args (`src/eval.c:2645-2652`)
//! and `quote` for extra arguments (`src/eval.c:520-522`).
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

#[test]
fn quit_at_quoted_catch_fixnum_body_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((rec nil))
  (let ((debugger (lambda (&rest args) (setq rec (cons args rec)) (setq quit-flag t) nil)))
    (list (condition-case e2
              (list (condition-case err
                        (progn (setq debug-on-next-call t) (catch 'tag 1))
                      (quit (list 'inner-quit err)))
                    (identity 'after))
            (quit (list 'outer-quit e2)))
          rec)))"#;
    let expected = expect_test::expect![[r#""OK (((inner-quit (quit)) after) ((t)))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

#[test]
fn throw_on_input_at_quoted_catch_fixnum_body_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((rec nil))
  (let ((debugger (lambda (&rest args) (setq rec (cons args rec)) (setq quit-flag 'toi) nil)))
    (list (catch 'toi
            (let ((throw-on-input 'toi))
              (list (progn (setq debug-on-next-call t) (catch 'tag 1))
                    (identity 'after))))
          rec)))"#;
    let expected = expect_test::expect![[r#""OK (t ((t)))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// `tw-max-ok` returns the first nesting that exceeds the limit, so the
/// absolute values carry the harness's own base eval depth. The contract
/// this pins is the relation: `catch` of a quoted tag consumes exactly the
/// depth of `progn` of a quoted tag at both parities, and the fixnum-only
/// `progn` body stays one level deeper only on the boundary limit
/// (`src/eval.c:2604`). Skipping the quote's depth count would make catch
/// succeed one level deeper than `progn 'tag` and break the first equality.
#[test]
fn quoted_catch_and_progn_share_the_depth_boundary_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defun tw-nest (n form) (if (= n 0) (eval form t) (tw-nest (1- n) form)))
  (defun tw-max-ok (form)
    (let ((n 0))
      (while (condition-case nil (progn (tw-nest n form) t) (excessive-lisp-nesting nil))
        (setq n (1+ n)))
      n))
  (list
   (let ((max-lisp-eval-depth 300))
     (list (tw-max-ok '(catch 'tag 1))
           (tw-max-ok '(progn 'tag 1))
           (tw-max-ok '(progn 1 2))))
   (let ((max-lisp-eval-depth 301))
     (list (tw-max-ok '(catch 'tag 1))
           (tw-max-ok '(progn 'tag 1))
           (tw-max-ok '(progn 1 2))))))"#;
    // Attested GNU 31.1 output in this harness: limit 300 is the boundary
    // (catch == progn-quote = 136, fixnum progn = 137); limit 301 is not
    // (all 137). These absolutes include the harness base depth; the
    // invariant is the relation documented above.
    let expected = expect_test::expect![[r#""OK ((136 136 137) (137 137 137))""#]];
    common::assert_oracle_parity_expect(form, expected);
}
