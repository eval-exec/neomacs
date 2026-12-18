//! `quit()` is continuable. `Fsignal` is not (`src/eval.c:1934`, `2055-2060`).
//!
//! Printed forms are the assertion. A `Value` kept across a later `eval_str`
//! is not a root, and `NEOVM_GC_STRESS=1` collects it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::emacs_core::eval::{Context, GcInhibitGuard, ThreadingMode};
use crate::emacs_core::print::print_value;
use neovm_value::value::Value;

fn fresh() -> Context {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx
}

fn green() -> Context {
    crate::test_utils::init_test_tracing();
    Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime())
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let value = match ctx.eval_str(src) {
        Ok(value) => value,
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => {
            return format!(
                "ERR {} {}",
                neovm_value::intern::resolve_sym(symbol),
                print_value(&Value::list(data))
            );
        }
        Err(error) => panic!("eval failed for `{src}`: {error:?}"),
    };
    ctx.push_eval_temp_root(value);
    print_value(&value)
}

/// Same form as `debug_on_quit_continue_oracle`, except the watcher's
/// `when` is written as `if`. `when` is a Lisp macro from `subr.el` and is
/// not fbound in the unit runtime.
#[test]
fn debug_on_quit_continue_returns_to_the_caller() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(progn \
           (defvar rv-dyn 'outer) \
           (defvar rv-fdyn 'outer) \
           (defvar rv-armed nil) \
           (add-variable-watcher \
            'rv-fdyn \
            (lambda (_s _nv op _w) \
              (if (and rv-armed (eq op 'let)) \
                  (setq quit-flag t)))) \
           (let ((f (eval '(lambda (rv-fdyn b) b) nil))) \
             (setq rv-armed t) \
             (let ((saw nil)) \
               (let ((debug-on-quit t) \
                     (debugger (lambda (&rest a) \
                                 (setq saw (list (car a) rv-dyn rv-fdyn)) \
                                 nil))) \
                 (let ((ret (condition-case e \
                                (funcall f 'inner 2) \
                              ((debug quit) (list 'quit (car e)))))) \
                   (setq quit-flag nil rv-armed nil) \
                   (list ret saw))))))",
    );
    assert_eq!(got, "(2 (error outer inner))");
}

/// `(signal 'quit nil)` passes continuable false. The debugger runs because
/// the clause contains `debug`, and its return does not resume the body.
#[test]
fn lisp_signal_of_quit_is_not_continuable() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(let ((debug-on-quit t) \
               (debugger (lambda (&rest _) 'continued))) \
           (condition-case e \
               (progn (signal 'quit nil) 'after) \
             ((debug quit) (list 'quit (car e)))))",
    );
    assert_eq!(got, "(quit quit)");
}

/// Fassq polls, then the symbol is read (`src/eval.c:2592-2594`). The
/// debugger `setq`s during the poll. The value after continue is the new
/// one. A stale capture is `(1 9)`.
#[test]
fn continued_quit_rereads_a_dynamic_symbol() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(progn \
           (defvar rv-reread 1) \
           (setq rv-reread 1) \
           (setq debug-on-quit t) \
           (setq debugger (lambda (&rest _) (setq rv-reread 9) nil)) \
           (let ((inhibit-quit t)) \
             (setq quit-flag t) \
             (let ((got (eval '(let ((a 0) (b 0)) \
                                  (setq inhibit-quit nil) \
                                  rv-reread) \
                               t))) \
               (setq quit-flag nil) \
               (list got rv-reread))))",
    );
    assert_eq!(got, "(9 9)");
}

/// Same re-read for a lexical cell. `rv-lex-saw` is set only by the
/// debugger, so a skipped quit is `(1 nil)` and a stale read is `(1 t)`.
#[test]
fn continued_quit_rereads_a_lexical_symbol() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(progn \
           (defvar rv-lex-saw nil) \
           (setq rv-lex-saw nil) \
           (setq debug-on-quit t) \
           (let ((inhibit-quit t)) \
             (setq quit-flag t) \
             (let ((got (eval '(let ((c 1) (a 0) (b 0)) \
                                  (setq debugger \
                                        (lambda (&rest _) \
                                          (setq rv-lex-saw t) \
                                          (setq c 9) \
                                          nil)) \
                                  (setq inhibit-quit nil) \
                                  c) \
                               t))) \
               (setq quit-flag nil) \
               (list got rv-lex-saw))))",
    );
    assert_eq!(got, "(9 t)");
}

/// The poll that observes `quit-flag` quits before the next subr runs.
#[test]
fn quit_at_the_poll_does_not_run_the_next_subr() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(let ((side nil)) \
           (condition-case e \
               (progn (setq quit-flag t) (setq side 'ran) 'after) \
             (quit (list 'quit side (car e)))))",
    );
    assert_eq!(got, "(quit nil quit)");
}

/// A continued quit returns to the `setq`. GNU: `(after ran)`.
#[test]
fn continued_quit_then_runs_the_subr() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(let ((side nil)) \
           (setq debug-on-quit t) \
           (setq debugger (lambda (&rest _) nil)) \
           (list \
            (condition-case e \
                (progn (setq quit-flag t) (setq side 'ran) 'after) \
              ((debug quit) (list 'quit (car e)))) \
            side))",
    );
    assert_eq!(got, "(after ran)");
}

/// `garbage-collect` during quit dispatch returns nil, and a cons the
/// debugger can still name stays intact. Same-thread half of the heap inhibit.
#[test]
fn garbage_collect_during_quit_dispatch_returns_nil() {
    let mut ctx = fresh();
    let got = eval_printed(
        &mut ctx,
        "(progn \
           (setq debug-on-quit t) \
           (setq debugger (lambda (&rest _) (setq r1 (garbage-collect)) nil)) \
           (setq signal-hook-function (lambda (&rest _) (setq r2 (garbage-collect)))) \
           (setq r1 'unset r2 'unset) \
           (setq held (cons 'keep 1)) \
           (setq quit-flag t) \
           (let ((ret (condition-case e \
                          (identity 1) \
                        (quit (list 'quit (car e)))))) \
             (list r1 r2 ret (car held) (cdr held))))",
    );
    assert_eq!(got, "(nil nil 1 keep 1)");
}

/// While one thread is inside quit dispatch, another thread's collector entry
/// sees the heap inhibit. The cons allocated on the dispatching thread is
/// still readable, and `(garbage-collect)` from the guard returns nil.
#[test]
fn other_thread_sees_quit_dispatch_inhibit_and_collect_does_not_run() {
    let mut ctx = green();
    assert_eq!(
        eval_printed(&mut ctx, "(thread-join (make-thread (lambda () 'warm)))"),
        "warm"
    );

    let seen = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let seen_thr = Arc::clone(&seen);
    let stop_thr = Arc::clone(&stop);
    let watcher = std::thread::spawn(move || {
        while !stop_thr.load(Ordering::Acquire) {
            if super::quit_dispatch_gc_inhibited() {
                seen_thr.store(true, Ordering::Release);
            }
            std::thread::yield_now();
        }
    });

    let got = eval_printed(
        &mut ctx,
        "(progn \
           (setq held (cons 'keep 1)) \
           (setq debug-on-quit t) \
           (setq r1 'unset) \
           (setq debugger \
                 (lambda (&rest _) \
                   (setq r1 (garbage-collect)) \
                   (let ((i 0)) \
                     (while (< i 200000) \
                       (setq i (1+ i)))) \
                   nil)) \
           (setq quit-flag t) \
           (let ((ret (identity 1))) \
             (list r1 ret (car held) (cdr held))))",
    );
    stop.store(true, Ordering::Release);
    watcher.join().expect("watcher");
    assert_eq!(got, "(nil 1 keep 1)");
    assert!(
        seen.load(Ordering::Acquire),
        "an OS thread must observe the heap inhibit while quit dispatch runs"
    );

    let cons = ctx.eval_str("(cons 'keep 1)").expect("cons");
    ctx.push_eval_temp_root(cons);
    let before = ctx.tagged_heap.gc_collections();
    {
        let mut guard = GcInhibitGuard::enter_quit_dispatch(&mut ctx);
        let cx = guard.context();
        assert_eq!(eval_printed(cx, "(garbage-collect)"), "nil");
        cx.gc_collect_from_current_roots_flow()
            .expect("inhibited collect returns");
        assert_eq!(
            cx.tagged_heap.gc_collections(),
            before,
            "quit-dispatch inhibit must not run a collection"
        );
        assert_eq!(print_value(&cons), "(keep . 1)");
    }
    ctx.green_teardown();
}
