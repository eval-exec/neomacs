//! PARALLEL-DEFAULT phase 4 slice 1b: an admitted byte-code thread function
//! runs owner-locally between serial tickets (`owner_local.rs`,
//! `owner_ports.rs`).
//!
//! The byte strings are GNU-shaped bytecode as `byte-compile` emits it at
//! `lexical-binding: t` (dumped from the Neomacs binary; the opcodes are
//! GNU's, bytecode.c), hand-assembled here through `make-byte-code` so the
//! rows do not depend on `bytecomp` being loaded in the unit runtime.

use crate::emacs_core::eval::parallel_exec::vm::CallEscape;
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
  (p4-call-sym1 '(1)) (fset 'p4-prim #'cons) (p4-call-sym2 1 2) (fset 'p4-prim #'identity) (p4-call-sym1 1)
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
            super::owner_local::entry_refusal_for_test(value),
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
        super::owner_local::entry_refusal_for_test(value),
        Some("the iterative frame admission refused")
    );
    let value = ctx
        .eval_str("(p4-bc 0 '(192 32 135) [current-buffer] 1)")
        .expect("thunk");
    assert_eq!(super::owner_local::entry_refusal_for_test(value), None);
    let value = ctx
        .eval_str("(p4-bc 0 '(112 135) [] 1)")
        .expect("current-buffer opcode");
    assert_eq!(
        super::owner_local::entry_refusal_for_test(value),
        Some("an opcode or the environment is outside the owner-local set")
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
/// result and every owner was admitted.
#[test]
fn p4s1b_row_b_four_owners_run_owner_locally_and_agree() {
    let mut ctx = with_prelude();
    let out = eval_printed(
        &mut ctx,
        "(let* ((ths (mapcar (lambda (_) (neomacs-make-parallel-thread (p4-thunk 'p4-loop-rem 100000) \"p4s1b-b\"))
                           '(1 2 3 4)))
                (vals (mapcar #'thread-join ths)))
           (list (mapcar #'neomacs-thread-parallel-p ths)
                 (mapcar (lambda (v) (= v (p4-loop-rem 100000))) vals)))",
    );
    assert_eq!(out, "((t t t t) (t t t t))");
    let stats = ctx
        .parallel_turn_stats_snapshot()
        .expect("an open era has counters");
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
/// admits (the production predicate `admits_owner_primitive` over the
/// catalog, not a hand list, so a newly declared arm is tested the day it is
/// declared) is called on Main and on an owner with the same argument sets,
/// 0 to 2 arguments of mixed classes, and the value or the error data must
/// be equal. The excluded Sealed arms (cons, list, setcar, setcdr) ride the
/// same form through their escape and must be equal too.
#[test]
fn p4s2_2_every_admitted_primitive_matches_main_on_an_owner() {
    use crate::emacs_core::eval::parallel_exec::dispatch::primitive_slot_by_name;
    use crate::emacs_core::eval::parallel_exec::owner_ports::admits_owner_primitive;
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
        if admits_owner_primitive(slot) {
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

/// Slice 2 item 2b, generated differential: every Primitive row with the
/// numeric arithmetic split (driven from the inventory) is called on Main
/// and on an owner with 0 to 3 arguments drawn from fixnums (including both
/// fixnum extremes and zero), a float, a bignum, a non-number and a marker;
/// the value or the error data must be equal. Every non-fixnum case is the
/// builtin under a ticket; every fixnum case is the kernel.
#[test]
fn p4s2_2b_every_numeric_split_primitive_matches_main_on_an_owner() {
    use crate::emacs_core::eval::parallel_exec::fixnum_kernel::IntKernel;
    use crate::emacs_core::subr::effect_catalog::inventory;
    use crate::emacs_core::subr::effect_schema::{ArithOperands, CatalogKind, ParallelVariant};
    let names: Vec<&str> = inventory()
        .iter()
        .filter(|entry| {
            entry.kind == CatalogKind::Primitive
                && entry.variant == Some(ParallelVariant::Arith(ArithOperands::Numeric))
        })
        .map(|entry| entry.name)
        .collect();
    assert!(names.len() >= 22, "numeric-split primitives: {names:?}");
    for name in ["+", "-", "logand", "ash", "mod", "/="] {
        assert!(names.contains(&name), "{names:?}");
        assert!(IntKernel::for_name(name).is_some(), "{name} has a kernel");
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
    assert_eq!(out, format!("({expected_count} nil)"));
    ctx.green_teardown();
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
/// is a live value in the VmExec arena, not in the Context; the give-back's
/// carried roots must include the arena, or the keeper's new image drops `x`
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
