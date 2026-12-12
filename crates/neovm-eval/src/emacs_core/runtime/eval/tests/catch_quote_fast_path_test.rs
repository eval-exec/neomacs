//! `catch` of a primitive `(quote TAG)` and a one-fixnum body.
//!
//! The fast path inside `sf_catch_value_named` must not change what GNU
//! `Fcatch` returns (`src/eval.c:1362-1363`). These locks cover the shapes
//! that stay on `eval_sub` and `Fprogn`: an `fset` `quote`, a wrong arity,
//! a dotted tag list, a throw, and a binding that has to unwind.
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn catch_of_a_quoted_tag_returns_the_body() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(eval(&mut ev, "(catch 'tw-tag 1)"), "1");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag 1 2)"), "2");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag 'done)"), "done");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag)"), "nil");
    // A dotted catch form is rejected by `list_length` before `Fcatch`
    // (`src/eval.c:2643`). The tail that fails the list test is `2`.
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch 'tw-tag 1 . 2) (error err))"
        ),
        "(wrong-type-argument listp 2)"
    );
    assert_eq!(eval(&mut ev, "(catch 'outer (catch 'inner 1))"), "1");
    assert_eq!(eval(&mut ev, "(catch (identity 'tw-tag) 1)"), "1");
    assert_eq!(eval(&mut ev, "(catch 1 2)"), "2");
    assert_eq!(eval(&mut ev, "(catch '(a . b) 1)"), "1");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag (progn 1))"), "1");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag (throw 'tw-tag 9))"), "9");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag (let ((x 2)) x))"), "2");
    assert_eq!(
        eval(
            &mut ev,
            "(let ((x 1)) (catch 'tw-tag (let ((x 3)) (throw 'tw-tag x))) x)"
        ),
        "1"
    );
    assert_eq!(
        eval(&mut ev, "(condition-case err (catch) (error err))"),
        "(wrong-number-of-arguments catch 0)"
    );
    assert_eq!(
        eval(&mut ev, "(condition-case err (catch . 1) (error err))"),
        "(wrong-type-argument listp 1)"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch (quote a b) 1) (error err))"
        ),
        "(wrong-number-of-arguments quote 2)"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch (quote) 1) (error err))"
        ),
        "(wrong-number-of-arguments quote 0)"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch (quote a . b) 1) (error err))"
        ),
        "(wrong-type-argument listp b)"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch 'tw-tag (throw 'other 1)) (no-catch (car err)))"
        ),
        "no-catch"
    );
}

#[test]
fn an_alias_of_quote_still_supplies_the_catch_tag() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(&mut ev, "(fset 'cf-qa (symbol-function 'quote))");
    assert_eq!(eval(&mut ev, "(catch (cf-qa tw-tag) 1)"), "1");
    assert_eq!(
        eval(&mut ev, "(catch (cf-qa tw-tag) (throw 'tw-tag 4))"),
        "4"
    );
}

#[test]
fn fset_of_quote_is_the_tag_evaluator() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    // The lambda's argument is evaluated, so the variable must exist.
    // `symbol-value` yields the tag without going through `quote` again.
    eval(&mut ev, "(setq tw-tag nil)");
    eval(&mut ev, "(setq tw-other 'other)");
    eval(&mut ev, "(setq tw-quote-sym 'quote)");
    // Bound before `quote` is replaced. The lambda must not call `quote`:
    // that cell is the lambda, so `'error` would evaluate the variable.
    eval(&mut ev, "(setq tw-err 'error)");
    eval(&mut ev, "(setq tw-data '(tw-quote-ran))");
    eval(
        &mut ev,
        "(fset 'quote (lambda (_x) (signal tw-err tw-data)))",
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch 'tw-tag 1) (error err))"
        ),
        "(error tw-quote-ran)"
    );
    // `'quote` would call the lambda just installed. The symbol was saved.
    // The body reads `tw-other`; a quoted name would call this lambda again.
    eval(&mut ev, "(fset tw-quote-sym (lambda (_x) tw-other))");
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (catch 'tw-tag (throw 'tw-tag 7)) (no-catch (car err)))"
        ),
        "7"
    );
}

#[test]
fn catch_nesting_still_signals_at_the_lisp_depth_limit() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(&mut ev, "(setq max-lisp-eval-depth 100)");
    eval(
        &mut ev,
        "(setq tw-catch-nest (lambda (n) (if (< n 1) 1 (catch 'tw-tag (funcall tw-catch-nest (1- n))))))",
    );
    assert_eq!(eval(&mut ev, "(funcall tw-catch-nest 5)"), "1");
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (funcall tw-catch-nest 400) (error (car err)))"
        ),
        "excessive-lisp-nesting"
    );
}

#[test]
fn an_armed_debugger_still_sees_the_quoted_catch_tag() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(&mut ev, "(setq tw-n 0)");
    // `prog1` returns the exit value before the re-arm, so the arming `setq`
    // is the last form and does not itself enter the debugger. Catch entry,
    // quote entry, and the two exits are four calls. Skipping the quote
    // frame leaves the counter at the catch pair.
    eval(
        &mut ev,
        "(setq debugger (lambda (&rest args) (setq tw-n (1+ tw-n)) (prog1 (if (eq (car args) 'exit) (car (cdr args)) nil) (setq debug-on-next-call t))))",
    );
    eval(&mut ev, "(setq debug-on-next-call t)");
    assert_eq!(eval(&mut ev, "(catch 'tw-tag 1)"), "1");
    assert_eq!(eval(&mut ev, "tw-n"), "4");
}

/// Quit is armed by the debugger on the quote entry, before the fixnum body
/// (`src/eval.c:2600`). The body must not run. GNU prints
/// `(((inner-quit (quit)) after) ((t)))`.
#[test]
fn quit_flag_set_on_the_quoted_tag_fires_before_the_fixnum_body() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(let ((rec nil))
               (let ((debugger (lambda (&rest args)
                                 (setq rec (cons args rec))
                                 (setq quit-flag t)
                                 nil)))
                 (list (condition-case e2
                           (list (condition-case err
                                     (progn (setq debug-on-next-call t)
                                            (catch 'tag 1))
                                   (quit (list 'inner-quit err)))
                                 (identity 'after))
                         (quit (list 'outer-quit e2)))
                       rec)))"
        ),
        "(((inner-quit (quit)) after) ((t)))"
    );
}

/// `throw-on-input` armed by the debugger on the quote entry throws before the
/// fixnum body (`src/eval.c:2600`). GNU prints `(t ((t)))`.
#[test]
fn throw_on_input_set_on_the_quoted_tag_throws_before_the_fixnum_body() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(let ((rec nil))
               (let ((debugger (lambda (&rest args)
                                 (setq rec (cons args rec))
                                 (setq quit-flag 'toi)
                                 nil)))
                 (list (catch 'toi
                         (let ((throw-on-input 'toi))
                           (list (progn (setq debug-on-next-call t)
                                        (catch 'tag 1))
                                 (identity 'after))))
                       rec)))"
        ),
        "(t ((t)))"
    );
}

/// The depth boundary of a quoted catch matches a quoted progn (`src/eval.c:2604`).
/// Testing consecutive even/odd limits (300 and 301) alongside `(progn 1 2)`
/// (which has no quote cons) guarantees one limit sits on the exact 1-depth
/// boundary where skipping the quote depth count would make `catch` match
/// `(progn 1 2)` instead of `(progn 'tag 1)`.
#[test]
fn quoted_catch_and_progn_share_the_depth_boundary() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(fset 'tw-nest (lambda (n form) (if (= n 0) (eval form t) (tw-nest (1- n) form))))",
    );
    eval(
        &mut ev,
        "(fset 'tw-max-ok (lambda (form)
           (let ((n 0))
             (while (condition-case nil (progn (tw-nest n form) t)
                      (excessive-lisp-nesting nil))
               (setq n (1+ n)))
             n)))",
    );
    assert_eq!(
        eval(
            &mut ev,
            "(list
               (let ((max-lisp-eval-depth 300))
                 (list (tw-max-ok '(catch 'tag 1))
                       (tw-max-ok '(progn 'tag 1))
                       (tw-max-ok '(progn 1 2))))
               (let ((max-lisp-eval-depth 301))
                 (list (tw-max-ok '(catch 'tag 1))
                       (tw-max-ok '(progn 'tag 1))
                       (tw-max-ok '(progn 1 2)))))"
        ),
        "((144 144 145) (145 145 145))"
    );
}
