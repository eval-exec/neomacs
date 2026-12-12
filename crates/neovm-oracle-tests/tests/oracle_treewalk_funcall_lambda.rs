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

/// The same rv-aq probe as [`lexenv_fassq_quit_cadence_oracle`], with a
/// fixnum atom body: the quit armed at the `Ffuncall` entry cannot fire
/// inside the body (a non-cons `eval_sub` returns before `maybe_quit`,
/// `src/eval.c:2597-2598`), so the body returns 7 and the quit is caught
/// afterwards. This row does reach the atom body.
#[test]
fn quit_at_a_one_atom_lambda_body_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defmacro rv-aq-once (tag mkfn)
    `(let ((box (list 'unset)) (n 0))
       (let* ((fn ,mkfn)
              (res
               (condition-case nil
                   (let ((debugger (lambda (&rest _)
                                     (setq n (1+ n))
                                     (backtrace-debug 0 nil (cond ((= n 1) 'setcar) ((= n 2) 'funcall) (t fn)))
                                     (if (< n 3) (setq debug-on-next-call t) (setq quit-flag t)))))
                     (setq debug-on-next-call t)
                     (setcar box (funcall fn))
                     (identity 'after))
                 (quit 'q))))
         (setq quit-flag nil debug-on-next-call nil)
         (list ',tag res (car box) n))))
  (rv-aq-once aq-fixnum (lambda () 7)))"#;
    let expected = expect_test::expect![[r#""OK (aq-fixnum q 7 3)""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// `Fassq` (`src/fns.c:1966-1974`) walks with `FOR_EACH_TAIL`, whose stepper
/// polls quit after the second cell and every `2^(k+1)-2` cells
/// (`src/lisp.h:5886-5889`). A symbol bound in the third cell, or missing
/// from a three-cell environment, therefore quits before the atom returns;
/// a first-cell binding does not.
#[test]
fn lexenv_fassq_quit_cadence_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-sv 'global)
  (defmacro rv-aq (tag mkfn)
    `(let ((a 1) (b 2) (c 3) (box (list 'unset)) (n 0))
       (ignore a b c)
       (let* ((fn ,mkfn)
              (res
               (condition-case nil
                   (let ((debugger (lambda (&rest _)
                                     (setq n (1+ n))
                                     (backtrace-debug 0 nil (cond ((= n 1) 'setcar) ((= n 2) 'funcall) (t fn)))
                                     (if (< n 3) (setq debug-on-next-call t) (setq quit-flag t)))))
                     (setq debug-on-next-call t)
                     (setcar box (funcall fn))
                     (identity 'after))
                 (quit 'q))))
         (setq quit-flag nil debug-on-next-call nil)
         (list ',tag res (car box) n))))
  (list
   (rv-aq aq-mic-third (make-interpreted-closure nil '(z) '((x . 1) (y . 2) (z . 3))))
   (rv-aq aq-mic-first (make-interpreted-closure nil '(x) '((x . 1) (y . 2) (z . 3))))
   (rv-aq aq-mic-special (make-interpreted-closure nil '(rv-sv) '((x . 1) (y . 2) (z . 3) t)))
   (rv-aq aq-fixnum (lambda () 7))
   (rv-aq aq-first (lambda () n))))"#;
    let expected = expect_test::expect![[
        r#""OK ((aq-mic-third q unset 3) (aq-mic-first q 1 3) (aq-mic-special q unset 3) (aq-fixnum q 7 3) (aq-first q 3 3))""#
    ]];
    common::assert_oracle_parity_expect(form, expected);
}

/// A quit from the deferred Fassq poll inside a dynamic `let` is dispatched
/// at the poll. `z` is the third cell, so GNU polls after the second step
/// (`src/lisp.h` `FOR_EACH_TAIL`) and `signal-hook-function` sees the let's
/// binding (`t`), not the binding left after the `let` unwinds (`outer`).
/// The argument and `if` rows quit at cons-form entry (`src/eval.c:2600`),
/// which dispatches at that poll for the same reason.
#[test]
fn let_body_fassq_quit_dispatches_inside_the_binding_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-dyn 'outer)
  (mapcar
   (lambda (form)
     (let ((seen nil))
       (let ((signal-hook-function (lambda (s _d) (push (list s rv-dyn) seen))))
         (condition-case e
             (eval form '((x . 1) (y . 2) (z . 3)))
           ((debug quit) (list 'quit (car e)))))
       (setq quit-flag nil)
       seen))
   '((let ((rv-dyn (set 'quit-flag t))) z)
     (let ((rv-dyn (set 'quit-flag t))) (list z))
     (let ((rv-dyn (set 'quit-flag t))) (if z 1 2)))))"#;
    let expected = expect_test::expect![[r#""OK (((quit t)) ((quit t)) ((quit t)))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// GNU polls quit at the head of every formal (`src/eval.c:3399`), before a
/// dynamic lambda's formal is bound. With a watcher on the formal, the quit
/// fires before `specbind`, so the watcher records nothing.
#[test]
fn formal_quit_cadence_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defmacro rv-qf (tag f &rest args)
    `(let ((fn ,f) (n 0) (rec nil) (out nil))
       (setq out
             (condition-case e
                 (let ((debugger (lambda (&rest dargs)
                                   (setq n (1+ n))
                                   (push dargs rec)
                                   (if (= n 1) (setq debug-on-next-call t) (setq quit-flag t)))))
                   (list 'returned (progn (setq debug-on-next-call t) (funcall fn ,@args))))
               (quit (list 'quit (car e)))))
       (setq quit-flag nil debug-on-next-call nil)
       (list ',tag out (reverse rec))))
  (defvar rv-w 0)
  (defvar rv-wlog nil)
  (add-variable-watcher 'rv-w (lambda (_s nv op _w) (push (list op nv) rv-wlog)))
  (let ((row (rv-qf qf-dyn-watch (eval '(lambda (rv-w) rv-w) nil) 5)))
    (list row (reverse rv-wlog))))"#;
    let expected =
        expect_test::expect![[r#""OK ((qf-dyn-watch (quit quit) ((t) (lambda))) nil)""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// GNU polls at formal 2's head with formal 1 still bound (`src/eval.c:3399`)
/// and runs the hook there (`src/eval.c:1965`). The watcher sits on `rv-fdyn`,
/// not on `rv-dyn`: a watcher on the variable whose new value is the quit
/// fires inside `specbind`, before that value is stored.
///
/// The signal-hook row includes the return. With no debugger, quit is not
/// continued (`src/eval.c:2059`), so both sides return `(quit quit)`. The
/// debugger row prints only what the debugger saw. GNU then continues and
/// the call returns `2`; that return is the continuable-quit gap, not this
/// row.
#[test]
fn dyn_formal_quit_dispatches_while_formal_1_is_bound_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-dyn 'outer)
  (defvar rv-fdyn 'outer)
  (defvar rv-armed nil)
  (add-variable-watcher
   'rv-fdyn
   (lambda (_s _nv op _w)
     (when (and rv-armed (eq op 'let))
       (setq quit-flag t))))
  (let ((f (eval '(lambda (rv-fdyn b) b) nil)))
    (setq rv-armed t)
    (let ((hook nil) (ret nil) (dbg nil))
      (let ((signal-hook-function
             (lambda (s _d) (push (list s rv-dyn rv-fdyn) hook))))
        (setq ret
              (condition-case e
                  (funcall f 'inner 2)
                ((debug quit) (list 'quit (car e))))))
      (setq quit-flag nil rv-armed nil)
      (setq rv-fdyn 'outer)
      (setq rv-armed t)
      (let ((debug-on-quit t)
            (debugger
             (lambda (&rest a) (push (list (car a) rv-dyn rv-fdyn) dbg) nil)))
        (condition-case e
            (funcall f 'inner 2)
          ((debug quit) (list 'quit (car e)))))
      (list (list hook ret) dbg))))"#;
    let expected = expect_test::expect![[
        r#""OK ((((quit outer inner)) (quit quit)) ((error outer inner)))""#
    ]];
    common::assert_oracle_parity_expect(form, expected);
}

/// A void-variable atom body must dispatch the computed error, not return it
/// undispatched: `signal-hook-function` sees it, and `debug-on-error`
/// selects its `(debug error)` handler. The dynamic hook must see the
/// callee's binding, not the binding left after the callee unwinds.
///
/// The dynamic debugger row is a separate test. GNU `maybe_call_debugger`
/// (`src/eval.c`) enters the debugger only when
/// `when_entered_debugger < num_nonmacro_input_events`. One batch evaluation
/// does not advance that counter, so a second `debug-on-error` row in this
/// form would not call the debugger.
#[test]
fn atom_error_signal_dispatch_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-dyn 'outer)
  (list
   (let ((log nil))
     (let ((signal-hook-function (lambda (s d) (push (list s d) log))))
       (condition-case nil (funcall (lambda () rv-void2)) (error nil)))
     (list log))
   (let ((log nil))
     (let ((debug-on-error t) (debugger (lambda (&rest a) (push (car a) log) nil)))
       (condition-case nil (funcall (lambda () rv-void3)) ((debug error) 'handled)))
     (list log))
   (let ((seen nil))
     (let ((signal-hook-function (lambda (_s _d) (push rv-dyn seen))))
       (condition-case nil
           (funcall (eval '(lambda (rv-dyn) rv-void5) nil) 'inner)
         (error nil)))
     seen)))"#;
    let expected =
        expect_test::expect![[r#""OK ((((void-variable (rv-void2)))) ((error)) (inner))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// `debug-on-error` must observe the callee's dynamic binding. Its own
/// evaluation, so it is the first debugger entry (`src/eval.c`
/// `maybe_call_debugger`). A late dispatch, after the callee's bindings
/// unwind, would push `outer`.
#[test]
fn atom_error_signal_dispatch_debugger_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-dyn 'outer)
  (let ((seen nil))
    (let ((debug-on-error t)
          (debugger (lambda (&rest _a) (push rv-dyn seen) nil)))
      (condition-case nil
          (funcall (eval '(lambda (rv-dyn) rv-void6) nil) 'inner)
        ((debug error) 'handled)))
    seen))"#;
    let expected = expect_test::expect![[r#""OK (inner)""#]];
    common::assert_oracle_parity_expect(form, expected);
}
