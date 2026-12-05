//! PARALLEL-IN-HOSTED-r6 §5 P1 row 3(a) + §7 A1/A2/A4/A7:
//! Live turn-free atomicity rows under the test-only out-of-stop World-ticket
//! hook (`set_allow_concurrent_world_ticket_for_test`), plus A2's
//! `multibyte-string-p` World reclassification and the 18 immutable
//! `HeaderWord` smoke rows.

use crate::emacs_core::eval::parallel_entry::keeper_driver::set_allow_concurrent_world_ticket_for_test;
use crate::emacs_core::eval::parallel_exec::dispatch::primitive_slot_by_name;
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::effect_schema::{ParallelArm, SealedAuthority, WorldSplit};

struct ConcurrentWorldTicketGuard {
    prev: bool,
}

impl ConcurrentWorldTicketGuard {
    fn enter() -> Self {
        Self {
            prev: set_allow_concurrent_world_ticket_for_test(true),
        }
    }
}

impl Drop for ConcurrentWorldTicketGuard {
    fn drop(&mut self) {
        set_allow_concurrent_world_ticket_for_test(self.prev);
    }
}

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

const ATOMICITY_PRELUDE: &str = r#"(progn
  (fset 'p1-bc (lambda (arglist bytes consts depth)
                 (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
  ;; Compiled with attested GNU Emacs 31.1 (a360712c9d, lexical-binding: t):
  ;; (lambda (_x) 101)
  (fset 'p1-fn-a (p1-bc 257 '(192 135) [101] 2))
  ;; (lambda (_x) 202)
  (fset 'p1-fn-b (p1-bc 257 '(192 135) [202] 2))
  ;; Returns (+ (if (> bad 0) 100 0) (if (> sa 0) 10 0) (if (> sb 0) 1 0)):
  ;; 11 proves zero torn values AND both old & new values observed concurrently!
  (fset 'p1-loop-call-target
        (p1-bc 257
               '(192 137 137 137 3 5 87 131 49 0 193 4 33 137 194 85 131 27 0 2 84 178 3 136 130 42 0 137 195 85 131 38 0 136 84 130 42 0 196 178 4 136 3 84 178 4 130 4 0 2 192 86 131 59 0 197 130 60 0 192 2 192 86 131 70 0 198 130 71 0 192 2 192 86 131 81 0 196 130 82 0 192 92 92 135)
               [0 p1-target 101 202 1 100 10]
               9))
  (fset 'p1-loop-cons-read
        (p1-bc 1285
               '(192 137 137 137 3 6 9 87 131 54 0 6 7 6 7 33 137 6 7 85 131 31 0 2 84 178 3 136 130 47 0 137 6 6 85 131 43 0 136 84 130 47 0 193 178 4 136 3 84 178 4 130 4 0 2 192 86 131 64 0 194 130 65 0 192 2 192 86 131 75 0 195 130 76 0 192 2 192 86 131 86 0 193 130 87 0 192 92 92 135)
               [0 1 100 10]
               13))
  (fset 'p1-loop-cons-read-pair
        (p1-bc 1028
               '(192 137 137 137 3 6 8 87 131 58 0 6 6 5 33 6 6 1 33 137 193 85 131 34 0 3 84 178 4 182 2 130 51 0 137 194 85 131 46 0 182 2 84 130 51 0 195 178 5 182 2 3 84 178 4 130 4 0 2 192 86 131 68 0 196 130 69 0 192 2 192 86 131 79 0 197 130 80 0 192 2 192 86 131 90 0 195 130 91 0 192 92 92 135)
               [0 11 21 1 100 10]
               12))
  ;; (lambda (n fn obj) (let ((i 0) (seen 0)) (while (< i n)
  ;;   (if (funcall fn obj) (setq seen (1+ seen))) (setq i (1+ i))) seen))
  (fset 'p1-loop-pred
        (p1-bc 771
               '(192 137 1 5 87 131 22 0 3 3 33 131 15 0 84 1 84 178 2 130 2 0 135)
               [0]
               7))
  (fset 'p1-thunk
        (lambda (fn &rest args)
          (let* ((n (length args))
                 (bytes (let ((out nil) (k 0))
                          (while (<= k n)
                            (setq out (cons (+ 192 k) out) k (1+ k)))
                          (nreverse (cons 135 (cons (+ 32 n) out))))))
            (p1-bc 0 bytes (apply #'vector fn args) (+ n 2)))))
  ;; Mirror `lisp/subr.el` alias for `error-type` in bare unit Contexts (direct subr).
  (fset 'error-type (symbol-function 'car))
  ;; Warm iterative admission cells for all bytecode helpers on Main.
  (fset 'p1-target (symbol-function 'p1-fn-a))
  (funcall (p1-thunk 'p1-fn-a 0))
  (funcall (p1-thunk 'p1-fn-b 0))
  (funcall (p1-thunk 'p1-loop-call-target 1))
  (funcall (p1-thunk 'p1-loop-cons-read 1 'car (cons 11 11) 11 22))
  (funcall (p1-thunk 'p1-loop-cons-read-pair 1 'car 'car (cons (cons 11 12) (cons 11 12))))
  (funcall (p1-thunk 'p1-loop-pred 1 'vectorp [1]))
  t)"#;

/// P1 row 3(a)(1) / A1: `ObarrayCells::function_cell` (`Call(sym)`) racing
/// concurrent World `fset` / `defalias` / `fmakunbound` under the out-of-stop
/// hook (`set_allow_concurrent_world_ticket_for_test`).
///
/// Before A1, `ObarrayCells::function_cell` reads `symbol.function_unbound`
/// and `symbol.function.get()` with plain loads while Main writes them via
/// `set_symbol_function_id_for` / `fmakunbound_id` -> RED under TSan.
/// After A1, `ObarrayCells::function_cell` uses one `Acquire` atomic load of
/// `symbol.function` (relying on `LispSymbol::function_unbound`'s NIL invariant)
/// -> GREEN under TSan, zero torn values, zero escapes during `fset` loop.
#[test]
fn p1_a1_function_cell_racing_fset_defalias_fmakunbound_under_concurrent_world_ticket() {
    let _concurrent = ConcurrentWorldTicketGuard::enter();
    for (label, force_serial) in [("vmexec", false), ("serial-vm-owner-mode", true)] {
        let _serial = force_serial.then(super::owner_local::ForceSerialOwnerForTest::arm);
        let mut ctx = green_context();
        assert_eq!(eval_printed(&mut ctx, ATOMICITY_PRELUDE), "t");
        ctx.ensure_live_parallel_era().unwrap();

        // Warm owner-mode admission cells for both `p1-fn-a` and `p1-fn-b`
        // (and `p1-loop-call-target`) once before measuring the zero-escape race.
        assert_eq!(
            eval_printed(
                &mut ctx,
                r#"(progn
                     (fset 'p1-target (symbol-function 'p1-fn-a))
                     (thread-join (neomacs-make-parallel-thread (p1-thunk 'p1-loop-call-target 1) "p1-wa"))
                     (fset 'p1-target (symbol-function 'p1-fn-b))
                     (thread-join (neomacs-make-parallel-thread (p1-thunk 'p1-loop-call-target 1) "p1-wb"))
                     (fset 'p1-target (symbol-function 'p1-fn-a))
                     t)"#,
            ),
            "t"
        );
        let _ = super::owner_local::take_call_escapes_for_test();
        let before = ctx.parallel_turn_stats_snapshot().unwrap();
        let out = eval_printed(
            &mut ctx,
            r#"(let ((fn-a (symbol-function 'p1-fn-a))
                     (fn-b (symbol-function 'p1-fn-b))
                     (t1 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-call-target 2000000) "p1-fn-r1"))
                     (t2 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-call-target 2000000) "p1-fn-r2")))
                 ;; Yield once so t1/t2 complete their bootstrap tickets and enter
                 ;; detached owner mode, then race fset/defalias continuously while
                 ;; Main holds WorldTurn concurrently under the out-of-stop hook.
                 (thread-yield)
                 (let ((i 0))
                   (while (and (< i 200000) (or (thread-live-p t1) (thread-live-p t2)))
                     (if (= (% i 2) 0)
                         (fset 'p1-target fn-b)
                       (defalias 'p1-target fn-a))
                     (if (and (> i 0) (= (% i 4096) 0))
                       (thread-yield))
                     (setq i (1+ i))))
                 (list (thread-join t1) (thread-join t2)))"#,
        );
        assert_eq!(
            out, "(11 11)",
            "{label}: function_cell race must observe zero torn values AND both old & new functions concurrently (got {out})"
        );
        let call_escapes = super::owner_local::take_call_escapes_for_test();
        let after = ctx.parallel_turn_stats_snapshot().unwrap();
        assert_eq!(
            after.escapes, before.escapes,
            "{label}: fset/defalias reader loop must stay purely turn-free (call_escapes={call_escapes:?}, before={before:?}, after={after:?})"
        );

        // Phase 2: fmakunbound / fset alternation — every call either returns 101
        // or signals `void-function`, never a torn value or crash.
        let out_unbind = eval_printed(
            &mut ctx,
            r#"(let ((fn-a (symbol-function 'p1-fn-a)))
                 (fset 'p1-target fn-a)
                 (let ((t1 (neomacs-make-parallel-thread
                             (lambda ()
                               (let ((i 0) (bad 0))
                                 (while (< i 2000)
                                   (condition-case nil
                                       (let ((r (p1-loop-call-target 50)))
                                         (if (>= r 100) (setq bad 1)))
                                     (void-function nil))
                                   (setq i (1+ i)))
                                 bad))
                             "p1-fn-unbind")))
                   (let ((i 0))
                     (while (and (< i 5000) (thread-live-p t1))
                       (if (= (% i 64) 0)
                         (thread-yield))
                       (if (= (% i 2) 0)
                           (fmakunbound 'p1-target)
                         (fset 'p1-target fn-a))
                       (setq i (1+ i))))
                   (thread-join t1)))"#,
        );
        assert_eq!(
            out_unbind, "0",
            "{label}: fmakunbound/fset race observed non-void invalid outcome: {out_unbind}"
        );
        ctx.green_teardown();
    }
}

/// P1 row 3(a)(3) / A1: All 5 turn-free `ConsFieldRead` primitives (`car`,
/// `cdr`, `car-safe`, `cdr-safe`, `error-type`) racing concurrent World
/// `setcar` / `setcdr` under the out-of-stop hook (both immediate fixnums and
/// freshly allocated conses dereferenced by the reader).
///
/// Before A1, `cons_car*` / `cons_cdr*` use plain `ConsWord::get()` /
/// `ConsCdrWord::get()` while `set_car` / `set_cdr` use `store_atomic()` ->
/// RED under TSan.
/// After A1, `cons_car*` / `cons_cdr*` use `load_atomic()` (`Ordering::Acquire`)
/// pairing with `store_atomic()` (`Ordering::Release`) -> GREEN under TSan.
#[test]
fn p1_a1_cons_field_read_primitives_racing_setcar_setcdr_under_concurrent_world_ticket() {
    let _concurrent = ConcurrentWorldTicketGuard::enter();
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, ATOMICITY_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // 1. Immediate fixnum alternation for all 5 ConsFieldRead primitives
    // (`car`, `cdr`, `car-safe`, `cdr-safe`, `error-type`).
    let before = ctx.parallel_turn_stats_snapshot().unwrap();
    let out = eval_printed(
        &mut ctx,
        r#"(let* ((cell (cons 11 11))
                  (t1 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read 200000 'car cell 11 22) "p1-car"))
                  (t2 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read 200000 'cdr cell 11 22) "p1-cdr"))
                  (t3 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read 200000 'car-safe cell 11 22) "p1-cars"))
                  (t4 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read 200000 'cdr-safe cell 11 22) "p1-cdrs"))
                  (t5 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read 200000 'error-type cell 11 22) "p1-errt")))
             (let ((i 0))
               (while (and (< i 50000)
                           (or (thread-live-p t1) (thread-live-p t2) (thread-live-p t3)
                               (thread-live-p t4) (thread-live-p t5)))
                 (if (= (% i 128) 0)
                   (thread-yield))
                 (let ((v (if (= (% i 2) 0) 22 11)))
                   (setcar cell v)
                   (setcdr cell v))
                 (setq i (1+ i))))
             (list (thread-join t1) (thread-join t2) (thread-join t3) (thread-join t4) (thread-join t5)))"#,
    );
    assert_eq!(
        out, "(11 11 11 11 11)",
        "ConsFieldRead immediate race must observe zero torn values AND both 11 & 22 concurrently: {out}"
    );
    let after = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        after.escapes, before.escapes,
        "ConsFieldRead immediate readers must stay purely turn-free (before={before:?}, after={after:?})"
    );

    // 2. Freshly allocated heap conses published via `setcar` / `setcdr` and
    // immediately dereferenced by detached readers (Acquire/Release publication proof).
    let before_heap = ctx.parallel_turn_stats_snapshot().unwrap();
    let out_heap = eval_printed(
        &mut ctx,
        r#"(let* ((cell (cons (cons 11 12) (cons 11 12)))
                  (t1 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read-pair 150000 'car 'car cell) "p1-hcar"))
                  (t2 (neomacs-make-parallel-thread (p1-thunk 'p1-loop-cons-read-pair 150000 'cdr 'car cell) "p1-hcdr")))
             (let ((i 0))
               (while (and (< i 40000) (or (thread-live-p t1) (thread-live-p t2)))
                 (if (= (% i 128) 0)
                   (thread-yield))
                 (let ((pair (if (= (% i 2) 0) (cons 21 22) (cons 11 12))))
                   (setcar cell pair)
                   (setcdr cell pair))
                 (setq i (1+ i))))
             (list (thread-join t1) (thread-join t2)))"#,
    );
    assert_eq!(
        out_heap, "(11 11)",
        "ConsFieldRead heap-publication race must observe zero torn values AND both conses concurrently: {out_heap}"
    );
    let after_heap = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        after_heap.escapes, before_heap.escapes,
        "ConsFieldRead heap-publication readers must stay purely turn-free (before={before_heap:?}, after={after_heap:?})"
    );
    ctx.green_teardown();
}

/// P1 row 3(a)(2) / A2:
/// - `multibyte-string-p` MUST be reclassified to `ParallelClass::World`
///   (reads mutable `LispString::size_byte`) and escape to a serial ticket.
/// - All 18 remaining `Sealed(HeaderWord)` primitives read strictly immutable
///   type tags / headers; run them as concurrent smoke rows under
///   `set_allow_concurrent_world_ticket_for_test` + TSan.
#[test]
fn p1_a2_multibyte_string_p_is_world_and_18_header_word_smoke_rows() {
    let mb_slot = primitive_slot_by_name("multibyte-string-p")
        .expect("multibyte-string-p must be in effect inventory");
    assert_eq!(
        mb_slot.arm,
        ParallelArm::World(WorldSplit::Escape),
        "A2: multibyte-string-p reads mutable size_byte and must be classified World(Escape)"
    );

    const IMMUTABLE_HEADER_WORD_PRIMS: [&str; 18] = [
        "arrayp",
        "bool-vector-p",
        "bufferp",
        "byte-code-function-p",
        "char-table-p",
        "closurep",
        "hash-table-p",
        "integerp",
        "interpreted-function-p",
        "markerp",
        "module-function-p",
        "numberp",
        "sequencep",
        "subrp",
        "symbol-with-pos-p",
        "user-ptrp",
        "vector-or-char-table-p",
        "vectorp",
    ];
    for name in IMMUTABLE_HEADER_WORD_PRIMS {
        let slot = primitive_slot_by_name(name)
            .unwrap_or_else(|| panic!("{name} must be in effect inventory"));
        assert_eq!(
            slot.arm,
            ParallelArm::Sealed(SealedAuthority::HeaderWord),
            "A2 audit: {name} reads immutable header/tag only"
        );
    }

    let _concurrent = ConcurrentWorldTicketGuard::enter();
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, ATOMICITY_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // Verify `multibyte-string-p` escapes cleanly to a serial ticket.
    let before_mb = ctx.parallel_turn_stats_snapshot().unwrap();
    let mb_seen = eval_printed(
        &mut ctx,
        r#"(let* ((s (copy-sequence "é"))
                  (th (neomacs-make-parallel-thread (p1-thunk 'p1-loop-pred 20 'multibyte-string-p s) "p1-mb")))
             (thread-join th))"#,
    );
    assert_eq!(mb_seen, "20");
    let after_mb = ctx.parallel_turn_stats_snapshot().unwrap();
    assert!(
        after_mb.escapes > before_mb.escapes,
        "A2: multibyte-string-p must escape to a serial ticket (before={before_mb:?}, after={after_mb:?})"
    );

    // Smoke rows for all 18 immutable HeaderWord primitives running concurrently
    // with World mutations on vectors, char-tables, hash-tables, buffers, and markers.
    let before_smoke = ctx.parallel_turn_stats_snapshot().unwrap();
    let smoke_out = eval_printed(
        &mut ctx,
        r#"(let* ((vec (vector 1 2 3))
                  (bv (make-bool-vector 8 t))
                  (ct (make-char-table 'generic nil))
                  (ht (make-hash-table))
                  (buf (get-buffer-create " *p1-a2-buf*"))
                  (mk (save-current-buffer (set-buffer buf) (point-marker)))
                  (bc (symbol-function 'p1-fn-a))
                  (sub (symbol-function 'car))
                  (cases (list (cons 'arrayp vec)
                               (cons 'bool-vector-p bv)
                               (cons 'bufferp buf)
                               (cons 'byte-code-function-p bc)
                               (cons 'char-table-p ct)
                               (cons 'closurep bc)
                               (cons 'hash-table-p ht)
                               (cons 'integerp 42)
                               (cons 'interpreted-function-p (lambda () 1))
                               (cons 'markerp mk)
                               (cons 'module-function-p sub)
                               (cons 'numberp 42)
                               (cons 'sequencep vec)
                               (cons 'subrp sub)
                               (cons 'symbol-with-pos-p 'foo)
                               (cons 'user-ptrp sub)
                               (cons 'vector-or-char-table-p ct)
                               (cons 'vectorp vec)))
                  (ths (mapcar (lambda (pair)
                                 (neomacs-make-parallel-thread
                                   (p1-thunk 'p1-loop-pred 1000 (car pair) (cdr pair))
                                   "p1-hw-smoke"))
                               cases)))
             (let ((i 0))
               (while (< i 500)
                 (if (= (% i 32) 0)
                   (thread-yield))
                 (aset vec 0 i)
                 (aset bv 0 (= (% i 2) 0))
                 (set-char-table-range ct ?a i)
                 (puthash i i ht)
                 (save-current-buffer
                   (set-buffer buf)
                   (insert "a")
                   (set-marker mk (point)))
                 (setq i (1+ i))))
             (save-current-buffer (set-buffer buf) (erase-buffer))
             (length (mapcar #'thread-join ths)))"#,
    );
    assert_eq!(smoke_out, "18");
    let after_smoke = ctx.parallel_turn_stats_snapshot().unwrap();
    assert_eq!(
        after_smoke.escapes, before_smoke.escapes,
        "all 18 immutable HeaderWord smoke rows must stay turn-free (before={before_smoke:?}, after={after_smoke:?})"
    );
    ctx.green_teardown();
}

/// P1 row 3(a)(3) / A1 + A3: All 4 widened `ConsFieldRead` opcodes (`Op::Car`,
/// `Op::Cdr`, `Op::CarSafe`, `Op::CdrSafe`) racing concurrent World `setcar` /
/// `setcdr` under `set_allow_concurrent_world_ticket_for_test` + TSan, tested
/// on BOTH the serial VM owner mode (`ForceSerialOwnerForTest`) and the
/// `VmExec` (`OwnerSealed`) path.
#[test]
fn p1_a3_cons_field_read_opcodes_racing_setcar_setcdr_under_concurrent_world_ticket() {
    let _concurrent = ConcurrentWorldTicketGuard::enter();

    let opcode_defs = r#"(progn
        (fset 'p1-op-car      (p1-bc 1028 '(192 137 137 137 3 6 8 87 131 52 0 6 6 64  137 6 7 85 131 29 0 2 84 178 3 136 130 45 0 137 6 6 85 131 41 0 136 84 130 45 0 193 178 4 136 3 84 178 4 130 4 0 2 192 86 131 62 0 194 130 63 0 192 2 192 86 131 73 0 195 130 74 0 192 2 192 86 131 84 0 193 130 85 0 192 92 92 135) [0 1 100 10] 12))
        (fset 'p1-op-cdr      (p1-bc 1028 '(192 137 137 137 3 6 8 87 131 52 0 6 6 65  137 6 7 85 131 29 0 2 84 178 3 136 130 45 0 137 6 6 85 131 41 0 136 84 130 45 0 193 178 4 136 3 84 178 4 130 4 0 2 192 86 131 62 0 194 130 63 0 192 2 192 86 131 73 0 195 130 74 0 192 2 192 86 131 84 0 193 130 85 0 192 92 92 135) [0 1 100 10] 12))
        (fset 'p1-op-car-safe (p1-bc 1028 '(192 137 137 137 3 6 8 87 131 52 0 6 6 162 137 6 7 85 131 29 0 2 84 178 3 136 130 45 0 137 6 6 85 131 41 0 136 84 130 45 0 193 178 4 136 3 84 178 4 130 4 0 2 192 86 131 62 0 194 130 63 0 192 2 192 86 131 73 0 195 130 74 0 192 2 192 86 131 84 0 193 130 85 0 192 92 92 135) [0 1 100 10] 12))
        (fset 'p1-op-cdr-safe (p1-bc 1028 '(192 137 137 137 3 6 8 87 131 52 0 6 6 163 137 6 7 85 131 29 0 2 84 178 3 136 130 45 0 137 6 6 85 131 41 0 136 84 130 45 0 193 178 4 136 3 84 178 4 130 4 0 2 192 86 131 62 0 194 130 63 0 192 2 192 86 131 73 0 195 130 74 0 192 2 192 86 131 84 0 193 130 85 0 192 92 92 135) [0 1 100 10] 12))
        (let ((c (cons 11 11)))
          (funcall (p1-thunk 'p1-op-car 1 c 11 22))
          (funcall (p1-thunk 'p1-op-cdr 1 c 11 22))
          (funcall (p1-thunk 'p1-op-car-safe 1 c 11 22))
          (funcall (p1-thunk 'p1-op-cdr-safe 1 c 11 22)))
        t)"#;

    let run_race = |label: &str, force_serial: bool| {
        let _serial = force_serial.then(super::owner_local::ForceSerialOwnerForTest::arm);
        let mut ctx = green_context();
        assert_eq!(eval_printed(&mut ctx, ATOMICITY_PRELUDE), "t");
        assert_eq!(eval_printed(&mut ctx, opcode_defs), "t");
        ctx.ensure_live_parallel_era().unwrap();

        // Warm owner-mode admission cells once before measuring zero-escape loop.
        assert_eq!(
            eval_printed(
                &mut ctx,
                r#"(let ((c (cons 11 11)))
                     (thread-join (neomacs-make-parallel-thread (p1-thunk 'p1-op-car      1 c 11 22) "p1-w1"))
                     (thread-join (neomacs-make-parallel-thread (p1-thunk 'p1-op-cdr      1 c 11 22) "p1-w2"))
                     (thread-join (neomacs-make-parallel-thread (p1-thunk 'p1-op-car-safe 1 c 11 22) "p1-w3"))
                     (thread-join (neomacs-make-parallel-thread (p1-thunk 'p1-op-cdr-safe 1 c 11 22) "p1-w4"))
                     t)"#,
            ),
            "t"
        );

        let before = ctx.parallel_turn_stats_snapshot().unwrap();
        let out = eval_printed(
            &mut ctx,
            r#"(let* ((cell (cons 11 11))
                      (t1 (neomacs-make-parallel-thread (p1-thunk 'p1-op-car      200000 cell 11 22) "p1-op-car"))
                      (t2 (neomacs-make-parallel-thread (p1-thunk 'p1-op-cdr      200000 cell 11 22) "p1-op-cdr"))
                      (t3 (neomacs-make-parallel-thread (p1-thunk 'p1-op-car-safe 200000 cell 11 22) "p1-op-cars"))
                      (t4 (neomacs-make-parallel-thread (p1-thunk 'p1-op-cdr-safe 200000 cell 11 22) "p1-op-cdrs")))
                 (let ((i 0))
                   (while (and (< i 50000)
                               (or (thread-live-p t1) (thread-live-p t2)
                                   (thread-live-p t3) (thread-live-p t4)))
                     (let ((v (if (= (% i 2) 0) 22 11)))
                       (setcar cell v)
                       (setcdr cell v))
                     (if (and (> i 0) (= (% i 128) 0))
                       (thread-yield))
                     (setq i (1+ i))))
                 (list (thread-join t1) (thread-join t2) (thread-join t3) (thread-join t4)))"#,
        );
        assert_eq!(
            out, "(11 11 11 11)",
            "{label}: ConsFieldRead opcode race must observe zero torn values AND both 11 & 22 concurrently: {out}"
        );
        let after = ctx.parallel_turn_stats_snapshot().unwrap();
        assert_eq!(
            after.escapes, before.escapes,
            "{label}: ConsFieldRead opcodes must stay purely turn-free under A3 (before={before:?}, after={after:?})"
        );
        ctx.green_teardown();
    };

    run_race("serial-vm-owner-mode", true);
    run_race("vmexec-owner-sealed", false);
}
