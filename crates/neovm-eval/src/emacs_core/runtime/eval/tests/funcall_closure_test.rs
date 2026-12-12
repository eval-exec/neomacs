//! `funcall` of an interpreted closure keeps the value, a lexical capture,
//! the arity error, and the non-closure path.
//!
//! `Flet` evaluates every init before binding (`eval.c:1156-1168`). A
//! `lambda` in the same `let` therefore closes over the outer environment,
//! and `(let ((captured 31) (closure (lambda () captured))) (funcall closure))`
//! is `void-variable`. The capture that `funcall` must keep is a lambda
//! built after the binding exists (`let` body, or `let*`).
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn funcall_of_an_interpreted_closure_returns_its_body() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(eval(&mut ev, "(funcall (lambda () 31))"), "31");
    assert_eq!(eval(&mut ev, "(funcall (lambda (x) x) 7)"), "7");
    assert_eq!(
        eval(
            &mut ev,
            "(eval '(let ((captured 31)) (funcall (lambda () captured))) t)"
        ),
        "31"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(eval '(let* ((captured 31) (closure (lambda () captured))) (funcall closure)) t)"
        ),
        "31"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(eval '(let ((captured 31)) (funcall (lambda (n) (+ captured n)) 11)) t)"
        ),
        "42"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (eval '(let ((captured 31) (closure (lambda () captured))) (funcall closure)) t) (error err))"
        ),
        "(void-variable captured)"
    );
    assert_eq!(eval(&mut ev, "(funcall 'identity 6)"), "6");
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (funcall (lambda () 1) 2) (error (car err)))"
        ),
        "wrong-number-of-arguments"
    );
    // A nil arglist skips the formal walk (`src/eval.c:3397`). A dotted
    // arglist is not nil: the walk still reports `invalid-function`.
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (funcall (lambda (a . b) a) 1) (error (car err)))"
        ),
        "invalid-function"
    );
    assert_eq!(eval(&mut ev, "(funcall (lambda ()))"), "nil");
}
