//! Empty formal lists, dotted tails and one-atom lambda bodies, against GNU
//! Emacs 31.1.
//!
//! `funcall_lambda` walks the formals only while `CONSP (syms_left)`
//! (`src/eval.c:3397`), so a nil arglist skips the loop and its `maybe_quit`;
//! the only remaining check is the post-loop extra-argument signal. The body
//! is `Fprogn` (`src/eval.c:3448-3455`), whose `eval_sub` returns a non-cons
//! atom before `maybe_quit`, the depth count and GC (`src/eval.c:2587-2594`).
use crate::common;

#[test]
fn empty_formal_list_and_dotted_tail_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((f (lambda ()))
      (g (lambda (a . b) a))
      (h (lambda (&optional a) a))
      (r (lambda (&rest xs) xs)))
  (list
   (funcall f)
   (condition-case err (funcall f 1)
     (wrong-number-of-arguments
      (list (car err) (nth 2 err) (eq (nth 1 err) f))))
   (condition-case err (funcall g)
     (wrong-number-of-arguments (list (car err) (nth 2 err))))
   (condition-case err (funcall g 1)
     (invalid-function (list (car err) (functionp (nth 1 err)))))
   (condition-case err (funcall g 1 2)
     (invalid-function (list (car err) (functionp (nth 1 err)))))
   (funcall h)
   (funcall h 7)
   (funcall r)
   (funcall r 1 2)))"#;
    let expected = expect_test::expect![[
        r#""OK (nil (wrong-number-of-arguments 1 t) (wrong-number-of-arguments 0) (invalid-function t) (invalid-function t) nil 7 nil (1 2))""#
    ]];
    common::assert_oracle_parity_expect(form, expected);
}

#[test]
fn one_atom_lambda_body_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(list (funcall (lambda () 1 2))
             (funcall (lambda () 'a))
             (funcall (lambda () 42))
             (funcall (lambda () nil))
             (condition-case err (funcall (lambda () no-such-tw-var)) (error (car err)))
             (funcall (lambda () "s")))"#;
    let expected = expect_test::expect![[r#""OK (2 a 42 nil void-variable \"s\")""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// The debugger arms `quit-flag` on the `funcall` entry; GNU checks quit
/// before the body (`src/eval.c:3194`), so the atom body does not run.
#[test]
fn quit_at_a_one_atom_lambda_body_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((rec nil))
  (let ((debugger (lambda (&rest args)
                    (setq rec (cons args rec))
                    (setq quit-flag t)
                    nil)))
    (list (condition-case e
              (list (progn (setq debug-on-next-call t)
                           (funcall (lambda () 31)))
                    (identity 'after))
            (quit (list 'inner-quit (car e))))
          rec)))"#;
    let expected = expect_test::expect![[r#""OK ((inner-quit quit) ((t)))""#]];
    common::assert_oracle_parity_expect(form, expected);
}
