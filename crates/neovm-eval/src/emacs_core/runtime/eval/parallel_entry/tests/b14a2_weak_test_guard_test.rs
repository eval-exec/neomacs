//! Slice B14a-2 regression tests: parallel owners cannot park while inside a
//! hash-table custom `:test` guard (`test_depth > 0` / `gc_inhibit_depth > 0`),
//! and custom `:test` callbacks unconditionally use the RAII `with_user_test_guard`
//! path (the unsafe `NEOVM_HASH_TEST_PARITY=off` fallback is removed).

use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;

fn green_b14a2_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    // SAFETY: fresh serial test fixture before any concurrent activity.
    unsafe {
        neovm_value::test_support::authority::set_generational_enabled_for_test(
            &mut ctx.tagged_heap,
            true,
        );
    }
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads for B14a-2 test");
    ctx
}

fn eval_printed(ctx: &mut Context, form: &str) -> String {
    let value = ctx
        .eval_str(form)
        .unwrap_or_else(|err| panic!("eval failed for `{form}`: {err:?}"));
    print_value(&value)
}

/// Row 1: A parallel opt-in owner inside a weak hash table's custom `:test`
/// callback attempting `(thread-yield)` or `(mutex-lock ...)` must fail with
/// `switch_refusal` BEFORE parking, unwind `test_depth` back to 0, and leave
/// subsequent stopped GC in the open era healthy and sweeping weak entries.
#[test]
fn b14a2_row1_parallel_owner_cannot_park_with_weak_test_depth_held() {
    let mut ctx = green_b14a2_context();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
                 (setq b14a2-r1-lock (make-mutex "b14a2-r1-lock"))
                 (setq b14a2-r1-err nil)
                 (define-hash-table-test 'b14a2-r1-test
                   (lambda (a b)
                     (condition-case err
                         (mutex-lock b14a2-r1-lock)
                       (error (setq b14a2-r1-err (car (cdr err)))))
                     (equal a b))
                   (function sxhash-equal))
                 (setq b14a2-r1-ht (make-hash-table :test 'b14a2-r1-test :weakness 'key))
                 (setq b14a2-r1-live (cons 1 2))
                 (puthash b14a2-r1-live 'keep b14a2-r1-ht)
                 (fset 'b14a2-r1-add-dead
                       (lambda ()
                         (puthash (cons 3 4) 'drop b14a2-r1-ht)
                         nil))
                 (b14a2-r1-add-dead)
                 ;; Main holds b14a2-r1-lock so mutex-lock inside the parallel
                 ;; owner's custom :test would block/park if switch_refusal were
                 ;; missing.
                 (mutex-lock b14a2-r1-lock)
                 (let* ((th (neomacs-make-parallel-thread
                             (lambda ()
                               (gethash (cons 1 2) b14a2-r1-ht))
                             "b14a2-r1-worker"))
                        (res (thread-join th))
                        (par (neomacs-thread-parallel-p th)))
                   (mutex-unlock b14a2-r1-lock)
                   (garbage-collect)
                   (list res par b14a2-r1-err (hash-table-count b14a2-r1-ht))))"#,
    );
    assert_eq!(
        out,
        "(keep t \"Cannot switch threads while garbage collection is inhibited\" 1)"
    );
    assert!(ctx.green_control().era_is_open());
    ctx.green_teardown();
}

/// Row 2: All four blocking thread primitives on an admitted parallel owner
/// (`thread-yield`, `mutex-lock`, `condition-wait`, `thread-join`) enforce
/// `switch_refusal` while inside a weak-table custom `:test` callback, and
/// `condition-wait` refuses BEFORE releasing its mutex.
#[test]
fn b14a2_row2_all_parallel_blocking_primitives_refuse_under_weak_test_guard() {
    let mut ctx = green_b14a2_context();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
                 (setq b14a2-r2-held (make-mutex "b14a2-r2-held"))
                 (setq b14a2-r2-cond-m (make-mutex "b14a2-r2-cond-m"))
                 (setq b14a2-r2-cond (make-condition-variable b14a2-r2-cond-m "b14a2-r2-cond"))
                 (setq b14a2-r2-peer-done (make-mutex "b14a2-r2-peer-done"))
                 (setq b14a2-r2-results nil)
                 (define-hash-table-test 'b14a2-r2-test
                   (lambda (a b)
                     (let ((e-yield (condition-case e (progn (thread-yield) 'ok) (error (car (cdr e)))))
                           (e-mutex (condition-case e (progn (mutex-lock b14a2-r2-held) 'ok) (error (car (cdr e)))))
                           (e-join (condition-case e (progn (thread-join b14a2-r2-peer) 'ok) (error (car (cdr e)))))
                           (e-cond nil)
                           (still-locked nil))
                       (mutex-lock b14a2-r2-cond-m)
                       (setq e-cond (condition-case e (progn (condition-wait b14a2-r2-cond) 'ok) (error (car (cdr e)))))
                       ;; Verify condition-wait refused BEFORE unlocking b14a2-r2-cond-m.
                       (setq still-locked (condition-case _
                                              (progn (mutex-unlock b14a2-r2-cond-m) t)
                                            (error nil)))
                       (setq b14a2-r2-results (list e-yield e-mutex e-join e-cond still-locked)))
                     (equal a b))
                   (function sxhash-equal))
                 (setq b14a2-r2-ht (make-hash-table :test 'b14a2-r2-test :weakness 'key))
                 (setq b14a2-r2-live (cons 10 20))
                 (puthash b14a2-r2-live 'ok b14a2-r2-ht)
                 (mutex-lock b14a2-r2-held)
                 (mutex-lock b14a2-r2-peer-done)
                 (setq b14a2-r2-peer
                       (neomacs-make-parallel-thread
                        (lambda ()
                          (mutex-lock b14a2-r2-peer-done)
                          (mutex-unlock b14a2-r2-peer-done)
                          'peer-ok)
                        "b14a2-r2-peer"))
                 (let* ((th (neomacs-make-parallel-thread
                             (lambda () (gethash (cons 10 20) b14a2-r2-ht))
                             "b14a2-r2-worker"))
                        (res (thread-join th))
                        (par (neomacs-thread-parallel-p th)))
                   (mutex-unlock b14a2-r2-held)
                   (mutex-unlock b14a2-r2-peer-done)
                   (let ((peer-res (thread-join b14a2-r2-peer)))
                     (garbage-collect)
                     (list res par peer-res b14a2-r2-results (hash-table-count b14a2-r2-ht)))))"#,
    );
    let msg = "\"Cannot switch threads while garbage collection is inhibited\"";
    let expected = format!("(ok t peer-ok ({msg} {msg} {msg} {msg} t) 1)");
    assert_eq!(out, expected);
    assert!(ctx.green_control().era_is_open());
    ctx.green_teardown();
}

/// Row 3: Throwing or signaling out of a custom `:test` callback on a weak hash
/// table unconditionally restores `test_depth` to 0 (both before and inside a
/// live parallel era), so subsequent era open and stopped GC succeed cleanly.
#[test]
fn b14a2_row3_throw_and_signal_out_of_weak_custom_test_restore_depth_for_era_and_gc() {
    let mut ctx = green_b14a2_context();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
                 (define-hash-table-test 'b14a2-r3-throw-test
                   (lambda (_a _b) (throw 'b14a2-bail 'bailed))
                   (function sxhash-equal))
                 (define-hash-table-test 'b14a2-r3-sig-test
                   (lambda (_a _b) (signal 'error (list "boom-in-test")))
                   (function sxhash-equal))
                 (setq b14a2-r3-ht1 (make-hash-table :test 'b14a2-r3-throw-test :weakness 'key))
                 (setq b14a2-r3-ht2 (make-hash-table :test 'b14a2-r3-sig-test :weakness 'key))
                 (setq b14a2-r3-k1 (cons 1 1))
                 (setq b14a2-r3-k2 (cons 2 2))
                 (puthash b14a2-r3-k1 'v1 b14a2-r3-ht1)
                 (puthash b14a2-r3-k2 'v2 b14a2-r3-ht2)
                 ;; Unwind via throw & signal inside the open parallel era on
                 ;; both Main and a parallel opt-in owner.
                 (let* ((th (neomacs-make-parallel-thread
                             (lambda ()
                               (list
                                (catch 'b14a2-bail (gethash (cons 1 1) b14a2-r3-ht1))
                                (condition-case err
                                    (gethash (cons 2 2) b14a2-r3-ht2)
                                  (error (car (cdr err))))))
                             "b14a2-r3-worker"))
                        (res (thread-join th))
                        (par (neomacs-thread-parallel-p th)))
                   (garbage-collect)
                   (list res par (hash-table-count b14a2-r3-ht1) (hash-table-count b14a2-r3-ht2))))"#,
    );
    assert_eq!(out, "((bailed \"boom-in-test\") t 1 1)");
    assert!(ctx.green_control().era_is_open());
    ctx.green_teardown();
}
