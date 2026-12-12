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
        Ok(value) => print_value(&value).into_lisp_text(),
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
    // A second form keeps the walk. A cons body is not the atom shortcut.
    assert_eq!(eval(&mut ev, "(funcall (lambda () 1 2))"), "2");
    assert_eq!(eval(&mut ev, "(funcall (lambda () 'a))"), "a");
}

/// GNU `Ffuncall` quits before the body (`src/eval.c:3194`). The handler
/// has to be entered before `quit-flag` is set: the next cons form's
/// `maybe_quit` runs at its own entry. `inhibit-quit` still suppresses it.
#[test]
fn funcall_of_a_closure_still_honors_quit() {
    // A thread holds one Context heap. Drop the first before the second.
    {
        let mut ev = Context::new(crate::test_utils::unit_runtime());
        assert_eq!(
            eval(
                &mut ev,
                "(condition-case nil
                     (progn (setq quit-flag t) (funcall (lambda () 31)))
                   (quit 'quit))"
            ),
            "quit"
        );
    }
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(let ((inhibit-quit t))
               (setq quit-flag t)
               (prog1 (funcall (lambda () 31))
                 (setq quit-flag nil)))"
        ),
        "31"
    );
}

/// Entry and debug-on-exit for each frame of `(funcall (lambda () 31))`
/// (`src/eval.c:2620-2621`, `src/eval.c:3208-3215`). The outer cons, the
/// `lambda` argument, and `Ffuncall` are three frames, so the re-armed
/// handler runs six times. The body is a fixnum and adds no frame. Skipping
/// the `Ffuncall` frame leaves the counter short of six.
#[test]
fn an_armed_debugger_still_sees_funcall_of_a_closure() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(&mut ev, "(setq tw-n 0)");
    eval(
        &mut ev,
        "(setq debugger (lambda (&rest args) (setq tw-n (1+ tw-n)) (prog1 (if (eq (car args) 'exit) (car (cdr args)) nil) (setq debug-on-next-call t))))",
    );
    eval(&mut ev, "(setq debug-on-next-call t)");
    assert_eq!(eval(&mut ev, "(funcall (lambda () 31))"), "31");
    assert_eq!(eval(&mut ev, "tw-n"), "6");
}

/// `lisp_eval_depth` still counts a closure `funcall` (`src/eval.c:3196`).
#[test]
fn funcall_of_a_closure_still_signals_at_the_lisp_depth_limit() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(&mut ev, "(setq max-lisp-eval-depth 100)");
    eval(
        &mut ev,
        "(setq tw-nest (lambda (n) (if (< n 1) 1 (funcall tw-nest (1- n)))))",
    );
    assert_eq!(eval(&mut ev, "(funcall tw-nest 5)"), "1");
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (funcall tw-nest 400) (error (car err)))"
        ),
        "excessive-lisp-nesting"
    );
}

/// The evaluated backtrace frame is live while the body runs
/// (`src/eval.c:3204`, `record_in_backtrace` of the function and its args).
#[test]
fn funcall_of_a_closure_keeps_its_backtrace_frame() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(eval '(let* ((closure nil) (hit nil))
                      (setq closure
                            (lambda ()
                              (let ((n 0))
                                (while (< n 6)
                                  (let ((frame
                                         (backtrace-frame--internal
                                          (lambda (evald func args flags)
                                            (list evald (eq func closure) args flags))
                                          n nil)))
                                    (if frame
                                        (if (car (cdr frame))
                                            (setq hit frame))))
                                  (setq n (1+ n))))))
                      (funcall closure)
                      hit) t)"
        ),
        "(t t nil nil)"
    );
}
