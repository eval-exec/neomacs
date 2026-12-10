//! PARALLEL-DEFAULT phase 4 slice 1b: an admitted byte-code thread function
//! runs owner-locally between serial tickets (`owner_local.rs`,
//! `owner_ports.rs`).
//!
//! The byte strings are GNU-shaped bytecode as `byte-compile` emits it at
//! `lexical-binding: t` (dumped from the Neomacs binary; the opcodes are
//! GNU's, bytecode.c), hand-assembled here through `make-byte-code` so the
//! rows do not depend on `bytecomp` being loaded in the unit runtime.

use super::driver_core::OwnerEntryRefusal;
use crate::emacs_core::bytecode::owner_mode::CallEscape;
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;

fn green_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val)
}

/// `(p4-bc ARGLIST BYTES CONSTS DEPTH)` and the byte-compiled bodies the
/// rows share. Every function below is Scalar/Arith/Call/Return only, so the
/// admission takes it, except `p4-loop-expt` whose `expt` is a World subr
/// call (no owner arm) that escapes once per iteration; `p4-loop-logand`
/// escaped the same way until slice 2 item 2b gave `logand` a fixnum arm.
const PRELUDE: &str = r#"(progn
  (fset 'p4-bc (lambda (arglist bytes consts depth)
                 (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
  ;; (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (% i 256))) (setq i (1+ i))) acc))
  (fset 'p4-loop-rem (p4-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
  ;; (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (logand i 255))) (setq i (1+ i))) acc))
  (fset 'p4-loop-logand (p4-bc 257 '(192 137 137 3 87 131 20 0 1 193 2 194 34 92 178 2 84 130 2 0 1 135) [0 logand 255] 7))
  ;; (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (expt i 0))) (setq i (1+ i))) acc))
  (fset 'p4-loop-expt (p4-bc 257 '(192 137 137 3 87 131 20 0 1 193 2 194 34 92 178 2 84 130 2 0 1 135) [0 expt 0] 7))
  ;; (lambda (n) (if (= n 0) 0 (1+ (p4-rec (1- n)))))
  (fset 'p4-rec (p4-bc 257 '(137 192 85 131 8 0 192 135 193 1 83 33 84 135) [0 p4-rec] 3))
  ;; (lambda (n) (let ((x (+ 1.0 1.5))) (while (> n 0) (setq n (1- n))) x))
  (fset 'p4-float-then-loop (p4-bc 257 '(192 193 92 1 194 87 131 16 0 1 83 178 2 130 3 0 135) [1.0 1.5 0] 4))
  ;; (lambda (n) (while (< max-lisp-eval-depth 100) (condition-case nil (p4-rec n) (error nil))) 0)
  (fset 'p4-rec-forever (p4-bc 257 '(8 193 86 131 22 0 194 49 18 0 195 1 33 48 136 130 0 0 136 130 0 0 196 135) [max-lisp-eval-depth 100 (error) p4-rec 0] 4))
  ;; (lambda (k) (let ((bad 0)) (while (> k 0) (let ((x (p4-prim 7 7))) (condition-case nil (p4-rec 1000) (error nil))
  ;;   (unless (eq (car x) (cdr x)) (setq bad (1+ bad)))) (setq k (1- k))) bad))  -- p4-prim = cons, through the Call arm
  (fset 'p4-keep-across-depth (p4-bc 257 '(192 1 192 86 131 40 0 197 193 193 34 194 49 19 0 195 196 33 48 136 137 64 1 65 61 132 32 0 1 84 178 2 136 1 83 178 2 130 1 0 135) [0 7 (error) p4-rec 1000 p4-prim] 6))
  ;; (lambda () (car (+ 1.0 2.0)))  -- a fresh float from the `+` arm, then `car` of it signals
  (fset 'p4-car-fresh-float (p4-bc 0 '(192 193 92 64 135) [1.0 2.0] 2))
  ;; (lambda (n) (let ((i n)) (while (> i 0) (setq i (1- i))) (p4-prim n n)))  -- p4-prim = cons, through the Call escape
  (fset 'p4-cons-loop (p4-bc 257 '(137 137 192 87 131 11 0 83 130 1 0 136 193 1 2 34 135) [0 p4-prim] 5))
  ;; (lambda () (let ((x (+ 1.0 1.5)) (y (+ 2.0 3.5))) (+ x y)))  -- two live locals across two `+` escapes
  (fset 'p4-two-floats (p4-bc 0 '(192 193 92 194 195 92 92 135) [1.0 1.5 2.0 3.5] 4))
  ;; (lambda () (let ((x (+ 1.0 1.5))) (garbage-collect) (sleep-for 0.05) x))  -- a value across a collect and a 50 ms park inside the escape
  (fset 'p4-gc-sleep-keep (p4-bc 0 '(192 193 92 194 32 136 195 196 33 136 135) [1.0 1.5 garbage-collect sleep-for 0.05] 3))
  ;; (lambda () (+ (p4-prim 1 2) 1))  -- p4-prim = cons: a fresh cons as the datum of a signal built while detached
  (fset 'p4-signal-fresh (p4-bc 0 '(192 193 194 34 193 92 135) [p4-prim 1 2] 3))
  ;; (lambda (n) (let ((acc 0.0)) (while (> n 0) (setq acc (+ acc 1.5) n (1- n))) acc))
  (fset 'p4-float-loop (p4-bc 257 '(192 1 193 86 131 19 0 137 194 92 178 1 1 83 178 2 130 1 0 135) [0.0 0 1.5] 4))
  ;; (lambda () (let ((i 0)) (while t (setq i (1+ i)))))
  (fset 'p4-spin (p4-bc 0 '(192 84 130 1 0) [0] 2))
  ;; (lambda (n) (let ((i 0)) (while (< i n) (setq i (1+ i))) "p4-kept"))
  (fset 'p4-const-string (p4-bc 257 '(192 137 2 87 131 11 0 84 130 1 0 193 135) [0 "p4-kept"] 4))
  ;; (lambda (n) (let ((x (p4-prim n n)) (i 0)) (while (< i n) (setq i (1+ i))) (if (consp x) (p4-prim2 x) 'lost)))
  ;; with p4-prim = cons, p4-prim2 = cdr: a fresh cons made under a ticket, held only on the operand
  ;; stack across the loop, read through the Direct arm (the `cdr` opcode is Sealed and not admitted)
  (fset 'p4-cons-keep (p4-bc 257 '(192 1 137 34 193 137 3 87 131 15 0 84 130 5 0 1 58 131 24 0 194 2 33 135 195 135) [p4-prim 0 p4-prim2 lost] 5))
  (fset 'p4-prim2 #'cdr)
  ;; (lambda (n) (p4-prim n n)): with p4-prim = cons, the thread function RETURNS a fresh cons
  (fset 'p4-cons-ret (p4-bc 257 '(192 1 137 34 135) [p4-prim] 4))
  ;; (lambda (n) (let ((s (p4-prim "x")) (i 0)) (while (< i n) (setq i (1+ i))) (p4-prim2 s)))
  ;; with p4-prim = make-symbol, p4-prim2 = symbol-name: an uninterned symbol held only on the operand stack
  (fset 'p4-sym-keep (p4-bc 257 '(192 193 33 194 137 3 87 131 14 0 84 130 4 0 195 2 33 135) [p4-prim "x" 0 p4-prim2] 5))
  ;; (lambda (x) (p4-prim3 1 t) (+ x 0.5)) with p4-prim3 = backtrace-debug: flags its OWN frame
  ;; debug-on-exit through a serial call, then returns a fresh float from the `+` ticket, so its
  ;; `Return` takes `NeedsSlowCleanup` (bytes from GNU 31.1 `byte-compile`, lexical-binding t)
  (fset 'p4-prim3 #'backtrace-debug)
  (fset 'p4-dexit (p4-bc 257 '(192 193 194 34 136 137 195 92 135) [p4-prim3 1 t 0.5] 4))
  ;; (lambda (n) (let ((acc 0.0)) (while (> n 0) (setq acc (+ acc (p4-dexit 1.0)) n (1- n))) acc))
  (fset 'p4-dexit-loop (p4-bc 257 '(192 1 193 86 131 21 0 137 194 195 33 92 178 1 1 83 178 2 130 1 0 135) [0.0 0 p4-dexit 1.0] 5))
  ;; (lambda (k n) (let ((x (p4-prim k k)) (i 0)) (while (< i k) (setq i (1+ i))) (+ (p4-rec n) (p4-prim2 x))))
  ;; with p4-prim = cons, p4-prim2 = cdr: a fresh cons held on the owner stack across a spin and a
  ;; recursion through admitted frames only (bytes from GNU 31.1 `byte-compile`, lexical-binding t)
  (fset 'p4-keep-across-rec (p4-bc 514 '(192 2 137 34 193 137 4 87 131 15 0 84 130 5 0 194 3 33 195 3 33 92 135) [p4-prim 0 p4-rec p4-prim2] 7))
  (fset 'p4-add (p4-bc 514 '(1 1 92 135) [] 4))
  (fset 'p4-sub (p4-bc 514 '(1 1 90 135) [] 4))
  (fset 'p4-mul (p4-bc 514 '(1 1 95 135) [] 4))
  (fset 'p4-div (p4-bc 514 '(1 1 165 135) [] 4))
  (fset 'p4-rem (p4-bc 514 '(1 1 166 135) [] 4))
  (fset 'p4-neg (p4-bc 257 '(91 135) [] 2))
  (fset 'p4-max (p4-bc 514 '(1 1 93 135) [] 4))
  (fset 'p4-min (p4-bc 514 '(1 1 94 135) [] 4))
  (fset 'p4-lt (p4-bc 514 '(1 1 87 135) [] 4))
  (fset 'p4-numeq (p4-bc 514 '(1 1 85 135) [] 4))
  (fset 'p4-add1 (p4-bc 257 '(84 135) [] 2))
  (fset 'p4-sub1 (p4-bc 257 '(83 135) [] 2))
  ;; (lambda (n x) (let ((acc 0) (i 0)) (while (< i n) (if (floatp x) (setq acc (1+ acc))) (setq i (1+ i))) acc))
  ;; `floatp` has no opcode: one Call(1) of a Scalar subr per iteration.
  (fset 'p4-loop-floatp (p4-bc 514 '(192 137 137 4 87 131 22 0 193 3 33 131 18 0 1 84 178 2 84 130 2 0 1 135) [0 floatp] 6))
  ;; same loop with `markerp` (Sealed HeaderWord)
  (fset 'p4-loop-markerp (p4-bc 514 '(192 137 137 4 87 131 22 0 193 3 33 131 18 0 1 84 178 2 84 130 2 0 1 135) [0 markerp] 6))
  ;; (lambda (f x) (funcall f x)): a Call(1) whose designator is whatever F is at run time
  (fset 'p4-call1 (p4-bc 514 '(1 1 33 135) [] 4))
  ;; (lambda () (p4-prim)) / (lambda (x) (p4-prim x)) / (lambda (x y) (p4-prim x y))
  (fset 'p4-call-sym0 (p4-bc 0 '(192 32 135) [p4-prim] 1))
  (fset 'p4-call-sym1 (p4-bc 257 '(192 1 33 135) [p4-prim] 3))
  (fset 'p4-call-sym2 (p4-bc 514 '(192 2 2 34 135) [p4-prim] 5))
  (fset 'p4-call-sym3 (p4-bc 771 '(192 3 3 3 35 135) [p4-prim] 7))
  ;; (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (ash i -3))) (setq i (1+ i))) acc))
  (fset 'p4-loop-ash (p4-bc 257 '(192 137 137 3 87 131 20 0 1 193 2 194 34 92 178 2 84 130 2 0 1 135) [0 ash -3] 7))
  ;; (lambda () (FN . ARGS)) as a 0-arg byte-code thread function: the
  ;; constants are the callee symbol and its arguments, one `Call(n)`.
  (fset 'p4-thunk
        (lambda (fn &rest args)
          (let* ((n (length args)) (k n) (bytes nil))
            (while (>= k 0) (setq bytes (cons (+ 192 k) bytes)) (setq k (1- k)))
            (p4-bc 0 (append bytes (list (+ 32 n) 135)) (vconcat (cons fn args)) (+ n 2)))))
  (fset 'p4-run
        (lambda (fn &rest args)
          (let ((th (neomacs-make-parallel-thread (apply #'p4-thunk fn args) "p4s1b")))
            (list (condition-case e (thread-join th) (error (list 'join-error e)))
                  (neomacs-thread-parallel-p th)))))
  ;; Warm every callee once on Main: a callee whose lazy admission cell is
  ;; cold escapes (`CallEscape::ColdAdmission`) and runs serially once; the
  ;; serial run initializes the cell. `byte-compile`d code in a session is
  ;; warm the same way.
  (p4-loop-rem 1) (p4-loop-logand 1) (p4-loop-expt 1) (p4-rec 1) (p4-const-string 1)
  (p4-loop-floatp 1 1) (p4-loop-markerp 1 1) (p4-loop-ash 1) (p4-call1 #'car '(1)) (fset 'p4-prim #'car)
  (p4-call-sym1 '(1)) (fset 'p4-prim #'cons) (p4-call-sym2 1 2) (p4-cons-keep 1) (fset 'p4-prim #'identity) (p4-call-sym1 1)
  (fset 'p4-prim #'byteorder) (p4-call-sym0)
  (p4-add 1 1) (p4-sub 1 1) (p4-mul 1 1) (p4-div 1 1) (p4-rem 1 1) (p4-neg 1)
  (p4-max 1 1) (p4-min 1 1) (p4-lt 1 1) (p4-numeq 1 1) (p4-add1 1) (p4-sub1 1)
  t)"#;

fn with_prelude() -> Context {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, PRELUDE), "t");
    ctx
}

/// The admission takes the hand-assembled thunk and the loop it calls.
#[test]
fn p4s1b_admission_takes_the_thunk_and_the_loop() {
    let mut ctx = with_prelude();
    for form in ["(p4-thunk 'p4-loop-rem 10)", "(symbol-function 'p4-spin)"] {
        let value = ctx.eval_str(form).expect("byte-code value");
        assert_eq!(
            super::owner_local::entry_refusal_for_test(&ctx, value),
            None,
            "{form}"
        );
    }
    // A one-argument function is not a thread function; a subr call in the
    // body is outside the set.
    let value = ctx
        .eval_str("(symbol-function 'p4-loop-rem)")
        .expect("byte-code value");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(&ctx, value),
        Some(OwnerEntryRefusal::FrameNotAdmitted)
    );
    let value = ctx
        .eval_str("(p4-bc 0 '(192 32 135) [current-buffer] 1)")
        .expect("thunk");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(&ctx, value),
        None
    );
    let value = ctx
        .eval_str("(p4-bc 0 '(112 135) [] 1)")
        .expect("current-buffer opcode");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(&ctx, value),
        Some(OwnerEntryRefusal::OutsideOwnerLocalSet)
    );
    ctx.green_teardown();
}

/// Row (a): the Scalar/Arith loop runs owner-locally. The whole loop body is
/// dispatched without a ticket; the only escapes are none (the `Call` of the
/// admitted callee pushes an owner-local frame), so the turn-free share is
/// 1 and the counters prove where the opcodes ran.
#[test]
fn p4s1b_row_a_scalar_loop_runs_owner_locally_with_full_turn_free_share() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-loop-rem 200000) (p4-loop-rem 200000))",
    );
    assert_eq!(out, "((25493856 t) 25493856)");
    // The callee's lazy admission cell is cold on the first `Call` (Main's
    // interpreted call did not initialize it): ONE escape warms it under a
    // ticket and asks for a re-dispatch (`EscapeCompletion::Retry`); the
    // re-dispatch pushes the owner-local frame and the loop runs there.
    let call_escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        call_escapes.is_empty() || call_escapes == [CallEscape::ColdAdmission],
        "{call_escapes:?}"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    // With Slice 3.1 `nmjit` enabled, `p4-loop-rem` executes natively turn-free
    // (`nmjit_dispatches >= 1`, honest call-level `owner_local_dispatches`, no
    // fabricated iteration estimate). With `nmjit` disabled (`NEOVM_NMJIT=0` or
    // `--no-default-features`), the owner-local VM interprets all 9 opcodes per
    // iteration.
    if stats.nmjit_dispatches > 0 {
        assert!(stats.owner_local_dispatches >= 1, "{stats:?}");
    } else {
        assert!(
            stats.owner_local_dispatches >= 9 * 200_000,
            "owner-local dispatches: {stats:?}"
        );
        assert!(
            stats.turn_free_share().is_some_and(|share| share > 0.9999),
            "{stats:?}"
        );
    }
    assert!(stats.escapes <= 1, "{stats:?}");
    // The entry ticket, the warming escape's ticket, the final ticket.
    assert!(stats.tickets_granted <= 3, "{stats:?}");
    ctx.green_teardown();
}

/// Row (b): N owners run the loop concurrently; every result is the serial
/// result and every owner was admitted. The counters are read before Main
/// computes its reference: Main's own native calls feed the same era
/// counters, so only the owners run in the measured window.
#[test]
fn p4s1b_row_b_four_owners_run_owner_locally_and_agree() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (setq p4s1b-b-ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 100000) \"p4s1b-b\"))
                                     '(1 2 3 4)))
           (setq p4s1b-b-vals (mapcar #'thread-join p4s1b-b-ths))
           (mapcar #'neomacs-thread-parallel-p p4s1b-b-ths))",
    );
    assert_eq!(out, "(t t t t)");
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    let agree = eval_printed(
        &mut ctx,
        "(let ((main (p4-loop-rem 100000))) (mapcar (lambda (v) (= v main)) p4s1b-b-vals))",
    );
    assert_eq!(agree, "(t t t t)");
    if stats.nmjit_dispatches > 0 {
        assert!(stats.nmjit_dispatches >= 4, "{stats:?}");
    } else {
        assert!(stats.owner_local_dispatches >= 4 * 9 * 100_000, "{stats:?}");
    }
    // At most one cold-admission warming escape per owner.
    assert!(stats.escapes <= 4, "{stats:?}");
    ctx.green_teardown();
}

/// Row (c): a World subr call inside the loop (`expt` has no opcode and no
/// owner arm) is one escape per iteration; the result is the serial result
/// and the share is strictly between 0 and 1.
#[test]
fn p4s1b_row_c_subr_call_in_the_loop_escapes_per_iteration() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-loop-expt 2000) (p4-loop-expt 2000))",
    );
    assert_eq!(out, "((2000 t) 2000)");
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(stats.escapes >= 2000, "{stats:?}");
    assert!(stats.owner_local_dispatches >= 8 * 2000, "{stats:?}");
    let share = stats.turn_free_share().expect("dispatches happened");
    assert!(share > 0.5 && share < 1.0, "{stats:?}");
    // One ticket per escape, plus the entry ticket and the final one.
    assert!(stats.tickets_granted >= 2000, "{stats:?}");
    ctx.green_teardown();
}

/// Slice 2 item 1a: an owner that takes one ticket per escape leaves a
/// bounded number of superseded root batches behind, at 10 tickets and at
/// 10,000. Before the fix the count grew by one per ticket for the life of
/// the era (every stop completion walked them all: 118 us per escape at 20k
/// tickets, 1.47 ms at 200k), because the only retirement point was the
/// era's end.
#[test]
fn p4s2_1a_retained_root_batches_stay_bounded_across_ten_and_ten_thousand_tickets() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(list (p4-run 'p4-loop-expt 10) (p4-loop-expt 10))"
        ),
        "((10 t) 10)"
    );
    let after_ten = neovm_value::tagged::gc::max_retained_root_batches_for_test();
    assert!(
        after_ten <= 2,
        "retained batches after 10 tickets: {after_ten}"
    );
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(list (p4-run 'p4-loop-expt 10000) (p4-loop-expt 10000))"
        ),
        "((10000 t) 10000)"
    );
    let after_ten_thousand = neovm_value::tagged::gc::max_retained_root_batches_for_test();
    assert!(
        after_ten_thousand <= 2,
        "retained batches after 10,000 tickets: {after_ten_thousand}"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(stats.escapes >= 10_010, "{stats:?}");
    ctx.green_teardown();
}

/// Slice 2 item 2, headline: a Scalar subr called as a function once per
/// iteration (`floatp`, no opcode) dispatches owner-locally through its
/// production `SubrFn`: no ticket, share ~1.0, and no escape at all (a subr
/// has no lazy admission cell to warm).
#[test]
fn p4s2_2_scalar_subr_call_in_the_loop_runs_owner_locally() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-loop-floatp 100000 1.5) (p4-loop-floatp 100000 1.5)
               (p4-run 'p4-loop-floatp 1000 1) (p4-run 'p4-loop-markerp 1000 (make-marker)))",
    );
    assert_eq!(out, "((100000 t) 100000 (0 t) (1000 t))");
    let call_escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        call_escapes.iter().all(|e| *e == CallEscape::ColdAdmission),
        "only the thunk's cold callee warms: {call_escapes:?}"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(stats.owner_local_dispatches >= 10 * 100_000, "{stats:?}");
    assert!(stats.escapes <= 3, "{stats:?}");
    assert!(
        stats.turn_free_share().is_some_and(|share| share > 0.9999),
        "{stats:?}"
    );
    ctx.green_teardown();
}

/// Slice 2 item 2: a subr OBJECT as the designator (`(funcall f x)` with
/// `f` = `#'car`) runs owner-locally too; an arity mismatch or a signal
/// escapes and the serial side produces GNU's error through the normal
/// `funcall`, equal to Main's.
#[test]
fn p4s2_2_subr_object_designator_and_its_errors_match_main() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-call1 #'car '(1 . 2))
               (p4-run 'p4-call1 #'floatp 1.5)
               (progn (thread-last-error t) (p4-run 'p4-call1 #'car 7) (thread-last-error t))
               (condition-case e (p4-call1 #'car 7) (error e))
               (progn (thread-last-error t) (p4-run 'p4-call1 #'byteorder 1) (thread-last-error t))
               (condition-case e (p4-call1 #'byteorder 1) (error e)))",
    );
    assert_eq!(
        out,
        "((1 t) (t t) (wrong-type-argument listp 7) (wrong-type-argument listp 7) \
         (wrong-number-of-arguments #<subr byteorder> 1) (wrong-number-of-arguments #<subr byteorder> 1))"
    );
    let call_escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        call_escapes.contains(&CallEscape::PrimitiveSignaled),
        "the signaling call re-ran under a ticket: {call_escapes:?}"
    );
    assert!(
        call_escapes.contains(&CallEscape::WrongNargs),
        "the arity mismatch escaped before the call: {call_escapes:?}"
    );
    ctx.green_teardown();
}

/// Slice 2 item 2, generated differential: EVERY primitive the inventory
/// admits (the unified predicate `admits_owner_slot(..., Primitive)` over the
/// catalog, not a hand list, so a newly declared arm is tested the day it is
/// declared) is called on Main and on an owner with the same argument sets,
/// 0 to 2 arguments of mixed classes, and the value or the error data must
/// be equal. The excluded Sealed arms (cons, list, setcar, setcdr) ride the
/// same form through their escape and must be equal too.
#[test]
fn p4s2_2_every_admitted_primitive_matches_main_on_an_owner() {
    use crate::emacs_core::eval::parallel_exec::dispatch::{
        AdmissionContext, admits_owner_slot, primitive_slot_by_name,
    };
    use crate::emacs_core::subr::effect_catalog::inventory;
    use crate::emacs_core::subr::effect_schema::{CatalogKind, ParallelClass};
    let mut admitted = Vec::new();
    let mut sealed_excluded = Vec::new();
    for entry in inventory() {
        if entry.kind != CatalogKind::Primitive {
            continue;
        }
        let Some(slot) = primitive_slot_by_name(entry.name) else {
            continue;
        };
        if admits_owner_slot(slot, AdmissionContext::Primitive) {
            admitted.push(entry.name);
        } else if matches!(entry.class, ParallelClass::Sealed(_)) {
            sealed_excluded.push(entry.name);
        }
    }
    assert!(admitted.len() >= 30, "admitted primitives: {admitted:?}");
    assert!(
        admitted.contains(&"floatp") && admitted.contains(&"car") && admitted.contains(&"markerp"),
        "{admitted:?}"
    );
    assert!(sealed_excluded.contains(&"cons"), "{sealed_excluded:?}");
    let names: Vec<String> = admitted
        .iter()
        .chain(sealed_excluded.iter())
        .map(|name| format!("{name}"))
        .collect();
    let mut ctx = with_prelude();
    let form = format!(
        r#"(let ((names '({names}))
              (samples (list nil 1 1.5 "s" (cons 1 2) (vector 1 2) 'sym))
              (bad nil) (count 0))
          (while names
            (let ((name (car names)) (argsets nil))
              (fset 'p4-prim (symbol-function name))
              (setq argsets (list nil))
              (let ((ss samples)) (while ss (setq argsets (cons (list (car ss)) argsets)) (setq ss (cdr ss))))
              (setq argsets (append argsets (list (list 1 2) (list (cons 1 2) 'sym) (list nil nil))))
              (while argsets
                (let* ((args (car argsets))
                       (n (length args))
                       (caller (cond ((= n 0) 'p4-call-sym0) ((= n 1) 'p4-call-sym1) (t 'p4-call-sym2)))
                       (on-main (condition-case e (apply caller args) (error (list 'err e))))
                       (_ (thread-last-error t))
                       (joined (car (apply #'p4-run caller args)))
                       (owner-err (thread-last-error t))
                       (on-owner (if owner-err (list 'err owner-err) joined)))
                  (setq count (1+ count))
                  (if (equal on-main on-owner) nil
                    (setq bad (cons (list name args on-main on-owner) bad))))
                (setq argsets (cdr argsets))))
            (setq names (cdr names)))
          (list count bad))"#,
        names = names.join(" ")
    );
    let out = eval_printed(&mut ctx, &form);
    let expected_count = names.len() * 11;
    assert_eq!(out, format!("({expected_count} nil)"));
    ctx.green_teardown();
}

/// Slice 2 item 2b, headline: the slice-1a body, one `logand` call per
/// iteration (a World primitive with the numeric split since 2b), runs
/// owner-locally through the fixnum kernel: no ticket per iteration.
#[test]
fn p4s2_2b_logand_body_runs_owner_locally_through_the_fixnum_kernel() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-loop-logand 100000) (p4-loop-logand 100000)
               (p4-run 'p4-loop-ash 100000) (p4-loop-ash 100000))",
    );
    assert_eq!(out, "((12742320 t) 12742320 (624950000 t) 624950000)");
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(
        stats.owner_local_dispatches >= 2 * 10 * 100_000,
        "{stats:?}"
    );
    assert!(stats.escapes <= 2, "{stats:?}");
    assert!(
        stats.turn_free_share().is_some_and(|share| share > 0.9999),
        "{stats:?}"
    );
    ctx.green_teardown();
}

/// The numeric-split primitives (slice 2 item 2b: every Primitive row the
/// inventory gives the numeric arithmetic split) by family. The generated
/// differential runs one family per row, so each row stays inside the TSan
/// gate's per-test budget: the single row started an owner for each of
/// 23 x 95 calls and timed out (600 s) in every treeroot TSan gate.
/// `p4s2_2b_numeric_split_families_partition_the_inventory` keeps the
/// families an exact partition of the inventory, so a new numeric-split
/// primitive fails there until it is placed in a family.
const NUMERIC_SPLIT_FAMILIES: &[(&str, &[&str])] = &[
    ("additive", &["+", "-", "1+", "1-", "abs"]),
    ("multiplicative", &["*", "/", "%", "mod"]),
    ("comparison", &["<", ">", "<=", ">=", "=", "/="]),
    ("extremum", &["max", "min"]),
    ("bitwise", &["logand", "logior", "logxor", "lognot", "ash"]),
];

fn numeric_split_primitive_names() -> Vec<&'static str> {
    use crate::emacs_core::subr::effect_catalog::inventory;
    use crate::emacs_core::subr::effect_schema::{ArithOperands, CatalogKind, ParallelVariant};
    inventory()
        .iter()
        .filter(|entry| {
            entry.kind == CatalogKind::Primitive
                && entry.variant == Some(ParallelVariant::Arith(ArithOperands::Numeric))
        })
        .map(|entry| entry.name)
        .collect()
}

/// The families are exactly the inventory's numeric-split primitives, each
/// once; the kernel-backed ones the differential leans on have kernels.
#[test]
fn p4s2_2b_numeric_split_families_partition_the_inventory() {
    use crate::emacs_core::eval::parallel_exec::fixnum_kernel::IntKernel;
    let mut inventory_names = numeric_split_primitive_names();
    assert!(
        inventory_names.len() >= 22,
        "numeric-split primitives: {inventory_names:?}"
    );
    let mut family_names: Vec<&str> = NUMERIC_SPLIT_FAMILIES
        .iter()
        .flat_map(|(_, names)| names.iter().copied())
        .collect();
    inventory_names.sort_unstable();
    family_names.sort_unstable();
    assert_eq!(
        family_names, inventory_names,
        "every numeric-split primitive belongs to exactly one family"
    );
    for name in ["+", "-", "logand", "ash", "mod", "/="] {
        assert!(IntKernel::for_name(name).is_some(), "{name} has a kernel");
    }
}

/// Slice 2 item 2b, generated differential, for one family: every primitive
/// is called on Main and on an owner with 0 to 3 arguments drawn from
/// fixnums (including both fixnum extremes and zero), a float, a bignum, a
/// non-number and a marker; the value or the error data must be equal.
/// Every non-fixnum case is the builtin under a ticket; every fixnum case is
/// the kernel.
fn numeric_split_family_matches_main_on_an_owner(family: &str) {
    let names = NUMERIC_SPLIT_FAMILIES
        .iter()
        .find(|(name, _)| *name == family)
        .map(|(_, names)| *names)
        .expect("a numeric-split family");
    let inventory_names = numeric_split_primitive_names();
    for name in names {
        assert!(inventory_names.contains(name), "{name} is numeric-split");
    }
    let mut ctx = with_prelude();
    let form = format!(
        r#"(let ((names '({names}))
              (samples (list 0 7 -3 most-positive-fixnum most-negative-fixnum 2.5 (expt 2 70) 'sym (point-marker)))
              (bad nil) (count 0))
          (while names
            (let ((name (car names)) (argsets (list nil)))
              (fset 'p4-prim (symbol-function name))
              (let ((a samples))
                (while a
                  (setq argsets (cons (list (car a)) argsets))
                  (let ((b samples))
                    (while b
                      (setq argsets (cons (list (car a) (car b)) argsets))
                      (setq b (cdr b))))
                  (setq a (cdr a))))
              (setq argsets (append argsets (list (list 1 2 3) (list 7 0 2) (list most-positive-fixnum 1 -1) (list 2.5 1 1))))
              (while argsets
                (let* ((args (car argsets))
                       (n (length args))
                       (caller (cond ((= n 0) 'p4-call-sym0) ((= n 1) 'p4-call-sym1) ((= n 2) 'p4-call-sym2) (t 'p4-call-sym3)))
                       (on-main (condition-case e (apply caller args) (error (list 'err e))))
                       (_ (thread-last-error t))
                       (joined (car (apply #'p4-run caller args)))
                       (owner-err (thread-last-error t))
                       (on-owner (if owner-err (list 'err owner-err) joined)))
                  (setq count (1+ count))
                  (if (equal on-main on-owner) nil
                    (setq bad (cons (list name args on-main on-owner) bad))))
                (setq argsets (cdr argsets))))
            (setq names (cdr names)))
          (list count bad))"#,
        names = names.join(" ")
    );
    let out = eval_printed(&mut ctx, &form);
    // 1 empty + 9 singles + 81 pairs + 4 triples per name.
    let expected_count = names.len() * 95;
    assert_eq!(out, format!("({expected_count} nil)"), "{family}");
    ctx.green_teardown();
}

#[test]
fn p4s2_2b_additive_numeric_split_primitives_match_main_on_an_owner() {
    numeric_split_family_matches_main_on_an_owner("additive");
}

#[test]
fn p4s2_2b_multiplicative_numeric_split_primitives_match_main_on_an_owner() {
    numeric_split_family_matches_main_on_an_owner("multiplicative");
}

#[test]
fn p4s2_2b_comparison_numeric_split_primitives_match_main_on_an_owner() {
    numeric_split_family_matches_main_on_an_owner("comparison");
}

#[test]
fn p4s2_2b_extremum_numeric_split_primitives_match_main_on_an_owner() {
    numeric_split_family_matches_main_on_an_owner("extremum");
}

#[test]
fn p4s2_2b_bitwise_numeric_split_primitives_match_main_on_an_owner() {
    numeric_split_family_matches_main_on_an_owner("bitwise");
}

/// Row (h): arithmetic edges, the same answer or the same error data on an
/// owner as on Main: fixnum overflow into a bignum, a float operand, `/` and
/// `%` by zero, most-negative-fixnum, a non-number. The differential runs
/// every (function, operands) pair on Main and on an owner and compares.
#[test]
fn p4s1b_row_h_arithmetic_edges_match_main_on_an_owner() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        r#"(let ((cases (list (list 'p4-add 1 2) (list 'p4-add most-positive-fixnum 1)
                          (list 'p4-add most-negative-fixnum -1) (list 'p4-add 1.5 2)
                          (list 'p4-add 'a 1) (list 'p4-add 1 "s")
                          (list 'p4-sub most-negative-fixnum 1) (list 'p4-sub 3 1.0)
                          (list 'p4-mul most-positive-fixnum 2) (list 'p4-mul 6 7) (list 'p4-mul 2.0 3)
                          (list 'p4-div 7 2) (list 'p4-div -7 2) (list 'p4-div 7 0) (list 'p4-div 7.0 0)
                          (list 'p4-div most-negative-fixnum -1) (list 'p4-div 1 'x)
                          (list 'p4-rem 7 2) (list 'p4-rem -7 2) (list 'p4-rem 7 0) (list 'p4-rem 7.5 2)
                          (list 'p4-rem most-negative-fixnum -1)
                          (list 'p4-neg most-negative-fixnum) (list 'p4-neg 5) (list 'p4-neg 2.5) (list 'p4-neg 'z)
                          (list 'p4-max 1 2) (list 'p4-max 2 1) (list 'p4-max 1 1.0) (list 'p4-max 1.0 1)
                          (list 'p4-max 1 'q)
                          (list 'p4-min 1 2) (list 'p4-min 2 1) (list 'p4-min 1 1.0)
                          (list 'p4-lt 1 2) (list 'p4-lt 2 1) (list 'p4-lt 1 1.5) (list 'p4-lt 'a 1)
                          (list 'p4-numeq 1 1) (list 'p4-numeq 1 1.0) (list 'p4-numeq 1 2)
                          (list 'p4-add1 most-positive-fixnum) (list 'p4-add1 1.5) (list 'p4-add1 'a)
                          (list 'p4-sub1 most-negative-fixnum) (list 'p4-sub1 0)))
              (bad nil) (cs nil))
          (setq cs cases)
          (while cs
            (let* ((c (car cs))
                   (on-main (condition-case e (apply (car c) (cdr c)) (error (list 'err e))))
                   (_ (thread-last-error t))
                   (joined (car (apply #'p4-run c)))
                   (owner-err (thread-last-error t))
                   (on-owner (if owner-err (list 'err owner-err) joined)))
              (if (equal on-main on-owner)
                  nil
                (setq bad (cons (list c on-main on-owner) bad))))
            (setq cs (cdr cs)))
          (list (length cases) bad))"#,
    );
    assert_eq!(out, "(46 nil)");
    ctx.green_teardown();
}

/// INTERPRETER-r0 step (1), finding 5 generalised (lead #18030 item 3): every
/// error path an admitted arm can take on an owner — a non-fixnum operand
/// (float, bignum, symbol, string) of every admitted arithmetic opcode, an
/// overflow into a bignum, a zero divisor, `most-negative-fixnum` negated and
/// divided by -1, a wrong arity, a void function, a signalling Direct
/// primitive (`car` of a fixnum), and the depth limit — produces Main's value
/// or Main's error data on the owner, and every one of them took a ticket
/// (the owner's escape count covers the cases): no error datum is built
/// while detached, where the parked thread heap would panic the owner.
#[test]
fn p4s2_3_every_admitted_arm_error_path_takes_the_ticket() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        r#"(let ((cases (list (list 'p4-add most-positive-fixnum 1) (list 'p4-add most-negative-fixnum -1)
                          (list 'p4-add 1.5 2) (list 'p4-add 'a 1) (list 'p4-add 1 "s") (list 'p4-add (expt 2 70) 1)
                          (list 'p4-sub most-negative-fixnum 1) (list 'p4-sub 3 1.0) (list 'p4-sub 'a 1)
                          (list 'p4-mul most-positive-fixnum 2) (list 'p4-mul 2.0 3) (list 'p4-mul 'a 1)
                          (list 'p4-div 7 0) (list 'p4-div 7.0 0) (list 'p4-div most-negative-fixnum -1) (list 'p4-div 1 'x)
                          (list 'p4-rem 7 0) (list 'p4-rem 7.5 2) (list 'p4-rem most-negative-fixnum -1) (list 'p4-rem 'a 1)
                          (list 'p4-neg most-negative-fixnum) (list 'p4-neg 2.5) (list 'p4-neg 'z)
                          (list 'p4-max 1 1.0) (list 'p4-max 1 'q) (list 'p4-min 1 1.0) (list 'p4-min 'q 1)
                          (list 'p4-lt 1 1.5) (list 'p4-lt 'a 1) (list 'p4-numeq 1 1.0) (list 'p4-numeq 'a 1)
                          (list 'p4-add1 most-positive-fixnum) (list 'p4-add1 1.5) (list 'p4-add1 'a)
                          (list 'p4-sub1 most-negative-fixnum) (list 'p4-sub1 'a)
                          (list 'p4-call1 #'car 7) (list 'p4-call1 #'byteorder 1) (list 'p4-call-sym1 1)))
              (bad nil) (cs nil))
          (fmakunbound 'p4-prim)
          (setq cs cases)
          (while cs
            (let* ((c (car cs))
                   (on-main (condition-case e (apply (car c) (cdr c)) (error (list 'err e))))
                   (_ (thread-last-error t))
                   (joined (car (apply #'p4-run c)))
                   (owner-err (thread-last-error t))
                   (on-owner (if owner-err (list 'err owner-err) joined)))
              (if (equal on-main on-owner)
                  nil
                (setq bad (cons (list c on-main on-owner) bad))))
            (setq cs (cdr cs)))
          (list (length cases) bad))"#,
    );
    assert_eq!(out, "(39 nil)");
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    // 39 owners ran; every case leaves the fixnum fast path, so each took at
    // least one ticket for its error datum, bignum or signal (the depth row
    // (i) covers `max-lisp-eval-depth`).
    assert!(stats.escapes >= 39, "{stats:?}");
    ctx.green_teardown();
}

/// Lead's P1 on step (1): a Direct primitive that signals on an owner must
/// not DISPATCH its signal while detached (`dispatch_signal` reads
/// `signal-hook-function`, `debug-on-signal` and the handlers, and can run
/// Lisp). With `signal-hook-function` set, `(car 7)` on an owner runs the
/// hook exactly once, under the ticket, as Main does once; the error data
/// is Main's. (On a5bb45a758 the hook ran on the detached first run and
/// again on the ticketed re-run.)
#[test]
fn p4s2_3_direct_primitive_signal_is_dispatched_once_under_the_ticket() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (setq p4-hook-calls 0)
           (setq signal-hook-function (lambda (_sym _data) (setq p4-hook-calls (1+ p4-hook-calls))))
           (unwind-protect
               (let* ((on-main (progn (setq p4-hook-calls 0)
                                      (list (condition-case e (p4-call1 #'car 7) (error e)) p4-hook-calls)))
                      (_ (thread-last-error t))
                      (joined (progn (setq p4-hook-calls 0) (p4-run 'p4-call1 #'car 7)))
                      (on-owner (list (thread-last-error t) p4-hook-calls)))
                 (list on-main on-owner))
             (setq signal-hook-function nil)))",
    );
    assert_eq!(
        out,
        "(((wrong-type-argument listp 7) 1) ((wrong-type-argument listp 7) 1))"
    );
    ctx.green_teardown();
}

/// Lead's P2 on step (1): the thread function's value is a Rust local while
/// the owner requests its final ticket, and the keeper may collect during
/// that request against the request's roots. Eight owners each return a
/// fresh cons (made under a ticket: `cons` is World) while Main collects
/// repeatedly; every joined value is intact. (On a5bb45a758 the value was
/// unrooted across the request.)
#[test]
fn p4s2_3_thread_function_value_survives_the_final_ticket_request() {
    let mut ctx = with_prelude();
    // Sixteen owners loop for staggered lengths and each returns a fresh
    // cons. Main alternates a collection with a short park (owners run only
    // while Main is parked or blocked), so final ticket requests are pending
    // across collections, and allocates dummy conses after every sweep so a
    // freed slot is reused at once (gcfix #18087: sweep relinks dead cells
    // and a fresh allocation overwrites both words).
    let out = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-prim #'cons)
           (let* ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread (p4-thunk 'p4-cons-loop (* 20000 i)) \"p4s2-3-ret\"))
                               '(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)))
                  (collected 0) (junk nil))
             (while (< collected 40)
               (sleep-for 0.002)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons 0 junk) k (1+ k))))
               (setq collected (1+ collected)))
             (mapcar (lambda (th) (let ((v (thread-join th))) (and (consp v) (eq (car v) (cdr v)) (cdr v)))) ths)))",
    );
    assert_eq!(
        out,
        "(20000 40000 60000 80000 100000 120000 140000 160000 180000 200000 220000 240000 260000 280000 300000 320000)"
    );
    ctx.green_teardown();
}

/// Lead's P5 on step (1): a bare symbol is not `is_heap_object`, but an
/// uninterned one is a heap root, and the owner's stop-time publication
/// must carry it. An owner holds `(make-symbol "x")` only on its operand
/// stack across a detached loop while Main collects, then reads its name
/// through a subr call: "x" on two owners, equal to Main. (On a5bb45a758
/// `context_roots` filtered symbols out.)
#[test]
fn p4s2_3_uninterned_symbol_on_the_owner_stack_survives_main_collections() {
    let mut ctx = with_prelude();
    // Main alternates a park with a collection while the owners loop, and
    // allocates fresh symbols after every sweep, so a symbol freed for want
    // of a root is reused (its slot is the page's free head) and its name
    // reads back changed.
    let out = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-prim #'make-symbol) (fset 'p4-prim2 #'symbol-name)
           (let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-sym-keep 300000) \"p4s2-3-sym\"))
                               '(1 2 3 4)))
                  (collected 0) (junk nil))
             (while (< collected 24)
               (sleep-for 0.002)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 2000) (setq junk (cons (make-symbol \"zz\") junk) k (1+ k))))
               (setq collected (1+ collected)))
             (list collected (mapcar #'thread-join ths) (p4-sym-keep 10))))",
    );
    assert_eq!(out, "(24 (\"x\" \"x\" \"x\" \"x\") \"x\")");
    ctx.green_teardown();
}

/// Row (k): an error the owner-local code raises through its escape reaches
/// `thread-last-error` and `thread-join` as on the ticket path. The World
/// write (`finish_make_thread_result`) happens under the ticket the section's
/// `leave` takes after the run ends; the signal itself was raised under the
/// escape's ticket.
#[test]
fn p4s1b_row_k_error_from_owner_local_code_reaches_thread_last_error_and_join() {
    let mut ctx = with_prelude();
    // The ticket path: an interpreted thread function is never admitted.
    let on_ticket = eval_printed(
        &mut ctx,
        "(progn
           (thread-last-error t)
           (let ((th (neomacs-make-parallel-thread (lambda () (p4-div 1 0)) \"p4s1b-k\")))
             (list (condition-case e (thread-join th) (error (list 'join-error e)))
                   (neomacs-thread-parallel-p th) (thread-last-error t))))",
    );
    let owner_local = eval_printed(
        &mut ctx,
        "(progn
           (thread-last-error t)
           (append (p4-run 'p4-div 1 0) (list (thread-last-error t))))",
    );
    assert_eq!(owner_local, on_ticket);
    assert_eq!(owner_local, "(nil t (arith-error))");
    let owner_local = eval_printed(
        &mut ctx,
        "(progn
           (thread-last-error t)
           (append (p4-run 'p4-add 'a 1) (list (thread-last-error t))))",
    );
    assert_eq!(
        owner_local,
        "(nil t (wrong-type-argument number-or-marker-p a))"
    );
    ctx.green_teardown();
}

/// Row (h'): the arena's roots are published at every stop: Main collects
/// while owners loop, and the owners' frames (the code object, its constant
/// vector, the loop's fixnums) survive; a constant string the function
/// returns after the loop is intact.
#[test]
fn p4s1b_row_gc_during_owner_local_loop_keeps_the_arena_rooted() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-const-string 300000) \"p4s1b-gc\"))
                           '(1 2)))
                (collected 0))
           (while (< collected 5) (garbage-collect) (setq collected (1+ collected)))
           (list collected (mapcar #'thread-join ths)))",
    );
    assert_eq!(out, "(5 (\"p4-kept\" \"p4-kept\"))");
    ctx.green_teardown();
}

/// INTERPRETER-r0 step (1): the admitted thread function runs on the serial
/// VM's owner mode, the one owner engine: the run is counted on the serial path, the
/// loop's opcodes are dispatched owner-locally (one dispatch per opcode,
/// fused shortcuts counted per opcode they consume), the only ticket is the
/// callee's cold admission, and the value is Main's.
#[test]
fn p4s2_3_thread_function_runs_on_the_serial_vm_owner_mode() {
    let mut ctx = with_prelude();
    let before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-loop-rem 100000) (p4-loop-rem 100000))",
    );
    assert_eq!(out, "((12742320 t) 12742320)");
    assert!(
        super::owner_local::serial_owner_runs_for_test() > before,
        "the thread function ran on the serial VM's owner mode"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(stats.owner_local_dispatches >= 9 * 100_000, "{stats:?}");
    assert!(stats.escapes <= 1, "{stats:?}");
    assert!(
        stats.turn_free_share().is_some_and(|share| share > 0.9999),
        "{stats:?}"
    );
    ctx.green_teardown();
}

/// INTERPRETER-r0 step (1), the frame the collector reads: a cons made
/// under a ticket (`cons` is a World subr: the call takes the ticket path
/// and the serial `Bcall` allocates it attached) is held only in the owner's
/// operand stack (`bc_buf`) across a detached loop while Main collects five
/// times; the owner's frame is published at every stop from its Context and
/// the cons survives: `(cdr x)` is the argument, on both owners, equal to
/// Main. The call path's escape reason is recorded as `NotByteCode` (a subr
/// with no owner arm).
#[test]
fn p4s2_3_fresh_cons_on_the_owner_stack_survives_main_collections() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-prim #'cons)
           (let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-cons-keep 300000) \"p4s2-3-gc\"))
                               '(1 2)))
                  (collected 0))
             (while (< collected 5) (garbage-collect) (setq collected (1+ collected)))
             (list collected (mapcar #'thread-join ths) (p4-cons-keep 300000))))",
    );
    assert_eq!(out, "(5 (300000 300000) 300000)");
    let call_escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        call_escapes.contains(&CallEscape::NotByteCode),
        "the cons call took the ticket path: {call_escapes:?}"
    );
    ctx.green_teardown();
}

/// Row (i): an admitted recursion past `max-lisp-eval-depth` signals the
/// same `excessive-lisp-nesting` with the same datum as on Main; a deep but
/// legal recursion returns (the arena's frame budget is a cap, not a fault).
#[test]
fn p4s1b_row_i_depth_limit_matches_main_and_deep_legal_recursion_returns() {
    let mut ctx = with_prelude();
    // A `let` of `max-lisp-eval-depth` is thread-local (GNU specbinds per
    // thread), so the limit the owner sees is the global value: set it.
    let out = eval_printed(
        &mut ctx,
        "(let ((saved max-lisp-eval-depth) out)
           (setq max-lisp-eval-depth 200)
           (setq out (list (p4-run 'p4-rec 100)
                           (condition-case e (p4-rec 1000) (error e))
                           (progn (thread-last-error t) (p4-run 'p4-rec 1000))
                           (thread-last-error t)))
           (setq max-lisp-eval-depth saved)
           (append out (list (p4-run 'p4-rec 1000))))",
    );
    // The owner's error equals Main's (symbol and data). The serial byte-code
    // VM's nesting error is what both print; whether it is GNU 31.1's
    // `(excessive-lisp-nesting DEPTH)` is the serial VM's row, not this one.
    let main_depth = eval_printed(
        &mut ctx,
        "(let ((saved max-lisp-eval-depth) out)
           (setq max-lisp-eval-depth 200)
           (setq out (condition-case e (p4-rec 1000) (error e)))
           (setq max-lisp-eval-depth saved)
           out)",
    );
    assert!(main_depth.contains("nesting"), "{main_depth}");
    assert_eq!(
        out,
        format!("((100 t) {main_depth} (nil t) {main_depth} (1000 t))")
    );
    ctx.green_teardown();
}

/// Retirement interleaved with another owner's tickets (gcfix's
/// ThreadSanitizer find, 2026-12-02: `complete_parallel_owner_retirement`
/// cleared this thread's `ObservationWorld` clone AFTER giving its final
/// ticket back, racing the next ticket holder's reattach). Three owners
/// finish and retire while a fourth takes a ticket per iteration (`expt`
/// escapes), so every retirement overlaps a reattach; the values are Main's.
/// Under ThreadSanitizer this row is the stimulus; without it, it is the
/// ordering row (the fix makes the misorder a compile error).
#[test]
fn p4s2_race_owner_retirement_overlaps_another_owners_tickets() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ticketing (neomacs-make-parallel-thread (p4-thunk 'p4-loop-expt 3000) \"p4s2-race-t\"))
                (retiring (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 2000) \"p4s2-race-r\"))
                                  '(1 2 3))))
           (list (mapcar #'thread-join retiring) (thread-join ticketing)))",
    );
    assert_eq!(out, "((250008 250008 250008) 3000)");
    ctx.green_teardown();
}

/// The bootstrap refusal of `run_parallel_opt_in_owner` that can be reached
/// (`OwnerSerialState::new`; a refused `begin` on a fresh owner aborts, see
/// there), through the test-only fault: the thread object ends as GNU ends
/// an erroring thread, the World carriers are restowed, and the refused
/// Context with the thread's observations clone dies under the ticket,
/// inside the releasing give-back, while another owner takes a ticket per
/// iteration. The fault is consumed exactly once and the era is healthy
/// afterwards: a normal owner runs and equals Main. The ordering itself is a
/// compile-time property of `give_back_initial_seat_releasing`; under
/// ThreadSanitizer this row is its stimulus.
#[test]
fn p4s2_race_bootstrap_refusals_release_the_context_under_the_ticket() {
    use crate::emacs_core::eval::parallel_entry::live_admission::{
        OwnerBootstrapFault, arm_owner_bootstrap_fault_for_test,
        owner_bootstrap_fault_armed_for_test,
    };
    let mut ctx = with_prelude();
    // The fault is taken by the next owner THREAD to start; owner threads
    // are spawned by the keeper after `neomacs-make-parallel-thread`
    // returns (FIFO), so a full owner round trip after creating the
    // ticketing owner guarantees its thread has started before the fault is
    // armed (the first draft of this row faulted the ticketing owner).
    let started = eval_printed(
        &mut ctx,
        "(progn (setq p4-ticketing (neomacs-make-parallel-thread (p4-thunk 'p4-loop-expt 4000) \"p4s2-race-t\"))
                (p4-run 'p4-loop-rem 1))",
    );
    assert_eq!(started, "(0 t)");
    for fault in [OwnerBootstrapFault::RefuseState] {
        arm_owner_bootstrap_fault_for_test(fault);
        // The refused owner's thread object ends as GNU 31.1 ends a thread
        // whose function signalled (thread.c:818 `internal_condition_case
        // (invoke_thread_function, Qt, record_thread_error)`): the join
        // returns nil (`Fthread_join` returns `tstate->result`, never set,
        // and re-signals only an injected `thread-signal`, thread.c:1130-1141),
        // `thread-last-error` is the error form (`record_thread_error`), here
        // GNU's own failure for a thread that could not start (thread.c:938
        // `error ("Could not start a new thread")`, signalled synchronously
        // there; detected on the new OS thread here), and the thread is no
        // longer live.
        let out = eval_printed(
            &mut ctx,
            "(progn (thread-last-error t)
               (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 10) \"p4s2-race-f\")))
                 (list (condition-case e (thread-join th) (error (list 'join-error e)))
                       (thread-last-error t)
                       (thread-live-p th))))",
        );
        assert_eq!(
            out, "(nil (error \"Could not start a new thread\") nil)",
            "{fault:?}"
        );
        assert!(
            !owner_bootstrap_fault_armed_for_test(),
            "{fault:?}: the faulted owner took the fault"
        );
    }
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-loop-rem 2000) (thread-join p4-ticketing))",
    );
    assert_eq!(out, "((250008 t) 4000)");
    ctx.green_teardown();
}

/// Row (g): an owner in a turn-free `(while t)` loop is interrupted at its
/// next poll by `thread-signal` from Main; the join reports the error.
#[test]
fn p4s1b_row_g_thread_signal_lands_in_a_turn_free_loop() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p4s1b-spin\")))
           (thread-last-error t)
           (thread-yield)
           (thread-signal th 'error '(\"stop-spinning\"))
           (list (condition-case e (thread-join th) (error (list 'join-error e)))
                 (neomacs-thread-parallel-p th)
                 (thread-last-error t)))",
    );
    // As on the ticket path (row 9 of `live_admission_test.rs`): a
    // `thread-signal`ed error is re-signaled by `thread-join` AND recorded.
    assert_eq!(
        out,
        "((join-error (error \"stop-spinning\")) t (error \"stop-spinning\"))"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(stats.owner_local_dispatches >= 3, "{stats:?}");
    ctx.green_teardown();
}

/// Row (g'): a quit aimed at the owner (`thread-signal` with `quit`, the
/// way one thread quits another) lands the same way.
#[test]
fn p4s1b_row_g_quit_signal_lands_in_a_turn_free_loop() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p4s1b-quit\")))
           (thread-last-error t)
           (thread-yield)
           (thread-signal th 'quit nil)
           (list (condition-case e (thread-join th) (quit (list 'join-quit e)))
                 (neomacs-thread-parallel-p th) (thread-last-error t)))",
    );
    assert_eq!(out, "((join-quit (quit)) t (quit))");
    ctx.green_teardown();
}

/// Row (g''): session exit with an owner spinning in a turn-free loop
/// terminates: `kill-emacs` on Main closes the runtime, the owner sees
/// `Lifecycle::Closing` at a poll edge and exits, and teardown does not wait
/// out the owner-exit bound (audit B23).
#[test]
fn p4s1b_row_g_kill_emacs_terminates_a_turn_free_loop() {
    let mut ctx = with_prelude();
    let started = eval_printed(
        &mut ctx,
        "(progn (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p4s1b-exit\")
                (thread-yield) t)",
    );
    assert_eq!(started, "t");
    let begin = std::time::Instant::now();
    let exit = ctx.eval_str("(kill-emacs 7)");
    assert!(exit.is_err(), "kill-emacs unwinds Main: {exit:?}");
    ctx.green_teardown();
    assert!(
        begin.elapsed() < std::time::Duration::from_secs(10),
        "teardown waited {:?} for a spinning owner",
        begin.elapsed()
    );
}

/// A value an owner's ticketed escape returns must survive the give-back: the
/// owner is `NativeStopped` from the give-back until it leaves native, and a
/// keeper collection in that window reads the owner's published root set. On
/// 80b49f576a that set was the one published with the ticket's REQUEST,
/// before the arm ran, so the escape's fresh value was swept and its slot
/// reused (15 and 16 of 16 owners corrupted per run). Sixteen owners
/// accumulate `1.5` through the `+` escape for staggered counts while Main
/// parks 2 ms, collects and allocates floats, 40 times; Main's sums are the
/// expectation.
#[test]
fn owner_escape_fresh_float_survives_main_collections() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread (p4-thunk 'p4-float-loop (* 2000 i)) \"p4-float\"))
                            '(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)))
               (collected 0) (junk nil))
           (while (< collected 40)
             (sleep-for 0.002)
             (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)
                 (mapcar (lambda (i) (p4-float-loop (* 2000 i))) '(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16))))",
    );
    let sums: Vec<String> = (1..=16)
        .map(|i| format!("{:.1}", 3000.0 * i as f64))
        .collect();
    let sums = sums.join(" ");
    assert_eq!(
        out,
        format!("(({sums}) (t t t t t t t t t t t t t t t t) ({sums}))")
    );
    ctx.green_teardown();
}

/// One fresh float per owner from a single `+` escape, then a long detached
/// loop while Main parks, collects and allocates floats: the single give-back
/// window after that escape is the only place the value can die (1 of 8 in 2
/// of 3 runs on 80b49f576a without any hold).
#[test]
fn owner_escape_single_fresh_float_survives_main_collections() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-float-then-loop 300000) \"p4-float-one\"))
                            '(1 2 3 4 5 6 7 8)))
               (collected 0) (junk nil))
           (while (< collected 40)
             (sleep-for 0.002) (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))",
    );
    assert_eq!(out, "((2.5 2.5 2.5 2.5 2.5 2.5 2.5 2.5) (t t t t t t t t))");
    ctx.green_teardown();
}

/// The same window for a cons returned by the `Call` escape (`cons` is not an
/// owner-local arm): sixteen owners loop for staggered lengths and return a
/// fresh cons while Main parks, collects and allocates conses; a dead cons is
/// relinked at sweep and overwritten by the next allocation, so an unrooted
/// result comes back with `car` /= `cdr`.
#[test]
fn owner_escape_fresh_cons_survives_main_collections() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-prim #'cons)
           (let* ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread (p4-thunk 'p4-cons-loop (* 20000 i)) \"p4-cons\"))
                               '(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)))
                  (collected 0) (junk nil))
             (while (< collected 40)
               (sleep-for 0.002)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons 0 junk) k (1+ k))))
               (setq collected (1+ collected)))
             (list (mapcar (lambda (th) (let ((v (thread-join th))) (and (consp v) (eq (car v) (cdr v)) (cdr v)))) ths)
                   (mapcar #'neomacs-thread-parallel-p ths))))",
    );
    assert_eq!(
        out,
        "((20000 40000 60000 80000 100000 120000 140000 160000 180000 200000 220000 240000 260000 280000 300000 320000) (t t t t t t t t t t t t t t t t))"
    );
    ctx.green_teardown();
}

/// The window forced: each owner is held 20 ms between its give-back and
/// leaving native, so Main's collections (every 2 ms) run while the owner is
/// `NativeStopped` and covered only by what its ticket carried. On
/// 80b49f576a this killed 4 to 7 of 8 floats per run; with the ticket
/// carrying the escape's roots (`CarriedRoots::Roots`, installed by
/// `retire_serial_grant_with_roots`) none dies.
#[test]
fn owner_escape_value_survives_a_collection_in_the_give_back_window() {
    let mut ctx = with_prelude();
    let _hold = GiveBackHold::arm(20);
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-float-then-loop 300000) \"p4-float-hold\"))
                            '(1 2 3 4 5 6 7 8)))
               (collected 0) (junk nil))
           (while (< collected 40)
             (sleep-for 0.002) (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))",
    );
    assert_eq!(out, "((2.5 2.5 2.5 2.5 2.5 2.5 2.5 2.5) (t t t t t t t t))");
    ctx.green_teardown();
}

/// Arms the give-back hold for a row and disarms it on every exit, so a
/// panicking row cannot leave the process-global hold set for a runner that
/// shares the process.
struct GiveBackHold;

impl GiveBackHold {
    fn arm(millis: u64) -> Self {
        super::owner_local::arm_owner_giveback_hold_for_test(std::time::Duration::from_millis(
            millis,
        ));
        Self
    }
}

impl Drop for GiveBackHold {
    fn drop(&mut self) {
        super::owner_local::arm_owner_giveback_hold_for_test(std::time::Duration::ZERO);
    }
}

/// gcfix B1: two live locals across two `+` escapes. At the second escape `x`
/// is a live value in the owner-local frame (on the deleted VmExec, its
/// arena); the give-back's carried roots must include that frame, or the
/// keeper's new image drops `x`
/// and a collection in the held window sweeps it (`(+ x y)` then reads a
/// reused slot). Expected: 8.0 (2.5 + 5.5) on every owner.
#[test]
fn owner_escape_live_arena_local_survives_a_second_escape_in_the_window() {
    let mut ctx = with_prelude();
    let _hold = GiveBackHold::arm(20);
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (symbol-function 'p4-two-floats) \"p4-two\"))
                            '(1 2 3 4 5 6 7 8)))
               (collected 0) (junk nil))
           (while (< collected 40)
             (sleep-for 0.002) (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))",
    );
    assert_eq!(out, "((8.0 8.0 8.0 8.0 8.0 8.0 8.0 8.0) (t t t t t t t t))");
    ctx.green_teardown();
}

/// gcfix B1, the interrupt path: a quit is pending while `inhibit-quit` is
/// non-nil, so every owner poll delivers the interrupt under a ticket and
/// returns `Ok(())` with nothing to carry — and the owner's live arena float
/// must still be in the roots the give-back carries. Main sets
/// `inhibit-quit` so its own safe points do not consume the quit.
#[test]
fn owner_interrupt_delivery_keeps_the_live_arena_value_rooted() {
    let mut ctx = with_prelude();
    let _hold = GiveBackHold::arm(20);
    eval_printed(&mut ctx, "(setq inhibit-quit t)");
    ctx.quit_requested.request_n(1);
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-float-then-loop 20000) \"p4-float-irq\"))
                            '(1 2 3 4 5 6 7 8)))
               (collected 0) (junk nil))
           (while (< collected 40)
             (sleep-for 0.002) (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))",
    );
    while ctx.quit_requested.is_requested() && ctx.quit_requested.consume_one() {}
    eval_printed(&mut ctx, "(setq inhibit-quit nil)");
    assert_eq!(out, "((2.5 2.5 2.5 2.5 2.5 2.5 2.5 2.5) (t t t t t t t t))");
    ctx.green_teardown();
}

/// gcfix B2: a value held across a `(garbage-collect)` and a `(sleep-for
/// 0.05)` inside the Call escape (some twenty-five Main collections). Both park the ticket from inside
/// `serial` (`with_world_collectible`, `with_world_parkable`); the detach
/// there publishes the Context's roots, and the resume re-requests with no
/// roots, so the arena's `x` must be reachable from the Context while the
/// escape runs. Expected: 2.5 on every owner.
#[test]
fn owner_escape_value_survives_a_collect_and_a_park_inside_the_escape() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (symbol-function 'p4-gc-sleep-keep) \"p4-gc-sleep\"))
                            '(1 2 3 4 5 6 7 8)))
               (collected 0) (junk nil))
           (while (< collected 40)
             (sleep-for 0.002) (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))",
    );
    assert_eq!(out, "((2.5 2.5 2.5 2.5 2.5 2.5 2.5 2.5) (t t t t t t t t))");
    ctx.green_teardown();
}

/// gcfix B3: a signal built while detached (`Phase::Local`, the arithmetic
/// refusal of `(+ <cons> 1)`) whose datum is a fresh heap value, the cons the
/// Call escape just returned. Its in-flight pin lands in an orphan registry
/// the Context does not walk, so the thread function's `Signaled` outcome
/// must carry the payload into the final request's roots. The owners signal
/// at once and wait for their final ticket while Main collects three times
/// and allocates conses without parking (the requests stay pending across
/// those collections); `thread-last-error` is one global slot, so the row
/// reads the last owner's datum, which must still be `(1 . 2)`.
#[test]
fn owner_detached_signal_payload_survives_the_final_request() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-prim #'cons) (thread-last-error t)
           (let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (symbol-function 'p4-signal-fresh) \"p4-sig\"))
                               '(1 2 3 4 5 6 7 8)))
                  (junk nil) (rounds 0))
             (while (< rounds 3)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons k k) k (1+ k))))
               (setq rounds (1+ rounds)))
             (mapc #'thread-join ths)
             (list (thread-last-error t) (mapcar #'neomacs-thread-parallel-p ths))))",
    );
    assert_eq!(
        out,
        "((wrong-type-argument number-or-marker-p (1 . 2)) (t t t t t t t t))"
    );
    ctx.green_teardown();
}

/// The TSan-sized shape of `owner_escape_fresh_float_survives_main_collections`
/// (the heavy shape takes about 400 s under ThreadSanitizer and stays out of
/// the TSan script; see `scripts/ci/run-tsan-parallel-rows.sh`): eight owners
/// accumulate `1.5` through the `+` escape for staggered counts while Main
/// parks, collects and allocates floats twenty times. Main's sums are the
/// expectation.
#[test]
fn owner_escape_fresh_float_survives_main_collections_small() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread (p4-thunk 'p4-float-loop (* 1000 i)) \"p4-float-small\"))
                            '(1 2 3 4 5 6 7 8)))
               (collected 0) (junk nil))
           (while (< collected 20)
             (sleep-for 0.002)
             (garbage-collect)
             (setq junk nil)
             (let ((k 0)) (while (< k 2000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
             (setq collected (1+ collected)))
           (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))",
    );
    let sums: Vec<String> = (1..=8)
        .map(|i| format!("{:.1}", 1500.0 * i as f64))
        .collect();
    assert_eq!(out, format!("(({}) (t t t t t t t t))", sums.join(" ")));
    ctx.green_teardown();
}

/// SERIAL-PATH GUARD (lead #18481 S3): `p4-keep-across-depth`'s `condition-case`, `car`, `cdr` and `eq` are outside the owner-local
/// set, so `admits_callee` sends this body to the ticketed serial call and
/// the owner's own depth and budget arms never run here. The owner-mode
/// rows are `p4s2_3_owner_depth_arm_*` and `p4s2_3_owner_budget_arm_*`.
///
/// Lead's P3 on step (1): both cold arms of the owner Call (depth overflow,
/// frame budget) took their ticket BEFORE publishing the cursor on
/// a5bb45a758, so the request's roots were `bc_buf` at its last publication
/// and an operand pushed since then was no root of a collection inside that
/// ticket. Four owners each keep a fresh cons below a recursion that
/// overflows `max-lisp-eval-depth` 300 times while Main alternates a park
/// (owners run only while Main is parked or blocked) with a collection and
/// dummy allocations; a cons freed inside one of those tickets is relinked
/// at sweep and overwritten by the next allocation, and the owner counts it
/// (`car` /= `cdr`). The tip publishes first: no owner counts one, same as
/// Main.
#[test]
fn p4s2_3_operand_pushed_since_the_last_publication_survives_a_cold_arm_collection() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let ((saved max-lisp-eval-depth) out)
           (setq max-lisp-eval-depth 200)
           (fset 'p4-prim #'cons)
           (let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-keep-across-depth 300) \"p4s2-3-cold\"))
                               '(1 2 3 4)))
                  (collected 0) (junk nil))
             (while (< collected 60)
               (sleep-for 0.002)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons 0 junk) k (1+ k))))
               (setq collected (1+ collected)))
             (setq out (list collected (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths) (p4-keep-across-depth 5))))
           (setq max-lisp-eval-depth saved)
           out)",
    );
    assert_eq!(out, "(60 (0 0 0 0) (t t t t) 0)");
    ctx.green_teardown();
}

/// SERIAL-PATH GUARD (lead #18481 S3): `p4-rec-forever`'s `condition-case` are outside the owner-local
/// set, so `admits_callee` sends this body to the ticketed serial call and
/// the owner's own depth and budget arms never run here. The owner-mode
/// rows are `p4s2_3_owner_depth_arm_*` and `p4s2_3_owner_budget_arm_*`.
///
/// Lead's P4 on step (1): the owner depth arm's `check_live_bytecode_call_depth`
/// ran `raise_lisp_eval_depth_floor` BEFORE the ticket on a5bb45a758: a read
/// of `max-lisp-eval-depth`, and a WRITE when it is below 100, detached,
/// while Main owns the variable. A data race, so its instrument is
/// ThreadSanitizer: four owners recurse past a limit Main keeps rewriting
/// below 100 between short parks (`p4-rec-forever` catches each overflow and
/// retries until the limit is raised). Under TSan the detached access on
/// a5bb is a report; on the tip none (the arm takes its ticket first). Both
/// print the same: the owners return once Main raises the limit, with no
/// error left, and Main's value is the last it set.
#[test]
fn p4s2_3_depth_arm_floor_raise_runs_under_the_ticket() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let ((saved max-lisp-eval-depth) out)
           (setq max-lisp-eval-depth 60)
           (thread-last-error t)
           (let ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-rec-forever 1000) \"p4s2-3-depth\")) '(1 2 3 4)))
                 (k 0))
             (while (< k 400)
               (setq max-lisp-eval-depth (if (= (% k 2) 0) 50 60) k (1+ k))
               (sleep-for 0.001))
             (setq max-lisp-eval-depth 200)
             (setq out (list (mapcar (lambda (th) (thread-join th) (consp (thread-last-error t))) ths)
                             (mapcar #'neomacs-thread-parallel-p ths)
                             max-lisp-eval-depth)))
           (setq max-lisp-eval-depth saved)
           out)",
    );
    assert_eq!(out, "((nil nil nil nil) (t t t t) 200)");
    ctx.green_teardown();
}

/// A MAIN-PATH GUARD, not an owner-mode row. `(car (+ 1.0 2.0))` signals
/// `(wrong-type-argument listp 3.0)`, and GNU's `Bcar` signals with the
/// argument still TOP (bytecode.c `TOP = Fcar (TOP)`). The serial VM used
/// to pop it first. Under Phase 2 P1 A3 (`admits_owner_slot`), `Op::Car` is
/// admitted owner-locally alongside A1's atomic cons loads, so this thread
/// function now executes directly on the serial VM's owner-mode path: the
/// fresh float from `+` stays on the published operand stack while `Op::Car`
/// signals through `vm_try!` under a ticket, with eight owners signalling
/// while Main parks, collects and allocates floats under the give-back hold;
/// the last error recorded must still carry 3.0.
#[test]
fn p4s2_3_car_error_datum_built_from_a_fresh_owner_value_survives() {
    let mut ctx = with_prelude();
    let _hold = GiveBackHold::arm(20);
    let out = eval_printed(
        &mut ctx,
        "(progn (thread-last-error t)
           (let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (symbol-function 'p4-car-fresh-float) \"p4-car\"))
                               '(1 2 3 4 5 6 7 8)))
                  (collected 0) (junk nil))
             (while (< collected 40)
               (sleep-for 0.002) (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
               (setq collected (1+ collected)))
             (mapc #'thread-join ths)
             (list (thread-last-error t) (mapcar #'neomacs-thread-parallel-p ths))))",
    );
    assert_eq!(out, "((wrong-type-argument listp 3.0) (t t t t t t t t))");
    ctx.green_teardown();
}

/// Lead #18481 (step 1 r3 BLOCKER): a ticket BEGIN carried no roots. An
/// admitted frame whose backtrace entry is flagged debug-on-exit returns
/// through `NeedsSlowCleanup`: `Return` has popped its value, and the ticket
/// the slow cleanup takes was requested with the Context's roots only while
/// the value sat in a Rust local. Sixteen owners call `p4-dexit` (it flags its
/// own frame, then returns a fresh float from the `+` ticket) for staggered
/// counts; the debugger runs under the ticket and returns the value it is
/// given, as GNU's `Breturn` lets it (`(exit VALUE)`, attested on GNU 31.1:
/// `(p4-dexit-loop 4)` => 6.0 with 4 debugger calls). Main collects TWICE per
/// round, so the `+` give-back's superseded publication is retired by the
/// first collection while an owner still waits in the request, and the second
/// one frees an unrooted value; then it reuses the slots with fresh floats.
/// PVM step 4 R1(b): the thread function's OWN frame. GNU calls it through
/// `Ffuncall` (`src/thread.c:743-749` `invoke_thread_function`), which
/// records the frame (`src/eval.c:3204`) and runs the exit debugger when
/// `backtrace-debug` flagged it (`src/eval.c:3214-3215`); attested on GNU
/// 31.1, a thread whose function flags its own frame and returns 1.5 joins
/// to 1.5 with one debugger entry. The owner entered its body with no frame,
/// so `(backtrace-debug 1 t)` flagged nothing and the debugger never ran.
/// The function is `(lambda () (p4-prim3 1 t) 1.5)`, bytes from GNU 31.1
/// `byte-compile` (lexical-binding t), with `p4-prim3` = `backtrace-debug`.
#[test]
fn an_owner_thread_function_that_flags_its_own_frame_runs_the_exit_debugger() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-dbg-calls 0)
                    (setq debugger (lambda (&rest args) (setq p4-dbg-calls (1+ p4-dbg-calls)) (car (cdr args))))
                    (fset 'p4-self-dexit (p4-bc 0 '(192 193 194 34 195 135) [p4-prim3 1 t 1.5] 4))
                    (setq p4-dbg-calls 0)
                    'ok)"
        ),
        "ok"
    );
    let before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p4-self-dexit) \"p4-self-dexit\")))
           (list (thread-join th) (neomacs-thread-parallel-p th) p4-dbg-calls))",
    );
    assert_eq!(out, "(1.5 t 1)");
    assert!(
        super::owner_local::serial_owner_runs_for_test() > before,
        "the thread function ran on the serial VM's owner mode"
    );
}

#[test]
fn p4s2_3_debug_on_exit_value_survives_the_slow_cleanup_ticket_request() {
    let mut ctx = with_prelude();
    // Warm both callees on Main (a cold admission cell escapes serially once).
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-dbg-calls 0)
                    (setq debugger (lambda (&rest args) (setq p4-dbg-calls (1+ p4-dbg-calls)) (car (cdr args))))
                    (list (p4-dexit-loop 4) p4-dbg-calls))"
        ),
        "(6.0 4)"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    let before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (setq p4-dbg-calls 0)
           (let* ((ths (mapcar (lambda (i) (neomacs-make-parallel-thread (p4-thunk 'p4-dexit-loop (* 10 i)) \"p4-dexit\"))
                               '(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)))
                  (collected 0) (junk nil))
             (while (< collected 60)
               (sleep-for 0.002)
               (garbage-collect)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons (* 1.0 k) junk) k (1+ k))))
               (setq collected (1+ collected)))
             (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths) p4-dbg-calls)))",
    );
    // One debugger entry per `p4-dexit` return: 10 * (1 + ... + 16) = 1360.
    let sums: Vec<String> = (1..=16)
        .map(|i| format!("{:.1}", 15.0 * f64::from(i)))
        .collect();
    assert_eq!(
        out,
        format!(
            "(({}) (t t t t t t t t t t t t t t t t) 1360)",
            sums.join(" ")
        )
    );
    // The frames ran owner-locally: all sixteen thread functions on the serial
    // VM's owner mode, and every `p4-dexit` frame was installed by the owner
    // driver (its `backtrace-debug` call is the owner's `NotByteCode` escape,
    // one per return, 1360), so each return is the owner's
    // `NeedsSlowCleanup`. A cold admission cell escapes once before warming.
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - before,
        16
    );
    let call_escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        call_escapes
            .iter()
            .all(|e| matches!(e, CallEscape::NotByteCode | CallEscape::ColdAdmission)),
        "{call_escapes:?}"
    );
    assert!(
        call_escapes
            .iter()
            .filter(|e| **e == CallEscape::NotByteCode)
            .count()
            >= 1360,
        "{} NotByteCode escapes",
        call_escapes.len()
    );
    ctx.green_teardown();
}

/// Lead #18481 S2: `kill-emacs` closes the runtime while an owner spins on
/// the serial VM's owner mode, and the owner must leave at the first
/// lifecycle sample that sees `Closing`. Closing raises no hint, so the
/// driver samples the lifecycle once per 1024 polls and enters the slow
/// path. On 71f0cdf687 that slow path asked the section again through its
/// own 1-in-1024 counter (`interrupt_pending`, the deleted VmExec's sampler), so the
/// owner left only after ~2^20 polls: about a thousand slow-path entries.
/// A turn-free loop does 2^20 polls in milliseconds, so the wall-clock bound
/// cannot see that, and the row counts the slow-path entries instead. The
/// thunk's `Call` warms `p4-spin` under a ticket, and the loop then runs in
/// the serial driver.
#[test]
fn p4s2_3_closing_reaches_a_spinning_serial_owner_at_the_first_sample() {
    let mut ctx = with_prelude();
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let slow_before = super::owner_local::serial_owner_slow_polls_for_test();
    let started = eval_printed(
        &mut ctx,
        "(progn (neomacs-make-parallel-thread (p4-thunk 'p4-spin) \"p4s2-exit\")
                (sleep-for 0.05) t)",
    );
    assert_eq!(started, "t");
    let exit = ctx.eval_str("(kill-emacs 7)");
    assert!(exit.is_err(), "kill-emacs unwinds Main: {exit:?}");
    ctx.green_teardown();
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        1
    );
    // A stop or two may also take the slow path; a swallowed Closing sample
    // costs about a thousand.
    let slow = super::owner_local::serial_owner_slow_polls_for_test() - slow_before;
    assert!(
        slow < 64,
        "{slow} slow-path polls before the owner saw Closing"
    );
}

/// Lead #18481 S3: the owner's own depth arm, reached through admitted
/// frames only. A thunk calls `p4-rec`, which recurses past
/// `max-lisp-eval-depth` in the serial driver's owner mode. The arm takes a
/// ticket, raises GNU's floor and signals, and the owner's error is the one
/// Main signals for the same form.
#[test]
fn p4s2_3_owner_depth_arm_signals_the_overflow_main_signals() {
    use crate::emacs_core::bytecode::vm::owner_arm_tickets_for_test::DEPTH;
    let mut ctx = with_prelude();
    let main = eval_printed(&mut ctx, "(condition-case e (p4-rec 5000) (error e))");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let depth_before = DEPTH.load(std::sync::atomic::Ordering::Relaxed);
    // GNU's `thread-join` re-signals only `error_symbol`, which only
    // `thread-signal` sets (thread.c `thread_set_error`). A thread's own error
    // goes to `last_thread_error` (`record_thread_error`), so the join returns
    // the nil result and the error is in `thread-last-error`. Attested on GNU
    // 31.1 with this recursion: `(nil (error "Lisp nesting exceeds ..."))`.
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-rec 5000) \"p4-depth\")))
           (list (thread-join th) (thread-last-error t) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(out, format!("(nil {main} t)"));
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        1
    );
    assert!(DEPTH.load(std::sync::atomic::Ordering::Relaxed) > depth_before);
    ctx.green_teardown();
}

/// Lead #18481 S3: the owner's own budget arm. `max-lisp-eval-depth` is
/// raised far past the bytecode stack budget, so an admitted recursion
/// exhausts the budget first. The arm takes a ticket, rejects the frame and
/// signals, and the owner's error is Main's for the same form.
#[test]
fn p4s2_3_owner_budget_arm_signals_the_stack_overflow_main_signals() {
    use crate::emacs_core::bytecode::vm::owner_arm_tickets_for_test::BUDGET;
    let mut ctx = with_prelude();
    let main = eval_printed(
        &mut ctx,
        "(let ((saved max-lisp-eval-depth))
           (setq max-lisp-eval-depth 4000000)
           (prog1 (condition-case e (p4-rec 2000000) (error e))
             (setq max-lisp-eval-depth saved)))",
    );
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let budget_before = BUDGET.load(std::sync::atomic::Ordering::Relaxed);
    let out = eval_printed(
        &mut ctx,
        "(let ((saved max-lisp-eval-depth))
           (setq max-lisp-eval-depth 4000000)
           (prog1
               (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-rec 2000000) \"p4-budget\")))
                 (list (thread-join th) (thread-last-error t) (neomacs-thread-parallel-p th)))
             (setq max-lisp-eval-depth saved)))",
    );
    assert_eq!(out, format!("(nil {main} t)"));
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        1
    );
    assert!(BUDGET.load(std::sync::atomic::Ordering::Relaxed) > budget_before);
    ctx.green_teardown();
}

/// Lead #18481 S3 (P3 and P4 in owner mode): the depth arm's Ok path, with a
/// fresh value on the owner's stack across its ticket. Four owners each make
/// a cons under a ticket (`p4-prim` also counts the owner in), then spin 10^8
/// iterations. Main raises `max-lisp-eval-depth` as soon as all four have
/// checked in, so every owner entered with the old limit. The owners'
/// recursion past the old limit takes the depth arm.
///
/// The raise cannot be ordered before every owner's recursion by a ticket:
/// every reattach runs `resume_owner`, which refreshes the owner's depth
/// mirror (serial_detach.rs `reattach_serial_owner`), so a ticket after the
/// raise hides the arm. Measured with a wait parked inside the check-in
/// ticket: the arm never fired. A ticketed poll reattaches through the same
/// path (`request_and_reattach` -> `Context::reattach`). The residual race (an owner that finishes its
/// 10^8-iteration spin before the last owner checks in) fails loudly, never
/// vacuously: that owner overflows the old limit, and the arm counter and
/// the sums both assert. Under that ticket the live
/// check reads the raised limit and the recursion continues, while Main
/// parks, collects and allocates conses. Each owner returns `n + k` only if
/// the cons survived (`cdr` of it is `k`).
#[test]
fn p4s2_3_owner_depth_arm_ok_path_keeps_a_fresh_operand_rooted() {
    use crate::emacs_core::bytecode::vm::owner_arm_tickets_for_test::DEPTH;
    let mut ctx = with_prelude();
    // Stress GCs during Main's check-in loop reattach owners and refresh their
    // depth mirror before the depth arm can fire; the test body already drives
    // 30 explicit `(garbage-collect)` passes with cons churn.
    ctx.gc_stress = false;
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let depth_before = DEPTH.load(std::sync::atomic::Ordering::Relaxed);
    let out = eval_printed(
        &mut ctx,
        "(progn
           (defvar p4-started 0)
           (setq p4-started 0)
           (fset 'p4-prim (lambda (a b) (setq p4-started (1+ p4-started)) (cons a b)))
           (fset 'p4-prim2 #'cdr)
           (let* ((saved max-lisp-eval-depth)
                  (ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-keep-across-rec 100000000 3000) \"p4-depth-ok\"))
                               '(1 2 3 4)))
                  (collected 0) (junk nil) out)
             (while (< p4-started 4) (sleep-for 0.001))
             (setq max-lisp-eval-depth 10000)
             (while (< collected 30)
               (sleep-for 0.002)
               (garbage-collect)
               (setq junk nil)
               (let ((k 0)) (while (< k 4000) (setq junk (cons 0 junk) k (1+ k))))
               (setq collected (1+ collected)))
             (setq out (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths)))
             (setq max-lisp-eval-depth saved)
             out))",
    );
    assert_eq!(out, "((100003000 100003000 100003000 100003000) (t t t t))");
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        4
    );
    assert!(DEPTH.load(std::sync::atomic::Ordering::Relaxed) > depth_before);
    ctx.green_teardown();
}

/// Lead #18676: no error is built on a detached owner. `(make-byte-code 0
/// "\300\207" [] 1)` reads constant 0 of an empty vector: the `Trap` arm
/// signals `(error "Invalid byte-code")`. The verifier accepts `Trap` as a
/// terminal, so the body is admitted, and the arm ran on the owner. On
/// 1d3d5271d1 `invalid_bytecode!` built the message string before
/// `resume_flow!` took the ticket, so the detached owner allocated and
/// panicked where Main signals. Called once on Main first, the body is
/// verified and the owner runs it on the serial VM's owner mode.
#[test]
fn p4s2_3_trap_on_a_serial_owner_signals_the_invalid_bytecode_main_signals() {
    let mut ctx = with_prelude();
    let main = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-trap (make-byte-code 0 \"\\300\\207\" [] 1))
                (condition-case e (funcall 'p4-trap) (error e)))",
    );
    assert_eq!(main, "(error \"Invalid byte-code\")");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p4-trap) \"p4-trap\")))
           (list (thread-join th) (thread-last-error t) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(out, format!("(nil {main} t)"));
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        1
    );
    ctx.green_teardown();
}

/// With no test override, an admitted loop runs on the serial VM's owner
/// mode in every build, including `jit` builds whose era runs nmjit. PVM
/// step 4 deleted the other engine and its `NEOVM_OWNER_INTERPRETER` knob,
/// so nothing moves an admitted owner off the serial VM.
#[test]
fn owner_engine_for_an_admitted_loop_is_the_serial_vm_in_every_build() {
    let mut ctx = with_prelude();
    let before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(&mut ctx, "(p4-run 'p4-loop-rem 1000)");
    assert_eq!(out, "(124716 t)");
    let serial_runs = super::owner_local::serial_owner_runs_for_test() - before;
    assert_eq!(serial_runs, 1, "the serial VM runs the owner");
    ctx.green_teardown();
}

/// `p4-ref-count`: `p4-loop-rem` that counts its runs in `p4-ref-runs`, so a
/// row sees the body ran exactly once.
const REF_COUNT_PRELUDE: &str = "(progn (defvar p4-ref-runs 0) (setq p4-ref-runs 0)
         (fset 'p4-ref-count (lambda (n) (setq p4-ref-runs (1+ p4-ref-runs)) (p4-loop-rem n)))
         (defvar p4-ref-fn nil)
         t)";

/// The admission's answer for each reason: the first three are the entry
/// admission's own; the owner path refuses the rest after admission took
/// the function.
fn admission_answer(reason: OwnerEntryRefusal) -> Option<OwnerEntryRefusal> {
    match reason {
        OwnerEntryRefusal::NotByteCode
        | OwnerEntryRefusal::FrameNotAdmitted
        | OwnerEntryRefusal::OutsideOwnerLocalSet
        | OwnerEntryRefusal::VariableOp => Some(reason),
        OwnerEntryRefusal::SectionRefused
        | OwnerEntryRefusal::ProofMismatch
        | OwnerEntryRefusal::DebugOnNextCall => None,
    }
}

/// Run one owner whose thread function, the value of FUNCTION_FORM, is
/// refused for REASON (by the admission, or by the owner path under the
/// caller's test hook), and check that the body ran whole under the owner's
/// ticket instead of on the serial VM: the value is Main's and the body ran
/// once (`p4-ref-runs`), the refusal is counted under REASON's keyword in
/// `neomacs-parallel-stats`' `:entry-refusals` and as one entry-refusal
/// escape, the serial VM ran nothing, and the thread is still a parallel
/// owner (`neomacs-thread-parallel-p` reads the era's admitted set, written
/// when the thread was created, not the engine its body ran on).
fn assert_owner_runs_whole_under_its_ticket(
    ctx: &mut Context,
    function_form: &str,
    reason: OwnerEntryRefusal,
) {
    assert_eq!(eval_printed(ctx, REF_COUNT_PRELUDE), "t");
    let function = ctx
        .eval_str(&format!("(setq p4-ref-fn {function_form})"))
        .expect("thread function");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(ctx, function),
        admission_answer(reason),
        "{reason:?}: the entry admission's answer for {function_form}"
    );
    ctx.ensure_live_parallel_era().unwrap();
    let before = ctx.parallel_turn_stats_snapshot().expect("an open era");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        ctx,
        "(let ((th (neomacs-make-parallel-thread p4-ref-fn \"p4-refused\")))
           (list (thread-join th) (thread-last-error t) p4-ref-runs (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(out, "(124716 nil 1 t)", "{reason:?}");
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test(),
        runs_before,
        "{reason:?}: the serial VM ran no owner body"
    );
    let after = ctx.parallel_turn_stats_snapshot().expect("an open era");
    for other in OwnerEntryRefusal::ALL {
        assert_eq!(
            after.entry_refusals[other as usize] - before.entry_refusals[other as usize],
            u64::from(other == reason),
            "{reason:?}: entry refusals by {other:?}"
        );
    }
    let escapes_before: u64 = before.escape_class_count.iter().sum();
    let escapes_after: u64 = after.escape_class_count.iter().sum();
    assert!(
        escapes_after > escapes_before,
        "{reason:?}: the whole-body run is attributed as an escape"
    );
    let plist = eval_printed(
        ctx,
        &format!(
            "(plist-get (plist-get (neomacs-parallel-stats) :entry-refusals) {})",
            reason.keyword_name()
        ),
    );
    assert_eq!(
        plist,
        (before.entry_refusals[reason as usize] + 1).to_string(),
        "{reason:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
}

/// The admitted thunk the owner-path refusal rows run: `(lambda ()
/// (p4-ref-count 1000))` as byte-code.
const ADMITTED_REF_THUNK: &str = "(p4-thunk 'p4-ref-count 1000)";

/// After an owner-path refusal row disarms its hook, the same body runs on
/// the serial VM again.
fn assert_disarmed_thunk_runs_on_the_serial_vm(ctx: &mut Context) {
    let before = super::owner_local::serial_owner_runs_for_test();
    assert_eq!(
        eval_printed(ctx, "(p4-run 'p4-ref-count 1000)"),
        "(124716 t)"
    );
    assert_eq!(super::owner_local::serial_owner_runs_for_test() - before, 1);
}

/// PVM step 4: an interpreted thread function is not byte-code, so the entry
/// admission refuses it and it runs whole under the owner's ticket.
#[test]
fn owner_entry_refusal_not_byte_code_runs_whole_under_the_ticket() {
    let mut ctx = with_prelude();
    assert_owner_runs_whole_under_its_ticket(
        &mut ctx,
        "(lambda () (p4-ref-count 1000))",
        OwnerEntryRefusal::NotByteCode,
    );
    ctx.green_teardown();
}

/// PVM step 4: a byte-code thread function with a `&rest` parameter
/// (arglist 128: no required, no optional, `&rest`) is a frame the
/// iterative admission refuses, so it runs whole under the owner's ticket.
/// `(lambda (&rest _) (p4-ref-count 1000))`, hand-assembled.
#[test]
fn owner_entry_refusal_frame_not_admitted_runs_whole_under_the_ticket() {
    let mut ctx = with_prelude();
    assert_owner_runs_whole_under_its_ticket(
        &mut ctx,
        "(p4-bc 128 '(192 193 33 135) [p4-ref-count 1000] 3)",
        OwnerEntryRefusal::FrameNotAdmitted,
    );
    ctx.green_teardown();
}

/// PVM step 4: a byte-code thread function that runs the `current-buffer`
/// opcode (`Bcurrent_buffer`, 112) is outside the owner-local set, so it runs
/// whole under the owner's ticket. `(lambda () (prog1 (p4-ref-count 1000)
/// (current-buffer)))`, hand-assembled.
#[test]
fn owner_entry_refusal_outside_owner_local_set_runs_whole_under_the_ticket() {
    let mut ctx = with_prelude();
    assert_owner_runs_whole_under_its_ticket(
        &mut ctx,
        "(p4-bc 0 '(192 193 33 112 136 135) [p4-ref-count 1000] 2)",
        OwnerEntryRefusal::OutsideOwnerLocalSet,
    );
    ctx.green_teardown();
}

/// PVM step 5a: a byte-code thread function whose other opcodes are all
/// owner-local but which `setq`s a special (`Bvarset`) is refused with
/// `:variable-op` (`:varset`), and runs whole under the owner's ticket.
/// `(lambda () (prog1 (p4-ref-count 1000) (setq p4-ref-fn p4-ref-fn)))`,
/// hand-assembled: Const0, Const1, Bcall1, Bvarref2, Bvarset2, Return.
#[test]
fn owner_entry_refusal_variable_op_runs_whole_under_the_ticket() {
    use super::driver_core::VarOpRefusal;
    let mut ctx = with_prelude();
    let before = ctx.parallel_turn_stats_snapshot().unwrap_or_default();
    assert_owner_runs_whole_under_its_ticket(
        &mut ctx,
        "(p4-bc 0 '(192 193 33 10 18 135) [p4-ref-count 1000 p4-ref-fn] 3)",
        OwnerEntryRefusal::VariableOp,
    );
    let function = ctx.eval_str("p4-ref-fn").expect("thread function");
    assert_eq!(
        super::owner_local::entry_var_op_refusal_for_test(&ctx, function),
        Some(VarOpRefusal::Set)
    );
    let after = ctx.parallel_turn_stats_snapshot().expect("an open era");
    let varset = super::driver_core::VarBodyOp::VarSet as usize;
    assert_eq!(
        after.var_body_refusals[varset] - before.var_body_refusals[varset],
        1
    );
    ctx.green_teardown();
}

/// PVM step 4: an admitted owner whose section cannot be entered (its detach
/// found no collect-root epoch, the real `MissingEpoch` refusal and its
/// recovery, forced by the test hook) runs whole under its ticket.
#[test]
fn owner_entry_refusal_section_refused_runs_whole_under_the_ticket() {
    let mut ctx = with_prelude();
    let armed = super::owner_local::ForceSectionRefusedForTest::arm();
    assert_owner_runs_whole_under_its_ticket(
        &mut ctx,
        ADMITTED_REF_THUNK,
        OwnerEntryRefusal::SectionRefused,
    );
    drop(armed);
    assert_disarmed_thunk_runs_on_the_serial_vm(&mut ctx);
    ctx.green_teardown();
}

/// PVM step 4: an admitted body that does not execute verified ops (a proof
/// or cache mismatch, forced by the test hook) is refused before the owner
/// leaves its ticket and runs whole under it.
#[test]
fn an_admitted_owner_with_a_proof_mismatch_runs_whole_under_its_ticket() {
    let mut ctx = with_prelude();
    let armed = super::owner_local::ForceProofMismatchForTest::arm();
    assert_owner_runs_whole_under_its_ticket(
        &mut ctx,
        ADMITTED_REF_THUNK,
        OwnerEntryRefusal::ProofMismatch,
    );
    drop(armed);
    assert_disarmed_thunk_runs_on_the_serial_vm(&mut ctx);
    ctx.green_teardown();
}

/// A `debugger` that logs its arguments in `p4-dbg-log` and, called on exit,
/// returns `(exited . VAL)`, so the row sees GNU's `val = call_debugger
/// (list2 (Qexit, val))` (`src/eval.c:3214-3215`) replace the value.
const LOGGING_DEBUGGER: &str = "(progn (defvar p4-dbg-log nil) (setq p4-dbg-log nil)
         (setq debugger (lambda (&rest args)
                          (setq p4-dbg-log (cons args p4-dbg-log))
                          (if (eq (car args) 'exit) (cons 'exited (car (cdr args))))))
         t)";

/// The debug rows' thread function, `(lambda () (1+ (p4-ref-count 1000)))`
/// as admitted byte-code. The `1+` after the call tells the thread
/// function's own frame from its callee's: flagged on the thread function,
/// the exit debugger sees `(exit 124717)`; flagged on `p4-ref-count`, it
/// would see `(exit 124716)` and `1+` would then signal on its cons.
const DEBUG_ROW_THUNK: &str = "(p4-bc 0 '(192 193 33 84 135) [p4-ref-count 1000] 2)";

/// Run `p4-ref-fn` on a parallel owner and report the join value, the last
/// error, the runs, the parallel hint, the debugger's calls in order and
/// `debug-on-next-call` afterwards.
const DEBUG_ROW_RUN: &str = "(let ((th (neomacs-make-parallel-thread p4-ref-fn \"p4-dbg\")))
     (list (thread-join th) (thread-last-error t) p4-ref-runs (neomacs-thread-parallel-p th)
           (reverse p4-dbg-log) debug-on-next-call))";

/// LOW-1: GNU's `Ffuncall` records the thread function's frame, then, with
/// `debug-on-next-call` armed, runs `do_debug_on_call (Qlambda, count)`
/// (`src/eval.c:3204-3209`): it disarms the flag, flags the frame for the
/// exit debugger and calls `debugger` with `(lambda)` (`src/eval.c:336-341`;
/// `call_debugger`'s `apply1 (Vdebugger, arg)`, `src/eval.c:321`). On return
/// the flagged frame calls `debugger` with `(exit VAL)` and returns what the
/// debugger returned (`src/eval.c:3214-3215`). An owner whose entry sees the
/// flag armed runs its body whole under its ticket, so the funcall path does
/// all of that, once, for the thread function's own frame.
///
/// The arm comes from Rust, under the owner's entry ticket, just before the
/// owner reads it (`ArmDebugOnNextCallAtEntryForTest`): arming it from Lisp
/// on Main would be consumed by Main's own next call.
#[test]
fn owner_entry_refusal_debug_on_next_call_enters_the_debugger_for_the_thread_function() {
    let mut ctx = with_prelude();
    assert_eq!(eval_printed(&mut ctx, REF_COUNT_PRELUDE), "t");
    assert_eq!(eval_printed(&mut ctx, LOGGING_DEBUGGER), "t");
    let function = ctx
        .eval_str(&format!("(setq p4-ref-fn {DEBUG_ROW_THUNK})"))
        .expect("thread function");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(&ctx, function),
        None,
        "the entry admission takes the thunk"
    );
    ctx.ensure_live_parallel_era().unwrap();
    let before = ctx.parallel_turn_stats_snapshot().expect("an open era");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let armed = super::owner_local::ArmDebugOnNextCallAtEntryForTest::arm();
    let out = eval_printed(&mut ctx, DEBUG_ROW_RUN);
    assert!(armed.consumed(), "the owner's entry consumed the arm");
    drop(armed);
    assert_eq!(
        out, "((exited . 124717) nil 1 t ((lambda) (exit 124717)) nil)",
        "one entry debugger call with `(lambda)`, one exit call with `(exit VAL)` \
         whose value is the thread's, and the flag disarmed"
    );
    assert_eq!(
        ctx.debug_on_next_call_cell().map(|cell| cell.get()),
        Some(false),
        "the DEFVAR_BOOL cell is disarmed"
    );
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test(),
        runs_before,
        "the body ran under the ticket, not on the serial VM"
    );
    let after = ctx.parallel_turn_stats_snapshot().expect("an open era");
    for reason in OwnerEntryRefusal::ALL {
        assert_eq!(
            after.entry_refusals[reason as usize] - before.entry_refusals[reason as usize],
            u64::from(reason == OwnerEntryRefusal::DebugOnNextCall),
            "entry refusals by {reason:?}"
        );
    }
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(plist-get (plist-get (neomacs-parallel-stats) :entry-refusals) :debug-on-next-call)"
        ),
        (before.entry_refusals[OwnerEntryRefusal::DebugOnNextCall as usize] + 1).to_string()
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// LOW-1 control: the same form with `debug-on-next-call` unarmed calls no
/// debugger and runs on the serial VM's owner mode.
#[test]
fn owner_entry_debug_on_next_call_unarmed_runs_on_the_serial_vm() {
    let mut ctx = with_prelude();
    assert_eq!(eval_printed(&mut ctx, REF_COUNT_PRELUDE), "t");
    assert_eq!(eval_printed(&mut ctx, LOGGING_DEBUGGER), "t");
    ctx.eval_str(&format!("(setq p4-ref-fn {DEBUG_ROW_THUNK})"))
        .expect("thread function");
    ctx.ensure_live_parallel_era().unwrap();
    let before = ctx.parallel_turn_stats_snapshot().expect("an open era");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(&mut ctx, DEBUG_ROW_RUN);
    assert_eq!(out, "(124717 nil 1 t nil nil)");
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test() - runs_before,
        1,
        "the serial VM ran the owner"
    );
    let after = ctx.parallel_turn_stats_snapshot().expect("an open era");
    assert_eq!(
        after.entry_refusals, before.entry_refusals,
        "no entry refusal"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// LOW-1 with a Lisp stimulus and no hook: the one interleaving in which a
/// new thread's own `Ffuncall` is the first call to see `debug-on-next-call`.
/// Main waits on a condition variable (not runnable); thread A creates the
/// owner B, arms the flag with a `setq` and returns, with no call after it;
/// B, the only thread left to run, enters its thread function. B's function
/// (`dnc-target`: `(mutex-lock M) (set 'dnc-done t) (condition-notify CV)
/// (mutex-unlock M) 124716`, hand-assembled with GNU's opcodes, the mutex
/// and the condition variable in its constants: `varref`/`varset` are
/// outside the owner-local set, and this row needs an admitted body)
/// notifies Main.
///
/// GNU 31.1 (the pinned oracle, `scripts/ci/check-gnu-oracle.sh` profile
/// `linux-gtk3`), the same interleaving with `make-thread` for B and
/// `byte-compile`d functions (B's body reads the globals and `setq`s
/// `dnc-done`), `-Q --batch`, five runs: `(t (exited . 124716) ((lambda)
/// (exit 124716)) nil t)`. There is no oracle-test row: GNU has no
/// `neomacs-make-parallel-thread`, and with `make-thread` Neomacs runs B as a
/// Baton thread, not on the owner path this row is about.
#[test]
fn owner_entry_refusal_debug_on_next_call_armed_by_an_exiting_creator_matches_gnu() {
    let mut ctx = with_prelude();
    assert_eq!(eval_printed(&mut ctx, LOGGING_DEBUGGER), "t");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (defvar dnc-m (make-mutex)) (defvar dnc-cv (make-condition-variable dnc-m))
               (defvar dnc-done nil) (defvar dnc-b nil) (defvar dnc-a nil)
               (fset 'dnc-target
                     (p4-bc 0 '(192 193 33 136 194 195 196 34 136 197 198 33 136 199 193 33 136 200 135)
                            (vector 'mutex-lock dnc-m 'set 'dnc-done t 'condition-notify dnc-cv
                                    'mutex-unlock 124716)
                            3))
               t)"
        ),
        "t"
    );
    let target = ctx
        .eval_str("(symbol-function 'dnc-target)")
        .expect("dnc-target");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(&ctx, target),
        None,
        "the entry admission takes dnc-target"
    );
    ctx.ensure_live_parallel_era().unwrap();
    let before = ctx.parallel_turn_stats_snapshot().expect("an open era");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (mutex-lock dnc-m)
           (setq dnc-a (make-thread
                        (lambda ()
                          (setq dnc-b (neomacs-make-parallel-thread (symbol-function 'dnc-target) \"dnc-b\"))
                          (setq debug-on-next-call t))
                        \"dnc-a\"))
           (condition-wait dnc-cv)
           (mutex-unlock dnc-m)
           (list dnc-done (thread-join dnc-b) (reverse p4-dbg-log) debug-on-next-call
                 (thread-join dnc-a) (neomacs-thread-parallel-p dnc-b)))",
    );
    assert_eq!(
        out, "(t (exited . 124716) ((lambda) (exit 124716)) nil t t)",
        "GNU's answer, from a parallel owner B"
    );
    assert_eq!(
        super::owner_local::serial_owner_runs_for_test(),
        runs_before,
        "B ran under its ticket, not on the serial VM"
    );
    let after = ctx.parallel_turn_stats_snapshot().expect("an open era");
    assert_eq!(
        after.entry_refusals[OwnerEntryRefusal::DebugOnNextCall as usize]
            - before.entry_refusals[OwnerEntryRefusal::DebugOnNextCall as usize],
        1,
        "B's entry saw the flag armed"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Defines `p4-s2a-loop`, `p4-s2a-ident` (admitted) and `p4-s2a-carf`
/// (runs the World `length` opcode `71` — refused in owner mode; under
/// Phase 2 P1 A3, `car` is now owner-admitted with atomic cons loads).
/// `p4-s2a-loop` is `p4-loop-floatp`'s bytes with the callee constant
/// replaced: `(lambda (n x) (let ((acc 0) (i 0)) (while (< i n) (if
/// (CALLEE x) (setq acc (1+ acc))) (setq i (1+ i))) acc))`, one `Call(1)`
/// of CALLEE per iteration.
const S2A_PRELUDE: &str = r#"(progn
  (fset 'p4-s2a-ident (p4-bc 257 '(137 135) [] 2))
  (fset 'p4-s2a-carf (p4-bc 257 '(137 71 135) [] 2))
  (fset 'p4-s2a-mk (lambda (callee)
     (p4-bc 514 '(192 137 137 4 87 131 22 0 193 3 33 131 18 0 1 84 178 2 84 130 2 0 1 135) (vector 0 callee) 6)))
  (fset 'p4-s2a-loop (p4-s2a-mk 'p4-s2a-ident))
  (fset 'p4-s2a-car-loop (p4-s2a-mk 'p4-s2a-carf))
  t)"#;

fn with_s2a_prelude() -> Context {
    let mut ctx = with_prelude();
    assert_eq!(eval_printed(&mut ctx, S2A_PRELUDE), "t");
    ctx
}

fn count_escapes(escapes: &[CallEscape], which: CallEscape) -> usize {
    escapes.iter().filter(|e| **e == which).count()
}

/// INTERPRETER step (2) S2a: an owner classifies an admitted callee from
/// the memo in its shared `LazyGnuCode`, not by scanning its instructions
/// on every call. 5000 calls of `p4-s2a-ident` from an owner scan two
/// callees once each (the thunk's callee `p4-s2a-loop` and `p4-s2a-ident`,
/// each warmed by one cold-admission ticket), plus the fresh thunk itself at
/// its entry (policy generation 5: entry and callee share one rule and
/// memo); without the memo the scan runs on every call (>= 5000).
///
/// Then the admission policy generation is bumped (as a commit that widens
/// or narrows the owner-local set would): the memos read as unknown, each
/// callee takes the cold-admission ticket again and is re-scanned once under
/// the new generation (lead #19000 condition 1). A memo that ignored the
/// generation would keep the old answer: no second ColdAdmission.
#[test]
fn s2a_owner_admission_is_memoized_per_callee_and_per_policy_generation() {
    use super::super::parallel_exec::owner_ports::{
        bump_owner_admission_policy_for_test, callee_admission_scans_for_test,
    };
    let mut ctx = with_s2a_prelude();
    // Warm the iterative cells on Main (not the owner memo: Main never
    // writes it), so the only cold escapes are the owner memo's.
    assert_eq!(eval_printed(&mut ctx, "(p4-s2a-loop 3 1)"), "3");
    let _ = super::owner_local::take_call_escapes_for_test();

    for round in 0..2 {
        let before = callee_admission_scans_for_test();
        let out = eval_printed(&mut ctx, "(p4-run 'p4-s2a-loop 5000 1)");
        assert_eq!(out, "(5000 t)", "round {round}");
        let scans = callee_admission_scans_for_test() - before;
        // The thunk `p4-run` makes is a fresh function, classified once at its
        // entry (the same rule and memo, `owner_ports::admission_at_stop`).
        assert_eq!(
            scans, 3,
            "round {round}: one scan per function, not per call"
        );
        let escapes = super::owner_local::take_call_escapes_for_test();
        assert_eq!(
            escapes,
            [CallEscape::ColdAdmission, CallEscape::ColdAdmission],
            "round {round}: each callee warms once under a ticket"
        );
        // The memo of this generation is now warm: a second run scans only
        // its fresh thunk.
        let before = callee_admission_scans_for_test();
        assert_eq!(
            eval_printed(&mut ctx, "(p4-run 'p4-s2a-loop 5000 1)"),
            "(5000 t)"
        );
        assert_eq!(
            callee_admission_scans_for_test() - before,
            1,
            "round {round}"
        );
        assert_eq!(
            super::owner_local::take_call_escapes_for_test(),
            Vec::<CallEscape>::new()
        );
        bump_owner_admission_policy_for_test();
    }
    ctx.green_teardown();
}

/// S2a: a refused callee stays refused after its memo exists. `p4-s2a-carf`
/// runs the World `length` opcode (refused in owner mode): its first call
/// warms the memo (false) under one cold-admission ticket, and every call,
/// that one included, then runs as the serial call under a ticket
/// (`Ineligible`), never as an iterative owner frame. A memo that answered
/// `true` would install it: no `Ineligible` escapes.
#[test]
fn s2a_refused_callee_stays_on_the_ticket_path_after_its_memo_is_written() {
    let mut ctx = with_s2a_prelude();
    assert_eq!(eval_printed(&mut ctx, "(p4-s2a-car-loop 3 '(1))"), "3");
    let _ = super::owner_local::take_call_escapes_for_test();
    let out = eval_printed(&mut ctx, "(p4-run 'p4-s2a-car-loop 200 '(1))");
    assert_eq!(out, "(200 t)");
    let escapes = super::owner_local::take_call_escapes_for_test();
    // The loop's own memo and the refused callee's: one warm each.
    assert_eq!(
        count_escapes(&escapes, CallEscape::ColdAdmission),
        2,
        "{escapes:?}"
    );
    assert_eq!(
        count_escapes(&escapes, CallEscape::Ineligible),
        200,
        "{escapes:?}"
    );
    assert_eq!(escapes.len(), 202, "{escapes:?}");
    ctx.green_teardown();
}

/// S2a publication (lead #19000 condition 2): the memo is written under one
/// owner's ticket and read by other owners between their tickets.
///
/// The read that needs the memo's `Release`/`Acquire` is a LATE reader: an
/// owner that peeks a memo another owner already warmed and has taken no
/// ticket since. A reader that finds the memo cold requests a ticket at once,
/// and the request/grant synchronizes it before the warming owner's write,
/// so racing first calls alone order every pair (an earlier version of this
/// row passed under ThreadSanitizer with a plain memo for that reason).
///
/// So the owners leave a common gate (`p4-s2a-go`, redefined by Main) and
/// then wait `i * 2000000` iterations before calling `p4-s2a-race`: owner 0
/// finds its callees cold and warms them under a ticket; owners 1-3 read the
/// warmed memos without a ticket in between. With a plain load and store
/// ThreadSanitizer (scripts/ci/run-tsan-parallel-rows.sh, this module is in
/// its default filter) reports owner 0's write against those reads.
///
/// Gate i is `(lambda () (while (not (p4-s2a-go))) (let ((k 0)) (while (< k
/// D_i) (setq k (1+ k)))) (p4-s2a-race 20000 1))`.
#[test]
fn s2a_owners_racing_the_first_call_of_a_cold_callee_agree() {
    let mut ctx = with_s2a_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (fset 'p4-s2a-no (p4-bc 0 '(192 135) [nil] 1))
           (fset 'p4-s2a-yes (p4-bc 0 '(192 135) [t] 1))
           (fset 'p4-s2a-go (symbol-function 'p4-s2a-no))
           (fset 'p4-s2a-ident2 (p4-bc 257 '(137 135) [] 2))
           (fset 'p4-s2a-race (p4-s2a-mk 'p4-s2a-ident2))
           (let* ((gate (lambda (delay)
                          (p4-bc 0 '(192 32 131 0 0 193 137 194 87 131 16 0 84 130 6 0 136 195 196 197 34 135)
                                 (vector 'p4-s2a-go 0 delay 'p4-s2a-race 20000 1) 4)))
                  (ths (mapcar (lambda (i) (neomacs-make-parallel-thread (funcall gate (* i 2000000)) \"s2a-race\"))
                               '(0 1 2 3))))
             (sleep-for 0.05)
             (fset 'p4-s2a-go (symbol-function 'p4-s2a-yes))
             (list (mapcar #'thread-join ths) (mapcar #'neomacs-thread-parallel-p ths))))",
    );
    assert_eq!(out, "((20000 20000 20000 20000) (t t t t))");
    let escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        escapes.iter().all(|e| *e == CallEscape::ColdAdmission),
        "only cold warms escape: {escapes:?}"
    );
    ctx.green_teardown();
}

/// S2a publication at the cell (lead #19000 condition 2), independent of
/// the owner protocol: one thread publishes a memo while another spins
/// peeking it, with no other synchronization between them. The Acquire load
/// pairs with the Release store; with a plain load and store this is a data
/// race that ThreadSanitizer reports whatever the schedule. The protocol row
/// above (`s2a_owners_racing_the_first_call_of_a_cold_callee_agree`) cannot
/// show that RED on its own: in nine TSan runs over three schedules a plain
/// memo was never reported there, because something in the ticket/poll
/// protocol orders those accesses (which edge was not identified). The memo
/// must not lean on that incidental ordering, so this row pins the cell's
/// own contract.
#[test]
fn s2a_owner_admission_memo_publishes_across_threads() {
    use crate::emacs_core::eval::parallel_exec::owner_ports::{MemoAnswer, OwnerAdmissionKey};
    use neovm_value::tagged::bytecode::chunk::LazyGnuCode;
    let cell = std::sync::Arc::new(LazyGnuCode::new());
    let refused = OwnerAdmissionKey::at(1)
        .word(MemoAnswer::Refused)
        .expect("a refusal fits a memo word");
    let reader = {
        let cell = std::sync::Arc::clone(&cell);
        std::thread::spawn(move || {
            while cell.owner_admission_word() == 0 {
                std::hint::spin_loop();
            }
            cell.owner_admission_word()
        })
    };
    // SAFETY: a refusal is always a sound answer; no code runs from this
    // empty cell.
    unsafe { cell.publish_owner_admission_word(refused) };
    assert_eq!(reader.join().expect("reader"), refused);
}

/// Callees for the S2b rows (each 0- or 1-argument, hand-assembled as the
/// prelude's are):
/// - `p4-s2b-nil` / `p4-s2b-t` / `p4-s2b-one` / `p4-s2b-ten`: `(lambda () K)`.
/// - `p4-s2b-spin`: `(lambda () (let ((i 0)) (while (and (not (p4-s2b-f))
///   (< i 20000000)) (setq i (1+ i))) i))`, one `Call(0)` per iteration.
/// - `p4-s2b-redef`: `(lambda () (+ (p4-s2b-g) (progn (fset 'p4-s2b-g
///   p4-s2b-ten-fn) (p4-s2b-g))))`: the owner redefines its own callee
///   between two calls (the `fset` is a World subr: a ticket).
/// - `p4-s2b-h`: `(lambda (x) (length x))` (World `length`: never
///   owner-admitted, but iterative-enterable on Main; under Phase 2 P1 A3,
///   `car` is now owner-admitted). `p4-s2b-w`: `(lambda (x) (p4-s2b-h x)
///   (length x))`, also refused, so it runs as the serial call under a ticket
///   and calls `p4-s2b-h` from a nested Main-mode run on the owner's `Vm`.
///   `p4-s2b-body`: `(lambda (x) (p4-s2b-w x) (p4-s2b-h x))`, admitted.
const S2B_PRELUDE: &str = r#"(progn
  (fset 'p4-s2b-nil (p4-bc 0 '(192 135) [nil] 1))
  (fset 'p4-s2b-t (p4-bc 0 '(192 135) [t] 1))
  (fset 'p4-s2b-one (p4-bc 0 '(192 135) [1] 1))
  (fset 'p4-s2b-ten (p4-bc 0 '(192 135) [10] 1))
  (fset 'p4-s2b-spin (p4-bc 0 '(192 193 32 132 16 0 137 194 87 131 16 0 84 130 1 0 135) [0 p4-s2b-f 20000000] 3))
  (fset 'p4-s2b-redef (p4-bc 0 '(192 32 193 192 194 34 136 192 32 92 135) (vector 'p4-s2b-g 'fset (symbol-function 'p4-s2b-ten)) 4))
  (fset 'p4-s2b-h (p4-bc 257 '(137 71 135) [] 2))
  (fset 'p4-s2b-w (p4-bc 257 '(192 1 33 136 137 71 135) [p4-s2b-h] 3))
  (fset 'p4-s2b-body (p4-bc 257 '(192 1 33 136 193 1 33 135) [p4-s2b-w p4-s2b-h] 3))
  t)"#;

fn with_s2b_prelude() -> Context {
    let mut ctx = with_s2a_prelude();
    assert_eq!(eval_printed(&mut ctx, S2B_PRELUDE), "t");
    ctx
}

/// INTERPRETER step (2) S2b: an owner's repeated `Call` of the same
/// designator is answered by the owner call cache, not re-resolved (function
/// cell, admission peek, catalog lookup). 5000 calls of an admitted
/// byte-code callee and 5000 calls of `floatp` (a Direct primitive arm)
/// resolve a handful of times between them (the thunk's call of the loop
/// and the first call of each callee, plus the re-classification after a
/// cold-admission warm); without the cache every call resolves (>= 10000).
#[test]
fn s2b_owner_call_cache_answers_repeated_calls() {
    use crate::emacs_core::bytecode::vm::owner_uncached_resolutions_for_test;
    let mut ctx = with_s2b_prelude();
    let before = owner_uncached_resolutions_for_test();
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-s2a-loop 5000 1) (p4-run 'p4-loop-floatp 5000 1.0))",
    );
    assert_eq!(out, "((5000 t) (5000 t))");
    let resolutions = owner_uncached_resolutions_for_test() - before;
    assert!(
        resolutions <= 16,
        "{resolutions} uncached owner resolutions for 10000 calls"
    );
    ctx.green_teardown();
}

/// S2b invalidation by the function clock: the owner calls `p4-s2b-g`
/// (returns 1), redefines it under a ticket to return 10, and calls it
/// again. The second call must run the new definition: `(+ 1 10)` = 11. A
/// cache keyed without the clock answers the first plan again: 2.
#[test]
fn s2b_owner_call_cache_sees_the_owners_own_redefinition() {
    let mut ctx = with_s2b_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn (fset 'p4-s2b-g (symbol-function 'p4-s2b-one))
                (list (p4-run 'p4-s2b-redef) (p4-s2b-g)))",
    );
    assert_eq!(out, "((11 t) 10)");
    ctx.green_teardown();
}

/// S2b invalidation by the CANONICAL clock: Main redefines `p4-s2b-f` while
/// an owner spins calling it, taking no ticket in its loop. The owner's own
/// admission header is refreshed only when it resumes from a ticket, so a
/// cache keyed on that copy keeps answering the old plan and the spin runs
/// to its bound (20000000). Keyed on the canonical clock, which the
/// redefinition moves with `Release` after storing the cell, the owner sees
/// `p4-s2b-t` and leaves the loop well before the bound.
#[test]
fn s2b_owner_call_cache_sees_a_redefinition_made_by_main() {
    let mut ctx = with_s2b_prelude();
    let out = eval_printed(
        &mut ctx,
        "(progn
           (fset 'p4-s2b-f (symbol-function 'p4-s2b-nil))
           (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-s2b-spin) \"s2b-redef\")))
             (sleep-for 0.05)
             (fset 'p4-s2b-f (symbol-function 'p4-s2b-t))
             (let ((i (thread-join th)))
               (list (< i 20000000) (neomacs-thread-parallel-p th)))))",
    );
    assert_eq!(out, "(t t)");
    ctx.green_teardown();
}

/// S2b, the plan's clock (lead #19379 review F1): a `Primitive` plan is
/// recorded under the clock the RESOLUTION loaded before it read the cell, and
/// never under a clock loaded later. Here a test hook redefines `p4-s2b-op`
/// from `+` to `-` exactly between the resolution's cell read and the
/// primitive arm, as another holder's `fset` can land there. The call in
/// flight still runs `+` (it was resolved before the write). Every later
/// call must see the new clock and run `-`: (0+1) + sum (i-1) for i in
/// 1..1000 = 498502. An arm that reloads the clock records `+` under the
/// NEW clock and keeps hitting it: sum (i+1) = 500500.
///
/// The loop is `p4-loop-logand`'s bytes with constants `[0 p4-s2b-op 1]`:
/// `(lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc
/// (p4-s2b-op i 1))) (setq i (1+ i))) acc))`.
#[test]
fn s2b_owner_primitive_plan_is_recorded_under_the_resolution_clock() {
    let mut ctx = with_s2b_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-s2b-op (symbol-function '+))
                    (fset 'p4-s2b-minus (symbol-function '-))
                    (fset 'p4-s2b-oploop (p4-bc 257 '(192 137 137 3 87 131 20 0 1 193 2 194 34 92 178 2 84 130 2 0 1 135) [0 p4-s2b-op 1] 7))
                    t)"
        ),
        "t"
    );
    crate::emacs_core::bytecode::vm::arm_owner_redefine_for_test(
        neovm_value::intern::intern("p4-s2b-op"),
        neovm_value::intern::intern("p4-s2b-minus"),
    );
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-s2b-oploop 1000) (p4-s2b-op 5 1))",
    );
    assert_eq!(out, "((498502 t) 4)");
    ctx.green_teardown();
}

/// S2b mode separation (lead #19000 condition 3, plan R4): Main's
/// `recent_interpreter_call` slot proves a callee iterative-enterable, not
/// owner-admissible. The owner calls the refused `p4-s2b-w`, which runs as
/// the serial call under a ticket on the owner's own `Vm`; its nested
/// Main-mode run calls `p4-s2b-h` (which runs the World `length` opcode).
/// The owner then calls `p4-s2b-h` itself: it must take the ticket path
/// (`Ineligible`) like `p4-s2b-w`, never run as an owner frame. An owner
/// that consulted Main's slot would install it: one `Ineligible` instead of
/// two.
#[test]
fn s2b_owner_call_cache_is_not_mains_slot() {
    let mut ctx = with_s2b_prelude();
    assert_eq!(eval_printed(&mut ctx, "(p4-s2b-body '(1 2 3 4 5))"), "5");
    let _ = super::owner_local::take_call_escapes_for_test();
    let out = eval_printed(&mut ctx, "(p4-run 'p4-s2b-body '(1 2 3 4 5))");
    assert_eq!(out, "(5 t)");
    let escapes = super::owner_local::take_call_escapes_for_test();
    assert_eq!(
        count_escapes(&escapes, CallEscape::Ineligible),
        2,
        "both refused callees take the ticket path: {escapes:?}"
    );
    ctx.green_teardown();
}

/// Owner-local dispatches of one owner run of `(BODY n)`, read from the
/// era's turn counters around it.
fn s2c_dispatches(ctx: &mut Context, body: &str, n: u64) -> u64 {
    let before = ctx
        .parallel_turn_stats_snapshot()
        .map_or(0, |stats| stats.owner_local_dispatches);
    let out = eval_printed(ctx, &format!("(p4-run '{body} {n})"));
    assert!(out.ends_with(" t)"), "{body} {n}: {out}");
    ctx.parallel_turn_stats_snapshot()
        .expect("an open era has counters")
        .owner_local_dispatches
        - before
}

/// INTERPRETER step (2) S2c: the owner dispatch counter is a driver local
/// added to the Vm's count at every exit of the driver, and the count stays
/// exact (lead #18037 T8: count or do not report). One owner run of a loop
/// of n iterations dispatches `a + b*n` turn-free opcodes, b being the loop
/// body's non-escaping opcode count: 12 for `p4-loop-rem`, 12 for
/// `p4-loop-expt` (13 opcodes per iteration minus the 1 escaping `expt` call,
/// as the deleted VmExec counted it). The rows check the slope between
/// n = 1000, 2000 and 3000 for both `owner_local_dispatches` and `escapes`.
#[test]
fn s2c_owner_dispatch_count_is_exact_across_exits_and_tickets() {
    let mut ctx = with_prelude();
    for (body, turn_free_per_iter, escapes_per_iter) in
        [("p4-loop-rem", 12, 0), ("p4-loop-expt", 12, 1)]
    {
        // Warm the owner memos: the cold first call's escape is not part of
        // the measured runs.
        let _ = s2c_dispatches(&mut ctx, body, 10);
        let before1 = ctx.parallel_turn_stats_snapshot().unwrap();
        let d1 = s2c_dispatches(&mut ctx, body, 1000);
        let e1 = ctx.parallel_turn_stats_snapshot().unwrap().escapes - before1.escapes;
        let before2 = ctx.parallel_turn_stats_snapshot().unwrap();
        let d2 = s2c_dispatches(&mut ctx, body, 2000);
        let e2 = ctx.parallel_turn_stats_snapshot().unwrap().escapes - before2.escapes;
        let before3 = ctx.parallel_turn_stats_snapshot().unwrap();
        let d3 = s2c_dispatches(&mut ctx, body, 3000);
        let e3 = ctx.parallel_turn_stats_snapshot().unwrap().escapes - before3.escapes;
        assert_eq!(d2 - d1, 1000 * turn_free_per_iter, "{body}: {d1} {d2} {d3}");
        assert_eq!(d3 - d2, 1000 * turn_free_per_iter, "{body}: {d1} {d2} {d3}");
        assert_eq!(e2 - e1, 1000 * escapes_per_iter, "{body}: {e1} {e2} {e3}");
        assert_eq!(e3 - e2, 1000 * escapes_per_iter, "{body}: {e1} {e2} {e3}");
    }
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// INTERPRETER step (2) S2d: `IntKernel` keeps up to eight fixnum operands
/// on the stack and spills a longer call to the heap. The p4s2_2b
/// differential calls every kernel with at most three operands, so this row
/// covers the spill: every variadic kernel with 9 and 10 operands (and an
/// overflowing `+`/`*`, which leaves the kernel for the builtin under a
/// ticket) on an owner, against the same call on Main. The thunk is
/// `(lambda () (FN A1 .. An))` with GNU's `Call` + operand byte (opcode 38),
/// since `p4-thunk`'s one-byte `Call(n)` stops at five operands.
#[test]
fn s2d_kernel_calls_with_more_than_eight_operands_match_main_on_an_owner() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let ((bad nil) (count 0)
               (fns '(+ - * max min logand logior logxor < > <= >= =))
               (all-args (list '(1 2 3 4 5 6 7 8 9) '(10 9 8 7 6 5 4 3 2 1) '(3 3 3 3 3 3 3 3 3 3)
                               (list most-positive-fixnum 1 1 1 1 1 1 1 1)
                               (list most-positive-fixnum 2 1 1 1 1 1 1 1))))
           (while fns
             (let ((fn (car fns)) (argsets all-args))
               (while argsets
                 (let* ((args (car argsets))
                        (n (length args))
                        (bytes (let ((k n) (acc (list 38 n 135)))
                                 (while (>= k 0) (setq acc (cons (+ 192 k) acc) k (1- k)))
                                 acc))
                        (thunk (p4-bc 0 bytes (vconcat (cons fn args)) (+ n 2)))
                        (on-main (condition-case e (apply fn args) (error (list 'err e))))
                        (th (neomacs-make-parallel-thread thunk \"s2d\"))
                        (joined (condition-case e (thread-join th) (error (list 'err e)))))
                   (setq count (1+ count))
                   (or (equal on-main joined)
                       (setq bad (cons (list fn args on-main joined) bad))))
                 (setq argsets (cdr argsets))))
             (setq fns (cdr fns)))
           (list count bad))",
    );
    assert_eq!(out, "(65 nil)");
    // No owner-local call above escapes except the overflowing ones (the
    // builtin answers them under a ticket).
    let escapes = super::owner_local::take_call_escapes_for_test();
    assert!(
        escapes.len() <= 2 * 13,
        "only the two overflow argument sets may escape: {escapes:?}"
    );
    ctx.green_teardown();
}

/// Regression row: a parallel owner mid-loop inside a retired `nmjit` kernel
/// survives THREE distinct `(garbage-collect)` stops (each deferring
/// reclamation via pinned native anchor) and returns the exact result, after
/// which a post-exit stop reclaims the retired mapping.
#[cfg(feature = "jit")]
#[test]
fn nmjit_owner_mid_loop_survives_retire_and_three_stops() {
    let mut ctx = with_prelude();
    let _ = eval_printed(
        &mut ctx,
        r#"(progn
  (fset 'p4-g1-3s-sum (p4-bc 514 '(192 137 137 4 87 131 19 0 193 3 33 2 92 178 2 84 130 2 0 1 135) [0 p4-loop-rem] 6))
  (setq p4-g1-3s-started nil)
  (fset 'p4-g1-3s-mark (lambda () (setq p4-g1-3s-started t)))
  (fset 'p4-g1-3s-replaced (lambda (_m) 'replaced))
  (thread-join (neomacs-make-parallel-thread (lambda () 'era-open) "g1-3s-era")))"#,
    );
    let grace_before = ctx
        .live_era_grace_stats()
        .expect("live era grace stats before");
    let out = eval_printed(
        &mut ctx,
        r#"(let ((th (neomacs-make-parallel-thread
                       (p4-bc 0 '(192 193 194 34 136 195 32 136 196 197 33 135)
                              [p4-g1-3s-sum 1001 1 p4-g1-3s-mark p4-loop-rem 1073741824] 3)
                       "g1-three-stops")))
             (while (null p4-g1-3s-started) (sleep-for 0.001))
             (sleep-for 0.01)
             (fset 'p4-loop-rem (symbol-function 'p4-g1-3s-replaced))
             (make-list 4000 'churn1) (garbage-collect)
             (make-list 4000 'churn2) (garbage-collect)
             (make-list 4000 'churn3) (garbage-collect)
             (list (thread-join th) (neomacs-thread-parallel-p th)))"#,
    );
    assert_eq!(out, "(136902082560 t)");
    let grace_after_join = ctx
        .live_era_grace_stats()
        .expect("live era grace stats after join");
    assert!(
        grace_after_join.busy_deferrals >= grace_before.busy_deferrals + 3,
        "all three stops must defer reclamation while the owner runs retired nmjit code: before={grace_before:?} after_join={grace_after_join:?}"
    );
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    let grace_after_reclaim = ctx
        .live_era_grace_stats()
        .expect("live era grace stats after reclaim");
    assert!(
        grace_after_reclaim.nmjit_leaves_reclaimed > grace_before.nmjit_leaves_reclaimed,
        "retired nmjit leaf must be reclaimed after owner exits: before={grace_before:?} after_reclaim={grace_after_reclaim:?}"
    );
    let reg_stats = ctx
        .live_era_nmjit_registry()
        .expect("live nmjit registry")
        .stats()
        .expect("nmjit registry stats");
    assert_eq!(
        reg_stats.retired, 0,
        "no retired nmjit leaves may remain after post-exit GC: {reg_stats:?}"
    );
    ctx.green_teardown();
}

/// Structural `!OWNER` exclusion for Main-side `nmjit` OSR (`Slice 3.3b`):
/// a parallel owner running a single-call hot loop in `Vm::run_loop`
/// inside an open era MUST NEVER transfer into
/// `nmjit_osr_transfer` (`nmjit_osr_transfers` delta == 0) and computes the
/// exact result, whereas Main executing the same single-call loop transfers
/// (`nmjit_osr_transfers` delta >= 1).
#[cfg(feature = "jit")]
#[test]
fn nmjit_osr_excluded_on_parallel_owner() {
    let mut ctx = with_prelude();
    ctx.ensure_live_parallel_era().unwrap();

    let expected: i64 = (0..50_000i64).map(|i| i % 256).sum();
    let before_owner = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let owner_out = eval_printed(
        &mut ctx,
        "(let ((f (p4-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6)))
           (p4-run f 50000))",
    );
    let after_owner = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(owner_out, format!("({expected} t)"));
    assert_eq!(
        after_owner, before_owner,
        "OWNER=true parallel owner must NEVER enter Main-side nmjit_osr_transfer (before={before_owner}, after={after_owner})"
    );

    // Identical single-call hot loop on Main (`OWNER=false`) MUST transfer.
    let before_main = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let main_out = eval_printed(
        &mut ctx,
        "(let ((f (p4-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6)))
           (funcall f 50000))",
    );
    let after_main = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(main_out, expected.to_string());
    assert!(
        after_main >= before_main + 1,
        "Main single-call hot loop must transfer via nmjit OSR (before={before_main}, after={after_main})"
    );

    ctx.green_teardown();
}

/// A summing caller for the S3b rows: `(lambda (n x) (let ((acc 0) (i 0))
/// (while (< i n) (setq acc (+ acc (CALLEE x))) (setq i (1+ i))) acc))`, one
/// `Call(1)` of CALLEE per iteration whose every value the result checks.
/// The registry compiles a loop only after `hot_threshold()` (1000) calls, so
/// a row that wants a native call drives the callee past that.
fn s3b_sum_caller(ctx: &mut Context, name: &str, callee: &str) {
    let form = format!(
        "(progn (fset '{name} (p4-bc 514 '(192 137 137 4 87 131 19 0 193 3 33 2 92 178 2 84 130 2 0 1 135) [0 {callee}] 6)) t)"
    );
    assert_eq!(eval_printed(ctx, &form), "t");
}

/// INTERPRETER step (3) S3b: the serial owner enters a compiled `nmjit` loop
/// from its `Call` arm. An owner on the serial engine
/// calls `p4-loop-rem` 3000 times; past the hot threshold the era compiles it
/// (synchronously under `cfg(test)`) and later calls run natively. The sum is
/// Main's (3000 * 1225), and `nmjit_dispatches` counts the native calls. With
/// the probe removed the owner interprets every call and the count stays 0.
#[cfg(feature = "jit")]
#[test]
fn s3b_serial_owner_enters_a_compiled_loop_through_nmjit() {
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-s3b-sum", "p4-loop-rem");
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    // Only the owner runs in this window: Main's own native calls feed the
    // same era counter, so Main's reference sum is taken after the snapshot.
    let out = eval_printed(&mut ctx, "(p4-run 'p4-s3b-sum 3000 50)");
    assert!(
        super::owner_local::serial_owner_runs_for_test() > runs_before,
        "the owner ran on the serial engine"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(
        stats.nmjit_dispatches >= 1,
        "the serial owner entered the compiled loop: {stats:?}"
    );
    let main = eval_printed(&mut ctx, "(p4-s3b-sum 3000 50)");
    assert_eq!(main, "3675000");
    assert_eq!(out, format!("({main} t)"));
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// INTERPRETER step (3) S3b: an owner on the serial engine offers a hot
/// compiled callee to the runner, the native run cannot complete it, and the
/// call falls back to the interpreter with Main's value and effects. The
/// callee ends with a call whose side effect counts invocations: `(lambda (n)
/// (let ((i 0)) (while (< i n) (% i 7) (setq i (1+ i))) (p4-s3b-side) i))`
/// (the discarded `%` is the numeric work the registry requires before it
/// compiles a loop that calls, `bytecode_ssa_candidate_quick`). The registry
/// compiles it on the owner's probe (`active >= 1`), the native run returns
/// `None` (an owner's `on_call` is None, so the call deopts at its site, or
/// the body leaves in its prologue), and the counter reads exactly 3000.
///
/// What this row does NOT discriminate (step (3) review): whether the replay
/// from pc 0 could repeat an effect. It cannot, by construction: an owner only
/// offers owner-admitted bodies to the runner, an admitted body has no store
/// (a vector `aset` body is not admitted and runs under a ticket; tried
/// while writing this row), its only effects are calls, and a native call on
/// an owner deopts before it runs. The prologue `world_heap` guard
/// (`needs_world_heap`) is what makes that hold if a store-bearing body were
/// ever admitted.
#[cfg(feature = "jit")]
#[test]
fn s3b_owner_enters_a_compiled_callee_that_calls_out_and_falls_back() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq p4-s3b-count 0)
                    (fset 'p4-s3b-side (lambda () (setq p4-s3b-count (1+ p4-s3b-count))))
                    (fset 'p4-s3b-loop-side (p4-bc 257 '(192 137 2 87 131 15 0 137 193 166 136 84 130 1 0 194 32 136 135) [0 7 p4-s3b-side] 4))
                    t)"
        ),
        "t"
    );
    s3b_sum_caller(&mut ctx, "p4-s3b-sum-side", "p4-s3b-loop-side");
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p4-s3b-sum-side 3000 5) p4-s3b-count)",
    );
    assert_eq!(out, "((15000 t) 3000)");
    let registry = ctx.live_era_nmjit_registry().expect("the era runs nmjit");
    let stats = registry.stats().expect("registry stats");
    assert!(
        stats.active >= 1,
        "the registry compiled the callee, so the owner entered its prologue: {stats:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Step (3) review nit: a compiled loop that returns an unboxed float runs
/// natively in full on an owner, which cannot box the result between tickets,
/// so the runner drops it and the call is interpreted again. The runner
/// remembers such loops and skips their native run on later calls. The owner
/// calls `(lambda (n) (let ((acc 0.0) (i 0)) (while (< i n) (setq acc (+ acc
/// 1.5)) (setq i (1+ i))) acc))` 3000 times; it compiles once it is hot, the
/// first native run returns a float, and no later call runs it natively. The
/// sum is Main's.
#[cfg(feature = "jit")]
#[test]
fn s3b_owner_skips_a_float_returning_loop_after_its_first_native_run() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-s3b-floop (p4-bc 257 '(192 193 137 3 87 131 17 0 1 194 92 178 2 84 130 2 0 1 135) [0.0 0 1.5] 5)) t)"
        ),
        "t"
    );
    s3b_sum_caller(&mut ctx, "p4-s3b-fsum", "p4-s3b-floop");
    let before = super::owner_local::owner_native_f64_returns_for_test();
    let out = eval_printed(&mut ctx, "(p4-run 'p4-s3b-fsum 3000 50)");
    let f64_runs = super::owner_local::owner_native_f64_returns_for_test() - before;
    let main = eval_printed(&mut ctx, "(p4-s3b-fsum 3000 50)");
    assert_eq!(out, format!("({main} t)"));
    assert_eq!(
        f64_runs, 1,
        "only the first native run of the float-returning loop happened"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// The K at which an owner's `(p4-rec K)` first signals `excessive-lisp-nesting`
/// under `max-lisp-eval-depth` 120, with the values and the last errors around
/// it: `(K (thread-join) (car-safe (thread-last-error t)))` for K in 116..=122.
fn owner_depth_transition(ctx: &mut Context) -> String {
    eval_printed(
        ctx,
        "(let ((saved max-lisp-eval-depth) out)
           (setq max-lisp-eval-depth 120)
           (setq out
                 (mapcar (lambda (k)
                           (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-rec k) \"depth\")))
                             (list k (thread-join th) (car-safe (thread-last-error t)))))
                         '(116 117 118 119 120 121 122)))
           (setq max-lisp-eval-depth saved)
           out)",
    )
}

/// The serial owner charges its thread function's own frame against
/// `max-lisp-eval-depth`, as GNU's `run_thread` -> `Ffuncall` does. Before
/// the fix the serial owner entered the body without that level and allowed
/// one more frame than GNU (see the oracle row
/// `nmjit_oracle_serial_owner_call_at_the_depth_ceiling_signals_like_gnu`).
#[test]
fn serial_owner_reaches_the_depth_ceiling_at_the_charged_frame() {
    let mut ctx = with_prelude();
    let before = super::owner_local::serial_owner_runs_for_test();
    let serial = owner_depth_transition(&mut ctx);
    assert!(
        super::owner_local::serial_owner_runs_for_test() > before,
        "the sweep ran on the serial engine"
    );
    ctx.green_teardown();
    // The sweep straddles the ceiling: some K return, the rest signal.
    assert!(
        serial.starts_with("((116 116 nil)") && serial.ends_with("(122 nil error))"),
        "the sweep crosses the ceiling: {serial}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
}

/// INTERPRETER step (3) S3b under collection: four owners on the serial engine
/// run the summing caller, entering the compiled `p4-loop-rem` natively, while
/// Main collects, allocates and yields until they finish (each owner's
/// first call of the fresh caller is a cold-admission ticket, which Main
/// grants only at a switch point, as GNU hands its lock over only at one). Each owner's `Call` arm
/// publishes its frame cursor before the native call and rejoins after, so a
/// stop that lands during the native run sees the serial frames and the native
/// frame's roots (`ContextNmjitRoots`). Every sum is Main's, and the owners
/// together dispatched natively. Under ThreadSanitizer this row is the
/// stimulus for the publish/rejoin bracket against Main's collector.
#[cfg(feature = "jit")]
#[test]
fn s3b_serial_owners_in_native_calls_survive_main_collections() {
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-s3b-sum", "p4-loop-rem");
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-s3b-sum 3000 50) \"s3b-gc\"))
                           '(1 2 3 4)))
                (collected 0) (junk nil))
           (garbage-collect) (setq collected 1)
           (while (memq t (mapcar #'thread-live-p ths))
             (setq junk (cons (make-list 64 collected) junk))
             (garbage-collect) (setq collected (1+ collected))
             (thread-yield))
           (list (> collected 0) (length junk) (mapcar #'thread-join ths)))",
    );
    let tail = "(3675000 3675000 3675000 3675000))";
    assert!(
        out.starts_with("(t ") && !out.starts_with("(t 0 ") && out.ends_with(tail),
        "Main collected while the owners ran, and every owner's sum is Main's: {out}"
    );
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(
        stats.nmjit_dispatches >= 4,
        "the owners entered the compiled loop: {stats:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// INTERPRETER step (3) S3b, gcfix #19520 G1 on the serial engine: a stop
/// must not unmap retired native code an owner on the serial VM is still
/// running. The owner warms `p4-loop-rem` past the hot threshold, signals
/// Main through `p4-s3b-mark` (a ticketed call), and enters one long native
/// call (2^30 iterations) from the serial `Call` arm. Main then collects
/// (stop 1), retires the compiled code by redefining `p4-loop-rem`, and
/// collects twice more (stops 2 and 3) while the owner is still inside it.
/// Both later stops must defer the reclaim (`busy_deferrals`), and the owner
/// must return Main's sum from the still-mapped code. The runner's anchor pin
/// around `poll.safepoint` (#19575) is what keeps the code mapped: without
/// it stop 2 unmaps the code under the owner's native frame.
#[cfg(feature = "jit")]
#[test]
fn s3b_stop_keeps_retired_native_code_an_owner_is_running() {
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-s3b-sum", "p4-loop-rem");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq p4-s3b-started nil)
                    (fset 'p4-s3b-mark (lambda () (setq p4-s3b-started t)))
                    (fset 'p4-s3b-replaced (lambda (_m) 'replaced))
                    t)"
        ),
        "t"
    );
    let before = ctx
        .live_era_grace_stats()
        .map_or(0, |stats| stats.busy_deferrals);
    // (lambda () (p4-s3b-sum 1001 1) (p4-s3b-mark) (p4-loop-rem 1073741824))
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread
                     (p4-bc 0 '(192 193 194 34 136 195 32 136 196 197 33 135)
                            [p4-s3b-sum 1001 1 p4-s3b-mark p4-loop-rem 1073741824] 3)
                     \"s3b-g1\")))
           (while (null p4-s3b-started) (sleep-for 0.001))
           (sleep-for 0.01)
           (garbage-collect)
           (fset 'p4-loop-rem (symbol-function 'p4-s3b-replaced))
           (make-list 4000 'churn)
           (garbage-collect)
           (make-list 4000 'churn2)
           (garbage-collect)
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(out, "(136902082560 t)");
    let after = ctx
        .live_era_grace_stats()
        .expect("live era grace stats")
        .busy_deferrals;
    assert!(
        after >= before + 2,
        "stops 2 and 3 must defer reclaiming the code the owner runs (before={before}, after={after})"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Step (3) review, G1 in the compile extent: the runner compiles a hot
/// callee inside `Mode::NativeStopped`, publishing the engine's roots. Those
/// hold the call's designator (the symbol `p4-s3b-fresh`), not the bytecode
/// object it resolved to, and Main may rebind the function cell and collect
/// while the owner is in the extent; the owner then reads the callee's code
/// and constants. The runner carries the resolved callee across the extent
/// (`CarriedNmjitRoots`). Here a test-only hook parks the owner's compile;
/// Main rebinds `p4-s3b-fresh` and collects twice; a weak-key table that held
/// the old bytecode object must still hold it (the owner's publication kept
/// it alive). Without the carried root the collection sweeps it (count 0) and
/// the owner's later reads are a use after free.
#[cfg(feature = "jit")]
#[test]
fn s3b_compile_extent_keeps_the_resolved_callee_alive_across_a_rebind_and_collect() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (fset 'p4-s3b-fresh (p4-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6))
               (setq p4-s3b-started nil)
               (fset 'p4-s3b-mark (lambda () (setq p4-s3b-started t)))
               (setq p4-s3b-weak (make-hash-table :test 'eq :weakness 'key))
               (puthash (symbol-function 'p4-s3b-fresh) t p4-s3b-weak)
               t)"
        ),
        "t"
    );
    s3b_sum_caller(&mut ctx, "p4-s3b-sum", "p4-s3b-fresh");
    let park = super::owner_local::CompileParkForTest::arm();
    // A slow owner: held 1.2 s after each give-back, so it reaches its
    // compile extent well after the one second Main used to wait blind. The
    // handshake below must wait for the park itself, however long the owner
    // takes (a loaded CI runner did what this hold does).
    let _slow_owner = GiveBackHold::arm(1200);
    // (lambda () (p4-s3b-fresh 1) (p4-s3b-sum 0 1) (p4-s3b-mark)
    // (p4-s3b-sum 3000 50)): the owner warms both admission cells (cold
    // admissions take tickets, which Main grants while it waits) and signals
    // Main, then runs the caller ticket-free until the callee is hot and its
    // compile parks.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq p4-s3b-th (neomacs-make-parallel-thread
                                (p4-bc 0 '(192 193 33 136 194 195 193 34 136 196 32 136 194 197 198 34 135)
                                       [p4-s3b-fresh 1 p4-s3b-sum 0 p4-s3b-mark 3000 50] 3)
                                \"s3b-park\"))
               (while (null p4-s3b-started) (sleep-for 0.001))
               t)"
        ),
        "t"
    );
    // Main stays in Lisp (`sleep-for` serves the owner's stops and tickets)
    // until the owner has parked in its compile extent, then rebinds the
    // callee and collects twice. The rebind must follow the park; the wait is
    // on the park itself, not on how long the owner usually takes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while park.parked_at().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the owner reached its compile extent within 120 s"
        );
        assert_eq!(eval_printed(&mut ctx, "(progn (sleep-for 0.01) t)"), "t");
    }
    let rebind_after = std::time::Instant::now();
    let held = eval_printed(
        &mut ctx,
        "(progn
           (fset 'p4-s3b-fresh (p4-bc 257 '(192 135) [0] 2))
           (garbage-collect)
           (garbage-collect)
           (hash-table-count p4-s3b-weak))",
    );
    let parked_at = park.parked_at();
    park.release();
    let out = eval_printed(
        &mut ctx,
        "(list (thread-join p4-s3b-th) (neomacs-thread-parallel-p p4-s3b-th))",
    );
    let parked_at = parked_at.expect("the owner reached its compile extent");
    assert!(
        parked_at <= rebind_after,
        "the owner parked before Main rebound the callee and collected"
    );
    assert_eq!(
        held, "1",
        "the owner's compile-extent publication kept the resolved callee alive"
    );
    // Calls before the rebind ran the old body (1225 for n = 50), later ones
    // the new (0); every call's value is one of the two.
    let sum: i64 = out
        .trim_start_matches('(')
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("an integer sum: {out}"));
    assert!(
        sum > 0 && sum % 1225 == 0 && sum < 3000 * 1225,
        "the old body ran up to the rebind and the new one after: {out}"
    );
    assert!(out.ends_with(" t)"), "{out}");
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// The A1 bodies, byte-compiled by GNU Emacs 31.1:
/// - p4-a1-cons: (lambda (n) (let ((acc nil) (i 0)) (while (< i n) (setq acc
///   (cons i acc)) (setq i (1+ i))) acc))
/// - p4-a1-list: the same with (setq acc (list i i acc))
/// - p4-a1-keep: (lambda (n) (let ((keep (cons 7 8)) (sum 0) (i 0)) (while (<
///   i n) (setq sum (+ sum (% i 7))) (setq i (1+ i))) (cons sum keep)))
/// - p4-a1-keepcall: p4-a1-keep with (setq sum (+ sum (p4-loop-rem 50)))
/// - p4-a1-conserr: p4-a1-cons ending in (car n) instead of acc, so the
///   owner signals wrong-type-argument after its conses.
/// - p4-a1-consgc: p4-a1-cons with (garbage-collect) as the first form. The
///   owner's own collection runs under its ticket and grants its mailbox (it
///   wants a reserve from birth); the give-back after that ticket takes the
///   grant, so its conses bump from the book until a collection returns
///   the lease.
fn a1_define(ctx: &mut Context) {
    assert_eq!(
        eval_printed(
            ctx,
            "(progn
               (fset 'p4-a1-cons (p4-bc 257 '(192 193 137 3 87 131 17 0 137 2 66 178 2 84 130 2 0 1 135) [nil 0] 5))
               (fset 'p4-a1-list (p4-bc 257 '(192 193 137 3 87 131 18 0 137 1 3 69 178 2 84 130 2 0 1 135) [nil 0] 6))
               (fset 'p4-a1-keep (p4-bc 257 '(192 193 66 194 137 137 4 87 131 22 0 1 1 192 166 92 178 2 84 130 5 0 1 3 66 135) [7 8 0] 7))
               (fset 'p4-a1-keepcall (p4-bc 257 '(192 193 66 194 137 137 4 87 131 22 0 1 195 196 33 92 178 2 84 130 5 0 1 3 66 135) [7 8 0 p4-loop-rem 50] 7))
               (fset 'p4-a1-conserr (p4-bc 257 '(192 193 137 3 87 131 17 0 137 2 66 178 2 84 130 2 0 2 64 135) [nil 0] 5))
               (fset 'p4-a1-consgc (p4-bc 257 '(192 32 136 193 194 137 3 87 131 20 0 137 2 66 178 2 84 130 5 0 1 135) [garbage-collect nil 0] 5))
               t)"
        ),
        "t"
    );
}

/// Run a granted row's BODY, then stop granting and collect so the era
/// returns every owner lease (retired books included) before anything is
/// asserted. A failing BODY is caught first: its panic resumes only after
/// that collection, so a red row never leaves a lease for the era's finish
/// (which would abort the test binary from a destructor).
fn a1_granted_row(
    ctx: &mut Context,
    grants: &super::owner_book::test_grants::Arm,
    body: impl FnOnce(&mut Context),
) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut *ctx)));
    grants.stop_granting();
    let collected = eval_printed(ctx, "(progn (garbage-collect) t)");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert_eq!(collected, "t");
    assert_eq!(
        grants.uncarvable(),
        0,
        "a book took a grant it held but could not carve ({} taken, {} returned before use)",
        grants.taken(),
        grants.returned_before_use()
    );
}

/// RAII guard restoring `Context::gc_stress` on normal return and panic unwind.
struct ScopedDisableGcStress<'a> {
    ctx: &'a mut Context,
    previous_stress: bool,
}

impl<'a> ScopedDisableGcStress<'a> {
    fn new(ctx: &'a mut Context) -> Self {
        let previous_stress = ctx.gc_stress;
        ctx.gc_stress = false;
        Self {
            ctx,
            previous_stress,
        }
    }
}

impl Drop for ScopedDisableGcStress<'_> {
    fn drop(&mut self) {
        self.ctx.gc_stress = self.previous_stress;
    }
}

/// Main serves the owners from Lisp (`sleep-for` lends their tickets) until
/// DONE holds, for at most 120 s.
fn a1_serve_until(ctx: &mut Context, what: &str, mut done: impl FnMut() -> bool) {
    // Callers rely on polling without triggering GC (so no stop returns a
    // freshly bound window grant before its first carve).
    let guard = ScopedDisableGcStress::new(ctx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what} within 120 s");
        assert_eq!(eval_printed(guard.ctx, "(progn (sleep-for 0.001) t)"), "t");
    }
}

/// Bind one grant in an owner's give-back window, deterministically (the
/// row arms `grant_only_at(GiveBackWindow)` and a long give-back hold that
/// ends when the grant is bound): wait until an owner is held in its
/// window, collect once (that stop grants only owners in the window), then
/// wait until a book hands out a cons, collecting nothing meanwhile so no
/// stop can return the lease before its first carve.
fn a1_grant_in_window(ctx: &mut Context, grants: &super::owner_book::test_grants::Arm) {
    use super::owner_book::test_grants::Spot;
    // Suppress stress GCs around the explicit `(garbage-collect)` and polling
    // loop so no trailing stress GC stops the world and returns the freshly
    // bound window lease before its first carve.
    let guard = ScopedDisableGcStress::new(ctx);
    a1_serve_until(guard.ctx, "an owner held in its give-back window", || {
        grants.owner_at(Spot::GiveBackWindow)
    });
    let bumps = grants.book_bumps();
    let window = grants.window_grants();
    assert_eq!(eval_printed(guard.ctx, "(progn (garbage-collect) t)"), "t");
    assert!(
        grants.window_grants() > window,
        "the collection bound a grant in the owner's give-back window"
    );
    a1_serve_until(
        guard.ctx,
        "a book handed out a cons from the window grant",
        || grants.book_bumps() > bumps,
    );
}

/// ALLOCATION A1, the A2b obligation (owner: gcfix): every book a section
/// retires, with whatever lease it still holds, must be returned before
/// `era.finish()`, or the era finishes with `OwnerReserveHeld` and
/// `live_admission`'s "keeper era finished cleanly" expect fires in
/// production. This row runs on the production channel (no test mailbox):
/// owners cons and end, one normally and one by its own error after its
/// conses (GNU 31.1, attested oracle: `thread-join` returns nil and
/// `thread-last-error` is `(wrong-type-argument listp 300)`), and the era
/// must then finish cleanly at teardown, with no collection in between to
/// return anything. Under `NoGrants` no book ever holds a
/// reserve, so it passes trivially today; once A2b grants reserves, the
/// same row fails unless retired leases are returned before the finish.
#[test]
fn a1_the_era_finishes_cleanly_after_owners_retire_their_books() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((done (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 300) \"a1-retire\"))
               (failed (neomacs-make-parallel-thread (p4-thunk 'p4-a1-conserr 300) \"a1-retire-error\")))
           (list (equal (thread-join done) (p4-a1-cons 300))
                 (thread-join failed)
                 (thread-last-error t)))",
    );
    assert_eq!(out, "(t nil (wrong-type-argument listp 300))");
    let _ = super::owner_local::take_call_escapes_for_test();
    // The assertion: the era's finish (inside teardown) is clean.
    ctx.green_teardown();
}

/// ALLOCATION A1 under `NoGrants` (production until A2b): an owner cons
/// with no reserve misses its book and takes the ticket, every time. A1 is a
/// production no-op: the same body allocates serially, once per cons, and
/// returns Main's list.
#[test]
fn a1_with_no_grants_every_owner_cons_takes_the_ticket() {
    let _no_grants = super::owner_book::ForceNoGrantsForTest::arm();
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((r (p4-run 'p4-a1-cons 300)))
           (prog1 (list (equal (car r) (p4-a1-cons 300)) (car (cdr r))) (garbage-collect)))",
    );
    assert_eq!(out, "(t t)");
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(
        stats.tickets_granted >= 300,
        "every cons took a ticket: {stats:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A1 with a granted reserve. The test keeper binds one grant
/// in the owner's entry give-back window (a handshake: the owner is held
/// there until Main's collection grants it), and Main collects nothing more
/// until the owner is done. The owner's conses then bump from that book
/// until its block is spent; the rest take tickets. The lists are Main's.
#[test]
fn a1_granted_owner_conses_bump_from_the_book() {
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.grant_only_at(super::owner_book::test_grants::Spot::GiveBackWindow);
    let _hold = GiveBackHold::arm(120_000);
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    a1_granted_row(&mut ctx, &grants, |ctx| {
        for (body, n) in [("p4-a1-cons", 3000), ("p4-a1-list", 150)] {
            grants.rearm_window();
            let before = ctx
                .parallel_turn_stats_snapshot()
                .map_or(0, |stats| stats.tickets_granted);
            let bumps = grants.book_bumps();
            assert_eq!(
                eval_printed(
                    ctx,
                    &format!(
                        "(progn (setq p4-a1-th (neomacs-make-parallel-thread (p4-thunk '{body} {n}) \"a1-bump\")) t)"
                    ),
                ),
                "t"
            );
            a1_grant_in_window(ctx, &grants);
            let out = eval_printed(ctx, &format!("(equal (thread-join p4-a1-th) ({body} {n}))"));
            assert_eq!(out, "t", "{body}");
            let stats = ctx
                .parallel_turn_stats_snapshot()
                .expect("an open era has counters");
            let conses = if body == "p4-a1-cons" { n } else { 3 * n };
            let bumped = grants.book_bumps() - bumps;
            assert!(
                bumped >= conses / 2 && stats.tickets_granted - before < conses / 2,
                "{body}: most conses bumped from the book ({bumped} bumps, {} tickets for {conses} conses): {stats:?}",
                stats.tickets_granted - before
            );
        }
    });
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A1: a grant bound while the owner sits out a stop in the
/// give-back window (its turn given back, not yet re-entered) reaches its
/// book. Handshake: the owner is held in its entry window until Main's one
/// collection binds the grant (the test keeper grants only owners in that
/// window); nothing on the way back from the window takes a grant, so the
/// owner's next miss or close must, because a close verifies against the
/// binding. A book that took grants only on the return of a poll park or a
/// ticket fails closed there with `NotOwnersBook`.
#[test]
fn a1_a_grant_bound_in_the_give_back_window_reaches_the_book() {
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.grant_only_at(super::owner_book::test_grants::Spot::GiveBackWindow);
    let _hold = GiveBackHold::arm(120_000);
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    a1_granted_row(&mut ctx, &grants, |ctx| {
        assert_eq!(
            eval_printed(
                ctx,
                "(progn (setq p4-a1-th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 600) \"a1-window\")) t)"
            ),
            "t"
        );
        a1_grant_in_window(ctx, &grants);
        assert_eq!(
            eval_printed(ctx, "(equal (thread-join p4-a1-th) (p4-a1-cons 600))"),
            "t"
        );
        assert!(
            grants.window_grants() >= 1 && grants.taken() >= 1,
            "the owner's book took the window grant ({} in the window, {} taken)",
            grants.window_grants(),
            grants.taken()
        );
    });
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A1: an owner whose book never held a reserve still retires it,
/// so the channel unregisters the owner's mailbox. Nothing is granted (the
/// keeper hook is off from the start), and the owner never conses. A book
/// that skipped the retire when it held no reserve left a dead mailbox
/// entry, still wanting a reserve, for an owner that no longer exists.
#[test]
fn a1_an_owner_that_never_held_a_reserve_unregisters_its_mailbox() {
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.stop_granting();
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 1000) \"a1-never\")))
           (equal (thread-join th) (p4-loop-rem 1000)))",
    );
    assert_eq!(out, "t");
    assert_eq!(grants.grants(), 0, "nothing was granted");
    assert_eq!(
        grants.live_mailboxes(),
        0,
        "the exited owner's book unregistered its mailbox"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A1: a grant bound by a stop on the owner's exit path, after
/// its book's last take, leaves with the book. Handshake: the leaving owner
/// waits at `Exiting` (its book closed for the last time), polling with
/// that close's proof, until a grant is bound for it; Main collects once,
/// which parks the owner at that poll and grants it (the test keeper grants
/// only owners at `Exiting`). No later miss or close can take that grant; retiring the
/// book must drain it and unregister the mailbox. The owner never conses,
/// so its book never held a reserve.
#[test]
fn a1_a_grant_bound_on_the_exit_path_leaves_with_the_book() {
    use super::owner_book::test_grants::Spot;
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.grant_only_at(Spot::Exiting);
    let mut ctx = with_prelude();
    a1_granted_row(&mut ctx, &grants, |ctx| {
        assert_eq!(
            eval_printed(
                ctx,
                "(progn (setq p4-a1-th (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 1000) \"a1-exit\")) t)"
            ),
            "t"
        );
        a1_serve_until(ctx, "the owner waiting at Exiting", || {
            grants.owner_at(Spot::Exiting)
        });
        assert_eq!(eval_printed(ctx, "(progn (garbage-collect) t)"), "t");
        assert_eq!(
            eval_printed(ctx, "(equal (thread-join p4-a1-th) (p4-loop-rem 1000))"),
            "t"
        );
        assert!(
            grants.grants() >= 1,
            "the collection granted the owner on its exit path"
        );
        assert_eq!(
            grants.waiting_grants(),
            0,
            "no granted reserve is left waiting in a mailbox"
        );
        assert_eq!(
            grants.live_mailboxes(),
            0,
            "the exited owner's book unregistered its mailbox"
        );
        assert!(
            grants.retired() as u64 >= grants.grants(),
            "every granted reserve came back through the retire ({} retired, {} granted)",
            grants.retired(),
            grants.grants()
        );
    });
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Start the owner of FORM (bound to `p4-a1-th`), place its grant in its
/// entry give-back window (the kept `(cons 7 8)` is its first cons after it
/// re-enters, so it bumps from that grant), then run Main's collections
/// with SURVIVE, which leaves the kept cell in `p4-a1-kept` and prints
/// EXPECT. The kept cell must be one the book handed out.
fn a1_kept_cell_row(
    ctx: &mut Context,
    grants: &super::owner_book::test_grants::Arm,
    start: &str,
    survive: &str,
    expect: &str,
) {
    assert_eq!(eval_printed(ctx, start), "t");
    a1_grant_in_window(ctx, grants);
    assert_eq!(eval_printed(ctx, survive), expect);
    let kept = ctx.eval_str("p4-a1-kept").expect("the kept cell");
    assert!(
        grants.bumped(kept),
        "the kept (7 . 8) came out of the owner's book ({} grants, {} in the window, {} taken, {} returned before use, {} bumps)",
        grants.grants(),
        grants.window_grants(),
        grants.taken(),
        grants.returned_before_use(),
        grants.book_bumps()
    );
}

/// ALLOCATION A1: a cons the owner bumped out of its book, held only on the
/// owner's stack, survives Main's collections. The kept `(7 . 8)` is placed
/// in the book by a window handshake; the owner then loops long enough for
/// several of Main's 50 ms collections while Main collects and allocates
/// conses. Every stop's publication closes the book first and publishes the
/// stack; a missing close or a stale root would let the sweep reclaim the
/// cell and Main's allocations reuse it, and minting the closed-book proof
/// without closing aborts this row.
#[test]
fn a1_owner_born_cons_survives_main_collections() {
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.grant_only_at(super::owner_book::test_grants::Spot::GiveBackWindow);
    grants.record_bumps();
    let _hold = GiveBackHold::arm(120_000);
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    a1_granted_row(&mut ctx, &grants, |ctx| {
        a1_kept_cell_row(
            ctx,
            &grants,
            "(progn (setq p4-a1-th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-keep 5000000) \"a1-keep\")) t)",
            "(let ((collected 0) (junk nil))
               (while (progn (setq junk (cons (make-list 64 collected) junk))
                             (garbage-collect) (setq collected (1+ collected))
                             (thread-live-p p4-a1-th))
                 (sleep-for 0.05))
               (let ((r (thread-join p4-a1-th)))
                 (setq p4-a1-kept (cdr r))
                 (list (> collected 0) (cdr r) (= (car r) (car (p4-a1-keep 5000000))))))",
            "(t (7 . 8) t)",
        );
    });
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A1, the fifth close point: an owner that has bumped a cons
/// out of its book (placed there by a window handshake) then calls a hot
/// compiled loop natively. The native extent publishes the owner's roots at
/// every safepoint and during the compile, so `try_nmjit` closes the book
/// first (a `ContextNmjitRoots` cannot be built without the proof). Main
/// collects throughout; the cons survives and the sum is Main's.
#[cfg(feature = "jit")]
#[test]
fn a1_owner_cons_survives_collections_during_a_native_call() {
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.grant_only_at(super::owner_book::test_grants::Spot::GiveBackWindow);
    grants.record_bumps();
    let _hold = GiveBackHold::arm(120_000);
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    a1_granted_row(&mut ctx, &grants, |ctx| {
        a1_kept_cell_row(
            ctx,
            &grants,
            "(progn (setq p4-a1-th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-keepcall 400000) \"a1-native\")) t)",
            "(let ((collected 0) (junk nil))
               (while (progn (setq junk (cons (make-list 64 collected) junk))
                             (garbage-collect) (setq collected (1+ collected))
                             (thread-live-p p4-a1-th))
                 (sleep-for 0.05))
               (let ((r (thread-join p4-a1-th)))
                 (setq p4-a1-kept (cdr r))
                 (list (> collected 0) (cdr r) (car r) (thread-last-error t))))",
            "(t (7 . 8) 490000000 nil)",
        );
    });
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(
        stats.nmjit_dispatches >= 1,
        "the owner ran the loop natively: {stats:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A1 under concurrency (the TSan stimulus): eight owners cons
/// out of their books while Main collects and allocates; every list is
/// Main's. The first owner Main finds in its give-back window gets a grant
/// by handshake (owners held there until it is bound), and Main waits for
/// that book's first cons before it starts collecting, so the books are
/// exercised every run; later collections grant and return leases freely.
#[test]
fn a1_eight_owners_cons_while_main_collects() {
    let grants = super::owner_book::test_grants::Arm::arm();
    grants.grant_only_at(super::owner_book::test_grants::Spot::GiveBackWindow);
    let _hold = GiveBackHold::arm(120_000);
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    a1_granted_row(&mut ctx, &grants, |ctx| {
        assert_eq!(
            eval_printed(
                ctx,
                "(progn (setq p4-a1-ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 1000) \"a1-many\"))
                                                '(1 2 3 4 5 6 7 8)))
                        t)"
            ),
            "t"
        );
        a1_grant_in_window(ctx, &grants);
        assert_eq!(
            eval_printed(
                ctx,
                "(let ((expect (p4-a1-cons 1000)))
                   (while (memq t (mapcar #'thread-live-p p4-a1-ths))
                     (garbage-collect)
                     (sleep-for 0.002))
                   (mapcar (lambda (th) (equal (thread-join th) expect)) p4-a1-ths))"
            ),
            "(t t t t t t t t)"
        );
        assert!(
            grants.grants() >= 1 && grants.book_bumps() >= 1,
            "the owners' books handed out conses ({} grants, {} taken, {} returned before use, {} bumps)",
            grants.grants(),
            grants.taken(),
            grants.returned_before_use(),
            grants.book_bumps()
        );
    });
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A2b: production `OwnerReserveHub` grants reserves on demand at
/// non-collecting stops WITHOUT `test_grants::Arm` and WITHOUT Main collecting.
/// Verifies both `cons` and `list` bump from the book (drastically fewer
/// tickets than conses) and teardown finishes cleanly with zero trailing GC.
#[test]
fn a2b_production_owner_conses_bump_from_book_without_test_grants() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    for (body, n) in [("p4-a1-cons", 1500), ("p4-a1-list", 150)] {
        let before = ctx
            .parallel_turn_stats_snapshot()
            .map_or(0, |stats| stats.tickets_granted);
        let out = eval_printed(
            &mut ctx,
            &format!(
                "(let ((th (neomacs-make-parallel-thread (p4-thunk '{body} {n}) \"a2b-prod\")))
                   (equal (thread-join th) ({body} {n})))"
            ),
        );
        assert_eq!(out, "t", "{body}");
        let stats = ctx
            .parallel_turn_stats_snapshot()
            .expect("an open era has turn stats");
        let tickets = stats.tickets_granted - before;
        let conses = if body == "p4-a1-cons" { n } else { 3 * n };
        assert!(
            tickets < conses / 10,
            "{body}: production OwnerReserveHub must grant on non-collecting stop ({tickets} tickets for {conses} conses): {stats:?}"
        );
    }
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    assert!(
        reserve_stats.grants_issued >= 2
            && (reserve_stats.stop_free_grants + reserve_stats.non_collecting_grants) >= 2,
        "production hub issued non-collecting / stop-free grants: {reserve_stats:?}"
    );
    assert_eq!(reserve_stats.collecting_grants, 0);
    assert_eq!(reserve_stats.refusals_recorded, 0);
    assert_eq!(reserve_stats.ticket_only_escalations, 0);
    let _ = super::owner_local::take_call_escapes_for_test();
    // No trailing GC: typed `OwnerReservesDrained` teardown reclaims all retired leases.
    ctx.green_teardown();
}

/// ALLOCATION A2b: multi-block refill across a non-collecting stop when an
/// owner allocates more conses than a single `ConsBlock` (`5000 > 2 * 2048`)
/// with zero Main GC. Verifies the keeper reclaims the spent lease before
/// re-granting, scales up via `MeasuredInterval`, produces the exact list with
/// far fewer tickets than blocks, and tears down cleanly without GC.
#[test]
fn a2b_non_collecting_refill_across_multiple_blocks_without_gc() {
    // Explicitly exercise the stopped non-collecting refill + refill_reclaims
    // fallback path (stop-free refill has its own dedicated rows below).
    let _disable_stop_free = super::owner_reserve_hub::ForceStopFreeDisabledForTest::arm();
    let mut ctx = with_prelude();
    // Explicitly exercises non-collecting refill with zero Main GC.
    ctx.gc_stress = false;
    a1_define(&mut ctx);
    let gcs_before: usize = eval_printed(&mut ctx, "gcs-done")
        .parse()
        .expect("gcs-done integer");
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 5000) \"a2b-refill\")))
           (equal (thread-join th) (p4-a1-cons 5000)))",
    );
    assert_eq!(out, "t");
    let gcs_after: usize = eval_printed(&mut ctx, "gcs-done")
        .parse()
        .expect("gcs-done integer");
    assert_eq!(
        gcs_after, gcs_before,
        "non-collecting refill test must have zero GC count delta ({gcs_before} -> {gcs_after})"
    );
    let turn_stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has turn stats");
    assert!(
        turn_stats.tickets_granted < 50,
        "5000 conses across multiple blocks must stay well under 50 tickets: {turn_stats:?}"
    );
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    assert_eq!(
        reserve_stats.collecting_grants, 0,
        "zero collecting grants when no GC ran: {reserve_stats:?}"
    );
    assert!(
        reserve_stats.non_collecting_grants >= 2,
        "5000 conses requires initial grant plus non-collecting refill(s): {reserve_stats:?}"
    );
    assert!(
        reserve_stats.refill_reclaims >= 1,
        "non-collecting refill must execute the spent-lease refill-reclaim branch: {reserve_stats:?}"
    );
    assert_eq!(reserve_stats.refusals_recorded, 0);
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A2b: owner-initiated `(garbage-collect)` in an admitted
/// owner-local body (`p4-a1-consgc`, no `Op::VarSet`) routes through
/// `collect_stopped` detached, then binds a production reserve and bumps conses
/// from the book.
#[test]
fn a2b_owner_local_gc_binds_grant_and_bumps_from_book() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-consgc 1500) \"a2b-consgc\")))
           (equal (thread-join th) (p4-a1-cons 1500)))",
    );
    assert_eq!(out, "t");
    let turn_stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has turn stats");
    assert!(
        turn_stats.tickets_granted < 50,
        "owner-initiated GC followed by 1500 conses must bump from book: {turn_stats:?}"
    );
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    assert!(
        reserve_stats.grants_issued >= 1,
        "production hub granted after owner-local GC: {reserve_stats:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A2b (Condition 4): bounded, traced per-owner refusal escalation.
/// When reserve grants are persistently refused (non-`Busy`), the keeper
/// bounds retries at `MAX_CONSECUTIVE_REFUSALS` and escalates that owner to
/// `ticket_only = true` so it does not keep retrying at every subsequent stop,
/// while still completing its consing cleanly via serial tickets.
#[test]
fn a2b_repeated_refusals_escalate_owner_to_ticket_only() {
    let _refuse = super::owner_reserve_hub::ForceReserveRefusalForTest::arm();
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 200) \"a2b-refuse\")))
           (equal (thread-join th) (p4-a1-cons 200)))",
    );
    assert_eq!(out, "t");
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    assert_eq!(
        reserve_stats.grants_issued, 0,
        "injected refusal must issue zero grants: {reserve_stats:?}"
    );
    assert_eq!(
        reserve_stats.refusals_recorded,
        u64::from(super::owner_reserve_hub::MAX_CONSECUTIVE_REFUSALS),
        "refusals must stop at MAX_CONSECUTIVE_REFUSALS instead of retrying every stop: {reserve_stats:?}"
    );
    assert_eq!(
        reserve_stats.ticket_only_escalations, 1,
        "owner must escalate to ticket_only exactly once: {reserve_stats:?}"
    );
    let turn_stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era has turn stats");
    assert!(
        turn_stats.tickets_granted >= 200,
        "escalated owner completes all conses via serial tickets: {turn_stats:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A2b (Condition 3): a panicking owner unwinding through
/// `OwnerAlloc::drop` while holding a LIVE open cons run granted through the
/// real keeper `Driver` (`with_batch`) retires its closed book into
/// `OwnerReserveHub`, and `keeper_serve` -> `drain_owner_reserves_for_finish`
/// -> `era.finish_drained` finishes cleanly with zero `OwnerReserveHeld` and
/// zero trailing GC.
#[test]
fn a2b_panicking_owner_unwind_retires_live_book_and_finishes_cleanly() {
    use super::keeper_custody::CarriedRoots;
    use super::keeper_driver::{ChannelPort, Driver, DriverEnd, KeeperMsg};
    use super::owned_source::{era_fixture, keeper_serve};
    use super::owner_book::OwnerAlloc;
    use super::serial_park::{KeeperPort, LendGuard, PortRefusal, RootlessTurnWitness};
    use super::serial_ticket::SerialDestination;
    use neovm_value::tagged::gc::RegistrationError;
    use neovm_value::value::Value;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    let source = era_fixture::ready();
    let closed = era_fixture::close(source);
    let (shell, start) = closed.prepare_era().expect("prepare era start");

    let returned = std::thread::spawn(move || {
        let (returned, ()) = keeper_serve(start, |keeper| {
            let permit = keeper.register(77, 4).expect("register owner");
            let key = permit.key();
            let heap_id = keeper.heap_identity();
            let hub = Arc::clone(keeper.owner_reserves());
            let (inbox_tx, inbox_rx) = mpsc::channel::<KeeperMsg>();
            let (grants_tx, grants_rx) = mpsc::sync_channel(1);
            let mut driver = Driver::new(keeper, inbox_rx);
            driver.enroll(77, key, grants_tx);
            let publishing_owners: Arc<AtomicUsize> = driver.publishing_owners_counter();

            std::thread::scope(|scope| {
                let owner_inbox = inbox_tx.clone();
                drop(inbox_tx);
                let handle = scope.spawn(move || {
                    let mut permit = permit;
                    let activate_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let mutator = loop {
                        match permit.activate(heap_id, 77) {
                            Ok(m) => break m,
                            Err(f) if f.reason == RegistrationError::Busy => {
                                permit = f.into_permit();
                                assert!(
                                    std::time::Instant::now() < activate_deadline,
                                    "activate Busy exceeded 10s"
                                );
                                std::thread::yield_now();
                            }
                            Err(f) => panic!("activate failed: {:?}", f.reason),
                        }
                    };
                    let mut port =
                        ChannelPort::new(77, mutator, owner_inbox, grants_rx, publishing_owners);
                    let mut book = OwnerAlloc::with_channel(key, hub.endpoint_for(key));

                    // Miss once so `OwnerReserveHub` records demand, then ask
                    // the real `Driver` for a ticket: `Driver::serve_stop` ->
                    // `KeeperEra::with_batch` services the non-collecting grant.
                    assert!(book.alloc_cons(Value::fixnum(1), Value::fixnum(2)).is_none());
                    let _closed = book.close(port.mutator_view()).expect("close empty book");
                    let retry_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let (grant, lend) = loop {
                        match port.request_turn_rootless(&RootlessTurnWitness::for_test()) {
                            Ok(pair) => break pair,
                            Err(PortRefusal::Retry) => {
                                assert!(
                                    std::time::Instant::now() < retry_deadline,
                                    "request_turn_rootless Retry exceeded 10s"
                                );
                                std::thread::yield_now();
                            }
                            Err(err) => panic!("request_turn_rootless failed: {err:?}"),
                        }
                    };
                    let mut seat = SerialDestination::new(grant.ticket.identity());
                    let local = seat
                        .receive_serial(grant.ticket)
                        .expect("receive ticket")
                        .guard();
                    let returnable = local.finish(&mut seat).expect("finish ticket");
                    port.give_back(returnable.return_ticket(CarriedRoots::Roots(Vec::new())));
                    lend.disarm();
                    let _ = port.enter_running().expect("enter running");

                    // Carve and bump a real cons from the Driver-granted
                    // production reserve, leaving its cons run OPEN when we panic.
                    let cons = book
                        .alloc_cons(Value::fixnum(10), Value::fixnum(20))
                        .expect("Driver::with_batch production grant must satisfy cons");
                    assert!(cons.is_cons());

                    // Unwind `OwnerAlloc` via a real Rust panic while holding a
                    // live open cons run; `OwnerAlloc::drop` closes and retires
                    // the book into `OwnerReserveHub`.
                    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        let _held_live_book = book;
                        panic!("simulated owner unwind with live open cons run");
                    }));
                    assert!(unwound.is_err(), "simulated panic must unwind OwnerAlloc");

                    // Exit port (dropping the last `inbox` sender so `Driver::run`
                    // drains) and retire mutator without any trailing GC.
                    let mut mutator = port.exit();
                    let retire_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(10);
                    loop {
                        match mutator.retire_rooted(&[]) {
                            Ok(()) => break,
                            Err(f)
                                if f.reason
                                    == neovm_value::tagged::gc::RendezvousError::Busy =>
                            {
                                mutator = f.into_owner();
                                assert!(
                                    std::time::Instant::now() < retire_deadline,
                                    "retire Busy exceeded 10s"
                                );
                                std::thread::yield_now();
                            }
                            Err(f) => panic!("retire failed: {:?}", f.reason),
                        }
                    }
                });

                assert_eq!(driver.run(), DriverEnd::Drained);
                handle.join().expect("owner thread joined after caught unwind");
            });

            let stats = keeper.owner_reserve_stats().snapshot();
            assert!(
                stats.non_collecting_grants >= 1 && stats.grants_issued >= 1,
                "Driver::with_batch must have issued the production non-collecting grant: {stats:?}"
            );
            // No trailing stop or GC here: `keeper_serve` immediately invokes
            // `keeper.drain_owner_reserves_for_finish()` -> `era.finish_drained()`.
        })
        .expect(
            "keeper_serve must finish cleanly via OwnerReservesDrained after panicking owner unwind",
        );
        returned
    })
    .join()
    .expect("keeper thread joined cleanly");

    let returned = shell
        .accept_return(returned)
        .expect("accept returned era after panicking owner unwind");
    era_fixture::finish_fixture(returned, Value::NIL);
}

/// ALLOCATION A2b (Item 2 & Item 3): real grant-path refusal escalation and
/// post-collection recovery.
/// - Pre-binds an external book on the owner's registration so the REAL
///   `ParallelHeapEra::grant_owner_cons_reserves_stopped` returns
///   `Err(ReserveError::NotOwnersBook)` (no pre-grant injection).
/// - Verifies escalation to `ticket_only` after `MAX_CONSECUTIVE_REFUSALS`
///   stops and that a 5th demand does not re-trigger `has_pending_work`.
/// - Verifies a subsequent real stopped collection clears `ticket_only` and
///   allows the next demand to grant cleanly via `grant_owner_cons_reserves_stopped`.
#[test]
fn a2b_real_grant_path_refusal_escalates_and_collection_clears_ticket_only() {
    use super::owned_source::{era_fixture, keeper_serve};
    use super::owner_book::OwnerAlloc;
    use neovm_value::tagged::gc::RegistrationError;
    use neovm_value::value::Value;
    use std::sync::Arc;
    use std::sync::mpsc;

    let source = era_fixture::ready();
    let closed = era_fixture::close(source);
    let (shell, start) = closed.prepare_era().expect("prepare era start");

    let returned = std::thread::spawn(move || {
        let (returned, ()) = keeper_serve(start, |keeper| {
            let permit = keeper.register(78, 4).expect("register owner");
            let key = permit.key();
            let heap_id = keeper.heap_identity();
            let hub = Arc::clone(keeper.owner_reserves());
            let (step_tx, step_rx) = mpsc::sync_channel::<()>(1);
            let (ack_tx, ack_rx) = mpsc::sync_channel::<()>(1);

            std::thread::scope(|scope| {
                let handle = scope.spawn(move || {
                    let mut permit = permit;
                    let activate_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let mut mutator = loop {
                        match permit.activate(heap_id, 78) {
                            Ok(m) => break m,
                            Err(f) if f.reason == RegistrationError::Busy => {
                                permit = f.into_permit();
                                assert!(
                                    std::time::Instant::now() < activate_deadline,
                                    "activate Busy exceeded 10s"
                                );
                                std::thread::yield_now();
                            }
                            Err(f) => panic!("activate failed: {:?}", f.reason),
                        }
                    };
                    let key = mutator.key();
                    let mut book = OwnerAlloc::with_channel(key, hub.endpoint_for(key));

                    // Phase 1: park once so keeper pre-binds an external lease
                    // on `key` (causing real `ReserveError::NotOwnersBook`).
                    mutator.enter_native(&[]).expect("enter native prebind");
                    step_tx.send(()).unwrap();
                    ack_rx.recv().unwrap();
                    mutator.leave_native().expect("leave native prebind");

                    // Phase 2: trigger `MAX_CONSECUTIVE_REFUSALS` demands so
                    // real `grant_owner_cons_reserves_stopped` refuses 4 times.
                    for _ in 0..super::owner_reserve_hub::MAX_CONSECUTIVE_REFUSALS {
                        assert!(
                            book.alloc_cons(Value::fixnum(1), Value::fixnum(2))
                                .is_none()
                        );
                        mutator.enter_native(&[]).expect("enter native refuse");
                        step_tx.send(()).unwrap();
                        ack_rx.recv().unwrap();
                        mutator.leave_native().expect("leave native refuse");
                    }

                    // Phase 3: 5th demand after escalation must NOT set
                    // `has_pending_work`.
                    assert!(
                        book.alloc_cons(Value::fixnum(3), Value::fixnum(4))
                            .is_none()
                    );
                    mutator.enter_native(&[]).expect("enter native escalated");
                    step_tx.send(()).unwrap();
                    ack_rx.recv().unwrap();
                    mutator.leave_native().expect("leave native escalated");

                    // Phase 4: keeper ran a real collection (clearing
                    // `ticket_only` and returning the external lease). Demand
                    // again and verify the next stop grants cleanly.
                    assert!(
                        book.alloc_cons(Value::fixnum(5), Value::fixnum(6))
                            .is_none()
                    );
                    mutator.enter_native(&[]).expect("enter native post-gc");
                    step_tx.send(()).unwrap();
                    ack_rx.recv().unwrap();
                    mutator.leave_native().expect("leave native post-gc");

                    let cons = book.alloc_cons(Value::fixnum(7), Value::fixnum(8)).expect(
                        "post-collection grant must satisfy cons after ticket_only cleared",
                    );
                    assert!(cons.is_cons());

                    drop(book);
                    let retire_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(10);
                    loop {
                        match mutator.retire_rooted(&[]) {
                            Ok(()) => break,
                            Err(f)
                                if f.reason == neovm_value::tagged::gc::RendezvousError::Busy =>
                            {
                                mutator = f.into_owner();
                                assert!(
                                    std::time::Instant::now() < retire_deadline,
                                    "retire Busy exceeded 10s"
                                );
                                std::thread::yield_now();
                            }
                            Err(f) => panic!("retire failed: {:?}", f.reason),
                        }
                    }
                });

                // Phase 1: pre-bind an external lease on `owner`'s registration.
                step_rx.recv().unwrap();
                let mut stopped = keeper.stop().expect("stop prebind");
                keeper
                    .inner_era_for_test()
                    .grant_closed_owner_cons_lease_for_test(&stopped, key)
                    .expect("pre-bind external lease");
                stopped.trace_serial().expect("trace");
                stopped.complete().expect("complete prebind");
                ack_tx.send(()).unwrap();

                // Phase 2: 4 stops hit real `ReserveError::NotOwnersBook`.
                for expected in 1..=u64::from(super::owner_reserve_hub::MAX_CONSECUTIVE_REFUSALS) {
                    step_rx.recv().unwrap();
                    let mut stopped = keeper.stop().expect("stop refuse");
                    assert!(keeper.has_pending_owner_reserve_work());
                    keeper.service_owner_reserves_stopped(&stopped, false);
                    stopped.trace_serial().expect("trace");
                    stopped.complete().expect("complete refuse");
                    let snap = keeper.owner_reserve_stats().snapshot();
                    assert_eq!(snap.refusals_recorded, expected);
                    assert_eq!(snap.grants_issued, 0);
                    ack_tx.send(()).unwrap();
                }
                let snap = keeper.owner_reserve_stats().snapshot();
                assert_eq!(snap.ticket_only_escalations, 1);

                // Phase 3: 5th demand is ignored (`has_pending_work == false`),
                // then run a real stopped collection to clear `ticket_only`.
                step_rx.recv().unwrap();
                let mut stopped = keeper.stop().expect("stop collect");
                assert!(
                    !keeper.has_pending_owner_reserve_work(),
                    "escalated owner must not keep setting has_pending_work"
                );
                keeper
                    .collect_requested(&mut stopped)
                    .expect("real stopped collection");
                keeper.service_owner_reserves_stopped(&stopped, true);
                stopped.complete().expect("complete collect");
                assert_eq!(
                    keeper.owner_reserve_stats().snapshot().refusals_recorded,
                    u64::from(super::owner_reserve_hub::MAX_CONSECUTIVE_REFUSALS)
                );
                ack_tx.send(()).unwrap();

                // Phase 4: post-collection demand succeeds via real grant path.
                step_rx.recv().unwrap();
                let mut stopped = keeper.stop().expect("stop post-gc grant");
                assert!(
                    keeper.has_pending_owner_reserve_work(),
                    "collection must have cleared ticket_only so owner can demand again"
                );
                keeper.service_owner_reserves_stopped(&stopped, false);
                stopped.trace_serial().expect("trace");
                stopped.complete().expect("complete post-gc grant");
                let snap = keeper.owner_reserve_stats().snapshot();
                assert_eq!(snap.grants_issued, 1);
                assert_eq!(snap.non_collecting_grants, 1);
                ack_tx.send(()).unwrap();

                handle.join().expect("owner thread joined");
            });
        })
        .expect("keeper_serve finishes cleanly");
        returned
    })
    .join()
    .expect("keeper thread joined");

    let returned = shell.accept_return(returned).expect("accept returned era");
    era_fixture::finish_fixture(returned, Value::NIL);
}

/// ALLOCATION A2b concurrent TSan stimulus: eight owners cons 6000 cells each
/// (> 1 cons block per owner) on the production `OwnerReserveHub` (no
/// `test_grants::Arm`) while Main collects continuously, proving Main
/// collections actually ran and granted (`collecting_grants > 0`) while owners
/// were alive, followed by clean typed teardown without a trailing collection.
///
/// `DeferNonCollectingRefillsUntilCollectionForTest` lets each owner receive
/// its initial detached grant immediately, then holds subsequent non-collecting
/// grants until the first real collecting stop grants to a live owner (and
/// automatically disarms afterward so remaining refills exercise both paths).
#[test]
fn a2b_eight_owners_cons_production_hub_concurrent_with_main_gc() {
    let _defer = super::owner_reserve_hub::DeferNonCollectingRefillsUntilCollectionForTest::arm();
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    let gcs_before: usize = eval_printed(&mut ctx, "gcs-done")
        .parse()
        .expect("gcs-done integer");
    let out = eval_printed(
        &mut ctx,
        "(let* ((expect (p4-a1-cons 6000))
                (ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 6000) \"a2b-many\"))
                             '(1 2 3 4 5 6 7 8))))
           (while (memq t (mapcar #'thread-live-p ths))
             (garbage-collect)
             (sleep-for 0.001))
           (mapcar (lambda (th) (equal (thread-join th) expect)) ths))",
    );
    assert_eq!(out, "(t t t t t t t t)");
    let gcs_after: usize = eval_printed(&mut ctx, "gcs-done")
        .parse()
        .expect("gcs-done integer");
    assert!(
        gcs_after > gcs_before,
        "Main must have run collections while owners were alive ({gcs_before} -> {gcs_after})"
    );
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    assert!(
        reserve_stats.grants_issued >= 8,
        "eight concurrent owners must receive production grants: {reserve_stats:?}"
    );
    assert!(
        reserve_stats.collecting_grants > 0,
        "Main collection must have granted to live owners (collecting_grants > 0): {reserve_stats:?}"
    );
    assert_eq!(reserve_stats.refusals_recorded, 0);
    assert_eq!(reserve_stats.ticket_only_escalations, 0);
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// The compiled function behind SYMBOL, with its shared `LazyGnuCode`
/// materialized (a call on Main decodes it).
fn a3_bytecode_of(ctx: &mut Context, symbol: &str) -> neovm_value::value::Value {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    let function = ctx
        .eval_str(&format!("(symbol-function '{symbol})"))
        .expect("symbol-function");
    assert!(
        function.bytecode_data_if_materialized().is_some(),
        "{symbol} is compiled"
    );
    function
}

/// ALLOCATION A3: on the production admission policy (no test flag), an
/// owner's `Cons` and `List` opcodes run owner-locally, bumping from the
/// production `OwnerReserveHub`: the reserve issues grants, and the owner
/// takes far fewer tickets than it conses. RED before A3: the cons body is
/// refused, so it runs whole under one ticket and no grant is ever issued.
#[test]
fn a3_cons_list_bodies_run_owner_locally_on_the_production_policy() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    // `p4-a1-list` nests N deep (`(list i i acc)`), so `equal` keeps N small.
    for (body, n) in [("p4-a1-cons", 6000), ("p4-a1-list", 200)] {
        let tickets_before = ctx
            .parallel_turn_stats_snapshot()
            .map_or(0, |stats| stats.tickets_granted);
        let grants_before = ctx
            .live_era_owner_reserve_stats()
            .map_or(0, |stats| stats.grants_issued);
        let out = eval_printed(
            &mut ctx,
            &format!(
                "(let ((r (p4-run '{body} {n})))
                   (list (equal (car r) ({body} {n})) (car (cdr r))))"
            ),
        );
        assert_eq!(out, "(t t)", "{body}: the owner's list is Main's");
        let tickets = ctx
            .parallel_turn_stats_snapshot()
            .expect("an open era has counters")
            .tickets_granted
            - tickets_before;
        let grants = ctx
            .live_era_owner_reserve_stats()
            .expect("an open era has owner reserve stats")
            .grants_issued
            - grants_before;
        assert!(
            grants > 0,
            "{body}: the owner bumped from production grants"
        );
        assert!(
            tickets < n / 10,
            "{body}: {tickets} tickets for {n} conses: the conses ran owner-locally"
        );
    }
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A3, the generation rule (owner_ports.rs: bump the policy in
/// the commit that widens the owner-local set): a cons body whose memo says
/// "refused" under generation 2 (A3's predecessor, where `Cons`/`List` were
/// refused) reads as cold under the current policy, and the owner's first
/// call re-scans it and admits it. A widening without the bump would keep
/// the stale refusal, and the body would stay on the ticket path.
#[test]
fn a3_a_cons_body_refused_under_generation_two_is_rescanned_and_admitted() {
    use super::super::parallel_exec::owner_ports::{
        CalleeAdmission, MemoAnswer, OWNER_ADMISSION_POLICY, OwnerAdmissionKey,
        memo_answer_for_test, peek_callee_admission,
    };
    use super::super::parallel_exec::plain_reads::ShapeView;
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    use neovm_value::tagged::bytecode::chunk::OwnerAdmissionGeneration;
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(length (p4-a1-cons 3))"), "3");
    let function = a3_bytecode_of(&mut ctx, "p4-a1-cons");
    let bc = function
        .bytecode_data_if_materialized()
        .expect("p4-a1-cons is compiled");
    let lazy = bc.lazy_gnu_code().as_ref().expect("a decoded LazyGnuCode");
    let old = OwnerAdmissionKey {
        policy: OwnerAdmissionGeneration::new(2),
        shape_epoch: 0,
    };
    // SAFETY: a refusal is always a sound answer, and it is generation 2's
    // real answer for a body with `Cons`.
    unsafe { lazy.publish_owner_admission_word(old.word(MemoAnswer::Refused).unwrap()) };
    let table = ctx.plain_table_at_stop();
    let view = ShapeView::Detached {
        clock: table.epoch(),
        table: Some(&table),
    };
    assert!(
        matches!(peek_callee_admission(bc, &view), CalleeAdmission::Cold),
        "a generation-2 refusal reads as unknown under {OWNER_ADMISSION_POLICY:?}"
    );
    let out = eval_printed(
        &mut ctx,
        "(let ((r (p4-run 'p4-a1-cons 300)))
           (list (equal (car r) (p4-a1-cons 300)) (car (cdr r))))",
    );
    assert_eq!(out, "(t t)");
    assert_eq!(
        memo_answer_for_test(bc, OwnerAdmissionKey::current(&ctx.obarray)),
        Some(MemoAnswer::Admitted),
        "the owner's first call re-scanned the body and admitted it"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// ALLOCATION A3 widens allocation only: a body that stores into an
/// existing cons (`setcar`, `ConsFieldWrite`) is still refused, as is the
/// `cons` primitive reached through a call (`AdmissionContext::Primitive`,
/// A3b). The cons bodies are admitted.
#[test]
fn a3_cons_field_writes_and_the_cons_primitive_stay_refused() {
    use super::super::parallel_exec::dispatch::{
        AdmissionContext, admits_owner_slot, primitive_slot_by_name,
    };
    use super::super::parallel_exec::owner_ports::static_ops_admit_for_test as admits_owner_local;
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    // (lambda (c) (setcar c 1) c)
    // Main's calls decode each body, so the predicate sees its instructions.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-a3-setcar (p4-bc 257 '(137 192 160 136 135) [1] 3))
               (list (p4-a3-setcar (list 0)) (length (p4-a1-cons 3)) (length (p4-a1-list 3))))"
        ),
        "((1) 3 3)"
    );
    for (symbol, admitted) in [
        ("p4-a1-cons", true),
        ("p4-a1-list", true),
        ("p4-a3-setcar", false),
    ] {
        let function = a3_bytecode_of(&mut ctx, symbol);
        let bc = function.bytecode_data_if_materialized().expect("compiled");
        assert_eq!(admits_owner_local(bc), admitted, "{symbol}");
    }
    for name in ["cons", "list"] {
        let slot =
            primitive_slot_by_name(name).unwrap_or_else(|| panic!("{name} has a primitive slot"));
        assert!(
            !admits_owner_slot(slot, AdmissionContext::Primitive),
            "the {name} primitive stays ticketed until A3b"
        );
    }
    ctx.green_teardown();
}

/// ALLOCATION A3 under `nmjit`: the parallel SSA compiler has no `Cons`
/// lowering (`classify_opaque_op`), so a cons body is ineligible for owner
/// native code and runs on the serial VM, bumping from the owner's book.
/// Main's own JIT lowers `Cons` (`MirOp::Cons`), but owners never run it.
#[cfg(feature = "jit")]
#[test]
fn a3_cons_bodies_stay_on_the_serial_vm_under_nmjit() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    // Warm the body on Main first, so a Main-side compile has happened.
    assert_eq!(eval_printed(&mut ctx, "(length (p4-a1-cons 3000))"), "3000");
    let before = ctx
        .parallel_turn_stats_snapshot()
        .map_or(0, |stats| stats.nmjit_dispatches);
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let out = eval_printed(
        &mut ctx,
        "(let ((r (p4-run 'p4-a1-cons 3000)))
           (list (equal (car r) (p4-a1-cons 3000)) (car (cdr r))))",
    );
    assert_eq!(out, "(t t)");
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters")
        .nmjit_dispatches;
    assert_eq!(after, before, "no owner native dispatch for a cons body");
    assert!(
        super::owner_local::serial_owner_runs_for_test() > runs_before,
        "the serial VM ran the owner"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Stop-free non-collecting owner cons refill in the allocation-only regime
/// (64 MiB `gc-cons-threshold`, covering 9 x 200k conses = ~28.8 MiB):
///
/// 1. Solo owner (no concurrent peer startup/retirement stops that can freeze
///    `EraConsBlockPool`): all 49 blocks (~9 batches) are served stop-free with
///    strictly zero stopped non-collecting grants and zero `refill_reclaims`.
/// 2. Eight concurrent owners each building a 200,000-cons list: refills are
///    served overwhelmingly stop-free (`stop_free_grants >= 60`) with zero GC
///    collections (`collecting_grants == 0`). Under heavy scheduling slowdown
///    (e.g. TSan), an owner's block miss can legitimately coincide with a peer's
///    unrelated startup/retirement stop (`POLL_STOP_REQUESTED` / pool `Frozen`),
///    piggybacking a bounded number of stopped non-collecting grants/refill
///    reclaims onto those unrelated stops without breaking pool accounting or
///    observable Lisp semantics.
#[test]
fn stop_free_eight_owners_cons_200k_scales_with_zero_non_collecting_refill_stops() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    // Raise gc-cons-threshold well above 9 x 200k conses (~28.8 MiB) BEFORE
    // opening the parallel era to measure the allocation-only regime cleanly.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq gc-cons-threshold (* 64 1024 1024)) (garbage-collect) t)"
        ),
        "t"
    );
    let stress = ctx.gc_stress || std::env::var("NEOVM_GC_STRESS").as_deref() == Ok("1");

    // Phase 1: solo owner with zero concurrent peer stops -> pool never freezes
    // while it has capacity, so stopped non-collecting grants and refill
    // reclaims MUST be strictly zero.
    let solo_out = eval_printed(
        &mut ctx,
        "(let* ((th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 200000) \"sf-solo\"))
                (xs (thread-join th)))
           (list (length xs) (car xs)))",
    );
    assert_eq!(solo_out, "(200000 199999)");
    let solo_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats after solo run");
    if !stress {
        assert!(
            solo_stats.stop_free_grants >= 8,
            "solo owner 200k conses (~49 blocks) must serve all refills stop-free: {solo_stats:?}"
        );
        assert_eq!(
            solo_stats.non_collecting_grants, 0,
            "with no concurrent peer stop freezing the pool, solo owner must take 0 stopped non-collecting grants: {solo_stats:?}"
        );
        assert_eq!(
            solo_stats.refill_reclaims, 0,
            "with no concurrent peer stop freezing the pool, solo owner must take 0 stopped refill reclaims: {solo_stats:?}"
        );
        assert_eq!(
            solo_stats.collecting_grants, 0,
            "allocation-only 64 MiB budget must not trigger GC collections: {solo_stats:?}"
        );
    }

    // Phase 2: 8 concurrent owners x 200k conses.
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 200000) \"sf-200k\"))
                             '(1 2 3 4 5 6 7 8)))
                (res (mapcar #'thread-join ths)))
           (mapcar (lambda (xs) (list (length xs) (car xs))) res))",
    );
    assert_eq!(
        out,
        "((200000 199999) (200000 199999) (200000 199999) (200000 199999) (200000 199999) (200000 199999) (200000 199999) (200000 199999))"
    );
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    if !stress {
        let stop_free_delta = reserve_stats.stop_free_grants - solo_stats.stop_free_grants;
        let non_collecting_delta =
            reserve_stats.non_collecting_grants - solo_stats.non_collecting_grants;
        let refill_reclaims_delta = reserve_stats.refill_reclaims - solo_stats.refill_reclaims;
        assert!(
            stop_free_delta >= 60,
            "8 owners x 200k conses must serve refills stop-free: delta={stop_free_delta} stats={reserve_stats:?}"
        );
        assert!(
            non_collecting_delta <= 8,
            "at most bounded peer startup/retirement stop overlaps may fall back to stopped non-collecting grants: delta={non_collecting_delta} stats={reserve_stats:?}"
        );
        assert!(
            refill_reclaims_delta <= non_collecting_delta,
            "every stopped refill reclaim must correspond to a stopped non-collecting grant (peer-stop Frozen overlap only): reclaims={refill_reclaims_delta} non_collecting={non_collecting_delta} stats={reserve_stats:?}"
        );
        assert_eq!(
            reserve_stats.collecting_grants, 0,
            "allocation-only 64 MiB budget must not trigger GC collections: {reserve_stats:?}"
        );
    }
    assert_eq!(reserve_stats.refusals_recorded, 0);
    assert_eq!(reserve_stats.ticket_only_escalations, 0);
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Deterministic regression (#22467 / G6 review N2): `try_refill_owner_cons_stop_free`
/// must only treat stop/shutdown poll bits (`POLL_STOP_REQUESTED | POLL_CLOSING`)
/// as `Frozen`. Transient non-stop poll bits (`POLL_QUIT_PENDING`,
/// `POLL_SIGNAL_PENDING`) do not freeze the pool and must still serve stop-free
/// grants.
#[test]
fn stop_free_refill_ignores_non_stop_poll_bits_and_freezes_on_stop_or_closing() {
    use crate::emacs_core::eval::world::{ParallelHeapEraWorldExt, WorldEra};
    use neovm_value::tagged::gc::{
        Gen1Admission, OwnerEraReserve, PlainSymbolBacking, StopFreeRefillOutcome,
    };
    use neovm_value::test_support::authority::take_legacy_roots_for_test;

    if std::env::var("NEOVM_GC_STRESS").as_deref() == Ok("1") {
        return;
    }
    let _harness = crate::test_utils::unit_harness();

    Context::try_with_test_symbol_backing_init_era(
        PlainSymbolBacking::Unprojected,
        |_, _| {},
        |mut proof, _| {
            let frozen = take_legacy_roots_for_test(&mut proof).unwrap();
            let (collector, keeper) = proof.finish().unwrap();
            let admitted = Gen1Admission::check(collector);
            let era = WorldEra::admit_rooted(admitted, keeper, frozen).unwrap();
            let mut owner = era
                .register(1, 1)
                .unwrap()
                .activate(era.heap_identity(), 1)
                .unwrap();
            let entry = owner.entry();
            let mut book = OwnerEraReserve::for_registration(owner.key());

            // 1. Non-stop bit `POLL_QUIT_PENDING` must NOT report `Frozen`.
            entry.set_quit_pending();
            assert_eq!(
                owner.try_refill_owner_cons_stop_free(&mut book, 1),
                Ok(StopFreeRefillOutcome::Granted { blocks: 1 }),
                "POLL_QUIT_PENDING must not freeze stop-free refill"
            );
            entry.clear_quit_pending();

            // 2. Non-stop bit `POLL_SIGNAL_PENDING` must NOT report `Frozen`.
            entry.set_signal_pending();
            assert_eq!(
                owner.try_refill_owner_cons_stop_free(&mut book, 1),
                Ok(StopFreeRefillOutcome::Granted { blocks: 1 }),
                "POLL_SIGNAL_PENDING must not freeze stop-free refill"
            );
            entry.clear_signal_pending();

            // 3. `POLL_STOP_REQUESTED` MUST report `Frozen`.
            owner.enter_native(&[]).unwrap();
            let _req = era.rendezvous().request().unwrap();
            assert_eq!(
                owner.try_refill_owner_cons_stop_free(&mut book, 1),
                Ok(StopFreeRefillOutcome::Frozen),
                "POLL_STOP_REQUESTED must freeze stop-free refill"
            );
            let mut stopped = era.stop().unwrap();
            stopped.trace(|_, _| Ok(())).unwrap();
            stopped.complete().unwrap();
            let _ = owner.leave_native().unwrap();

            // 4. `POLL_CLOSING` MUST report `Frozen`.
            entry.set_closing();
            assert_eq!(
                owner.try_refill_owner_cons_stop_free(&mut book, 1),
                Ok(StopFreeRefillOutcome::Frozen),
                "POLL_CLOSING must freeze stop-free refill"
            );

            // Reclaim the book's lease cleanly before era teardown.
            let reg = owner.key().registration();
            owner.enter_native(&[]).unwrap();
            let mut stopped = era.stop().unwrap();
            era.reclaim_owner_cons_registrations_stopped(&stopped, &[reg])
                .unwrap();
            stopped.trace(|_, _| Ok(())).unwrap();
            stopped.complete().unwrap();
            let _ = owner.leave_native().unwrap();
            drop(book);
            owner.retire_rooted(&[]).unwrap();
            let (collector, keeper) = era.finish().unwrap();
            drop(collector);
            drop(keeper);
        },
    )
    .unwrap();
}

/// Stop-free pacing budget exhaustion: with a tight `gc-cons-threshold`
/// (256 KiB, ~4 cons blocks), owners refill stop-free until the atomic pacing
/// budget runs out, then fall back to the stopped path which triggers real
/// keeper-coordinated GC collections (`gc_collections()` and
/// `collecting_grants` advance) and refreshes the pacing budget for subsequent
/// stop-free refills.
#[test]
fn stop_free_budget_exhaustion_triggers_real_collection_and_refreshes_budget() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    // Tighten gc-cons-threshold BEFORE opening the parallel era so the era's
    // initial stop-free budget starts at ~256 KiB (~4 cons blocks).
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq gc-cons-threshold 262144 gc-cons-percentage 0.0) (garbage-collect) t)"
        ),
        "t"
    );
    let collections_before = ctx.tagged_heap.gc_collections();
    // 4 owners x 40,000 conses = 160,000 conses (~2.56 MB >> 256 KiB threshold).
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 40000) \"sf-budget\"))
                             '(1 2 3 4)))
                (res (mapcar #'thread-join ths)))
           (mapcar (lambda (xs) (list (length xs) (car xs))) res))",
    );
    assert_eq!(
        out,
        "((40000 39999) (40000 39999) (40000 39999) (40000 39999))"
    );
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    if !ctx.gc_stress && std::env::var("NEOVM_GC_STRESS").as_deref() != Ok("1") {
        assert!(
            reserve_stats.stop_free_grants > 0,
            "stop-free refills must serve blocks within each cycle's pacing budget: {reserve_stats:?}"
        );
        assert!(
            reserve_stats.collecting_grants > 0,
            "exhausting stop-free pacing budget must trigger collecting stops: {reserve_stats:?}"
        );
    }
    assert_eq!(reserve_stats.refusals_recorded, 0);
    assert_eq!(reserve_stats.ticket_only_escalations, 0);
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
    let collections_after = ctx.tagged_heap.gc_collections();
    assert!(
        collections_after > collections_before,
        "exhausting stop-free pacing budget must trigger real GC collections ({collections_before} -> {collections_after})"
    );
}

/// Unadopted-block escape audit (Condition 1): owner-born conses allocated
/// from unadopted stop-free blocks reach Main BEFORE the next GC via:
/// 1. `thread-join`,
/// 2. a real mutex+condvar channel queue (while the relay worker stays alive),
/// 3. a real mutex-protected shared variable (while the relay worker stays alive), and
/// 4. a live owner publishing directly to a shared variable without retiring.
///
/// Main runs `consp`, `eq`, `prin1-to-string`, and `setcar` on every escaped
/// cons BEFORE any collection occurs, then runs `(garbage-collect)` and
/// verifies every mutated cons list survives intact.
#[test]
fn stop_free_unadopted_cons_escapes_to_main_before_next_stop_via_join_channel_and_mutex() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq gc-cons-threshold (* 64 1024 1024))
               (garbage-collect)
               (setq p4-sf-ch-mx (make-mutex \"sf-ch-mx\"))
               (setq p4-sf-ch-ready (make-condition-variable p4-sf-ch-mx \"sf-ch-ready\"))
               (setq p4-sf-ch-done (make-condition-variable p4-sf-ch-mx \"sf-ch-done\"))
               (setq p4-sf-ch-queue nil)
               (setq p4-sf-ch-release nil)
               (setq p4-sf-sh-mx (make-mutex \"sf-sh-mx\"))
               (setq p4-sf-sh-ready (make-condition-variable p4-sf-sh-mx \"sf-sh-ready\"))
               (setq p4-sf-sh-done (make-condition-variable p4-sf-sh-mx \"sf-sh-done\"))
               (setq p4-sf-sh-release nil)
               (setq p4-sf-shared nil)
               (setq p4-sf-direct nil)
               ;; Admitted byte-code wrapper: (lambda (cb n) (funcall cb (p4-a1-cons n)))
               ;; Allocates 5000 conses owner-locally via stop-free blocks, then calls `cb`.
               (fset 'p4-sf-alloc-then (p4-bc 514 '(1 192 2 33 33 135) [p4-a1-cons] 5))
               (p4-sf-alloc-then #'identity 1)
               (fset 'p4-sf-pub-direct
                     (lambda (xs)
                       (setq p4-sf-direct xs)
                       (p4-loop-rem 20000)
                       xs))
               t)"
        ),
        "t"
    );
    let gcs_before: usize = eval_printed(&mut ctx, "gcs-done")
        .parse()
        .expect("gcs-done integer");
    let escape_src = "(let* (;; (1) Escape via thread-join (5000 conses > 1 block = 2 stop-free blocks)
                (th-join (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 5000) \"sf-esc-join\"))
                ;; (2) Escape via real mutex+condvar channel queue (relay keeps owner-born cons live)
                (_ (setq p4-sf-ch-alloc
                         (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 5000) \"sf-esc-ch-alloc\")))
                (th-chan-relay (make-thread
                                 (lambda ()
                                   (let ((xs (thread-join p4-sf-ch-alloc)))
                                     (mutex-lock p4-sf-ch-mx)
                                     (setq p4-sf-ch-queue (cons xs p4-sf-ch-queue))
                                     (condition-notify p4-sf-ch-ready)
                                     (while (null p4-sf-ch-release)
                                       (condition-wait p4-sf-ch-done))
                                     (mutex-unlock p4-sf-ch-mx)
                                     'chan-ok))
                                 \"sf-esc-ch-relay\"))
                ;; (3) Escape via real mutex-protected shared var
                (_ (setq p4-sf-sh-alloc
                         (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 5000) \"sf-esc-sh-alloc\")))
                (th-sh-relay (make-thread
                               (lambda ()
                                 (let ((xs (thread-join p4-sf-sh-alloc)))
                                   (mutex-lock p4-sf-sh-mx)
                                   (setq p4-sf-shared xs)
                                   (condition-notify p4-sf-sh-ready)
                                   (while (null p4-sf-sh-release)
                                     (condition-wait p4-sf-sh-done))
                                   (mutex-unlock p4-sf-sh-mx)
                                   'shared-ok))
                               \"sf-esc-sh-relay\"))
                ;; (4) Escape directly from a still-live parallel owner into a shared var
                (th-direct (neomacs-make-parallel-thread
                             (p4-thunk 'p4-sf-alloc-then 'p4-sf-pub-direct 5000)
                             \"sf-esc-direct\"))
                (from-join (thread-join th-join))
                (from-chan (progn
                             (mutex-lock p4-sf-ch-mx)
                             (while (null p4-sf-ch-queue)
                               (condition-wait p4-sf-ch-ready))
                             (let ((v (car p4-sf-ch-queue)))
                               (setq p4-sf-ch-queue (cdr p4-sf-ch-queue))
                               (mutex-unlock p4-sf-ch-mx)
                               v)))
                (from-shared (progn
                               (mutex-lock p4-sf-sh-mx)
                               (while (null p4-sf-shared)
                                 (condition-wait p4-sf-sh-ready))
                               (let ((v p4-sf-shared))
                                 (mutex-unlock p4-sf-sh-mx)
                                 v)))
                (from-direct (progn
                               (while (null p4-sf-direct)
                                 (thread-yield))
                               p4-sf-direct))
                (gcs-before-ops gcs-done)
                ;; Exercise consp, eq, print (prin1-to-string), setcar on ALL
                ;; four unadopted owner-born conses BEFORE any GC!
                (join-ok (let ((p (prin1-to-string (list (car from-join) (car (cdr from-join))))))
                           (setcar from-join 'mutated-join)
                           (and (consp from-join)
                                (eq from-join from-join)
                                (string-equal p \"(4999 4998)\")
                                (eq (car from-join) 'mutated-join)
                                (= (length from-join) 5000))))
                (chan-ok (let ((p (prin1-to-string (list (car from-chan) (car (cdr from-chan))))))
                           (setcar from-chan 'mutated-chan)
                           (and (consp from-chan)
                                (eq from-chan from-chan)
                                (string-equal p \"(4999 4998)\")
                                (eq (car from-chan) 'mutated-chan)
                                (= (length from-chan) 5000))))
                (shared-ok (let ((p (prin1-to-string (list (car from-shared) (car (cdr from-shared))))))
                             (setcar from-shared 'mutated-shared)
                             (and (consp from-shared)
                                  (eq from-shared from-shared)
                                  (string-equal p \"(4999 4998)\")
                                  (eq (car from-shared) 'mutated-shared)
                                  (= (length from-shared) 5000))))
                (direct-ok (let ((p (prin1-to-string (list (car from-direct) (car (cdr from-direct))))))
                             (setcar from-direct 'mutated-direct)
                             (and (consp from-direct)
                                  (eq from-direct from-direct)
                                  (string-equal p \"(4999 4998)\")
                                  (eq (car from-direct) 'mutated-direct)
                                  (= (length from-direct) 5000))))
                (gcs-after-ops gcs-done))
           ;; Release the two still-live relay workers and join all threads.
           (mutex-lock p4-sf-ch-mx)
           (setq p4-sf-ch-release t)
           (condition-notify p4-sf-ch-done)
           (mutex-unlock p4-sf-ch-mx)
           (mutex-lock p4-sf-sh-mx)
           (setq p4-sf-sh-release t)
           (condition-notify p4-sf-sh-done)
           (mutex-unlock p4-sf-sh-mx)
           (thread-join th-chan-relay)
           (thread-join th-sh-relay)
           (thread-join th-direct)
           ;; Now force real STW collection (adopting all stop-free blocks &
           ;; verifying all 4 mutated lists survive intact).
           (garbage-collect)
           (list join-ok chan-ok shared-ok direct-ok
                 (= gcs-before-ops gcs-after-ops)
                 (eq (car from-join) 'mutated-join)
                 (eq (car from-chan) 'mutated-chan)
                 (eq (car from-shared) 'mutated-shared)
                 (eq (car from-direct) 'mutated-direct)
                 (= (length from-join) 5000)
                 (= (length from-chan) 5000)
                 (= (length from-shared) 5000)
                 (= (length from-direct) 5000)))";
    let out = eval_printed(
        &mut ctx,
        &format!("(condition-case e {escape_src} (error (list 'ESCAPE-ERR e)))"),
    );
    let gc_stress = ctx.gc_stress || std::env::var("NEOVM_GC_STRESS").as_deref() == Ok("1");
    if gc_stress {
        assert!(
            out == "(t t t t t t t t t t t t t)" || out == "(t t t t nil t t t t t t t t)",
            "under GC_STRESS all escape and post-GC invariants must hold (only gcs-before-ops==gcs-after-ops may differ): {out}"
        );
    } else {
        assert_eq!(out, "(t t t t t t t t t t t t t)");
    }
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    if !gc_stress {
        // Multi-owner invariant matching `stop_free_cons_refill_avoids_stops_and_respects_budget`
        // (Phase 2 above): all 4 escape owners allocate via stop-free grants
        // (`stop_free_grants >= 4`) with zero collecting grants and zero refusals.
        // Because this test runs 4 concurrent owners alongside 2 green relay
        // threads and `th-direct`'s World-ticket escape (`setq p4-sf-direct`),
        // an owner's 2nd block refill can legitimately overlap a peer's
        // non-collecting stop (`POLL_STOP_REQUESTED` / `era_cons_pool` `Frozen`,
        // see `token.rs:353-357,382`), falling back to a stopped non-collecting
        // grant that reclaims its spent 1st lease (`owner_reserve_hub.rs:382-388`).
        assert!(
            reserve_stats.stop_free_grants >= 4,
            "all 4 escape owners must have allocated via stop-free grants: {reserve_stats:?}"
        );
        assert!(
            reserve_stats.non_collecting_grants <= 4,
            "at most bounded peer-stop Frozen overlaps across 4 owners may take stopped non-collecting grants: {reserve_stats:?}"
        );
        assert!(
            reserve_stats.refill_reclaims <= reserve_stats.non_collecting_grants,
            "every stopped refill reclaim must correspond to a stopped non-collecting grant (peer-stop Frozen overlap only): {reserve_stats:?}"
        );
        assert_eq!(
            reserve_stats.collecting_grants, 0,
            "64 MiB threshold escape test must take zero collecting grants: {reserve_stats:?}"
        );
        assert_eq!(
            reserve_stats.refusals_recorded, 0,
            "escape test must record zero reserve refusals: {reserve_stats:?}"
        );
    }
    let gcs_after: usize = eval_printed(&mut ctx, "gcs-done")
        .parse()
        .expect("gcs-done integer");
    assert!(
        gcs_after > gcs_before,
        "trailing garbage-collect must advance gcs-done ({gcs_before} -> {gcs_after})"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Condition 3 stress target: N=8 parallel owners allocate cons lists and
/// share them concurrently through a shared vector AND via `thread-join` while
/// Main inspects, mutates (`setcar`), and collects.
/// Exercises stop-free allocation, unadopted-cons escapes, tenured->young
/// remembered barriers, and `NEOVM_GC_STRESS=1` + `debug_assertions` x100.
#[test]
fn stop_free_n8_allocate_and_share_survives_collections() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq p4-sf-n8-vec (make-vector 8 nil))
               (fset 'p4-sf-share-slot
                     (lambda (idx xs)
                       (aset p4-sf-n8-vec idx xs)
                       xs))
               ;; Admitted byte-code wrapper: (lambda (idx n) (p4-sf-share-slot idx (p4-a1-cons n)))
               (fset 'p4-sf-alloc-then-share
                     (p4-bc 514 '(193 2 192 3 33 34 135) [p4-a1-cons p4-sf-share-slot] 6))
               (p4-sf-alloc-then-share 0 1)
               (aset p4-sf-n8-vec 0 nil)
               t)"
        ),
        "t"
    );
    let out = eval_printed(
        &mut ctx,
        "(let* ((expect (p4-a1-cons 6000))
                (ths (mapcar (lambda (idx)
                               (neomacs-make-parallel-thread
                                 (p4-thunk 'p4-sf-alloc-then-share idx 6000)
                                 (format \"sf-share-%d\" idx)))
                             '(0 1 2 3 4 5 6 7))))
           (while (memq t (mapcar #'thread-live-p ths))
             (let ((i 0))
               (while (< i 8)
                 (let ((v (aref p4-sf-n8-vec i)))
                   (if (consp v)
                       (setcar v (car v))))
                 (setq i (1+ i))))
             (garbage-collect)
             (sleep-for 0.001))
           (let ((joined (mapcar #'thread-join ths))
                 (i 0)
                 (ok t))
             (garbage-collect)
             (while (< i 8)
               (let ((j (nth i joined))
                     (s (aref p4-sf-n8-vec i)))
                 (if (null (and (eq j s) (equal j expect)))
                     (setq ok nil)))
               (setq i (1+ i)))
             ok))",
    );
    assert_eq!(out, "t");
    let reserve_stats = ctx
        .live_era_owner_reserve_stats()
        .expect("open era has owner reserve stats");
    assert_eq!(reserve_stats.refusals_recorded, 0);
    assert_eq!(reserve_stats.ticket_only_escalations, 0);
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Shared pacing budget (single source of truth across Main and parallel
/// owners): with `gc-cons-threshold = 800000` (`gc-cons-percentage = 0.0`),
/// Main allocates 35,000 conses (560 KB < 800 KB) concurrently with 2 parallel
/// owners allocating 15,000 conses each (480 KB total < 800 KB). Neither side
/// reaches 800 KB alone, yet their combined 1,040 KB exceeds one threshold
/// plus bounded block-tail slack (at most 2 x 65,536 B = 131,072 B across the
/// 2 owners, total ceiling 931,072 B << 1,040,000 B << 2 x 800,000 B) and
/// MUST trigger at least one real GC.
#[test]
fn stop_free_shared_pacing_budget_charges_main_and_owners_concurrently() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (p4-a1-cons 1)
               ;; Open the parallel era first so both Main and owners run under
               ;; the shared EraPoolShared pacing budget from the start.
               (thread-join (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 1) \"sf-open\"))
               (setq gc-cons-threshold 800000 gc-cons-percentage 0.0)
               (garbage-collect)
               t)"
        ),
        "t"
    );
    let collections_before = ctx.tagged_heap.gc_collections();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (list (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 15000) \"sf-p1\")
                          (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 15000) \"sf-p2\")))
                ;; Main concurrently allocates 35,000 conses (560 KB < 800 KB).
                (main-xs (p4-a1-cons 35000))
                (res (mapcar #'thread-join ths)))
           ;; Force one final safepoint after joins so any pending shared-budget
           ;; exhaustion observed on Main triggers collection deterministically.
           (setq p4-sf-shared-keep (cons main-xs res))
           (list (length main-xs) (length (car res)) (length (car (cdr res)))))",
    );
    assert_eq!(out, "(35000 15000 15000)");
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
    let collections_after = ctx.tagged_heap.gc_collections();
    assert!(
        collections_after > collections_before,
        "shared pacing budget (800,000 B) must trigger a real GC when Main (560 KB) + 2 owners (480 KB) together exceed 1x threshold + bounded block-tail slack: gc_collections {collections_before}->{collections_after}"
    );
}

/// Escape coverage for old-owner -> unadopted-cons edges followed by minor
/// collection: promotes an old cons cell and an old vector before the era,
/// lets a parallel owner allocate an unadopted stop-free cons list, links both
/// old owners to that unadopted cons BEFORE any stop, drops all direct roots
/// to the unadopted cons, triggers allocation-driven collection, and verifies
/// both old owners retain the exact 5000-cons list intact (under normal mode
/// and `NEOVM_GC_STRESS=1`).
#[test]
fn stop_free_old_owner_edge_to_unadopted_cons_survives_minor_collection() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (p4-a1-cons 1)
               (setq p4-sf-old-cons (cons 'init-car 'init-cdr))
               (setq p4-sf-old-vec (make-vector 2 'init-slot))
               ;; Promote both owners to tenured/old before opening the era.
               (garbage-collect)
               (garbage-collect)
               (setq gc-cons-threshold (* 64 1024 1024) gc-cons-percentage 0.0)
               (garbage-collect)
               t)"
        ),
        "t"
    );
    let gc_stress = ctx.gc_stress || std::env::var("NEOVM_GC_STRESS").as_deref() == Ok("1");
    let out = eval_printed(
        &mut ctx,
        "(let ((gcs0 gcs-done))
           (let* ((th (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 5000) \"sf-old-edge\"))
                  (escaped (thread-join th))
                  (gcs-at-link gcs-done))
             ;; Link tenured old-cons and old-vec to the unadopted stop-free
             ;; cons BEFORE any stop/GC, then drop `escaped` on let exit.
             (setcar p4-sf-old-cons escaped)
             (aset p4-sf-old-vec 0 escaped)
             (setq p4-sf-link-no-gc (= gcs0 gcs-at-link)))
           ;; Lower threshold and allocate fresh garbage on Main to trigger a
           ;; real allocation-driven collection (not only explicit major GC).
           (setq gc-cons-threshold 65536 gc-cons-percentage 0.0)
           (let ((gcs-pre-alloc gcs-done)
                 (i 0))
             (while (< i 12000)
               (cons i nil)
               (setq i (1+ i)))
             (let ((c (car p4-sf-old-cons))
                   (v (aref p4-sf-old-vec 0)))
               (list p4-sf-link-no-gc
                     (> gcs-done gcs-pre-alloc)
                     (eq c v)
                     (consp c)
                     (= (length c) 5000)
                     (= (car c) 4999)))))",
    );
    if gc_stress {
        assert!(
            out == "(t t t t t t)" || out == "(nil t t t t t)",
            "under GC_STRESS old->unadopted edge must survive collection intact: {out}"
        );
    } else {
        assert_eq!(out, "(t t t t t t)");
    }
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Live threshold updates on Main immediately propagate to `EraPoolShared`
/// BEFORE the next owner stop-free refill: open the era with a 64 MiB budget,
/// then lower `gc-cons-threshold` to 256 KiB via `setq` on Main WITHOUT
/// calling `(garbage-collect)` first, spawn parallel allocating owners, and
/// verify real collection fires promptly.
#[test]
fn stop_free_threshold_change_on_main_updates_pool_budget_before_next_refill() {
    let mut ctx = with_prelude();
    a1_define(&mut ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (p4-a1-cons 1)
               (setq gc-cons-threshold (* 64 1024 1024) gc-cons-percentage 0.0)
               (garbage-collect)
               ;; Open the parallel era while threshold is 64 MiB.
               (thread-join (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 100) \"sf-hi\"))
               ;; Lower threshold on Main WITHOUT calling (garbage-collect).
               (setq gc-cons-threshold 262144 gc-cons-percentage 0.0)
               t)"
        ),
        "t"
    );
    let collections_before = ctx.tagged_heap.gc_collections();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (list (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 30000) \"sf-lo-1\")
                          (neomacs-make-parallel-thread (p4-thunk 'p4-a1-cons 30000) \"sf-lo-2\")))
                (res (mapcar #'thread-join ths)))
           (mapcar #'length res))",
    );
    assert_eq!(out, "(30000 30000)");
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
    let collections_after = ctx.tagged_heap.gc_collections();
    assert!(
        collections_after > collections_before,
        "lowering gc-cons-threshold on Main inside an open era must update the shared pool budget before the next owner refill ({collections_before} -> {collections_after})"
    );
}

/// A `garbage-collect` call, `(setq p4-yw t)`, then an N-step loop summing
/// `(% i 7)`, returning `(cons SUM '(7 . 8))` (hand-assembled); for N = 1000
/// the sum is 2997.
const P4_YW_BODY: &str = "(fset 'p4-yw-body (p4-bc 257 '(193 32 136 194 195 66 196 137 197 16 137 4 87 131 27 0 1 1 194 166 92 178 2 84 130 10 0 1 3 66 135) [p4-yw garbage-collect 7 8 0 t] 7))";

/// Start a parallel owner running `p4-cell-spin` (chunks of `p4-loop-rem`
/// over 2000 steps until Main sets the car of `p4-cell`). Then Main yields
/// 2000 times inside one evaluation, with 50 us windows, until a batch shows
/// the owner parked at SITE (it has started); then, in one of up to ten more
/// full batches, the owner must park at SITE at least three times. Then Main
/// stops the owner and joins it.
///
/// Each park after the first needs the owner to have run again since the
/// previous one. Inside one Lisp loop that only yields, nothing but a yield
/// that ends Main's interval for the parked owner gives it that run (step
/// (b)'s window). So the row fails on a yield that keeps the interval. Both
/// conditions matter: one evaluation, because an evaluation boundary can
/// itself release the owner (a mutation run with yields that kept the
/// interval passed when each yield was its own evaluation), and an owner that
/// runs until stopped, so no fixed amount of work can finish inside one window
/// before the asserted park (seen on macmini arm64 with the earlier rows).
fn main_yields_release_an_owner_parked_at(
    ctx: &mut Context,
    site: super::super::parallel_exec::owner_ports::ParkSiteForTest,
    label: &str,
) {
    use super::super::parallel_exec::owner_ports::parks_for_test;
    define_stoppable_spin(ctx);
    ctx.set_yield_window_quantum_for_test(std::time::Duration::from_micros(50));
    assert_eq!(
        eval_printed(
            ctx,
            &format!(
                "(progn (defvar p4-site-th nil) (setq p4-cell (list nil))
                   (setq p4-site-th (neomacs-make-parallel-thread (p4-thunk 'p4-cell-spin p4-cell 2000) \"{label}\"))
                   (neomacs-thread-parallel-p p4-site-th))"
            )
        ),
        "t",
        "the owner was admitted"
    );
    // Batches of 2000 yields in which the owner never parks mean the owner
    // thread had not started yet (seen on a loaded x86 host: the batch took
    // 67 ms). The first batch with a park only shows that it has started:
    // when the owner starts late in a batch, few yields are left after its
    // first park (seen at load 40: one park). The next full batch must show
    // three or more parks: one park per batch is what a yield that keeps the
    // interval gives (the stop at the batch's start).
    let batch = |ctx: &mut Context| {
        let before = parks_for_test(site);
        assert_eq!(
            eval_printed(
                ctx,
                "(let ((k 0)) (while (< k 2000) (thread-yield) (setq k (1+ k))) k)"
            ),
            "2000"
        );
        parks_for_test(site) - before
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while batch(ctx) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the owner never parked at {site:?}"
        );
    }
    // A loaded host can starve the owner for a whole batch (seen at load 40:
    // zero parks in the batch after the warm-up). Up to ten full
    // batches are measured, and the first with three or more parks passes;
    // under the mutation no batch can show more than one.
    let mut parks = 0;
    for _ in 0..10 {
        parks = batch(ctx);
        if parks >= 3 {
            break;
        }
    }
    assert_eq!(
        eval_printed(ctx, "(progn (setcar p4-cell t) (thread-join p4-site-th))"),
        "2000",
        "the owner stopped on its flag"
    );
    assert!(
        parks >= 3,
        "in ten batches of 2000 Main yields the owner parked at most {parks} times at {site:?} per batch, wanted 3 or more"
    );
}

/// The serial VM's owner mode (`SerialOwnerPort::stop_or_interrupt`, its
/// back-edge poll): Main's yields keep releasing an owner parked there.
#[test]
fn main_thread_yield_ends_its_interval_for_an_owner_parked_on_a_held_stop() {
    use super::super::parallel_exec::owner_ports::ParkSiteForTest;
    let mut ctx = with_prelude();
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    main_yields_release_an_owner_parked_at(&mut ctx, ParkSiteForTest::SerialVm, "yw-serial");
    assert!(
        super::owner_local::serial_owner_runs_for_test() > runs_before,
        "the serial VM ran the owner"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// The `nmjit` safepoint: Main compiles `p4-loop-rem` first (`p4-yw-sum`
/// 3000 x 2000), so the owner's calls run natively and it parks at the
/// compiled loop's safepoints.
#[cfg(feature = "jit")]
#[test]
fn main_thread_yield_ends_its_interval_for_an_owner_parked_at_an_nmjit_safepoint() {
    use super::super::parallel_exec::owner_ports::ParkSiteForTest;
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-yw-sum", "p4-loop-rem");
    // Open the era (an owner admission) and compile the loop on Main.
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p4-loop-rem 1)"), "(0 t)");
    let _ = eval_printed(&mut ctx, "(p4-yw-sum 3000 2000)");
    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    main_yields_release_an_owner_parked_at(&mut ctx, ParkSiteForTest::Nmjit, "yw-nmjit");
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
    assert!(
        after.nmjit_dispatches > before.nmjit_dispatches,
        "the owner ran the compiled loop: {after:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Blocking points hand an owner parked on the held stop its turn too, with
/// no parked-owner hand-back involved: a Main that waits in `sleep-for`
/// ends its interval (the era transfer's Case (i)), so the stop is released
/// and the owner runs (GNU releases the global lock in every blocking wait,
/// thread.c `thread_select`). The same owner as the serial row; Main sleeps
/// 1 ms per iteration instead of yielding.
#[test]
fn main_sleep_for_ends_its_interval_for_an_owner_parked_on_a_held_stop() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            &format!(
                "(progn (defvar p4-yw nil) {P4_YW_BODY}
                   (fset 'p4-yw-spin (p4-bc 257 '(192 1 33 136 193 194 33 135) [p4-loop-rem p4-yw-body 1000] 3))
                   (p4-yw-spin 1))"
            )
        ),
        "(2997 7 . 8)"
    );
    let out = eval_printed(
        &mut ctx,
        "(progn (setq p4-yw nil)
           (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-yw-spin 300000) \"yw-sleep\")) (k 0))
             (while (and (null p4-yw) (< k 20000)) (sleep-for 0.001) (setq k (1+ k)))
             (list p4-yw (< k 20000) (thread-join th) (neomacs-thread-parallel-p th))))",
    );
    assert_eq!(
        out, "(t t (2997 7 . 8) t)",
        "the owner's flag appeared while Main slept"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// The park signal counts only on a poll's stop path, keeps the count
/// across the park, and drops it on return, on error and on unwind (lead: a
/// count left behind would make every later Main `thread-yield` give its
/// interval back for nobody). It never touches the waiter bit Main's quit
/// polls read. Drives `ParkSignal::poll`, the body of
/// `OwnerSerial::poll_running`, with a stand-in for the poll.
#[test]
fn a_park_signal_is_raised_only_by_a_parking_poll_and_dropped_on_unwind() {
    use super::driver_core::RingWaiter;
    use super::keeper_driver::ParkSignal;
    use neovm_value::tagged::gc::RendezvousError;
    let waiter = RingWaiter::new_for_test();
    let signal = ParkSignal::for_test(&waiter);
    let quiet = |waiter: &RingWaiter| (waiter.owner_parked(), waiter.load_bits());
    // The fast path (and a non-targeting stop): the batch is never called.
    assert_eq!(signal.poll((), |(), _batch| 7, || Ok(Vec::new())), 7);
    assert_eq!(quiet(&waiter), (false, 0));
    // The stop path: counted from the batch until the poll returns, even
    // when `acknowledge`'s Busy retry reuses the batch; the bits stay clear.
    let seen = signal.poll(
        (),
        |(), batch| {
            let _ = batch();
            let _ = batch();
            (waiter.owner_parked(), waiter.load_bits())
        },
        || Ok(Vec::new()),
    );
    assert_eq!(seen, (true, 0));
    assert_eq!(quiet(&waiter), (false, 0));
    // Two owners parked at once: the count, not a flag.
    let outer = signal.poll(
        (),
        |(), batch| {
            let _ = batch();
            signal.poll(
                (),
                |(), inner| {
                    let _ = inner();
                    waiter.owner_parked()
                },
                || Ok(Vec::new()),
            ) && waiter.owner_parked()
        },
        || Ok(Vec::new()),
    );
    assert!(outer);
    assert_eq!(quiet(&waiter), (false, 0));
    // A batch that fails (the poll returns before `acknowledge`).
    let failed = signal.poll(
        (),
        |(), batch| batch().map(|_| ()),
        || Err(RendezvousError::Capacity),
    );
    assert_eq!(failed, Err(RendezvousError::Capacity));
    assert_eq!(quiet(&waiter), (false, 0));
    // An unwind out of the parked poll.
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        signal.poll(
            (),
            |(), batch| -> () {
                let _ = batch();
                panic!("a parked poll unwinds")
            },
            || Ok(Vec::new()),
        )
    }));
    assert!(unwound.is_err());
    assert_eq!(quiet(&waiter), (false, 0));
}

/// #45 step 1 (A): a compiled Main caller loop calls a tiny straight-line
/// leaf without leaving native code. `p4-tl-main` is the `s3b_sum_caller`
/// loop (`(lambda (a b) ... (setq s (+ s (p4-add1 b))) ...)`); `p4-add1` is
/// `(lambda (x) (1+ x))`, two ops, below the `>= 32`-op straight-line compile
/// threshold, so today it is never compiled, never bound as a `DirectCall`
/// target, and every call leaves native code through `on_call`
/// (`nmjit_call_transitions`) to be interpreted. With an owner alive the
/// legacy JIT is withdrawn, so this is Main's only native tier (the
/// `yw-main-loop` CLI harness: 95450 transitions for 200000 calls).
#[cfg(feature = "jit")]
#[test]
fn main_native_caller_calls_a_tiny_leaf_without_leaving_native_code() {
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-tl-main", "p4-add1");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-tl-th nil)
                    (setq p4-tl-th (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 4000000000) \"tl\"))
                    (neomacs-thread-parallel-p p4-tl-th))"
        ),
        "t"
    );
    // Warm: the caller reaches its hot threshold and runs natively.
    assert_eq!(eval_printed(&mut ctx, "(p4-tl-main 5000 1)"), "10000");
    let stats = |ctx: &mut Context| ctx.parallel_turn_stats_snapshot().expect("an open era");
    let before = stats(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(p4-tl-main 200000 1)"), "400000");
    let after = stats(&mut ctx);
    let dispatches = after.nmjit_dispatches - before.nmjit_dispatches;
    let transitions = after.nmjit_call_transitions - before.nmjit_call_transitions;
    assert!(dispatches >= 1, "the caller ran natively: {after:?}");
    assert!(
        transitions <= 16,
        "calls to the tiny leaf left native code {transitions} times for 200000 calls"
    );
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (thread-signal p4-tl-th 'error '(\"stop\")) (condition-case e (thread-join p4-tl-th) (error e)))"
        ),
        "(error \"stop\")"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// #45 step 1 (A) helper: an owner alive (so the era stays open and Main's
/// legacy JIT is withdrawn) for the rows below; signal it to end the row.
#[cfg(feature = "jit")]
fn tl_start_owner(ctx: &mut Context) {
    assert_eq!(
        eval_printed(
            ctx,
            "(progn (defvar p4-tl-th nil)
                    (setq p4-tl-th (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 4000000000) \"tl\"))
                    (neomacs-thread-parallel-p p4-tl-th))"
        ),
        "t"
    );
}

#[cfg(feature = "jit")]
fn tl_stop_owner(ctx: &mut Context) {
    assert_eq!(
        eval_printed(
            ctx,
            "(progn (thread-signal p4-tl-th 'error '(\"stop\")) (condition-case e (thread-join p4-tl-th) (error e)))"
        ),
        "(error \"stop\")"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
}

/// The bytecode of a `symbol-function`'s byte-code object, for registry probes.
#[cfg(feature = "jit")]
fn tl_direct_slot(
    registry: &crate::emacs_core::jit::parallel::NmjitCodeRegistry,
    bc: &crate::emacs_core::bytecode::ByteCodeFunction,
) -> neovm_value::value::jit_runtime::NmjitLoopSlotProbe {
    bc.runtime()
        .as_deref()
        .expect("a runtime")
        .probe_nmjit_direct_call_slot(registry.dispatch_epoch())
}

#[cfg(feature = "jit")]
fn tl_bytecode(ctx: &mut Context, sym: &str) -> neovm_value::value::Value {
    ctx.eval_str(&format!("(symbol-function '{sym})"))
        .expect("a function")
}

/// #45 step 1 (A): a tiny leaf compiled as a `DirectCall` target stays
/// interpreted for interpreted callers. The `>= 32`-op threshold keeps
/// native entry off bodies too small to pay for it, and that verdict
/// (`Ineligible` in the template's `nmjit_loop_slot`) is untouched: the
/// interpreter's entry probe still finds nothing, only the `DirectCall`-target
/// slot holds the leaf, and calling the leaf from Lisp (interpreted caller)
/// enters no native code.
#[cfg(feature = "jit")]
#[test]
fn a_direct_call_target_stays_interpreted_for_interpreted_callers() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-tl-main", "p4-add1");
    tl_start_owner(&mut ctx);
    // Long enough for Main's back-edge OSR to take the caller native; its
    // entry compiles and binds the leaf.
    assert_eq!(eval_printed(&mut ctx, "(p4-tl-main 200000 1)"), "400000");
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let leaf = tl_bytecode(&mut ctx, "p4-add1");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf_bc)
            .is_some(),
        "the native caller compiled the leaf as a DirectCall target"
    );
    assert!(
        registry.probe_compiled_dispatch_lockfree(leaf_bc).is_none(),
        "the interpreter-entry slot still refuses the tiny leaf"
    );
    // A byte-compiled caller the bytecode interpreter runs (straight-line,
    // 4 ops: never compiled itself), so its `Bcall` probe meets the leaf:
    // `(lambda (x) (p4-add1 x))`.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-ic-call (p4-bc 257 '(192 1 33 135) [p4-add1] 3)) (p4-ic-call 1))"
        ),
        "2"
    );
    let stats = |ctx: &mut Context| ctx.parallel_turn_stats_snapshot().expect("an open era");
    let before = stats(&mut ctx);
    // Interpreted callers: the tree-walker's loop, and the bytecode caller.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(let ((i 0) (s 0)) (while (< i 3000) (setq s (+ s (p4-add1 i) (p4-ic-call i)) i (1+ i))) s)"
        ),
        "9003000"
    );
    let after = stats(&mut ctx);
    assert_eq!(
        after.nmjit_dispatches - before.nmjit_dispatches,
        0,
        "no interpreted call entered the DirectCall-only leaf natively"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A): a redefinition while the caller runs natively. The caller
/// (`p4-dc-main`) calls the tiny leaf `p4-dc-leaf` (bound as a `DirectCall`)
/// and then a Lisp hook; at `i = 1000` the hook rebinds `p4-dc-leaf` to
/// `(lambda (x) (+ x 100))`. GNU's `Bcall` reads the function cell at every
/// call, so calls 0..1000 return 2 and calls 1001..1999 return 101. The
/// invariant this rests on: an `fset` runs Lisp, Lisp runs on Main only
/// inside a transition out of native code, and every transition re-resolves
/// the `DirectCall` entries (`refresh_after_transition` ->
/// `populate_direct_calls`) before native code continues.
#[cfg(feature = "jit")]
#[test]
fn redefining_a_direct_call_leaf_mid_loop_takes_effect_at_the_next_call() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    // (lambda (a b) (let ((s 0) (i 0))
    //   (while (< i a) (setq s (+ s (p4-dc-leaf b))) (p4-dc-hook i) (setq i (1+ i))) s))
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (fset 'p4-dc-leaf (p4-bc 257 '(84 135) [] 2))
               (fset 'p4-dc-leaf2 (p4-bc 257 '(137 192 92 135) [100] 3))
               (defvar p4-dc-armed nil)
               (fset 'p4-dc-hook (lambda (i) (if (and p4-dc-armed (= i 1000))
                                             (fset 'p4-dc-leaf (symbol-function 'p4-dc-leaf2)))
                                   nil))
               (fset 'p4-dc-main (p4-bc 514 '(192 137 137 4 87 131 23 0 193 3 33 2 92 178 2 194 1 33 136 84 130 2 0 1 135)
                                        [0 p4-dc-leaf p4-dc-hook] 7))
               (p4-dc-leaf 1) (p4-dc-leaf2 1)
               t)"
        ),
        "t"
    );
    tl_start_owner(&mut ctx);
    // Warm: the caller goes native (back-edge OSR) and binds the leaf as a
    // DirectCall target.
    assert_eq!(eval_printed(&mut ctx, "(p4-dc-main 200000 1)"), "400000");
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let leaf = tl_bytecode(&mut ctx, "p4-dc-leaf");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf.get_bytecode_data().expect("byte-code"))
            .is_some(),
        "the leaf is a DirectCall target before the redefinition"
    );
    let stats = |ctx: &mut Context| ctx.parallel_turn_stats_snapshot().expect("an open era");
    let before = stats(&mut ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(progn (setq p4-dc-armed t) (p4-dc-main 2000 1))"),
        // 1001 calls before the rebinding return 2, 999 after it return 101.
        (1001 * 2 + 999 * 101).to_string()
    );
    let after = stats(&mut ctx);
    assert!(
        after.nmjit_dispatches > before.nmjit_dispatches,
        "the caller ran natively: {after:?}"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A): two hot native callers of the same tiny leaf share one
/// `DirectCall`-target compile.
#[cfg(feature = "jit")]
#[test]
fn two_native_callers_bind_one_direct_call_target_compile() {
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-tl-main", "p4-add1");
    s3b_sum_caller(&mut ctx, "p4-tl-main2", "p4-add1");
    tl_start_owner(&mut ctx);
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let compiles_before = registry.direct_call_target_installs_for_test();
    assert_eq!(eval_printed(&mut ctx, "(p4-tl-main 200000 1)"), "400000");
    assert_eq!(eval_printed(&mut ctx, "(p4-tl-main2 200000 1)"), "400000");
    let stats = |ctx: &mut Context| ctx.parallel_turn_stats_snapshot().expect("an open era");
    let before = stats(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(p4-tl-main2 100000 1)"), "200000");
    let after = stats(&mut ctx);
    assert_eq!(
        registry.direct_call_target_installs_for_test() - compiles_before,
        1,
        "one DirectCall-target compile served both callers"
    );
    assert!(
        after.nmjit_call_transitions - before.nmjit_call_transitions <= 16,
        "the second caller bound the shared leaf: {after:?}"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A): a tiny callee that cannot be a `DirectCall` target (it
/// calls out) is recorded once and not retried at every native entry.
#[cfg(feature = "jit")]
#[test]
fn a_callee_that_is_not_a_direct_call_target_is_tried_once() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    // (lambda (x) (p4-prim x)) with p4-prim = identity: a tiny body with a call.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-prim #'identity) (fset 'p4-nl-leaf (p4-bc 257 '(192 1 33 135) [p4-prim] 3)) (p4-nl-leaf 1))"
        ),
        "1"
    );
    s3b_sum_caller(&mut ctx, "p4-nl-main", "p4-nl-leaf");
    tl_start_owner(&mut ctx);
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let compiles_before = registry.direct_call_target_compile_attempts_for_test();
    for _ in 0..3 {
        assert_eq!(eval_printed(&mut ctx, "(p4-nl-main 200000 1)"), "200000");
    }
    assert_eq!(
        registry.direct_call_target_compile_attempts_for_test() - compiles_before,
        0,
        "the prefilter refused the calling body without a compile attempt"
    );
    let leaf = tl_bytecode(&mut ctx, "p4-nl-leaf");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf_bc)
            .is_none()
    );
    assert_eq!(
        tl_direct_slot(&registry, leaf_bc),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible,
        "the refusal is recorded in the template's DirectCall slot"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A): the live `DirectCall`-target cap evicts the oldest leaf
/// (FIFO) instead of refusing new ones, and an evicted leaf's caller keeps
/// computing the right value (it recompiles the leaf at its next native
/// entry). Cap lowered to 1: two callers with distinct tiny leaves, run in
/// turn, evict each other.
#[cfg(feature = "jit")]
#[test]
fn the_direct_call_target_cap_evicts_the_oldest_leaf() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-cap-a (p4-bc 257 '(84 135) [] 2))
                    (fset 'p4-cap-b (p4-bc 257 '(137 192 92 135) [100] 3))
                    (list (p4-cap-a 1) (p4-cap-b 1)))"
        ),
        "(2 101)"
    );
    s3b_sum_caller(&mut ctx, "p4-cap-main-a", "p4-cap-a");
    s3b_sum_caller(&mut ctx, "p4-cap-main-b", "p4-cap-b");
    tl_start_owner(&mut ctx);
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_direct_call_target_live_cap_for_test(1);
    let (_, evictions_before) = registry.direct_call_target_counts();
    for _ in 0..2 {
        assert_eq!(eval_printed(&mut ctx, "(p4-cap-main-a 200000 1)"), "400000");
        assert_eq!(
            eval_printed(&mut ctx, "(p4-cap-main-b 200000 1)"),
            "20200000"
        );
    }
    let (compiles, evictions) = registry.direct_call_target_counts();
    assert!(
        evictions - evictions_before >= 1,
        "one live slot: the second leaf evicted the first ({compiles} compiles)"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review (gcfix #20855 item 1): a `make-closure` instance
/// that captures more variables widens the shared template's
/// `patched_prefix`. The prototype `p4-pc-proto` is
/// `(lambda (x) (if V1 (+ x V0) 0))` with placeholders `[0 t 0]`. Instance A
/// captures one variable (`[10 t 0]`, prefix 1) and is bound as a
/// `DirectCall` leaf from `p4-pc-main`; under prefix 1 `V1` is a literal, so
/// the compile folds the branch on it (`opt` `bools`). Instance B captures
/// two (`[10 nil 0]`) and widens the prefix to 2. B is bound to another
/// symbol, so no `fset` retires the shared leaf: a native caller of B must
/// bind a leaf that reads `V1` from B (0 per call), not A's leaf with the
/// branch folded on `t` (11 per call).
#[cfg(feature = "jit")]
#[test]
fn a_widened_closure_prefix_recompiles_the_direct_call_leaf() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-pc-proto (p4-bc 257 '(193 131 8 0 137 192 92 135 194 135) [0 t 0] 3))
                    (fset 'p4-pc-a (make-closure p4-pc-proto 10))
                    (p4-pc-a 1))"
        ),
        "11"
    );
    s3b_sum_caller(&mut ctx, "p4-pc-main", "p4-pc-a");
    s3b_sum_caller(&mut ctx, "p4-pc-main2", "p4-pc-b");
    tl_start_owner(&mut ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(p4-pc-main 200000 1)"),
        (200_000 * 11).to_string()
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let a = tl_bytecode(&mut ctx, "p4-pc-a");
    assert!(
        registry
            .probe_direct_call_target_lockfree(a.get_bytecode_data().expect("byte-code"))
            .is_some(),
        "A is a DirectCall target compiled under prefix 1"
    );
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-pc-b (make-closure p4-pc-proto 10 nil)) (p4-pc-b 1))"
        ),
        "0"
    );
    assert_eq!(
        eval_printed(&mut ctx, "(p4-pc-main2 200000 1)"),
        "0",
        "B's captured nil, not the t A's leaf folded"
    );
    // A's caller still computes A's values.
    assert_eq!(
        eval_printed(&mut ctx, "(p4-pc-main 200000 1)"),
        (200_000 * 11).to_string()
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review (gcfix #20855 item 2): a `DirectCall`-only leaf
/// that keeps deopting through a native caller retires at
/// `NMJIT_MAX_DEOPTS`, and its template is recorded as no `DirectCall`
/// target, so the caller's next deopt-resume transition re-resolves the
/// entry to `CallGeneral` instead of deopting on every call. `p4-do-leaf` is
/// `(1+ x)`, compiled on fixnum feedback; the caller (`p4-do-main`,
/// `(while (< i a) (p4-do-leaf b) (setq i (1+ i)))`, the result discarded so
/// the caller itself never meets a float) then passes `1.5`.
#[cfg(feature = "jit")]
#[test]
fn a_chronically_deopting_direct_call_leaf_retires() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-do-leaf (p4-bc 257 '(84 135) [] 2))
                    (fset 'p4-do-main (p4-bc 514 '(192 137 137 4 87 131 16 0 193 3 33 136 84 130 2 0 1 135)
                                             [0 p4-do-leaf] 6))
                    (p4-do-leaf 1))"
        ),
        "2"
    );
    tl_start_owner(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(p4-do-main 200000 1)"), "0");
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let leaf = tl_bytecode(&mut ctx, "p4-do-leaf");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    let bound = registry
        .probe_direct_call_target_lockfree(leaf_bc)
        .expect("the leaf is a DirectCall target");
    assert_eq!(eval_printed(&mut ctx, "(p4-do-main 2000 1.5)"), "0");
    assert!(
        !registry.is_leaf_active(bound.id()),
        "the chronically deopting leaf retired"
    );
    assert_eq!(
        tl_direct_slot(&registry, leaf_bc),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible,
        "its template is no DirectCall target any more"
    );
    // A later native entry neither binds nor recompiles it.
    let attempts = registry.direct_call_target_compile_attempts_for_test();
    assert_eq!(eval_printed(&mut ctx, "(p4-do-main 2000 1.5)"), "0");
    assert_eq!(
        registry.direct_call_target_compile_attempts_for_test(),
        attempts
    );
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf_bc)
            .is_none()
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review (gcfix #20855 item 3): a lazily decoded `.elc`
/// leaf that no interpreter ever ran is decoded and bound by a native
/// caller, not recorded as no `DirectCall` target. The caller (`p4-lz-main`,
/// `(while (< i a) (if (>= i 400000) (setq s (+ s (p4-lz-leaf b)))) (setq i (1+ i)))`)
/// goes native by back-edge OSR long before `i` reaches 400000, so its
/// native entry meets the never-called leaf undecoded.
#[cfg(feature = "jit")]
#[test]
fn an_undecoded_lazy_leaf_is_decoded_and_bound_by_a_native_caller() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-lz-leaf (p4-bc 257 '(137 192 92 135) [100] 3))
                    (fset 'p4-lz-main (p4-bc 514 '(192 137 137 4 87 131 25 0 137 194 89 131 21 0 193 3 33 2 92 178 2 84 130 2 0 1 135)
                                             [0 p4-lz-leaf 400000] 7))
                    t)"
        ),
        "t"
    );
    tl_start_owner(&mut ctx);
    let leaf = tl_bytecode(&mut ctx, "p4-lz-leaf");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    assert!(
        crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(leaf_bc).is_none(),
        "the leaf is still undecoded"
    );
    assert_eq!(
        eval_printed(&mut ctx, "(p4-lz-main 500000 1)"),
        (100_000 * 101).to_string()
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf_bc)
            .is_some(),
        "the native caller decoded and bound the lazy leaf"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review: a body the prefilter admits but the compile
/// cannot make a `DirectCall` leaf (a dynamic `let`, `varbind`/`unbind`) is
/// tried once: one compile attempt across three native entries, and the
/// template's slot records the refusal.
#[cfg(feature = "jit")]
#[test]
fn a_direct_call_compile_failure_is_recorded_once() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    // (lambda (x) (let ((p4-fl-dyn x)) p4-fl-dyn))
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-fl-dyn nil)
                    (fset 'p4-fl-leaf (p4-bc 257 '(137 24 8 41 135) [p4-fl-dyn] 3))
                    (p4-fl-leaf 7))"
        ),
        "7"
    );
    s3b_sum_caller(&mut ctx, "p4-fl-main", "p4-fl-leaf");
    tl_start_owner(&mut ctx);
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let attempts_before = registry.direct_call_target_compile_attempts_for_test();
    for _ in 0..3 {
        assert_eq!(eval_printed(&mut ctx, "(p4-fl-main 200000 1)"), "200000");
    }
    assert_eq!(
        registry.direct_call_target_compile_attempts_for_test() - attempts_before,
        1,
        "one compile attempt, then the recorded refusal"
    );
    let leaf = tl_bytecode(&mut ctx, "p4-fl-leaf");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf_bc)
            .is_none()
    );
    assert_eq!(
        tl_direct_slot(&registry, leaf_bc),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review: a redefinition at Main's poll. A parallel owner
/// spins owner-locally, then rebinds the leaf under a serial ticket, which
/// Main serves at a native poll (`on_poll`). Timing-based, with a wide
/// margin: the spin is about 1 ms and Main's native run tens of ms. I tried
/// a handshake (the owner waits for `:nmjit-osr-transfers` to move), but it
/// costs the owner a ticket per check, and a busy Main serves owner tickets
/// rarely (a GNU-like loop with no switch point), so the fset then landed
/// after the run. The assertion is two-sided, so a run that misses the
/// window fails instead of passing vacuously. The rest of the run must call the new definition:
/// `p4-op-leaf` returns `(1+ x)` (2) before and `(+ x 100)` (101) after, so
/// the sum lies strictly between all-old and all-new. Without the refresh
/// after `on_poll` every call keeps the old binding (`2 * N`).
#[cfg(feature = "jit")]
#[test]
fn a_redefinition_served_at_a_native_poll_takes_effect_in_the_same_run() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-op-leaf (p4-bc 257 '(84 135) [] 2))
                    (fset 'p4-op-leaf2 (p4-bc 257 '(137 192 92 135) [100] 3))
                    (list (p4-op-leaf 1) (p4-op-leaf2 1)))"
        ),
        "(2 101)"
    );
    s3b_sum_caller(&mut ctx, "p4-op-main", "p4-op-leaf");
    tl_start_owner(&mut ctx);
    // No warm-up run: the measured call starts interpreted (calls before
    // OSR return 2 too) and reaches native code by back-edge OSR.
    const N: i64 = 20_000_000;
    let s0 = ctx.parallel_turn_stats_snapshot().unwrap();
    let out = eval_printed(
        &mut ctx,
        &format!(
            "(let ((th (neomacs-make-parallel-thread
                        (lambda () (p4-loop-rem 300000)
                                   (fset 'p4-op-leaf (symbol-function 'p4-op-leaf2))
                                   t)
                        \"op-fset\")))
               (prog1 (p4-op-main {N} 1) (thread-join th)))"
        ),
    );
    let sum: i64 = out.parse().expect("a fixnum sum");
    let s1 = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        sum > 2 * N && sum < 101 * N,
        "the redefinition took effect mid-run: sum {sum} (all old {}, all new {})",
        2 * N,
        101 * N
    );
    assert_eq!((sum - 2 * N) % 99, 0, "every call returned 2 or 101: {sum}");
    // The switch happened inside the native run, at a native poll: the
    // native entry bound the old leaf as a `DirectCall`; the poll's refresh
    // (`BindOnly`) found the new definition not yet compiled and unbound the
    // site, so every call after the switch went through `CallGeneral`.
    // Had the redefinition landed before the native entry, that entry would
    // have compiled and bound the new leaf (`CompileAtEntry`) and these
    // calls would be native.
    let new_calls = (sum - 2 * N) / 99;
    assert!(
        s1.nmjit_poll_hits > s0.nmjit_poll_hits,
        "Main served the owner's ticket at a native poll"
    );
    assert_eq!(
        i64::try_from(s1.nmjit_call_transitions - s0.nmjit_call_transitions).expect("count"),
        new_calls,
        "every call after the switch went through CallGeneral after the poll's refresh"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review: a `DirectCall` leaf evicted (cap 1) and reclaimed
/// while a suspended native caller still has it bound. `p4-cr-main` calls
/// `p4-cr-leaf` and a hook; at `i = 1000` the hook runs the other caller
/// (`p4-cap-main-b`), whose leaf evicts `p4-cr-leaf`, and collects, which
/// reclaims the evicted code (nothing on any stopped stack is inside it).
/// Back in `p4-cr-main`, the transition re-resolves the entry, so the
/// remaining calls never enter freed code and every call returns 2.
#[cfg(feature = "jit")]
#[test]
fn an_evicted_direct_call_leaf_reclaimed_under_a_suspended_caller() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (fset 'p4-cr-leaf (p4-bc 257 '(84 135) [] 2))
               (fset 'p4-cap-b (p4-bc 257 '(137 192 92 135) [100] 3))
               (defvar p4-cr-armed nil)
               (fset 'p4-cr-hook (lambda (i) (if (and p4-cr-armed (= i 1000))
                                             (progn (p4-cap-main-b 200000 1) (garbage-collect)))
                                   nil))
               (fset 'p4-cr-main (p4-bc 514 '(192 137 137 4 87 131 23 0 193 3 33 2 92 178 2 194 1 33 136 84 130 2 0 1 135)
                                        [0 p4-cr-leaf p4-cr-hook] 7))
               (list (p4-cr-leaf 1) (p4-cap-b 1)))"
        ),
        "(2 101)"
    );
    s3b_sum_caller(&mut ctx, "p4-cap-main-b", "p4-cap-b");
    tl_start_owner(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(p4-cr-main 200000 1)"), "400000");
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_direct_call_target_live_cap_for_test(1);
    let (_, evictions_before) = registry.direct_call_target_counts();
    let grace_before = ctx.live_era_grace_stats().expect("grace stats");
    assert_eq!(
        eval_printed(&mut ctx, "(progn (setq p4-cr-armed t) (p4-cr-main 2000 1))"),
        "4000"
    );
    let grace_after = ctx.live_era_grace_stats().expect("grace stats");
    let (_, evictions_after) = registry.direct_call_target_counts();
    assert!(
        evictions_after > evictions_before,
        "the hook evicted p4-cr-leaf"
    );
    assert!(
        grace_after.nmjit_leaves_reclaimed > grace_before.nmjit_leaves_reclaimed,
        "the collection reclaimed retired code: {grace_before:?} -> {grace_after:?}"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) review (lead item 4): in the production background mode
/// Main never runs Cranelift for a `DirectCall` leaf. The first native entry
/// queues the compile and calls the leaf through `CallGeneral`; once the
/// worker installs it, a later entry binds it.
#[cfg(feature = "jit")]
#[test]
fn background_mode_queues_the_direct_call_compile_off_main() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-bg-leaf (p4-bc 257 '(84 135) [] 2)) (p4-bg-leaf 1))"
        ),
        "2"
    );
    s3b_sum_caller(&mut ctx, "p4-bg-main", "p4-bg-leaf");
    tl_start_owner(&mut ctx);
    // The caller's own OSR leaf compiles in Sync mode first: queued to the
    // worker too, it could miss the first run, which then never enters
    // native code and never queues the leaf. Then rebind the callee to a
    // fresh template for the background compile.
    assert_eq!(eval_printed(&mut ctx, "(p4-bg-main 200000 1)"), "400000");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-bg-leaf (p4-bc 257 '(84 135) [] 2)) t)"
        ),
        "t"
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_bg_mode_for_test(NmjitBgMode::Background);
    let main_compiles_before = registry.direct_call_target_main_compiles_for_test();
    let attempts_before = registry.direct_call_target_compile_attempts_for_test();
    assert_eq!(eval_printed(&mut ctx, "(p4-bg-main 200000 1)"), "400000");
    registry.drain_bg_queue();
    assert_eq!(
        registry.direct_call_target_main_compiles_for_test(),
        main_compiles_before,
        "no DirectCall compile ran on Main"
    );
    let leaf = tl_bytecode(&mut ctx, "p4-bg-leaf");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf.get_bytecode_data().expect("byte-code"))
            .is_some(),
        "the worker installed the leaf"
    );
    let stats = |ctx: &mut Context| ctx.parallel_turn_stats_snapshot().expect("an open era");
    let before = stats(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(p4-bg-main 200000 1)"), "400000");
    let after = stats(&mut ctx);
    assert!(
        after.nmjit_call_transitions - before.nmjit_call_transitions <= 16,
        "a later entry bound the installed leaf: {after:?}"
    );
    assert_eq!(
        registry.direct_call_target_compile_attempts_for_test() - attempts_before,
        1,
        "one queued compile"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item 2: a `DirectCall` leaf that always exits
/// with a non-resumable `Fallback` retires at `NMJIT_MAX_DEOPTS`. The leaf
/// is a hand-built frameless `(eq a b)` (`Arg`, `Arg`, pure `Eq` with no
/// frame), the shape the opt passes produce for a frameless guard: a
/// `SymbolWithPos` operand makes it return `Fallback` (`deopt_id == 0`),
/// which the caller's code turns into `CallGeneral`, never into
/// `on_resume_callee_deopt`. Installed for `p4-fb-leaf`'s template; the
/// caller (`p4-fb-main`, `(while (< i a) (p4-fb-leaf b 'foo) (setq i (1+ i)))`)
/// passes a symbol with position.
#[cfg(feature = "jit")]
#[test]
fn a_direct_call_leaf_that_always_falls_back_retires() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::opt::ir::{
        Block, BlockData, Func, Inst, InstData, Opcode, ParamShape, Rep, Term, Value as IrValue,
        ValueData, ValueDef,
    };
    use crate::emacs_core::jit::opt::mem::{AliasClass, Effects};
    use crate::emacs_core::jit::opt::types::TypeSet;
    use crate::emacs_core::jit::parallel::ssa_compiler::{SsaCompileOptions, compile_opt_ssa};
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-fb-swp (position-symbol 'foo 5))
                    (fset 'p4-fb-leaf (p4-bc 514 '(1 1 61 135) [] 4))
                    (fset 'p4-fb-main (p4-bc 514 '(192 137 137 4 87 131 17 0 193 3 194 34 136 84 130 2 0 1 135)
                                             [0 p4-fb-leaf foo] 7))
                    (list (p4-fb-leaf 'foo 'foo) (p4-fb-leaf p4-fb-swp 'foo)))"
        ),
        "(t nil)"
    );
    let mut func = Func::new(
        Box::new([]),
        ParamShape {
            required: 2,
            optional: 0,
            has_rest: false,
        },
        0,
    );
    func.blocks.push(BlockData::new(0));
    func.entry = Block(0);
    let mut add = |op: Opcode, args: Vec<IrValue>, ty: TypeSet, rep: Rep, pc: u32| -> IrValue {
        let id = Inst(func.insts.len() as u32);
        let v = IrValue(func.values.len() as u32);
        func.values.push(ValueData {
            ty,
            rep,
            def: ValueDef::Inst(id),
        });
        func.insts.push(InstData {
            op,
            args,
            result: Some(v),
            eff: Effects::PURE,
            mem: AliasClass::None,
            frame: None,
            pc,
        });
        func.blocks[0].insts.push(id);
        v
    };
    let a = add(Opcode::Arg(0), vec![], TypeSet::TOP, Rep::Tagged, 0);
    let b = add(Opcode::Arg(1), vec![], TypeSet::TOP, Rep::Tagged, 1);
    let cmp = add(Opcode::Eq, vec![a, b], TypeSet::BOOLEAN, Rep::Bool, 2);
    let ret = add(
        Opcode::BoolToLisp,
        vec![cmp],
        TypeSet::BOOLEAN,
        Rep::Tagged,
        3,
    );
    func.blocks[0].term = Term::Return(ret);
    let compiled = compile_opt_ssa(&func, SsaCompileOptions::for_source_constants(0))
        .expect("compile the frameless Eq leaf");
    assert!(compiled.is_direct_call_leaf());
    tl_start_owner(&mut ctx);
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let leaf = tl_bytecode(&mut ctx, "p4-fb-leaf");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    let bound = registry
        .install_direct_call_target_for_test(leaf_bc, compiled)
        .expect("the test leaf is installed");
    // Plain symbols: the leaf answers natively.
    assert_eq!(eval_printed(&mut ctx, "(p4-fb-main 200000 'foo)"), "0");
    assert!(registry.is_leaf_active(bound.id()));
    // A symbol with position: every native call falls back.
    assert_eq!(eval_printed(&mut ctx, "(p4-fb-main 200000 p4-fb-swp)"), "0");
    assert!(
        !registry.is_leaf_active(bound.id()),
        "the leaf that always falls back retired"
    );
    assert_eq!(
        tl_direct_slot(&registry, leaf_bc),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item 1: a `patched_prefix` widening that lands
/// after `install_direct_call_target`'s own prefix check and before its
/// publication. The widening's invalidation finds nothing to clear (the
/// slot is not published yet), so only the re-check under the publish lock
/// keeps the narrow leaf out of the slot. The window is forced with the
/// test hook between the check and the publication.
#[cfg(feature = "jit")]
#[test]
fn a_prefix_widened_before_publication_is_not_published() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-pw-proto (p4-bc 257 '(193 131 8 0 137 192 92 135 194 135) [0 t 0] 3))
                    (fset 'p4-pw-a (make-closure p4-pw-proto 10))
                    (p4-pw-a 1))"
        ),
        "11"
    );
    s3b_sum_caller(&mut ctx, "p4-pw-main", "p4-pw-a");
    tl_start_owner(&mut ctx);
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let a = tl_bytecode(&mut ctx, "p4-pw-a");
    let a_bc = a.get_bytecode_data().expect("byte-code");
    let rt = a_bc.runtime().clone().expect("a runtime");
    registry.set_test_before_direct_publish_hook(Box::new(move || {
        let _ = rt.note_patched_prefix(2);
    }));
    assert_eq!(
        eval_printed(&mut ctx, "(p4-pw-main 200000 1)"),
        (200_000 * 11).to_string()
    );
    assert!(
        registry.probe_direct_call_target_lockfree(a_bc).is_none(),
        "the leaf compiled under prefix 1 was not published after the widening to 2"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review items 1 and 3: in background mode a prefix that
/// widens between the snapshot and the worker's install discards the leaf.
/// The worker's compile hook widens the template's prefix before it
/// compiles.
#[cfg(feature = "jit")]
#[test]
fn background_mode_discards_a_leaf_whose_prefix_widened_after_capture() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-bw-proto (p4-bc 257 '(193 131 8 0 137 192 92 135 194 135) [0 t 0] 3))
                    (fset 'p4-bw-a (p4-bc 257 '(84 135) [] 2))
                    (p4-bw-a 1))"
        ),
        "2"
    );
    s3b_sum_caller(&mut ctx, "p4-bw-main", "p4-bw-a");
    tl_start_owner(&mut ctx);
    // Compile the caller's OSR leaf in Sync mode first, so the only
    // background job below is the DirectCall compile (the compile hook is
    // one-shot).
    assert_eq!(eval_printed(&mut ctx, "(p4-bw-main 200000 1)"), "400000");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-bw-a (make-closure p4-bw-proto 10)) (p4-bw-a 1))"
        ),
        "11"
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_bg_mode_for_test(NmjitBgMode::Background);
    let a = tl_bytecode(&mut ctx, "p4-bw-a");
    let a_bc = a.get_bytecode_data().expect("byte-code");
    let rt = a_bc.runtime().clone().expect("a runtime");
    registry.set_test_compile_hook(Some(Box::new(move |_| {
        let _ = rt.note_patched_prefix(2);
    })));
    let installs = registry.direct_call_target_installs_for_test();
    assert_eq!(
        eval_printed(&mut ctx, "(p4-bw-main 200000 1)"),
        (200_000 * 11).to_string()
    );
    registry.drain_bg_queue();
    assert_eq!(
        registry.direct_call_target_installs_for_test(),
        installs,
        "the worker discarded the leaf compiled under the narrower prefix"
    );
    assert!(registry.probe_direct_call_target_lockfree(a_bc).is_none());
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item 3: a background compile that cannot make a
/// `DirectCall` leaf records the template, absorbingly, on the worker; no
/// later native entry queues it again.
#[cfg(feature = "jit")]
#[test]
fn background_mode_records_a_compile_failure_once() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (defvar p4-bf-dyn nil)
                    (fset 'p4-bf-leaf (p4-bc 257 '(137 135) [] 2))
                    (p4-bf-leaf 7))"
        ),
        "7"
    );
    s3b_sum_caller(&mut ctx, "p4-bf-main", "p4-bf-leaf");
    tl_start_owner(&mut ctx);
    // The caller's OSR leaf compiles in Sync mode first (against a
    // stand-in), so the first background run is native and queues the leaf.
    assert_eq!(eval_printed(&mut ctx, "(p4-bf-main 200000 1)"), "200000");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-bf-leaf (p4-bc 257 '(137 24 8 41 135) [p4-bf-dyn] 3)) (p4-bf-leaf 7))"
        ),
        "7"
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_bg_mode_for_test(NmjitBgMode::Background);
    let attempts = registry.direct_call_target_compile_attempts_for_test();
    assert_eq!(eval_printed(&mut ctx, "(p4-bf-main 200000 1)"), "200000");
    registry.drain_bg_queue();
    for _ in 0..2 {
        assert_eq!(eval_printed(&mut ctx, "(p4-bf-main 200000 1)"), "200000");
    }
    registry.drain_bg_queue();
    assert_eq!(
        registry.direct_call_target_compile_attempts_for_test() - attempts,
        1,
        "one queued compile, then the worker's recorded refusal"
    );
    let leaf = tl_bytecode(&mut ctx, "p4-bf-leaf");
    assert_eq!(
        tl_direct_slot(&registry, leaf.get_bytecode_data().expect("byte-code")),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item 3: a background compile still queued when
/// the era starts closing is dropped, not installed. The worker's compile
/// hook shuts the worker down before the compile.
#[cfg(feature = "jit")]
#[test]
fn background_mode_drops_a_direct_call_compile_when_closing() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-bcl-leaf (p4-bc 257 '(84 135) [] 2)) (p4-bcl-leaf 1))"
        ),
        "2"
    );
    s3b_sum_caller(&mut ctx, "p4-bc-main", "p4-bcl-leaf");
    tl_start_owner(&mut ctx);
    // The caller's OSR leaf compiles in Sync mode first (one-shot hook).
    assert_eq!(eval_printed(&mut ctx, "(p4-bc-main 200000 1)"), "400000");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-bcl-leaf (p4-bc 257 '(137 192 92 135) [1] 3)) t)"
        ),
        "t"
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_bg_mode_for_test(NmjitBgMode::Background);
    let closer = std::sync::Arc::clone(&registry);
    registry.set_test_compile_hook(Some(Box::new(move |_| closer.shutdown_bg_worker())));
    let installs = registry.direct_call_target_installs_for_test();
    assert_eq!(eval_printed(&mut ctx, "(p4-bc-main 200000 1)"), "400000");
    registry.drain_bg_queue();
    assert_eq!(
        registry.direct_call_target_installs_for_test(),
        installs,
        "the closing worker dropped the job"
    );
    let leaf = tl_bytecode(&mut ctx, "p4-bcl-leaf");
    assert!(
        registry
            .probe_direct_call_target_lockfree(leaf.get_bytecode_data().expect("byte-code"))
            .is_none()
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item 3: the background worker evicts a leaf
/// (cap 1) that a native Main caller has bound. `p4-we-main` calls
/// `p4-we-leaf` and a hook; at `i = 1000` the hook runs another native
/// caller whose leaf the worker compiles and installs, evicting
/// `p4-we-leaf`, and collects. Back in `p4-we-main`, the next transition
/// re-resolves the entry, so every call returns 2 and no freed code runs.
#[cfg(feature = "jit")]
#[test]
fn background_mode_eviction_under_a_bound_native_caller() {
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (fset 'p4-we-leaf (p4-bc 257 '(84 135) [] 2))
               (fset 'p4-we-b (p4-bc 257 '(137 192 92 135) [100] 3))
               (defvar p4-we-armed nil)
               (fset 'p4-we-hook (lambda (i) (if (and p4-we-armed (= i 1000))
                                             (progn (p4-we-main-b 200000 1) (garbage-collect)))
                                   nil))
               (fset 'p4-we-main (p4-bc 514 '(192 137 137 4 87 131 23 0 193 3 33 2 92 178 2 194 1 33 136 84 130 2 0 1 135)
                                        [0 p4-we-leaf p4-we-hook] 7))
               (list (p4-we-leaf 1) (p4-we-b 1)))"
        ),
        "(2 101)"
    );
    s3b_sum_caller(&mut ctx, "p4-we-main-b", "p4-we-b");
    tl_start_owner(&mut ctx);
    // Sync mode first: both callers' OSR leaves and `p4-we-leaf` compile on
    // Main (a queued OSR compile could leave a caller interpreted). The
    // second caller warms against a stand-in, then `p4-we-b` is rebound to a
    // fresh template, so the worker's install inside the hook is the one
    // that evicts.
    assert_eq!(eval_printed(&mut ctx, "(p4-we-main 200000 1)"), "400000");
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-we-b-real (symbol-function 'p4-we-b))
                    (fset 'p4-we-b (p4-bc 257 '(84 135) [] 2))
                    (prog1 (p4-we-main-b 200000 1)
                      (fset 'p4-we-b (symbol-function 'p4-we-b-real))))"
        ),
        "400000"
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    registry.set_bg_mode_for_test(NmjitBgMode::Background);
    registry.set_direct_call_target_live_cap_for_test(1);
    let (_, evictions_before) = registry.direct_call_target_counts();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq p4-we-armed t) (prog1 (p4-we-main 2000 1) (setq p4-we-armed nil)))"
        ),
        "4000"
    );
    registry.drain_bg_queue();
    assert_eq!(
        eval_printed(&mut ctx, "(p4-we-main-b 200000 1)"),
        "20200000"
    );
    let (_, evictions_after) = registry.direct_call_target_counts();
    assert!(
        evictions_after > evictions_before,
        "the worker's install evicted the bound leaf"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item 6: one try per template survives a
/// publication that is retired without clearing the slot (`retire(id)`
/// leaves it `Stale`). A compile failure then must record the refusal from
/// that state too, so later entries stop retrying.
#[cfg(feature = "jit")]
#[test]
fn a_failure_after_a_retired_publication_is_recorded_once() {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    use crate::emacs_core::jit::parallel::registry::FAIL_NEXT_DIRECT_CALL_COMPILE_FOR_TEST;
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-ot-main", "p4-add1");
    tl_start_owner(&mut ctx);
    assert_eq!(eval_printed(&mut ctx, "(p4-ot-main 200000 1)"), "400000");
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let leaf = tl_bytecode(&mut ctx, "p4-add1");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    let bound = registry
        .probe_direct_call_target_lockfree(leaf_bc)
        .expect("the leaf is published");
    registry.retire(bound.id()).expect("retire the leaf");
    assert_eq!(
        tl_direct_slot(&registry, leaf_bc),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Stale
    );
    FAIL_NEXT_DIRECT_CALL_COMPILE_FOR_TEST.store(true, std::sync::atomic::Ordering::Release);
    let attempts = registry.direct_call_target_compile_attempts_for_test();
    for _ in 0..3 {
        assert_eq!(eval_printed(&mut ctx, "(p4-ot-main 200000 1)"), "400000");
    }
    assert_eq!(
        registry.direct_call_target_compile_attempts_for_test() - attempts,
        1,
        "one failed attempt, then the recorded refusal"
    );
    assert_eq!(
        tl_direct_slot(&registry, leaf_bc),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

/// #45 step 1 (A) re-review item A: an ordinary general call to a function
/// that a site in the same native activation binds as a `DirectCall` leaf is
/// not a fallback of that leaf. The caller (`p4-fc-main`,
/// `(while (< i a) (p4-fc-leaf i) (funcall f i) (setq i (1+ i)))`) binds
/// `p4-fc-leaf` at its constant site and calls the same function through a
/// variable `f`. After far more than `NMJIT_MAX_DEOPTS` such general calls
/// the leaf must stay active and its template a `DirectCall` target.
/// Inferring a fallback from the callee's identity (symbol or function bits,
/// arity) retired it after 16.
#[cfg(feature = "jit")]
fn funcall_to_a_bound_leaf_keeps_it(shape: &str, f: &str) {
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt as _;
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (fset 'p4-fc-leaf (p4-bc 257 '(84 135) [] 2))
                    (fset 'p4-fc-main (p4-bc 514 '(192 137 3 87 131 19 0 193 1 33 136 1 1 33 136 84 130 1 0 135)
                                             [0 p4-fc-leaf] 6))
                    (p4-fc-leaf 1))"
        ),
        "2"
    );
    tl_start_owner(&mut ctx);
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p4-fc-main 200000 {f})")),
        "200000"
    );
    let registry = ctx.live_era_nmjit_registry().expect("an open era");
    let leaf = tl_bytecode(&mut ctx, "p4-fc-leaf");
    let leaf_bc = leaf.get_bytecode_data().expect("byte-code");
    let bound = registry
        .probe_direct_call_target_lockfree(leaf_bc)
        .unwrap_or_else(|| {
            panic!("the leaf is still a DirectCall target after funcall via {shape}")
        });
    assert!(
        registry.is_leaf_active(bound.id()),
        "funcall via {shape} did not retire the bound leaf"
    );
    tl_stop_owner(&mut ctx);
    ctx.green_teardown();
}

#[cfg(feature = "jit")]
#[test]
fn a_funcall_through_the_symbol_does_not_retire_a_bound_leaf() {
    funcall_to_a_bound_leaf_keeps_it("the symbol", "'p4-fc-leaf");
}

#[cfg(feature = "jit")]
#[test]
fn a_funcall_through_the_function_object_does_not_retire_a_bound_leaf() {
    funcall_to_a_bound_leaf_keeps_it("the function object", "(symbol-function 'p4-fc-leaf)");
}

/// The serial owner's dispatch denominator on a warm loop: one escape per
/// iteration (the `expt` call) and every other opcode counted turn-free.
/// The run's dispatches are stable across two identical warm runs.
#[test]
fn serial_vm_owner_dispatch_denominator_is_stable_on_a_warm_loop() {
    let mut ctx = with_prelude();
    // Warm the callee admission memo once so both measured runs execute the
    // exact same warm bytecode loop (`p4-loop-expt`, 12 turn-free ops + 1
    // escaping `expt` call per iteration).
    let _ = eval_printed(&mut ctx, "(p4-run 'p4-loop-expt 10)");

    let measure = |ctx: &mut Context| {
        let before = ctx.parallel_turn_stats_snapshot().unwrap();
        assert_eq!(eval_printed(ctx, "(p4-run 'p4-loop-expt 1000)"), "(1000 t)");
        let after = ctx.parallel_turn_stats_snapshot().unwrap();
        (
            after.owner_local_dispatches - before.owner_local_dispatches,
            after.escapes - before.escapes,
        )
    };
    let (first_dispatches, first_escapes) = measure(&mut ctx);
    let (second_dispatches, second_escapes) = measure(&mut ctx);
    assert_eq!(
        first_dispatches, second_dispatches,
        "two warm runs of one loop must report identical turn-free owner_local_dispatches"
    );
    assert_eq!(first_escapes, second_escapes);
    assert_eq!(first_escapes, 1000);
    assert!(first_dispatches >= 12 * 1000, "{first_dispatches}");
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn escape_attribution_classifies_per_op_and_unadmitted_callees_and_exposes_plist() {
    use super::driver_core::TicketEscapeClass;
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar attr-dyn 42)
           (defvar attr-ht (make-hash-table :test 'eql))
           ;; Unadmitted bytecode callees for each domain:
           ;; (lambda () (symbol-value 'attr-dyn)) => Const0, SymbolValue(74), Return.
           ;; PVM step 5a admits the variable opcodes, so a `varref` body
           ;; (`(lambda () attr-dyn)`) runs on the owner; `symbol-value` is
           ;; still outside the owner-local set and keeps this row's
           ;; unadmitted Specials callee.
           (fset 'attr-bc-specials (p4-bc 0 '(192 74 135) [attr-dyn] 2))
           ;; (lambda () (save-current-buffer (point))) => SaveCurrentBuffer(114), Bpoint(96), Unbind(1)=41, Return(135)
           (fset 'attr-bc-buffer (p4-bc 0 '(114 96 41 135) [] 2))
           ;; (lambda () (cons 1 2)) => Const0, Const1, Cons(66), Return
           (fset 'attr-bc-cons (p4-bc 0 '(192 193 66 135) [1 2] 3))
           ;; (lambda () (aref [10 20] 1)) => Const0, Const1, Aref(72), Return
           (fset 'attr-bc-vector (p4-bc 0 '(192 193 72 135) [[10 20] 1] 3))
           ;; (lambda () (setcar (cons 1 2) 9)) => Const0, Const1, Cons(66), Const2, Setcar(160), Return
           ;; Contains both Cons and Setcar; SetcarWrite must win.
           (fset 'attr-bc-setcar (p4-bc 0 '(192 193 66 194 160 135) [1 2 9] 4))
           ;; Admitted owner-local bytecode calling per-op hash subrs (puthash + gethash):
           ;; (lambda (ht) (puthash 1 99 ht) (gethash 1 ht))
           (fset 'attr-perop-hash
                 (p4-bc 257 '(192 193 194 3 35 135) [puthash 1 99] 5))
           (fset 'attr-perop-gethash
                 (p4-bc 257 '(192 193 2 34 135) [gethash 1] 4))
           ;; Admitted owner-local bytecode calling per-op OtherWorld subr (number-to-string):
           (fset 'attr-perop-other
                 (p4-bc 257 '(192 1 33 135) [number-to-string] 3))
           ;; Wrapper thunks (0-arg admitted bytecode calling a 0-arg callee):
           (fset 'attr-call0 (lambda (fn) (p4-bc 0 '(192 32 135) (vector fn) 2)))
           ;; Fresh cold admitted 1-arg callee (identity) for ColdAdmission/Retry check:
           (fset 'attr-cold-callee (p4-bc 257 '(0 135) [] 2))
           ;; Fresh unadmitted 2-arg callee (SymbolValue; a VarRef body is
           ;; admitted since PVM step 5a) + admitted 50-iter loop for O(1)
           ;; cache proof:
           (fset 'attr-cached-unadmitted (p4-bc 514 '(192 74 135) [attr-dyn] 3))
           (fset 'attr-loop-unadmitted
                 (p4-bc 257 '(192 137 137 3 87 131 20 0 1 193 2 194 34 92 178 2 84 130 2 0 1 135)
                        [0 attr-cached-unadmitted 0] 7)))",
    );

    // Warm the unadmitted callees' admission cells once so single-call checks
    // below measure exact deterministic post-warm counts (1 escape per call,
    // zero ColdAdmission retries).
    eval_printed(
        &mut ctx,
        "(progn
           (let ((th (neomacs-make-parallel-thread (attr-call0 'attr-bc-specials) \"w1\"))) (thread-join th))
           (let ((th (neomacs-make-parallel-thread (attr-call0 'attr-bc-buffer) \"w2\"))) (thread-join th))
           (let ((th (neomacs-make-parallel-thread (attr-call0 'attr-bc-cons) \"w3\"))) (thread-join th))
           (let ((th (neomacs-make-parallel-thread (attr-call0 'attr-bc-vector) \"w4\"))) (thread-join th))
           (let ((th (neomacs-make-parallel-thread (attr-call0 'attr-bc-setcar) \"w5\"))) (thread-join th))
           (p4-run 'attr-perop-hash attr-ht)
           (p4-run 'attr-perop-gethash attr-ht)
           (p4-run 'attr-perop-other 123)
           (p4-run 'attr-loop-unadmitted 0))",
    );

    // 1. ColdAdmission / Retry attribution: first call to a cold admitted callee
    //    takes 1 OtherWorld retry ticket with unadmitted_callee_escapes == 0;
    //    second call takes 0 tickets.
    {
        let before = ctx.parallel_turn_stats_snapshot().unwrap();
        let out = eval_printed(
            &mut ctx,
            "(let ((th (neomacs-make-parallel-thread (p4-thunk 'attr-cold-callee 7) \"cold1\")))
               (list (thread-join th) (neomacs-thread-parallel-p th)))",
        );
        assert_eq!(out, "(7 t)");
        let after = ctx.parallel_turn_stats_snapshot().unwrap();
        assert_eq!(
            after.escapes - before.escapes,
            1,
            "cold admission takes 1 retry escape"
        );
        assert_eq!(
            after.unadmitted_callee_escapes - before.unadmitted_callee_escapes,
            0,
            "ColdAdmission retry must not increment unadmitted_callee_escapes"
        );
        for class in TicketEscapeClass::ALL {
            let idx = class as usize;
            let expected = u64::from(class == TicketEscapeClass::OtherWorld);
            assert_eq!(
                after.escape_class_count[idx] - before.escape_class_count[idx],
                expected,
                "ColdAdmission retry class {class:?} count mismatch"
            );
        }
        let ow = TicketEscapeClass::OtherWorld as usize;
        assert!(after.escape_class_wait_ns_total[ow] > before.escape_class_wait_ns_total[ow]);
        assert!(after.escape_class_hold_ns_total[ow] > before.escape_class_hold_ns_total[ow]);

        let before2 = after;
        let out2 = eval_printed(
            &mut ctx,
            "(let ((th (neomacs-make-parallel-thread (p4-thunk 'attr-cold-callee 9) \"cold2\")))
               (list (thread-join th) (neomacs-thread-parallel-p th)))",
        );
        assert_eq!(out2, "(9 t)");
        let after2 = ctx.parallel_turn_stats_snapshot().unwrap();
        assert_eq!(
            after2.escapes - before2.escapes,
            0,
            "warm admitted callee takes 0 escapes"
        );
        for class in TicketEscapeClass::ALL {
            let idx = class as usize;
            assert_eq!(
                after2.escape_class_count[idx] - before2.escape_class_count[idx],
                0
            );
        }
    }

    let run_checked = |ctx: &mut Context,
                       thunk_expr: &str,
                       expected_class: TicketEscapeClass,
                       expect_unadmitted: bool,
                       expect_ticket_wait: bool| {
        let before = ctx.parallel_turn_stats_snapshot().unwrap_or_default();
        let out = eval_printed(
            ctx,
            &format!(
                "(let ((th (neomacs-make-parallel-thread {thunk_expr} \"attr\")))
                   (list (thread-join th) (neomacs-thread-parallel-p th)))"
            ),
        );
        assert!(out.ends_with(" t)"), "{thunk_expr}: {out}");
        let after = ctx.parallel_turn_stats_snapshot().unwrap();
        let idx = expected_class as usize;
        let count_delta = after.escape_class_count[idx] - before.escape_class_count[idx];
        let ns_delta = after.escape_class_ns_total[idx] - before.escape_class_ns_total[idx];
        let wait_delta =
            after.escape_class_wait_ns_total[idx] - before.escape_class_wait_ns_total[idx];
        let hold_delta =
            after.escape_class_hold_ns_total[idx] - before.escape_class_hold_ns_total[idx];
        let unadmitted_delta = after.unadmitted_callee_escapes - before.unadmitted_callee_escapes;
        let run_delta = after.owner_run_ns_total - before.owner_run_ns_total;
        assert_eq!(
            count_delta, 1,
            "{thunk_expr} expected exact {expected_class:?} count == 1, got {count_delta} (before={before:?} after={after:?})"
        );
        // Every other class must be 0 — this also proves `owner_attribute_call_escape`
        // overwrote `owner_ticket_begin`'s initial `OtherWorld` attribution.
        for other in TicketEscapeClass::ALL {
            if other != expected_class {
                let oi = other as usize;
                assert_eq!(
                    after.escape_class_count[oi] - before.escape_class_count[oi],
                    0,
                    "{thunk_expr} unexpected count on {other:?} (expected only {expected_class:?})"
                );
            }
        }
        assert!(
            hold_delta > 0,
            "{thunk_expr} expected {expected_class:?} hold_ns > 0"
        );
        if expect_ticket_wait {
            assert!(
                wait_delta > 0,
                "{thunk_expr} expected ticketed {expected_class:?} wait_ns > 0"
            );
        } else {
            assert_eq!(
                wait_delta, 0,
                "{thunk_expr} entry refusal runs under initial ticket so wait_ns must be 0"
            );
        }
        assert!(
            run_delta >= ns_delta,
            "{thunk_expr} owner_run_ns_total delta ({run_delta}) must cover escape duration ({ns_delta})"
        );
        assert_eq!(
            unadmitted_delta,
            u64::from(expect_unadmitted),
            "{thunk_expr} unadmitted_callee_escapes delta mismatch"
        );
    };

    // Unadmitted callees (warmed -> exact 1 escape of expected class, 0 OtherWorld):
    run_checked(
        &mut ctx,
        "(attr-call0 'attr-bc-specials)",
        TicketEscapeClass::Specials,
        true,
        true,
    );
    run_checked(
        &mut ctx,
        "(attr-call0 'attr-bc-buffer)",
        TicketEscapeClass::Buffer,
        true,
        true,
    );
    // ALLOCATION A3: a cons body is admitted and the serial owner allocates
    // its `Cons` on the owner book, so it takes no ticket and has no row here.
    run_checked(
        &mut ctx,
        "(attr-call0 'attr-bc-vector)",
        TicketEscapeClass::Vector,
        true,
        true,
    );
    run_checked(
        &mut ctx,
        "(attr-call0 'attr-bc-setcar)",
        TicketEscapeClass::SetcarWrite,
        true,
        true,
    );
    // Unadmitted direct entry function (runs via `admitted_entry` refusal path, wait == 0):
    run_checked(
        &mut ctx,
        "(symbol-function 'attr-bc-specials)",
        TicketEscapeClass::Specials,
        true,
        false,
    );
    // Per-op escapes inside admitted bytecode (exact 1 escape, 0 unadmitted, 0 OtherWorld for Hash):
    run_checked(
        &mut ctx,
        "(p4-thunk 'attr-perop-hash attr-ht)",
        TicketEscapeClass::Hash,
        false,
        true,
    );
    run_checked(
        &mut ctx,
        "(p4-thunk 'attr-perop-gethash attr-ht)",
        TicketEscapeClass::Hash,
        false,
        true,
    );
    run_checked(
        &mut ctx,
        "(p4-thunk 'attr-perop-other 123)",
        TicketEscapeClass::OtherWorld,
        false,
        true,
    );

    // 2. O(1) cached unadmitted bytecode callee classification: 50 calls to
    //    `attr-cached-unadmitted` must scan its ops exactly ONCE (at cold
    //    admission warm), then serve all 50 classifications from the memo.
    {
        let scans_before = super::escape_class::bytecode_escape_class_scans_for_test();
        let before = ctx.parallel_turn_stats_snapshot().unwrap();
        assert_eq!(
            eval_printed(&mut ctx, "(p4-run 'attr-loop-unadmitted 50)"),
            "(2100 t)"
        );
        let after = ctx.parallel_turn_stats_snapshot().unwrap();
        let scans_after = super::escape_class::bytecode_escape_class_scans_for_test();
        assert_eq!(
            scans_after - scans_before,
            1,
            "50 calls to one unadmitted bytecode callee must scan its ops only once (O(1) memo)"
        );
        let sp = TicketEscapeClass::Specials as usize;
        let ow = TicketEscapeClass::OtherWorld as usize;
        assert_eq!(
            after.escape_class_count[sp] - before.escape_class_count[sp],
            50
        );
        assert_eq!(
            after.unadmitted_callee_escapes - before.unadmitted_callee_escapes,
            50
        );
        assert_eq!(
            after.escape_class_count[ow] - before.escape_class_count[ow],
            1,
            "exactly 1 ColdAdmission warm ticket on the first call"
        );
    }

    // Check `neomacs-parallel-stats` plist exposure and owner_run_ns_total coverage:
    let stats = ctx.parallel_turn_stats_snapshot().unwrap();
    let total_escape_ns: u64 = stats.escape_class_ns_total.iter().sum();
    assert!(
        stats.owner_run_ns_total >= total_escape_ns,
        "owner_run_ns_total ({}) must cover sum of escape_class_ns_total ({})",
        stats.owner_run_ns_total,
        total_escape_ns
    );
    let plist_check = eval_printed(
        &mut ctx,
        "(let* ((s (neomacs-parallel-stats))
                (counts (plist-get s :escape-class-counts))
                (ns (plist-get s :escape-class-ns-total))
                (wait (plist-get s :escape-class-wait-ns-total))
                (hold (plist-get s :escape-class-hold-ns-total)))
           (list (> (plist-get s :owner-run-ns-total) 0)
                 (> (plist-get s :unadmitted-callee-escapes) 0)
                 (> (plist-get counts :specials) 0)
                 (> (plist-get counts :buffer) 0)
                 (> (plist-get counts :hash) 0)
                 (numberp (plist-get counts :cons-alloc))
                 (> (plist-get counts :vector) 0)
                 (> (plist-get counts :setcar-write) 0)
                 (> (plist-get counts :other-world) 0)
                 (> (plist-get wait :hash) 0)
                 (> (plist-get hold :hash) 0)
                 (= (plist-get ns :hash) (+ (plist-get wait :hash) (plist-get hold :hash)))))",
    );
    assert_eq!(plist_check, "(t t t t t t t t t t t t)");

    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn erroring_escaping_op_is_subtracted_from_dispatch_denominator_once() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           ;; Const0(1), Const1(0), Div(165), Return(135): 2 turn-free ops before
           ;; signaling `arith-error` (vm_try! ticket #1 + resume_flow! ticket #2).
           (fset 'p4-div-zero (p4-bc 0 '(192 193 165 135) [1 0] 3))
           ;; Const0(signal), Const1(error), Const2((\"boom\")), Call(2)=34, Return(135): 3 turn-free
           ;; ops before signaling `error` (serial Op::Call ticket #1 + resume_flow! ticket #2).
           (fset 'p4-call-signal (p4-bc 0 '(192 193 194 34 135) [signal error (\"boom\")] 4))
           ;; Admitted countdown loop running (/ 10 n) for n = 10..0: 10 successful
           ;; iterations followed by arith-error on n = 0.
           (fset 'p4-loop-div-zero
                 (p4-bc 257 '(192 1 193 86 131 21 0 137 194 3 165 92 178 1 1 83 178 2 130 1 0 135)
                        [0 -1 10] 5)))",
    );
    // Open the era and warm `p4-rec` once so both engines run identical warm paths.
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p4-loop-rem 1)"), "(0 t)");
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p4-rec 2)"), "(2 t)");

    let measure_parity = |ctx: &mut Context,
                          label: &str,
                          thunk_expr: &str,
                          expected_err_sym: &str,
                          exact_expected: Option<u64>| {
        let serial_before = ctx.parallel_turn_stats_snapshot().unwrap();
        {
            let out = eval_printed(
                ctx,
                &format!(
                    "(let ((th (neomacs-make-parallel-thread {thunk_expr} \"{label}-s\")))
                       (list (thread-join th)
                             (car (thread-last-error))
                             (neomacs-thread-parallel-p th)))"
                ),
            );
            assert_eq!(out, format!("(nil {expected_err_sym} t)"), "{label} serial");
        }
        let serial_after = ctx.parallel_turn_stats_snapshot().unwrap();
        let serial_dispatches =
            serial_after.owner_local_dispatches - serial_before.owner_local_dispatches;

        if let Some(exact) = exact_expected {
            assert_eq!(
                serial_dispatches, exact,
                "{label}: expected exact {exact} turn-free dispatches on serial VM"
            );
        } else {
            assert!(
                serial_dispatches > 0,
                "{label}: expected positive turn-free dispatches before unwind"
            );
        }
    };

    // 1. Direct vm_try! + resume_flow! signaling op:
    measure_parity(
        &mut ctx,
        "div0",
        "(symbol-function 'p4-div-zero)",
        "arith-error",
        Some(2),
    );
    // 2. Direct serial Op::Call + resume_flow! signaling op:
    measure_parity(
        &mut ctx,
        "call-sig",
        "(symbol-function 'p4-call-signal)",
        "error",
        Some(3),
    );
    // 3. Multi-iteration admitted loop ending in signaling Div by 0:
    measure_parity(
        &mut ctx,
        "loop-div0",
        "(p4-thunk 'p4-loop-div-zero 10)",
        "arith-error",
        None,
    );
    // 4. Depth-overflow unwind path (`p4-rec` exceeding `max-lisp-eval-depth`):
    //    Thunk (3 ops: Const, Const, Call) + (max_depth - 2) frames * 8 ops +
    //    final overflowing frame (7 ops before Call escapes for depth overflow).
    //    Serial VM runs all frames up to `max-lisp-eval-depth` (1600) owner-locally
    //    and subtracts the overflowing Call exactly once (`3 + 1598*8 + 7 = 12794`).
    {
        let max_depth = ctx.max_depth as u64;
        let expected_serial_depth_ops = 3 + (max_depth - 2) * 8 + 7;

        let serial_before = ctx.parallel_turn_stats_snapshot().unwrap();
        {
            let out = eval_printed(
                &mut ctx,
                "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-rec 5000) \"depth-s\")))
                   (list (thread-join th)
                         (car (thread-last-error))
                         (neomacs-thread-parallel-p th)))",
            );
            assert_eq!(out, "(nil error t)", "depth-unwind serial");
        }
        let serial_after = ctx.parallel_turn_stats_snapshot().unwrap();
        let serial_dispatches =
            serial_after.owner_local_dispatches - serial_before.owner_local_dispatches;
        assert_eq!(
            serial_dispatches, expected_serial_depth_ops,
            "serial VM depth-overflow unwind must subtract the overflowing Call once"
        );
    }
    // 5. Repeated erroring escaping op caught in a `condition-case` loop:
    {
        let out = eval_printed(
            &mut ctx,
            "(let ((th (neomacs-make-parallel-thread
                         (lambda ()
                           (let ((caught 0) (i 0))
                             (while (< i 50)
                               (condition-case nil
                                   (p4-div-zero)
                                 (arith-error (setq caught (1+ caught))))
                               (setq i (1+ i)))
                             caught))
                         \"cc-div0\")))
               (list (thread-join th) (neomacs-thread-parallel-p th)))",
        );
        assert_eq!(out, "(50 t)");
    }
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Ring waiter N2: a Baton-to-Baton `thread-yield` ping-pong still hands each
/// yield's turn to a parallel owner parked on the held stop. Main and a Green
/// worker both loop on `thread-yield` until the owner sets `p4-yw`. Before
/// N2 a ready Green peer short-circuited the parked-owner check, so the two
/// Baton threads handed the interval to each other and the owner stayed
/// parked: GNU's `thread-yield` lets every other thread run, the owner
/// included.
#[test]
fn a_baton_yield_ping_pong_still_hands_turns_to_a_parked_owner() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            &format!(
                "(progn (defvar p4-yw nil) {P4_YW_BODY}
                   (fset 'p4-yw-spin (p4-bc 257 '(192 1 33 136 193 194 33 135) [p4-loop-rem p4-yw-body 1000] 3))
                   (p4-yw-spin 1))"
            )
        ),
        "(2997 7 . 8)"
    );
    let out = eval_printed(
        &mut ctx,
        "(progn (setq p4-yw nil)
           (let* ((owner (neomacs-make-parallel-thread (p4-thunk 'p4-yw-spin 300000) \"pp-owner\"))
                  (peer (make-thread (lambda ()
                                       (let ((k 0))
                                         (while (and (null p4-yw) (< k 300000))
                                           (thread-yield) (setq k (1+ k)))))
                                     \"pp-peer\"))
                  (k 0))
             (while (and (null p4-yw) (< k 300000)) (thread-yield) (setq k (1+ k)))
             (thread-join peer)
             (list p4-yw (< k 300000) (thread-join owner) (neomacs-thread-parallel-p owner))))",
    );
    assert_eq!(
        out, "(t t (2997 7 . 8) t)",
        "the parked owner progressed while two Baton threads yielded to each other"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Define `p4-yw-spin` (the parked-owner body the yield rows share):
/// `(lambda (n) (p4-loop-rem n) (p4-yw-body 1000))`.
fn define_yield_spin(ctx: &mut Context) {
    assert_eq!(
        eval_printed(
            ctx,
            &format!(
                "(progn (defvar p4-yw nil) {P4_YW_BODY}
                   (fset 'p4-yw-spin (p4-bc 257 '(192 1 33 136 193 194 33 135) [p4-loop-rem p4-yw-body 1000] 3))
                   (p4-yw-spin 1))"
            )
        ),
        "(2997 7 . 8)"
    );
}

/// Step (b), the GNU contract: once another thread wins the lock at a
/// `thread-yield`, it keeps it until its own switch point (thread.c
/// `yield_callback`; on the attested oracle a worker's 3M-step loop went
/// from 0 to done inside one yield). With a 30 s window, Main's yields while
/// the owner runs open a window that lasts until the owner finishes: the loop
/// ends with the owner dead. The row asserts at least one window and a
/// finished owner, not exactly one window: an owner that blocks for a moment
/// (a ticket) ends a window early. RED before the window: each yield gave the
/// owner only the gap until Main's next interval (no window counter moved).
///
/// A window opens only when a yield finds the owner parked at Main's stop.
/// The owner also gets turns without a window (its `garbage-collect` park
/// points can be served at Main's stops), so on a loaded host it can finish
/// before any yield finds it parked: an oversubscribed run (two CPUs, six
/// spinners) finished window-less in 24 of 200 runs, Main yielding 4,596 to
/// 8,123 times (78z nojit flake). The row therefore settles on the event:
/// each attempt starts a fresh owner, and an attempt in which no yield
/// opened a window is retried, up to 10 attempts.
#[test]
fn a_yield_window_runs_a_parked_owner_until_it_finishes() {
    const ATTEMPTS: usize = 10;
    let mut ctx = with_prelude();
    define_yield_spin(&mut ctx);
    ctx.set_yield_window_quantum_for_test(std::time::Duration::from_secs(30));
    for attempt in 1..=ATTEMPTS {
        let windows_before = ctx.yield_windows_opened_for_test();
        let out = eval_printed(
            &mut ctx,
            "(progn (setq p4-yw nil)
               (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-yw-spin 300000) \"yw-win\")) (k 0))
                 (while (and (thread-live-p th) (< k 300000)) (thread-yield) (setq k (1+ k)))
                 (list (thread-live-p th) (< k 300000) (thread-join th) (neomacs-thread-parallel-p th))))",
        );
        assert_eq!(
            out, "(nil t (2997 7 . 8) t)",
            "the owner finished while Main yielded (attempt {attempt})"
        );
        if ctx.yield_windows_opened_for_test() > windows_before {
            break;
        }
        assert!(
            attempt < ATTEMPTS,
            "no yield opened a window for the parked owner in {ATTEMPTS} attempts"
        );
    }
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Step (b): a yield window ends as soon as the owner blocks, not at its
/// deadline (GNU: the winner keeps the lock only until its own switch
/// point; `condition-wait` is one, thread.c :446-471). The owner spins,
/// then calls the interpreted `p4-cv-block`, which waits on a condition
/// variable under a ticket. With a 30 s window, Main sees the owner waiting
/// well inside the bound. Mutation (the window ignores a blocked owner):
/// Main's first yield returns only at the 30 s deadline.
#[test]
fn a_yield_window_ends_when_the_owner_blocks() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (defvar p4-stage nil) (defvar p4-m (make-mutex)) (defvar p4-cv (make-condition-variable p4-m))
           (fset 'p4-cv-block (lambda (n) (mutex-lock p4-m) (unwind-protect (progn (setq p4-stage 'waiting) (condition-wait p4-cv)) (mutex-unlock p4-m)) (setq p4-stage 'woken) n))
           (fset 'p4-cv-spin (p4-bc 257 '(192 1 33 136 193 194 33 135) [p4-loop-rem p4-cv-block 1000] 3)))",
    );
    ctx.set_yield_window_quantum_for_test(std::time::Duration::from_secs(30));
    let windows_before = ctx.yield_windows_opened_for_test();
    let started = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(progn (setq p4-stage nil)
           (let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-cv-spin 300000) \"yw-cv\")) (k 0))
             (while (and (null (eq p4-stage 'waiting)) (< k 300000)) (thread-yield) (setq k (1+ k)))
             (mutex-lock p4-m) (condition-notify p4-cv t) (mutex-unlock p4-m)
             (let ((result (thread-join th))) (list p4-stage result (neomacs-thread-parallel-p th)))))",
    );
    let elapsed = started.elapsed();
    assert!(
        ctx.yield_windows_opened_for_test() > windows_before,
        "a yield opened a window for the parked owner"
    );
    assert_eq!(out, "(woken 1000 t)", "the owner blocked, then woke");
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "the window ended when the owner blocked, not at its 30 s deadline: {elapsed:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Define `p4-cell-spin`, an owner body that runs until Main sets the car
/// of its CELL argument: `(lambda (cell n) (while (null (car cell))
/// (p4-loop-rem n)) n)`. The flag is a cons field, read owner-locally
/// (`Sealed(ConsFieldRead)`); a special-variable flag would make the body an
/// unadmitted callee that runs whole under one ticket and never sees Main's
/// store. `p4-cell` holds the cell.
fn define_stoppable_spin(ctx: &mut Context) {
    eval_printed(
        ctx,
        "(progn (defvar p4-cell nil)
           (fset 'p4-cell-spin (p4-bc 514 '(1 64 132 12 0 192 1 33 136 130 0 0 135) [p4-loop-rem] 4)))",
    );
}

/// Step (b): a ready Baton peer ends a yield window at once, so a
/// Baton-to-Baton yield ping-pong stays fast beside an owner that never
/// finishes on its own. The window's give-back still ends the keeper's stop,
/// so the parked owner runs in each gap (N2's row covers its progress). The
/// row uses a 1 s window and 20 peer yields: with the window, the ping-pong
/// takes milliseconds; under the mutation (the window ignores a ready Baton
/// peer) every Main yield waits out its 1 s, so the row fails on its 10 s
/// bound after about 20 s instead of hanging.
///
/// A window opens only when a yield finds the owner parked at the group's
/// stop. The keeper takes a stop for Main, and grants Main the World only
/// once every enrolled owner has parked; so once the owner has joined the
/// era, every Main yield finds it parked. The flake (3/40 under 8-way load on
/// main da74867b56) was the gap before the new owner first joined: the 20
/// yields could all run in it. Main therefore settles on the event itself:
/// it yields, one at a time, until a yield has opened a window (the counter
/// moves only when the yield saw the owner parked), and only then starts the
/// peer.
#[test]
fn a_ready_baton_peer_ends_a_yield_window_at_once() {
    let mut ctx = with_prelude();
    define_stoppable_spin(&mut ctx);
    ctx.set_yield_window_quantum_for_test(std::time::Duration::from_secs(1));
    eval_printed(
        &mut ctx,
        "(progn (setq p4-cell (list nil))
           (setq p4-yw-owner
                 (neomacs-make-parallel-thread (p4-thunk 'p4-cell-spin p4-cell 100000) \"pp-owner\"))
           t)",
    );
    let settle = std::time::Instant::now();
    let joined_before = ctx.yield_windows_opened_for_test();
    while ctx.yield_windows_opened_for_test() == joined_before {
        assert!(
            settle.elapsed() < std::time::Duration::from_secs(60),
            "a Main yield finds the spinning owner parked"
        );
        eval_printed(&mut ctx, "(thread-yield)");
    }
    let windows_before = ctx.yield_windows_opened_for_test();
    let started = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(let ((peer (make-thread (lambda () (let ((k 0)) (while (< k 20) (thread-yield) (setq k (1+ k)))) 'peer-done) \"pp-peer\")))
           ;; Main yields only while the peer lives: with the peer gone,
           ;; each yield would rightly wait out its window.
           (while (thread-live-p peer) (thread-yield))
           (let ((peer-result (thread-join peer)))
             (setcar p4-cell t)
             (list peer-result (thread-join p4-yw-owner))))",
    );
    let elapsed = started.elapsed();
    assert_eq!(out, "(peer-done 100000)", "both threads finished");
    assert!(
        ctx.yield_windows_opened_for_test() > windows_before,
        "Main's yields opened windows for the parked owner"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "a ready Baton peer ended each window at once: {elapsed:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Step (b): a Baton peer whose `sleep-for` ends inside a yield window ends
/// the window (GNU's `thread-yield` lets every other thread run, so a
/// sleeper whose time is up competes for the lock). Main yields while the
/// peer sleeps 300 ms beside a parked owner, with 30 s windows; the window
/// expires the peer's deadline at its next step and ends, so the loop ends
/// in about 300 ms. Mutation (the window does not expire deadlines or poll
/// the selectors): the yield returns only at the 30 s deadline, and the row
/// fails on its 10 s bound.
#[test]
fn a_sleeping_baton_peer_whose_time_is_up_ends_a_yield_window() {
    let mut ctx = with_prelude();
    define_stoppable_spin(&mut ctx);
    ctx.set_yield_window_quantum_for_test(std::time::Duration::from_secs(30));
    let windows_before = ctx.yield_windows_opened_for_test();
    let started = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(progn (setq p4-cell (list nil))
           (let* ((owner (neomacs-make-parallel-thread (p4-thunk 'p4-cell-spin p4-cell 100000) \"sl-owner\"))
                  (peer (make-thread (lambda () (sleep-for 0.3) 'slept) \"sl-peer\")))
             (while (thread-live-p peer) (thread-yield))
             (let ((peer-result (thread-join peer)))
               (setcar p4-cell t)
               (list peer-result (thread-join owner)))))",
    );
    let elapsed = started.elapsed();
    assert_eq!(out, "(slept 100000)", "both threads finished");
    assert!(
        ctx.yield_windows_opened_for_test() > windows_before,
        "Main's yields opened windows for the parked owner"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the peer's expired sleep ended the window: {elapsed:?}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

/// Step (b) at the production quantum: the owner computes `p4-yw-sum`
/// (3000 calls over 2000 steps) while Main yields until it is done. Every
/// yield that finds the owner parked opens a window of up to
/// `YIELD_WINDOW_QUANTUM`, so the owner's work takes few windows, each a real
/// slice of owner progress. Main's yield count is not the measure: a yield
/// that finds the owner waiting for a serial ticket rather than parked serves
/// the ticket and opens no window (macmini arm64 counted 9666 such yields in
/// one run). The upper bound scales with the run's wall time, so it holds in
/// TSan and debug builds. Mutation (the yield takes the ordinary transfer): no
/// window opens.
#[test]
fn a_main_yield_loop_needs_few_windows_at_the_production_quantum() {
    let mut ctx = with_prelude();
    s3b_sum_caller(&mut ctx, "p4-yw-sum", "p4-loop-rem");
    let windows_before = ctx.yield_windows_opened_for_test();
    let started = std::time::Instant::now();
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p4-yw-sum 3000 2000) \"yw-q\")) (k 0))
           (while (and (thread-live-p th) (< k 300000)) (thread-yield) (setq k (1+ k)))
           (list (null (thread-live-p th)) (thread-join th)))",
    );
    let elapsed = started.elapsed();
    let windows = ctx.yield_windows_opened_for_test() - windows_before;
    let main = eval_printed(&mut ctx, "(p4-yw-sum 3000 2000)");
    assert_eq!(
        out,
        format!("(t {main})"),
        "the owner finished with Main's result"
    );
    assert!(windows >= 1, "Main's yields opened windows for the owner");
    // Each window runs to its 4 ms deadline unless the owner finishes or
    // blocks, so the count is bounded by the run's own length: at most one
    // window per 2 ms of wall time (twice the quantum's rate) plus slack.
    // This scales with the build (TSan, debug) instead of a fixed count.
    let bound = elapsed.as_millis() as u64 / 2 + 10;
    assert!(
        windows <= bound,
        "{windows} windows in {elapsed:?}: each window should give the owner a real slice"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn fast_reattach_hits_on_same_world_escapes_without_gc() {
    let mut ctx = with_prelude();
    // Open the era and warm `p4-loop-expt` once.
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p4-loop-expt 5)"), "(5 t)");

    let (hits_before, fallbacks_before) = super::serial_detach::fast_reattach_counts_for_test();
    assert_eq!(
        eval_printed(&mut ctx, "(p4-run 'p4-loop-expt 100)"),
        "(100 t)"
    );
    let (hits_after, fallbacks_after) = super::serial_detach::fast_reattach_counts_for_test();

    let hits_delta = hits_after - hits_before;
    let fallbacks_delta = fallbacks_after - fallbacks_before;
    assert!(
        hits_delta >= 100,
        "100 escaping iterations on same World/carrier without GC must use fast reattach: hits={hits_delta}, fallbacks={fallbacks_delta}"
    );
    // Only the initial thread-entry attach (from `OwnerSerialState::begin`)
    // takes the full path; every mid-turn escape reattach takes the fast path.
    assert!(
        fallbacks_delta <= 1,
        "no mid-turn escape should fall back to full reset when no GC ran: hits={hits_delta}, fallbacks={fallbacks_delta}"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn fast_reattach_fails_closed_on_gc_between_escapes_and_invalidates_caches() {
    let mut ctx = with_prelude();
    // Open the era and define a two-phase escaping owner:
    // 1. Escape to run regex/symbol-name/multibyte-string ops (populating
    //    GC-sensitive carrier caches), set `fr-ready`, then spin owner-locally
    //    waiting for Main to run `(garbage-collect)` and flip `fr-go`.
    // 2. Escape again after GC and verify regex, symbol-name, and multibyte
    //    indexing still produce exact GNU results.
    eval_printed(
        &mut ctx,
        "(progn
           (defvar fr-ready nil)
           (defvar fr-go nil)
           (defvar fr-str (copy-sequence \"a\\u00e9b\\u00e9c\"))
           (fset 'fr-phase1 (lambda ()
                              (let ((m (string-match \"b\\\\(é\\\\)c\" fr-str))
                                    (n (symbol-name 'fr-phase1))
                                    (c (aref fr-str 3)))
                                (setq fr-ready t)
                                (list m n c))))
           (fset 'fr-check-go (lambda () fr-go))
           (fset 'fr-phase2 (lambda ()
                              (list (string-match \"b\\\\(é\\\\)c\" fr-str)
                                    (symbol-name 'fr-phase2)
                                    (aref fr-str 3))))
           ;; Admitted owner-local loop: call fr-phase1, spin until fr-check-go, call fr-phase2.
           ;; Bytes: Const0(fr-phase1) Call0 Dup
           ;; loop: Const1(fr-check-go) Call0 GotoIfNil(loop)
           ;; Const2(fr-phase2) Call0 Cons Return -> use Call2(list) instead of Cons so body stays admitted!
           (fset 'fr-body
                 (p4-bc 0 '(192 193 32 194 32 131 3 0 195 32 34 135)
                        [list fr-phase1 fr-check-go fr-phase2] 5)))",
    );
    // Warm the era once.
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p4-loop-rem 1)"), "(0 t)");
    let (_, fallbacks_before) = super::serial_detach::fast_reattach_counts_for_test();

    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'fr-body) \"fr-gc\"))
               (k 0))
           (while (and (null fr-ready) (< k 200000))
             (thread-yield)
             (setq k (1+ k)))
           ;; Force a real GC while the owner is detached/escaping, then let it finish.
           (garbage-collect)
           (setq fr-go t)
           (list fr-ready (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    let (hits_after, fallbacks_after) = super::serial_detach::fast_reattach_counts_for_test();
    assert_eq!(
        out, "(t ((2 \"fr-phase1\" 233) (2 \"fr-phase2\" 233)) t)",
        "post-GC regex, symbol-name, and multibyte indexing must match GNU"
    );
    assert!(
        hits_after >= 1,
        "pre-GC escapes must still exercise fast reattach: hits={hits_after}"
    );
    assert!(
        fallbacks_after - fallbacks_before >= 2,
        "forcing GC between escapes must fail closed to full reset (entry + post-GC fallback >= 2, got {})",
        fallbacks_after - fallbacks_before
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn fast_reattach_invalidates_string_pos_cache_on_width_changing_main_mutation() {
    let mut ctx = with_prelude();
    // Explicitly covers non-GC mutation under fast reattach.
    ctx.gc_stress = false;
    // Multibyte string "éa" (2 chars, 3 bytes: [0xc3, 0xa9, 0x61]):
    // char 0 = ?é (2 bytes), char 1 = ?a (97, byte offset 2).
    // Owner reads `(aref sp-str 1)` -> 97, caching (char_pos=1 -> byte_pos=2)
    // in its thread-local `string_pos_cache`.
    // Main mutates `sp-str` IN PLACE (exact same Value, `data` pointer, and
    // `sbytes == 3`) to "aé" ([0x61, 0xc3, 0xa9]): char 1 is now ?é (233) at
    // byte offset 1. Main's mutation bumps only Main's thread-local `EPOCH`.
    // Owner fast-reattaches without GC and reads `(aref sp-str 1)` -> MUST get
    // 233 (removing `reset_string_pos_cache()` in `carrier_tls.rs` fails this
    // test RED because the owner reads the stale byte offset 2 = 0xa9).
    let sp_str = ctx
        .eval_str(
            "(progn
               (defvar sp-ready nil)
               (defvar sp-go nil)
               (defvar sp-str (copy-sequence \"\\u00e9a\"))
               (fset 'sp-read (lambda () (aref sp-str 1)))
               (fset 'sp-phase1 (lambda () (prog1 (sp-read) (setq sp-ready t))))
               (fset 'sp-check-go (lambda () sp-go))
               (fset 'sp-body
                     (p4-bc 0 '(192 193 32 194 32 131 3 0 195 32 34 135)
                            [list sp-phase1 sp-check-go sp-read] 5))
               sp-str)",
        )
        .expect("setup sp-str");
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p4-loop-rem 1)"), "(0 t)");
    let gc_before = ctx.tagged_heap.gc_collections();
    let (hits_before, _) = super::serial_detach::fast_reattach_counts_for_test();

    let th = ctx
        .eval_str("(neomacs-make-parallel-thread (symbol-function 'sp-body) \"sp-width\")")
        .expect("spawn owner");
    ctx.eval_str(
        "(let ((k 0))
           (while (and (null sp-ready) (< k 200000))
             (thread-yield)
             (setq k (1+ k))))",
    )
    .expect("wait for owner phase 1");

    // Mutate `sp-str` in place on Main: same data pointer, same sbytes (3),
    // shifted multibyte char boundaries ("éa" -> "aé"), zero GC.
    let ptr_before = sp_str.as_lisp_string().expect("string").as_bytes().as_ptr();
    let sbytes_before = sp_str.as_lisp_string().expect("string").sbytes();
    assert_eq!(sbytes_before, 3);
    sp_str.with_lisp_string_mut(|s| {
        s.mutate_bytes(|bytes| {
            bytes.clear();
            bytes.extend_from_slice("aé".as_bytes());
        });
    });
    assert_eq!(
        sp_str.as_lisp_string().expect("string").as_bytes().as_ptr(),
        ptr_before,
        "in-place mutation must preserve data pointer so only string_pos_cache invalidation can save the owner"
    );
    assert_eq!(sp_str.as_lisp_string().expect("string").sbytes(), 3);

    ctx.eval_str("(setq sp-go t)").expect("release owner");
    let joined = ctx
        .apply(neovm_value::value::Value::symbol("thread-join"), vec![th])
        .expect("join owner");
    let is_par = ctx
        .apply(
            neovm_value::value::Value::symbol("neomacs-thread-parallel-p"),
            vec![th],
        )
        .expect("parallel-p");
    let gc_after = ctx.tagged_heap.gc_collections();
    let (hits_after, _) = super::serial_detach::fast_reattach_counts_for_test();

    assert_eq!(
        print_value(&joined),
        "(97 233)",
        "fast reattach must invalidate string_pos_cache so owner reads ?é (233), not stale byte offset 2"
    );
    assert_eq!(print_value(&is_par), "t");
    assert_eq!(
        gc_before, gc_after,
        "test intends to cover non-GC mutation under fast reattach"
    );
    assert!(
        hits_after > hits_before,
        "fast reattach must have been taken during the non-GC width-changing mutation"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn fast_reattach_kept_caches_revalidate_across_main_mutations() {
    let mut ctx = with_prelude();
    // Explicitly covers non-GC mutations under fast reattach.
    ctx.gc_stress = false;
    // Covers all three kept carrier-TLS caches across same-World fast reattach
    // with Main mutating between detach and reattach (zero GC):
    // 1. Regex compiled pattern cache (`\\sw`) across Main's `modify-syntax-entry`;
    // 2. `SUBR_BY_SYM` across Main's `unintern` (bumps `symbol_registry_epoch`);
    // 3. JIT-inlined / cached callee across Main's `defalias`.
    eval_printed(
        &mut ctx,
        "(progn
           (defvar kc-ready nil)
           (defvar kc-go nil)
           (defvar kc-st (copy-syntax-table))
           ;; Callee mutated by Main via `defalias` between owner's fast-reattach phases:
           (fset 'kc-callee (p4-bc 257 '(137 192 92 135) [1] 3))
           (fset 'kc-callee-v2 (p4-bc 257 '(137 192 92 135) [100] 3))
           ;; Loop calling `kc-callee` (admitted; compiles under JIT):
           (fset 'kc-call-loop
                 (p4-bc 257 '(192 137 137 3 87 131 19 0 1 193 2 33 92 178 2 84 130 2 0 1 135)
                        [0 kc-callee] 6))
           (fset 'kc-unintern-probe-fn (lambda () (unintern 'kc-ephemeral-sym)))
           (fset 'kc-phase1
                 (lambda ()
                   (set-syntax-table kc-st)
                   (let ((r1 (string-match \"\\\\sw\" \"a\"))
                         (s1 (car '(11 22)))
                         (j1 (kc-call-loop 10)))
                     (setq kc-ready t)
                     (list r1 s1 j1))))
           (fset 'kc-check-go (lambda () kc-go))
           (fset 'kc-phase2
                 (lambda ()
                   (set-syntax-table kc-st)
                   (let ((r2 (string-match \"\\\\sw\" \"a\"))
                         (s2 (car '(33 44)))
                         (j2 (kc-call-loop 10)))
                     (list r2 s2 j2))))
           (fset 'kc-body
                 (p4-bc 0 '(192 193 32 194 32 131 3 0 195 32 34 135)
                        [list kc-phase1 kc-check-go kc-phase2] 5)))",
    );
    // Warm `kc-call-loop` and open era before measuring.
    assert_eq!(
        eval_printed(&mut ctx, "(p4-run 'kc-call-loop 10)"),
        "(55 t)"
    );
    let gc_before = ctx.tagged_heap.gc_collections();
    let (hits_before, _) = super::serial_detach::fast_reattach_counts_for_test();

    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'kc-body) \"kc-mut\"))
               (k 0))
           (while (and (null kc-ready) (< k 200000))
             (thread-yield)
             (setq k (1+ k)))
           ;; 1. Mutate syntax table (invalidates regex cache via SYNTAX_TABLE_MUTATION_EPOCH)
           (modify-syntax-entry ?a \".\" kc-st)
           ;; 2. Unintern a symbol (bumps symbol_registry_epoch, invalidating SUBR_BY_SYM)
           (intern \"kc-temp-subr-epoch-bump\")
           (unintern \"kc-temp-subr-epoch-bump\" obarray)
           ;; 3. Redefine JIT/cached callee via defalias (bumps function_epoch)
           (defalias 'kc-callee (symbol-function 'kc-callee-v2))
           (setq kc-go t)
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    let gc_after = ctx.tagged_heap.gc_collections();
    let (hits_after, _) = super::serial_detach::fast_reattach_counts_for_test();

    // sum_{i=0..9} (i + 1) = 55; sum_{i=0..9} (i + 100) = 1045.
    assert_eq!(
        out, "(((0 11 55) (nil 33 1045)) t)",
        "kept regex, SUBR_BY_SYM, and JIT/function-cell caches must all revalidate across Main mutations under fast reattach"
    );
    assert_eq!(
        gc_before, gc_after,
        "test intends to cover non-GC mutations under fast reattach"
    );
    assert!(
        hits_after > hits_before,
        "fast reattach must have been taken across Main's mutations"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn owner_local_uncontended_mutex_lock_unlock_takes_zero_escapes() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar b22-mx (make-mutex \"b22-mx\"))
           ;; (lambda (m n) (let ((i 0)) (while (< i n) (mutex-lock m) (mutex-lock m) (mutex-unlock m) (mutex-unlock m) (setq i (1+ i))) i))
           (fset 'b22-loop
                 (p4-bc 514 '(192 137 2 87 131 27 0 193 3 33 136 193 3 33 136 194 3 33 136 194 3 33 136 84 130 1 0 135)
                        [0 mutex-lock mutex-unlock] 6))
           ;; 0-arg wrapper thunk calling (b22-loop b22-mx n)
           (fset 'b22-thunk (lambda (m n) (p4-bc 0 '(192 193 194 34 135) (vector 'b22-loop m n) 4))))",
    );
    // Warm `b22-loop` admission memo once on an owner.
    let warm = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (b22-thunk b22-mx 5) \"b22-warm\")))
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(warm, "(5 t)");

    let before = ctx.parallel_turn_stats_snapshot().unwrap();
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (b22-thunk b22-mx 5000) \"b22-run\")))
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(out, "(5000 t)");
    let after = ctx.parallel_turn_stats_snapshot().unwrap();

    assert_eq!(
        after.escapes - before.escapes,
        0,
        "20,000 uncontended mutex-lock/mutex-unlock calls (including recursive depth 2) must take 0 escapes"
    );
    assert!(
        after.owner_local_dispatches - before.owner_local_dispatches >= 5000 * 16,
        "loop must run turn-free on the serial owner VM"
    );
    // Verify mutex is cleanly unlocked afterwards by locking/unlocking on Main.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (mutex-lock b22-mx) (mutex-unlock b22-mx) 'ok)"
        ),
        "ok"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn owner_local_mutex_wrong_type_and_not_owner_escape_with_gnu_errors() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar b22-err-free (make-mutex \"b22-err-free\"))
           (defvar b22-err-main (make-mutex \"b22-err-main\"))
           (fset 'b22-lock1 (lambda (x) (p4-bc 0 '(192 193 33 135) (vector 'mutex-lock x) 3)))
           (fset 'b22-unlock1 (lambda (x) (p4-bc 0 '(192 193 33 135) (vector 'mutex-unlock x) 3))))",
    );
    let wta_lock = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (b22-lock1 42) \"wta-l\")))
           (list (thread-join th) (thread-last-error) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(wta_lock, "(nil (wrong-type-argument mutexp 42) t)");

    let wta_unlock = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (b22-unlock1 nil) \"wta-u\")))
           (list (thread-join th) (thread-last-error) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(wta_unlock, "(nil (wrong-type-argument mutexp nil) t)");

    let unowned_free = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (b22-unlock1 b22-err-free) \"unowned-free\")))
           (list (thread-join th) (thread-last-error) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(
        unowned_free,
        "(nil (error \"Cannot unlock mutex owned by another thread\") t)"
    );

    eval_printed(&mut ctx, "(mutex-lock b22-err-main)");
    let unowned_main = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (b22-unlock1 b22-err-main) \"unowned-main\")))
           (list (thread-join th) (thread-last-error) (neomacs-thread-parallel-p th)))",
    );
    assert_eq!(
        unowned_main,
        "(nil (error \"Cannot unlock mutex owned by another thread\") t)"
    );
    eval_printed(&mut ctx, "(mutex-unlock b22-err-main)");
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn owner_local_mutex_recursive_depth_overflow_escapes_without_wrapping() {
    let mut ctx = with_prelude();
    let mx_val = ctx
        .eval_str("(defvar b22-ovf-mx (make-mutex \"b22-ovf-mx\")) b22-ovf-mx")
        .expect("create mutex");
    let mx_handle = ctx
        .threads
        .mutex_id_from_handle(&mx_val)
        .expect("mutex handle");

    // 1. Direct atomic payload unit check: depth == u32::MAX refuses turn-free
    //    re-entrant lock without wrapping, and serial lock returns DepthExhausted.
    {
        let payload = ctx.threads.mutex_payload(mx_handle).expect("payload");
        assert!(payload.try_lock_uncontended(77));
        payload.set_depth_for_test(u32::MAX);
        assert!(
            !payload.try_lock_uncontended(77),
            "depth == u32::MAX must fail turn-free lock so caller escapes"
        );
        assert_eq!(
            payload.lock_serial_or_mark_waiter(77),
            neovm_value::heap_types::threading::MutexSerialLock::DepthExhausted,
            "serial lock at u32::MAX must report DepthExhausted without wrapping"
        );
        // Verify depth stayed u32::MAX (did not wrap to 0) and still owned by 77:
        match payload.ownership() {
            neovm_value::heap_types::threading::MutexOwnership::Locked { owner, depth } => {
                assert_eq!(owner.native_key(), 77);
                assert_eq!(depth.get(), u32::MAX);
            }
            other => panic!("expected Locked at u32::MAX, got {other:?}"),
        }
        // Reset back to depth 1 and unlock cleanly.
        payload.set_depth_for_test(1);
        assert!(payload.try_unlock_uncontended(77, || false));
    }

    // 2. End-to-end parallel owner: lock `b22-ovf-mx`, escape via `b22-max-depth`
    //    hook (on Main/ticket) to set depth to `u32::MAX`, then return to
    //    turn-free owner bytecode and execute `(mutex-lock b22-ovf-mx)` -> must
    //    escape cleanly and signal "Mutex recursion depth limit exceeded" while
    //    leaving `b22-ovf-mx` locked at depth `u32::MAX`.
    eval_printed(
        &mut ctx,
        "(progn
           (defvar b22-ovf-gate (make-mutex \"b22-ovf-gate\"))
           (defvar b22-ovf-ready nil)
           (mutex-lock b22-ovf-gate)
           ;; (lambda () (mutex-lock b22-ovf-mx) (setq b22-ovf-ready t) (mutex-lock b22-ovf-gate) (mutex-unlock b22-ovf-gate) (mutex-lock b22-ovf-mx))
           ;; Use an admitted owner-local body calling a helper that sets ready+waits on gate,
           ;; then performs a turn-free (mutex-lock b22-ovf-mx) right after!
           (fset 'b22-ovf-wait (lambda ()
                                 (setq b22-ovf-ready t)
                                 (mutex-lock b22-ovf-gate)
                                 (mutex-unlock b22-ovf-gate)))
           (fset 'b22-ovf-body
                 (p4-bc 0 '(192 193 33 136 194 32 136 192 193 33 135)
                        (vector 'mutex-lock b22-ovf-mx 'b22-ovf-wait) 4)))",
    );
    let th_val = ctx
        .eval_str("(neomacs-make-parallel-thread (symbol-function 'b22-ovf-body) \"b22-ovf\")")
        .expect("spawn owner");
    ctx.eval_str("(while (null b22-ovf-ready) (thread-yield))")
        .expect("wait for owner to acquire b22-ovf-mx");
    // Owner now holds `b22-ovf-mx` at depth 1 and is parked on `b22-ovf-gate`.
    {
        let payload = ctx.threads.mutex_payload(mx_handle).expect("payload");
        match payload.ownership() {
            neovm_value::heap_types::threading::MutexOwnership::Locked { owner, depth } => {
                assert_ne!(owner.native_key(), 0, "owner must hold b22-ovf-mx");
                assert_eq!(depth.get(), 1);
            }
            other => panic!("expected owner to hold b22-ovf-mx, got {other:?}"),
        }
        payload.set_depth_for_test(u32::MAX);
    }
    ctx.eval_str("(mutex-unlock b22-ovf-gate)")
        .expect("release gate");
    ctx.eval_str("(setq b22-ovf-th nil)").unwrap();
    let joined = ctx
        .apply(
            neovm_value::value::Value::symbol("thread-join"),
            vec![th_val],
        )
        .expect("join");
    assert!(joined.is_nil());
    let last_err = eval_printed(&mut ctx, "(thread-last-error)");
    assert_eq!(
        last_err, "(error \"Mutex recursion depth limit exceeded\")",
        "owner-local recursive lock at u32::MAX must signal exact overflow error"
    );
    // Verify depth stayed u32::MAX (never wrapped to 0)
    {
        let payload = ctx.threads.mutex_payload(mx_handle).expect("payload");
        match payload.ownership() {
            neovm_value::heap_types::threading::MutexOwnership::Locked { depth, .. } => {
                assert_eq!(depth.get(), u32::MAX);
            }
            other => panic!("mutex must remain locked at u32::MAX after overflow, got {other:?}"),
        }
    }
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn owner_local_mutex_final_unlock_delivers_pending_thread_signal_not_nested() {
    let mut ctx = with_prelude();
    let mx_val = ctx
        .eval_str("(defvar b22-sig-mx (make-mutex \"b22-sig-mx\")) b22-sig-mx")
        .expect("create mutex");
    let mx_handle = ctx
        .threads
        .mutex_id_from_handle(&mx_val)
        .expect("mutex handle");

    // 1. Direct atomic payload unit check (matches GNU `lisp_mutex_unlock` +
    //    `mutex_unlock_callback`, src/thread.c:259-271, 372-379):
    //    - nested unlock (depth 2 -> 1) does NOT consult `signal_pending` and succeeds;
    //    - final unlock (depth 1 -> 0) consults `signal_pending`: when true, returns
    //      `false` WITHOUT releasing so the caller escapes to release + raise signal.
    {
        let payload = ctx.threads.mutex_payload(mx_handle).expect("payload");
        assert!(payload.try_lock_uncontended(99));
        assert!(payload.try_lock_uncontended(99));
        let mut probed = false;
        assert!(
            payload.try_unlock_uncontended(99, || {
                probed = true;
                true
            }),
            "nested unlock (depth 2 -> 1) must succeed without probing signal_pending"
        );
        assert!(
            !probed,
            "nested unlock must not probe signal_pending (GNU thread.c:264-265)"
        );
        assert!(
            !payload.try_unlock_uncontended(99, || {
                probed = true;
                true
            }),
            "final unlock with pending signal must fail fast path so serial path unlocks & raises"
        );
        assert!(probed, "final unlock must check signal_pending");
        assert!(
            payload.is_owned_by(99),
            "failed fast unlock must leave mutex owned at depth 1 for serial unlock"
        );
        assert!(payload.try_unlock_uncontended(99, || false));
    }

    // 2. End-to-end GNU 31.1 oracle parity form on a thread:
    //    uncontended lock, recursive lock, and nested unlock do NOT raise;
    //    final unlock releases the mutex AND raises the pending thread-signal.
    let gnu_form_out = eval_printed(
        &mut ctx,
        "(progn
           (defvar b22-gnu-mx (make-mutex \"b22-gnu-sig\"))
           (defvar b22-gnu-log nil)
           (let ((th (make-thread
                      (lambda ()
                        (mutex-lock b22-gnu-mx)
                        (mutex-lock b22-gnu-mx)
                        (setq b22-gnu-log (cons 'locked-2 b22-gnu-log))
                        (mutex-unlock b22-gnu-mx)
                        (setq b22-gnu-log (cons 'nested-unlock-ok b22-gnu-log))
                        (condition-case e
                            (progn
                              (mutex-unlock b22-gnu-mx)
                              (setq b22-gnu-log (cons 'final-unlock-no-sig b22-gnu-log)))
                          (error
                           (setq b22-gnu-log (cons (list 'caught e) b22-gnu-log))
                           (mutex-lock b22-gnu-mx)
                           (mutex-unlock b22-gnu-mx)
                           (setq b22-gnu-log (cons 'relocked-after-caught b22-gnu-log))))))))
             (thread-signal th 'error (list \"sig-on-unlock\"))
             (condition-case nil (thread-join th) (error nil))
             (nreverse b22-gnu-log)))",
    );
    assert_eq!(
        gnu_form_out,
        "(locked-2 nested-unlock-ok (caught (error \"sig-on-unlock\")) relocked-after-caught)"
    );
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn owner_local_mutex_contended_wakeup_between_main_and_owners_no_lost_wake() {
    let mut ctx = with_prelude();
    // 3 parallel owners + Main all hammer one shared mutex (mixing turn-free
    // uncontended fast-path locks/unlocks, recursive depth-2 locks, and
    // contended WAITERS_BIT handoffs). Verifies 0 deadlocks, 0 lost wakeups,
    // and exact mutual exclusion under heavy contention.
    eval_printed(
        &mut ctx,
        "(progn
           (defvar b22-race-mx (make-mutex \"b22-race-mx\"))
           (defvar b22-race-counter 0)
           (fset 'b22-bump (lambda () (setq b22-race-counter (1+ b22-race-counter))))
           ;; Admitted owner-local loop:
           ;; (lambda (m n) (let ((i 0)) (while (< i n) (mutex-lock m) (mutex-lock m) (b22-bump) (mutex-unlock m) (mutex-unlock m) (setq i (1+ i))) i))
           (fset 'b22-race-loop
                 (p4-bc 514
                        '(192 137 2 87 131 30 0
                          193 3 33 136
                          193 3 33 136
                          195 32 136
                          194 3 33 136
                          194 3 33 136
                          84 130 1 0 135)
                        [0 mutex-lock mutex-unlock b22-bump] 6))
           (fset 'b22-race-thunk (lambda (m n) (p4-bc 0 '(192 193 194 34 135) (vector 'b22-race-loop m n) 4))))",
    );
    let out = eval_printed(
        &mut ctx,
        "(let ((t1 (neomacs-make-parallel-thread (b22-race-thunk b22-race-mx 150) \"b22-r1\"))
               (t2 (neomacs-make-parallel-thread (b22-race-thunk b22-race-mx 150) \"b22-r2\"))
               (t3 (neomacs-make-parallel-thread (b22-race-thunk b22-race-mx 150) \"b22-r3\"))
               (i 0))
           (while (< i 150)
             (mutex-lock b22-race-mx)
             (setq b22-race-counter (1+ b22-race-counter))
             (mutex-unlock b22-race-mx)
             (setq i (1+ i)))
           (list (thread-join t1) (thread-join t2) (thread-join t3)
                 b22-race-counter
                 (neomacs-thread-parallel-p t1)
                 (neomacs-thread-parallel-p t2)
                 (neomacs-thread-parallel-p t3)))",
    );
    assert_eq!(out, "(150 150 150 600 t t t)");
    let _ = super::owner_local::take_call_escapes_for_test();
    ctx.green_teardown();
}

#[test]
fn owner_local_mutex_kernel_rejects_foreign_world_heap_identity() {
    use crate::emacs_core::eval::parallel_exec::fixnum_kernel::MutexKernel;
    use neovm_value::tagged::gc::TaggedHeap;
    use neovm_value::value::Value;

    let mut ctx = with_prelude();
    let mutex_val = ctx
        .eval_str("(make-mutex \"world-a\")")
        .expect("make-mutex");
    let own_heap = ctx.tagged_heap.heap_identity();
    let foreign_heap = TaggedHeap::new().heap_identity();
    assert_ne!(own_heap, foreign_heap);

    assert_eq!(
        MutexKernel::Lock.run(&[mutex_val], foreign_heap, 1, || false),
        None,
        "foreign World HeapIdentity must fail closed to serial rejection"
    );
    assert_eq!(
        MutexKernel::Lock.run(&[mutex_val], own_heap, 1, || false),
        Some(Value::NIL),
        "same World HeapIdentity must take the turn-free uncontended lock fast path"
    );
    assert_eq!(
        MutexKernel::Unlock.run(&[mutex_val], foreign_heap, 1, || false),
        None,
        "foreign World HeapIdentity must not unlock another World's mutex"
    );
    assert_eq!(
        MutexKernel::Unlock.run(&[mutex_val], own_heap, 1, || false),
        Some(Value::NIL),
        "same World HeapIdentity must release the lock turn-free"
    );
    ctx.green_teardown();
}

#[test]
fn escape_class_sym_table_matches_name_map_and_inventory() {
    use super::driver_core::TicketEscapeClass;
    use super::escape_class::{classify_subr_name, classify_subr_sym};
    use crate::emacs_core::subr::effect_catalog::inventory;
    use crate::emacs_core::subr::effect_schema::CatalogKind;
    use neovm_value::intern::intern;

    for entry in inventory() {
        if entry.kind != CatalogKind::Primitive {
            continue;
        }
        let by_name = classify_subr_name(entry.name);
        let by_sym = classify_subr_sym(intern(entry.name));
        assert_eq!(
            by_sym, by_name,
            "classify_subr_sym diverged from classify_subr_name for primitive {}",
            entry.name
        );
    }

    for (name, expected) in [
        ("number-to-string", TicketEscapeClass::OtherWorld),
        ("string-to-number", TicketEscapeClass::OtherWorld),
        ("puthash", TicketEscapeClass::Hash),
        ("gethash", TicketEscapeClass::Hash),
        ("symbol-value", TicketEscapeClass::Specials),
        ("cons", TicketEscapeClass::ConsAlloc),
        ("setcar", TicketEscapeClass::SetcarWrite),
        ("aset", TicketEscapeClass::Vector),
        ("insert", TicketEscapeClass::Buffer),
    ] {
        assert_eq!(classify_subr_name(name), expected, "name={name}");
        assert_eq!(classify_subr_sym(intern(name)), expected, "sym={name}");
    }
}

#[test]
fn local_escape_stats_flushes_idempotently_into_turn_stats() {
    use super::driver_core::{
        EscapeAttribution, EscapePhase, LocalEscapeStats, TicketEscapeClass, TurnStats,
    };
    use std::time::Duration;

    let stats = TurnStats::default();
    let mut local = LocalEscapeStats::default();

    local.record_phase(EscapePhase::RequestToGrant, Duration::from_nanos(120));
    local.record_phase(EscapePhase::RequestToGrant, Duration::from_nanos(300));
    local.record_phase(EscapePhase::Reattach, Duration::from_nanos(50));
    local.record_class(
        EscapeAttribution::per_op(TicketEscapeClass::Hash),
        Duration::from_nanos(100),
        Duration::from_nanos(400),
    );
    local.record_class(
        EscapeAttribution::unadmitted_callee(TicketEscapeClass::Buffer),
        Duration::from_nanos(20),
        Duration::from_nanos(80),
    );

    local.flush_into(&stats);
    // Second flush with no new records must be a complete no-op.
    local.flush_into(&stats);

    let snap = stats.snapshot();
    assert_eq!(
        snap.escape_phase_ns_total[EscapePhase::RequestToGrant as usize],
        420
    );
    assert_eq!(
        snap.escape_phase_ns_max[EscapePhase::RequestToGrant as usize],
        300
    );
    assert_eq!(
        snap.escape_phase_ns_total[EscapePhase::Reattach as usize],
        50
    );
    assert_eq!(snap.escape_class_count[TicketEscapeClass::Hash as usize], 1);
    assert_eq!(
        snap.escape_class_wait_ns_total[TicketEscapeClass::Hash as usize],
        100
    );
    assert_eq!(
        snap.escape_class_hold_ns_total[TicketEscapeClass::Hash as usize],
        400
    );
    assert_eq!(
        snap.escape_class_ns_total[TicketEscapeClass::Hash as usize],
        500
    );
    assert_eq!(
        snap.escape_class_count[TicketEscapeClass::Buffer as usize],
        1
    );
    assert_eq!(snap.unadmitted_callee_escapes, 1);
}

// ---------------------------------------------------------------------------
// Step 11 P2a: Detached parallel-owner quit consumption & Condition 2 rows
// (Lead #21549 Conditions 1 & 2, Peer #21554 Requirements 1-4)
// ---------------------------------------------------------------------------

/// Step 11 P2a (r6.1 A5 + Condition 1): a detached parallel owner running
/// with `inhibit-quit = t` stays detached with ZERO serial escapes when 1 or 2
/// `C-g` presses land, and atomically claims `ForceQuit` on the 3rd `C-g`,
/// clearing `inhibit-quit` and signaling `(quit)`.
#[test]
fn p2a_detached_owner_inhibit_quit_zero_escapes_below_three_and_force_quits_on_third_cg() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq inhibit-quit t) (thread-last-error t) t)"
        ),
        "t"
    );
    let quit = ctx.quit_requested.clone();
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let th_out = eval_printed(
        &mut ctx,
        "(progn
           (setq p2a-th (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p2a-inhibit\"))
           (neomacs-thread-parallel-p p2a-th))",
    );
    assert_eq!(th_out, "t");
    // Deterministically wait until the detached parallel owner has entered its
    // detached run (`serial_owner_runs_for_test` incremented) rather than using
    // a fixed sleep (`#21794` F6).
    let settle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_runs_for_test() <= runs_before {
        assert!(
            std::time::Instant::now() < settle_deadline,
            "detached parallel owner never entered owner-local execution"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    let stats_before = ctx.parallel_turn_stats_snapshot().unwrap();

    // Raise 1st and 2nd C-g while Main is idle (`read_char_idle_state = true`)
    // and owner is detached with inhibit-quit = t: wait until slow polls
    // advance (proving the owner actively polled while C-g was pending), then
    // verify 0 serial escapes.
    ctx.set_read_char_idle_state(true);
    let p1_before = super::owner_local::serial_owner_slow_polls_for_test();
    quit.request();
    let d1_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_slow_polls_for_test() < p1_before + 4 {
        assert!(
            std::time::Instant::now() < d1_deadline,
            "detached owner never polled after 1st C-g"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    let p2_before = super::owner_local::serial_owner_slow_polls_for_test();
    quit.request();
    let d2_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_slow_polls_for_test() < p2_before + 4 {
        assert!(
            std::time::Instant::now() < d2_deadline,
            "detached owner never polled after 2nd C-g"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    ctx.set_read_char_idle_state(false);
    assert_eq!(eval_printed(&mut ctx, "(thread-live-p p2a-th)"), "t");

    let stats_after_two = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        stats_after_two.escapes - stats_before.escapes,
        0,
        "detached owner under inhibit-quit must incur 0 serial escapes on 1-2 C-g presses"
    );
    assert_eq!(
        quit.owned_pending(),
        2,
        "1st and 2nd C-g presses must remain unconsumed while inhibited"
    );

    // 3rd C-g arrives from the input thread deterministically AFTER Main parks
    // in `thread-join` (`!control.main_owns_keyboard_quit()`, zero `sleep(15ms)`,
    // `#21794` F6): crosses exact count == 3 -> detached owner wins ForceQuit,
    // sets active inhibit-quit value to nil, and signals (quit).
    let control_bg = ctx.green_control();
    let quit_bg = quit.clone();
    let sender = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while control_bg.main_owns_keyboard_quit() {
            assert!(
                std::time::Instant::now() < deadline,
                "Main never entered thread-join wait"
            );
            std::thread::yield_now();
        }
        quit_bg.request();
    });
    let joined = eval_printed(
        &mut ctx,
        "(list (condition-case e (thread-join p2a-th) (error (list 'join-err e)))
               (thread-last-error t)
               (thread-live-p p2a-th))",
    );
    sender.join().unwrap();
    assert_eq!(
        joined, "(nil (quit) nil)",
        "3rd C-g must break inhibit-quit via ForceQuit and signal (quit)"
    );
    assert_eq!(
        eval_printed(&mut ctx, "inhibit-quit"),
        "nil",
        "ForceQuit must clear the owner's active (global) inhibit-quit binding"
    );
    quit.clear();
    ctx.set_quit_flag_value(neovm_value::value::Value::NIL);
    ctx.set_inhibit_quit_value(neovm_value::value::Value::NIL);
    ctx.green_teardown();
}

/// Step 11 P2a (Lead #21549 Condition 2): Main sets global `inhibit-quit` to
/// `nil` while a detached owner (with no local `let` binding) loops with a
/// pending `C-g`. The owner MUST observe the global `setq` within a bounded
/// number of polls and quit cleanly.
#[test]
fn p2a_condition2_main_global_setq_inhibit_quit_nil_quits_detached_owner_with_pending_cg() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq inhibit-quit t) (thread-last-error t) t)"
        ),
        "t"
    );
    let quit = ctx.quit_requested.clone();
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq p2a-c2-th (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p2a-c2-global\"))
               (neomacs-thread-parallel-p p2a-c2-th))"
        ),
        "t"
    );
    let settle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_runs_for_test() <= runs_before {
        assert!(
            std::time::Instant::now() < settle_deadline,
            "detached parallel owner never entered owner-local execution"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    // Raise 1 C-g while global inhibit-quit is t and Main is idle: wait until
    // slow polls advance, proving the owner actively polled and stayed alive.
    ctx.set_read_char_idle_state(true);
    let p_before = super::owner_local::serial_owner_slow_polls_for_test();
    quit.request();
    let d_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_slow_polls_for_test() < p_before + 4 {
        assert!(
            std::time::Instant::now() < d_deadline,
            "detached owner never polled after 1st C-g"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    ctx.set_read_char_idle_state(false);
    assert_eq!(eval_printed(&mut ctx, "(thread-live-p p2a-c2-th)"), "t");
    assert_eq!(quit.owned_pending(), 1);

    // Main executes global `(setq inhibit-quit nil)` (publishes GLOBAL_INHIBIT_QUIT=0
    // with Release), then returns to the idle command loop (`read_char_idle_state=true`,
    // releasing keyboard-quit ownership). The detached owner observes global
    // `inhibit-quit == nil` on its next poll via `global_quit_flags` (`Acquire`),
    // wins `QuitClaim::Normal`, takes its SerialTurn, and signals `(quit)`.
    assert_eq!(eval_printed(&mut ctx, "(setq inhibit-quit nil)"), "nil");
    ctx.set_read_char_idle_state(true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while quit.owned_pending() != 0 && std::time::Instant::now() < deadline {
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    // Give the winner a slice to finish unwinding its SerialTurn.
    ctx.green_fairness_slice(std::time::Duration::from_millis(20))
        .expect("fairness slice");
    ctx.set_read_char_idle_state(false);
    assert_eq!(
        quit.owned_pending(),
        0,
        "detached owner must consume the pending C-g promptly after global (setq inhibit-quit nil)"
    );
    let joined = eval_printed(
        &mut ctx,
        "(list (condition-case e (thread-join p2a-c2-th) (error (list 'join-err e)))
               (thread-last-error t)
               (thread-live-p p2a-c2-th))",
    );
    assert_eq!(
        joined, "(nil (quit) nil)",
        "global (setq inhibit-quit nil) on Main must let detached owner claim pending C-g and quit"
    );
    quit.clear();
    ctx.set_quit_flag_value(neovm_value::value::Value::NIL);
    ctx.set_inhibit_quit_value(neovm_value::value::Value::NIL);
    ctx.green_teardown();
}

/// Step 11 P2a (Lead #21549 Condition 2 local-binding control):
/// 1. A detached owner with a local binding (`make-local-variable 'inhibit-quit`
///    = `t` in its buffer) MUST NOT quit when Main runs global `(set-default 'inhibit-quit nil)`
///    with 1 pending `C-g` (`0` escapes on that `C-g`), and still breaks on 3rd `C-g`.
/// 2. A Green thread with a per-thread `(let ((inhibit-quit t)) ...)` binding
///    likewise ignores Main's global `(setq inhibit-quit nil)` (matching GNU `specbind`).
#[test]
fn p2a_condition2_local_let_and_buffer_local_inhibit_quit_immune_to_main_global_setq() {
    let mut ctx = with_prelude();

    // Part 1: Detached parallel owner with buffer-local `inhibit-quit = t` in its own buffer.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq inhibit-quit t)
               (thread-last-error t)
               (fset 'p2a-enter-local-inhibit
                     (lambda ()
                       (set-buffer (get-buffer-create \" *p2a-local-inhibit*\"))
                       (set (make-local-variable 'inhibit-quit) t)))
               ;; Admitted bytecode: call `p2a-enter-local-inhibit` (escapes once to bind
               ;; buffer-local `inhibit-quit` and detach with `QuitFlagBinding::Local(true)`),
               ;; then spin 100% detached in `p4-spin`.
               (fset 'p2a-local-inhibit-spin
                     (p4-bc 0 '(192 32 136 193 32 135) [p2a-enter-local-inhibit p4-spin] 2))
               (setq p2a-loc-th (neomacs-make-parallel-thread
                                  (symbol-function 'p2a-local-inhibit-spin)
                                  \"p2a-c2-local\"))
               (list (neomacs-thread-parallel-p p2a-loc-th)
                     (thread-live-p p2a-loc-th)))"
        ),
        "(t t)"
    );
    // Deterministically wait until `p2a-enter-local-inhibit` has run (creating
    // the buffer-local `inhibit-quit = t` and detaching into `p4-spin`).
    let settle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while eval_printed(
        &mut ctx,
        "(and (get-buffer \" *p2a-local-inhibit*\")
              (save-current-buffer
                (set-buffer \" *p2a-local-inhibit*\")
                (and (local-variable-p 'inhibit-quit) inhibit-quit)))",
    ) != "t"
    {
        assert!(
            std::time::Instant::now() < settle_deadline,
            "local-inhibit detached owner never completed setup and entered detached loop"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    let quit = ctx.quit_requested.clone();
    // Main sets global default `inhibit-quit` to `nil` (publishes GLOBAL_INHIBIT_QUIT=0),
    // then enters idle command loop (`read_char_idle_state = true`) and raises 1 C-g.
    // The detached owner keeps `Local(true)`, stays alive, incurs 0 serial escapes,
    // and leaves the 1 C-g unconsumed!
    assert_eq!(
        eval_printed(&mut ctx, "(set-default 'inhibit-quit nil)"),
        "nil"
    );
    let stats_before = ctx.parallel_turn_stats_snapshot().unwrap();
    let p_before = super::owner_local::serial_owner_slow_polls_for_test();
    ctx.set_read_char_idle_state(true);
    quit.request();
    let d_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_slow_polls_for_test() < p_before + 4 {
        assert!(
            std::time::Instant::now() < d_deadline,
            "local-inhibit detached owner never polled after 1st C-g"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    let stats_after = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        stats_after.escapes - stats_before.escapes,
        0,
        "local inhibit-quit=t detached owner must incur 0 serial escapes on 1 C-g even when global inhibit-quit=nil"
    );
    assert_eq!(
        quit.owned_pending(),
        1,
        "1st C-g must remain unconsumed while detached owner holds local inhibit-quit=t"
    );

    // Cleanly stop the detached local-inhibit owner via 2 more C-g presses
    // (total = 3 -> ForceQuit) while Main remains idle in command loop.
    quit.request_n(2);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while quit.owned_pending() != 0 && std::time::Instant::now() < deadline {
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    ctx.green_fairness_slice(std::time::Duration::from_millis(20))
        .expect("fairness slice");
    ctx.set_read_char_idle_state(false);
    assert_eq!(
        quit.owned_pending(),
        0,
        "3rd C-g must be consumed by detached local-inhibit owner via ForceQuit"
    );
    let joined = eval_printed(
        &mut ctx,
        "(list (condition-case e (thread-join p2a-loc-th) (error (list 'join-err e)))
               (thread-last-error t)
               (thread-live-p p2a-loc-th))",
    );
    assert_eq!(joined, "(nil (quit) nil)");
    quit.clear();
    ctx.set_quit_flag_value(neovm_value::value::Value::NIL);
    ctx.set_inhibit_quit_value(neovm_value::value::Value::NIL);
    ctx.green_teardown();
}

/// Step 11 P2a (Lead #21549 Condition 2 per-thread `let` control):
/// A Green thread with a per-thread `(let ((inhibit-quit t)) ...)` binding
/// keeps its local `t` when Main runs global `(setq inhibit-quit nil)`
/// (matching attested GNU 31.1 oracle `GNU_PLAIN=(t nil)`).
#[test]
fn p2a_condition2_per_thread_let_inhibit_quit_immune_to_main_global_setq() {
    let mut ctx = with_prelude();
    let let_isolated = eval_printed(
        &mut ctx,
        "(progn
           (setq inhibit-quit t)
           (setq p2a-let-ready nil)
           (setq p2a-let-go nil)
           (setq p2a-let-seen 'unset)
           (setq p2a-let-th
                 (make-thread
                  (lambda ()
                    (let ((inhibit-quit t))
                      (setq p2a-let-ready t)
                      (while (null p2a-let-go) (thread-yield))
                      (setq p2a-let-seen inhibit-quit)))
                  \"p2a-let-control\"))
           (while (null p2a-let-ready) (thread-yield))
           (setq inhibit-quit nil)
           (setq p2a-let-go t)
           (thread-join p2a-let-th)
           (list p2a-let-seen inhibit-quit))",
    );
    assert_eq!(
        let_isolated, "(t nil)",
        "worker's per-thread (let ((inhibit-quit t))) must remain t when Main executes global (setq inhibit-quit nil)"
    );
    ctx.set_inhibit_quit_value(neovm_value::value::Value::NIL);
    ctx.green_teardown();
}

/// Step 11 P2a (Condition 1 + Peer Req 4a end-to-end): two detached parallel
/// owners looping concurrently when ONE `C-g` lands while Main is idle.
/// Strictly ONE owner wins the single-claimant CAS and signals `(quit)`; the
/// sibling remains alive until explicitly stopped with `thread-signal`.
#[test]
fn p2a_two_detached_owners_racing_one_cg_strictly_one_quits() {
    let mut ctx = with_prelude();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (setq inhibit-quit nil) (thread-last-error t) t)"
        ),
        "t"
    );
    let quit = ctx.quit_requested.clone();
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn
               (setq p2a-w1 (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p2a-race-1\"))
               (setq p2a-w2 (neomacs-make-parallel-thread (symbol-function 'p4-spin) \"p2a-race-2\"))
               (list (neomacs-thread-parallel-p p2a-w1)
                     (neomacs-thread-parallel-p p2a-w2)))"
        ),
        "(t t)"
    );
    let settle_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while super::owner_local::serial_owner_runs_for_test() < runs_before + 2 {
        assert!(
            std::time::Instant::now() < settle_deadline,
            "both detached owners never entered owner-local execution"
        );
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }

    // Main enters idle command loop (`read_char_idle_state = true`) and ONE C-g
    // arrives: strictly ONE detached owner wins `try_claim_quit` and signals `(quit)`,
    // while the sibling stays alive!
    ctx.set_read_char_idle_state(true);
    quit.request();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while quit.owned_pending() != 0 && std::time::Instant::now() < deadline {
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    // Give both owners extra slices to confirm the winner exited and sibling did NOT quit.
    for _ in 0..8 {
        ctx.green_fairness_slice(std::time::Duration::from_millis(5))
            .expect("fairness slice");
    }
    ctx.set_read_char_idle_state(false);
    assert_eq!(
        quit.owned_pending(),
        0,
        "the single C-g must be fully consumed"
    );
    let live_after_one_cg = eval_printed(
        &mut ctx,
        "(list (thread-live-p p2a-w1) (thread-live-p p2a-w2))",
    );
    assert!(
        live_after_one_cg == "(nil t)" || live_after_one_cg == "(t nil)",
        "strictly ONE detached owner must quit on 1 C-g, sibling must stay alive; got {live_after_one_cg}"
    );

    // Cleanly stop the surviving sibling with `thread-signal` and join both.
    let cleanup = eval_printed(
        &mut ctx,
        "(let ((inhibit-quit t))
           (if (thread-live-p p2a-w1) (thread-signal p2a-w1 'error '(\"stop-sibling\")))
           (if (thread-live-p p2a-w2) (thread-signal p2a-w2 'error '(\"stop-sibling\")))
           (condition-case nil (thread-join p2a-w1) (error nil))
           (condition-case nil (thread-join p2a-w2) (error nil))
           (list (thread-live-p p2a-w1) (thread-live-p p2a-w2)))",
    );
    assert_eq!(cleanup, "(nil nil)");
    quit.clear();
    ctx.set_quit_flag_value(neovm_value::value::Value::NIL);
    ctx.set_inhibit_quit_value(neovm_value::value::Value::NIL);
    ctx.green_teardown();
}
