//! Tests for `SymbolByteCodeCallCache`'s `PreparedByteCode*` entries and
//! outlined `Vm::resolve_interpreter_stack_call_target_miss`:
//! - Invalidation on `fset`/`defalias`/`fmakunbound` and
//!   `internal--compiler-function-overrides`.
//! - Arity range bounds (`required..=nonrest`) and `wrong-number-of-arguments`.
//! - `debug-on-next-call` bypass.
//! - Lazy GNU bytecode (`LazyGnuCode`) materialization before caching, plus
//!   debug-build soundness tripwire proving stale/relocated `ops` under an
//!   unchanged `function_epoch` panics `verify_prepared_bytecode_cache_hit`.
//! - `OpenEraNmjit`: an entry cached under `NEOVM_JIT=0` (`nmjit_ineligible=false`)
//!   never bypasses `nmjit` compilation once an era opens; permanently ineligible
//!   callees promote to `PreparedByteCodeNmjitIneligible`.
//! - Parallel-era isolation: parallel owners never read/write Main's
//!   `symbol_bytecode_call_cache`, and Main's cached entry survives era open/close.

use super::*;
use crate::emacs_core::bytecode::{ByteCodeFunction, Op, StackDepth};
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::intern::intern;
use neovm_value::value::{LambdaParams, Value};

#[cfg(feature = "jit")]
struct JitOffGuard;

#[cfg(feature = "jit")]
impl JitOffGuard {
    fn new() -> Self {
        crate::emacs_core::jit::force_jit_off_for_test(true);
        Self
    }
}

#[cfg(feature = "jit")]
impl Drop for JitOffGuard {
    fn drop(&mut self) {
        crate::emacs_core::jit::force_jit_off_for_test(false);
    }
}

/// Build-aware expectation for `SymbolByteCodeCallCache`'s `nmjit` metadata
/// and era-open epoch invalidation.
///
/// Under `feature = "jit"`, a callee cached under `JitOffGuard` has not been
/// probed by `nmjit` yet (`nmjit_ineligible == false`), and opening a parallel
/// era bumps `function_epoch` (`live_admission.rs`) so pre-era entries cannot
/// bypass `OpenEraNmjit`. Under `--no-default-features` (`not(feature = "jit")`),
/// `nmjit` does not exist at all, so every cached bytecode entry is permanently
/// `nmjit`-ineligible (`nmjit_ineligible == true`) and era open preserves
/// `function_epoch` because the VM remains `InterpreterOnly`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedPreparedNmjit {
    /// Cached while JIT is off (`JitOffGuard` in jit builds; always in no-jit).
    UnprobedUnderJitOff,
    /// Proven permanently ineligible for `nmjit` in both builds.
    PermanentlyIneligible,
}

impl ExpectedPreparedNmjit {
    const fn nmjit_ineligible(self) -> bool {
        match self {
            Self::UnprobedUnderJitOff => !cfg!(feature = "jit"),
            Self::PermanentlyIneligible => true,
        }
    }

    const fn entry(self, required: u8, nonrest: u8) -> Option<(u8, u8, bool)> {
        Some((required, nonrest, self.nmjit_ineligible()))
    }

    fn assert_era_open_epoch(epoch_pre_open: u64, epoch_open: u64) {
        if cfg!(feature = "jit") {
            assert!(
                epoch_open > epoch_pre_open,
                "era open bumps function_epoch so pre-era entries are invalidated cleanly"
            );
        } else {
            assert_eq!(
                epoch_open, epoch_pre_open,
                "without jit, era open keeps function_epoch unchanged (InterpreterOnly throughout)"
            );
        }
    }
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    match ctx.eval_str(src) {
        Ok(val) => print_value(&val),
        Err(flow) => format!("ERR:{flow:?}"),
    }
}

fn eval_err_sym(ctx: &mut Context, src: &str) -> String {
    eval_printed(
        ctx,
        &format!("(condition-case err {src} (error (car err)))"),
    )
}

fn make_bc_fn(
    required: usize,
    optional: usize,
    ops: Vec<Op>,
    constants: Vec<Value>,
    max_stack: usize,
) -> Value {
    let mut bc = ByteCodeFunction::new(LambdaParams {
        required: (0..required)
            .map(|i| intern(&format!("pcc-req-{i}")))
            .collect(),
        optional: (0..optional)
            .map(|i| intern(&format!("pcc-opt-{i}")))
            .collect(),
        rest: None,
    });
    let nonrest = required + optional;
    bc.set_lexical(true);
    bc.set_arglist(Value::fixnum((required | (nonrest << 8)) as i64));
    bc.set_ops(ops);
    bc.set_constants(constants.into());
    bc.set_max_stack(StackDepth::for_test(max_stack));
    bc.seal_hand_assembled_ops_for_test();
    Value::make_bytecode(bc)
}

/// Bind `name` to `(lambda (x) (+ x delta))`.
fn def_add_k(ctx: &mut Context, name: &str, delta: i64) {
    let f = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::fixnum(delta)],
        4,
    );
    ctx.obarray.set_symbol_function(name, f);
}

/// Bind `name` to `(lambda (iters) (let ((acc 0) (i 0)) (while (< i iters) (setq acc (+ acc (sym_a 1) (sym_b 10)) i (1+ i))) acc))`.
/// Alternating `sym_a` and `sym_b` ensures 1-entry `recent_interpreter_call`
/// misses on every call and forces probes through `Context::symbol_bytecode_call_cache`.
fn def_polymorphic_driver(ctx: &mut Context, name: &str, sym_a: &'static str, sym_b: &'static str) {
    // Stack: [iters (sp-2), acc (sp-1), i (sp-0)]
    let drv = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: acc = 0
            Op::Constant(0),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::StackRef(3),   // 3: iters
            Op::Lss,           // 4
            Op::GotoIfNil(18), // 5: exit
            Op::StackRef(1),   // 6: acc
            Op::Constant(1),   // 7: sym_a
            Op::Constant(3),   // 8: 1
            Op::Call(1),       // 9: (sym_a 1)
            Op::Add,           // 10
            Op::Constant(2),   // 11: sym_b
            Op::Constant(4),   // 12: 10
            Op::Call(1),       // 13: (sym_b 10)
            Op::Add,           // 14
            Op::StackSet(2),   // 15: acc = ...
            Op::Add1,          // 16: i = 1+i
            Op::Goto(2),       // 17
            Op::Pop,           // 18: pop i
            Op::Return,        // 19: return acc
        ],
        vec![
            Value::fixnum(0),
            Value::symbol(sym_a),
            Value::symbol(sym_b),
            Value::fixnum(1),
            Value::fixnum(10),
        ],
        8,
    );
    ctx.obarray.set_symbol_function(name, drv);
}

#[test]
fn prepared_call_cache_fset_defalias_fmakunbound_invalidation() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    def_add_k(&mut ctx, "pcc-a", 1);
    def_add_k(&mut ctx, "pcc-b", 2);
    def_polymorphic_driver(&mut ctx, "pcc-drv", "pcc-a", "pcc-b");

    // Each iter: (1+1) + (10+2) = 14 -> 4 iters = 56.
    assert_eq!(eval_printed(&mut ctx, "(pcc-drv 4)"), "56");
    let epoch1 = ctx.obarray.function_epoch();
    let sym_a = intern("pcc-a");
    let sym_b = intern("pcc-b");
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch1),
        ExpectedPreparedNmjit::UnprobedUnderJitOff.entry(1, 1)
    );
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_b, epoch1),
        ExpectedPreparedNmjit::UnprobedUnderJitOff.entry(1, 1)
    );

    // `fset` bumps function_epoch and invalidates immediately.
    let f_a100 = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::fixnum(100)],
        4,
    );
    ctx.obarray.set_symbol_value("pcc-new-a", f_a100);
    ctx.eval_str("(fset 'pcc-a pcc-new-a)").unwrap();
    let epoch2 = ctx.obarray.function_epoch();
    assert_ne!(epoch1, epoch2);
    assert!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch2)
            .is_none()
    );
    // Each iter: (1+100) + (10+2) = 113 -> 2 iters = 226.
    assert_eq!(eval_printed(&mut ctx, "(pcc-drv 2)"), "226");
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch2),
        ExpectedPreparedNmjit::UnprobedUnderJitOff.entry(1, 1)
    );

    // `defalias` bumps function_epoch and invalidates immediately.
    let f_b200 = make_bc_fn(
        1,
        0,
        vec![Op::StackRef(0), Op::Constant(0), Op::Add, Op::Return],
        vec![Value::fixnum(200)],
        4,
    );
    ctx.obarray.set_symbol_value("pcc-new-b", f_b200);
    ctx.eval_str("(defalias 'pcc-b pcc-new-b)").unwrap();
    // 1 iter: (1+100) + (10+200) = 311.
    assert_eq!(eval_printed(&mut ctx, "(pcc-drv 1)"), "311");

    // `fmakunbound` bumps function_epoch and signals void-function.
    ctx.eval_str("(fmakunbound 'pcc-a)").unwrap();
    assert_eq!(eval_err_sym(&mut ctx, "(pcc-drv 1)"), "void-function");
}

#[test]
fn prepared_call_cache_compiler_function_overrides_bypasses_and_invalidates() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    def_add_k(&mut ctx, "pcc-ovr-a", 5);
    def_add_k(&mut ctx, "pcc-ovr-b", 7);
    def_add_k(&mut ctx, "pcc-ovr-repl", 500);
    def_polymorphic_driver(&mut ctx, "pcc-ovr-drv", "pcc-ovr-a", "pcc-ovr-b");

    // 2 iters: 2 * ((1+5) + (10+7)) = 46.
    assert_eq!(eval_printed(&mut ctx, "(pcc-ovr-drv 2)"), "46");
    let sym_a = intern("pcc-ovr-a");
    let epoch_before = ctx.obarray.function_epoch();
    assert!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_before)
            .is_some()
    );

    // Enabling `internal--compiler-function-overrides` bumps function_epoch and
    // prevents caching while active.
    ctx.eval_str("(setq internal--compiler-function-overrides '((pcc-ovr-a . pcc-ovr-repl)))")
        .unwrap();
    let epoch_ovr = ctx.obarray.function_epoch();
    assert_ne!(epoch_before, epoch_ovr);
    // 1 iter: (1+500) + (10+7) = 518.
    assert_eq!(eval_printed(&mut ctx, "(pcc-ovr-drv 1)"), "518");
    assert!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_ovr)
            .is_none()
    );

    // Disabling overrides bumps epoch again and restores normal caching.
    ctx.eval_str("(setq internal--compiler-function-overrides nil)")
        .unwrap();
    let epoch_after = ctx.obarray.function_epoch();
    assert_ne!(epoch_ovr, epoch_after);
    assert_eq!(eval_printed(&mut ctx, "(pcc-ovr-drv 1)"), "23");
    assert!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_after)
            .is_some()
    );
}

#[test]
fn prepared_call_cache_arity_range_and_mismatch_error() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    // (lambda (a &optional b) (+ a (or b 10))): required=1, optional=1 -> range 1..=2.
    let f_opt = make_bc_fn(
        1,
        1,
        vec![
            Op::StackRef(1),     // 0: a
            Op::StackRef(1),     // 1: b
            Op::Dup,             // 2
            Op::GotoIfNotNil(6), // 3
            Op::Pop,             // 4
            Op::Constant(0),     // 5: 10
            Op::Add,             // 6: (+ a (or b 10))
            Op::Return,          // 7
        ],
        vec![Value::fixnum(10)],
        6,
    );
    ctx.obarray.set_symbol_function("pcc-opt", f_opt);
    def_add_k(&mut ctx, "pcc-other", 0);

    // Driver calling (pcc-opt 1) -> 11, (pcc-other 2) -> 2, (pcc-opt 3 4) -> 7, (pcc-other 5) -> 5; sum=25.
    let drv = make_bc_fn(
        0,
        0,
        vec![
            Op::Constant(0), // pcc-opt
            Op::Constant(2), // 1
            Op::Call(1),
            Op::Constant(1), // pcc-other
            Op::Constant(3), // 2
            Op::Call(1),
            Op::Add,
            Op::Constant(0), // pcc-opt
            Op::Constant(4), // 3
            Op::Constant(5), // 4
            Op::Call(2),
            Op::Add,
            Op::Constant(1), // pcc-other
            Op::Constant(6), // 5
            Op::Call(1),
            Op::Add,
            Op::Return,
        ],
        vec![
            Value::symbol("pcc-opt"),
            Value::symbol("pcc-other"),
            Value::fixnum(1),
            Value::fixnum(2),
            Value::fixnum(3),
            Value::fixnum(4),
            Value::fixnum(5),
        ],
        8,
    );
    ctx.obarray.set_symbol_function("pcc-opt-drv", drv);

    let call0 = make_bc_fn(
        0,
        0,
        vec![Op::Constant(0), Op::Call(0), Op::Return],
        vec![Value::symbol("pcc-opt")],
        4,
    );
    let call3 = make_bc_fn(
        0,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(1),
            Op::Constant(1),
            Op::Constant(1),
            Op::Call(3),
            Op::Return,
        ],
        vec![Value::symbol("pcc-opt"), Value::fixnum(1)],
        6,
    );
    ctx.obarray.set_symbol_function("pcc-opt-0", call0);
    ctx.obarray.set_symbol_function("pcc-opt-3", call3);

    // Both 1-arg and 2-arg calls succeed and hit the same `PreparedByteCode` slot.
    assert_eq!(eval_printed(&mut ctx, "(pcc-opt-drv)"), "25");
    let sym = intern("pcc-opt");
    let epoch = ctx.obarray.function_epoch();
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym, epoch),
        ExpectedPreparedNmjit::UnprobedUnderJitOff.entry(1, 2)
    );

    // Out-of-range arity must still signal `wrong-number-of-arguments`.
    assert_eq!(
        eval_err_sym(&mut ctx, "(pcc-opt-0)"),
        "wrong-number-of-arguments"
    );
    assert_eq!(
        eval_err_sym(&mut ctx, "(pcc-opt-3)"),
        "wrong-number-of-arguments"
    );
}

#[test]
fn prepared_call_cache_debug_on_next_call_still_invokes_debugger() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    def_add_k(&mut ctx, "pcc-dbg-a", 1);
    def_add_k(&mut ctx, "pcc-dbg-b", 2);
    def_polymorphic_driver(&mut ctx, "pcc-dbg-drv", "pcc-dbg-a", "pcc-dbg-b");

    // Define the bytecode trigger BEFORE warming the cache so `fset` does not
    // bump `function_epoch` and invalidate `pcc-dbg-a`'s `PreparedByteCode`
    // entry before the `debug-on-next-call` call executes.
    let trigger = make_bc_fn(
        0,
        0,
        vec![
            Op::Constant(0), // t
            Op::VarSet(1),   // debug-on-next-call = t
            Op::Constant(2), // pcc-dbg-a
            Op::Constant(3), // 1
            Op::Call(1),     // (pcc-dbg-a 1) — MUST hit debugger despite warm cache!
            Op::Return,
        ],
        vec![
            Value::T,
            Value::symbol("debug-on-next-call"),
            Value::symbol("pcc-dbg-a"),
            Value::fixnum(1),
        ],
        4,
    );
    ctx.obarray.set_symbol_function("pcc-dbg-trigger", trigger);

    // Warm `PreparedByteCode` cache for `pcc-dbg-a`.
    assert_eq!(eval_printed(&mut ctx, "(pcc-dbg-drv 2)"), "28");
    let epoch = ctx.obarray.function_epoch();
    assert!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(intern("pcc-dbg-a"), epoch)
            .is_some()
    );

    // GNU `bytecode.c:Bcall` enters the debugger with `'lambda` before
    // entering the bytecode callee when `debug-on-next-call` is armed.
    let out = eval_printed(
        &mut ctx,
        "(let ((debugger (lambda (&rest args) (throw 'pcc-dbg-hit (list 'dbg (car args)))))) \
           (catch 'pcc-dbg-hit (pcc-dbg-trigger)))",
    );
    assert_eq!(ctx.obarray.function_epoch(), epoch);
    assert_eq!(out, "(dbg lambda)");
}

#[test]
fn prepared_call_cache_lazy_gnu_materializes_before_caching_and_survives_repeat_calls() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    // Real lazy GNU bytecode: (lambda (x) (1+ x)) encoded as [stack-ref 0, add1, return].
    ctx.eval_str("(fset 'pcc-lazy-a (make-byte-code 257 (unibyte-string 137 84 135) [] 2))")
        .unwrap();
    ctx.eval_str("(fset 'pcc-lazy-b (make-byte-code 257 (unibyte-string 137 84 84 135) [] 2))")
        .unwrap();
    def_polymorphic_driver(&mut ctx, "pcc-lazy-drv", "pcc-lazy-a", "pcc-lazy-b");

    let sym_a = intern("pcc-lazy-a");
    let fn_a = ctx.obarray.symbol_function_id(sym_a).unwrap();
    let bc_a = fn_a.bytecode_data_if_materialized().unwrap();
    assert!(
        bc_a.lazy_gnu_code()
            .as_deref()
            .expect("must be lazy GNU code")
            .decoded_ready()
            .is_none(),
        "lazy GNU code must start undecoded"
    );

    // Multiple iterations force both initial materialization and repeat
    // `PreparedByteCode` cache hits (audited by `verify_prepared_bytecode_cache_hit`
    // in debug builds).
    assert_eq!(eval_printed(&mut ctx, "(pcc-lazy-drv 5)"), "70");
    assert!(
        bc_a.lazy_gnu_code()
            .as_deref()
            .unwrap()
            .decoded_ready()
            .is_some(),
        "lazy GNU code must be materialized before/at caching"
    );
    let epoch = ctx.obarray.function_epoch();
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch),
        ExpectedPreparedNmjit::UnprobedUnderJitOff.entry(1, 1)
    );
    // Run again in a fresh `Vm` (wiping 1-entry `recent_interpreter_call`) so
    // every call hits `PreparedByteCode` in `Context::symbol_bytecode_call_cache`.
    assert_eq!(eval_printed(&mut ctx, "(pcc-lazy-drv 3)"), "42");
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "PreparedByteCode cached ops pointer diverged")]
fn prepared_call_cache_debug_assert_trips_on_changed_ops_buffer_under_same_epoch() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    def_add_k(&mut ctx, "pcc-trip-a", 1);
    def_add_k(&mut ctx, "pcc-trip-b", 2);
    def_polymorphic_driver(&mut ctx, "pcc-trip-drv", "pcc-trip-a", "pcc-trip-b");

    assert_eq!(eval_printed(&mut ctx, "(pcc-trip-drv 2)"), "28");

    // Simulate an `ops` slice relocation/replacement under an UNCHANGED
    // `function_epoch`: the debug soundness audit MUST trip on the next hit.
    static BOGUS_OPS: [Op; 2] = [Op::StackRef(0), Op::Return];
    ctx.symbol_bytecode_call_cache
        .corrupt_prepared_ops_for_test(intern("pcc-trip-a"), &BOGUS_OPS);
    let _ = ctx.eval_str("(pcc-trip-drv 1)");
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "without materialized decoded_ready")]
fn prepared_call_cache_debug_assert_trips_if_lazy_gnu_cached_before_materialization() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    let _jit_off = JitOffGuard::new();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());

    ctx.eval_str("(fset 'pcc-unmat-a (make-byte-code 257 (unibyte-string 137 84 135) [] 2))")
        .unwrap();
    def_add_k(&mut ctx, "pcc-unmat-b", 2);
    def_polymorphic_driver(&mut ctx, "pcc-unmat-drv", "pcc-unmat-a", "pcc-unmat-b");

    let sym_a = intern("pcc-unmat-a");
    let callee_a = ctx.obarray.symbol_function_id(sym_a).unwrap();
    let epoch = ctx.obarray.function_epoch();
    static DUMMY_OPS: [Op; 1] = [Op::Return];
    // Plant a `PreparedByteCode` entry for an unmaterialized lazy GNU function
    // under the live `function_epoch`: debug audit MUST trip immediately.
    ctx.symbol_bytecode_call_cache
        .plant_prepared_bytecode_for_test(sym_a, epoch, callee_a, &DUMMY_OPS, 1, 1, false);
    let _ = ctx.eval_str("(pcc-unmat-drv 1)");
}

#[cfg(feature = "jit")]
#[test]
fn prepared_call_cache_jit0_entry_never_bypasses_nmjit_in_open_era() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.gc_collect_exact();
    ctx.start_green_threads().expect("start Green threads");

    // Hot `nmjit`-eligible counted loop: (lambda (n) (let ((i 0) (s 0)) (while (< i n) (setq s (+ s i) i (1+ i))) s))
    let f_hot = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: s = 0
            Op::Constant(0),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(12), // 5: exit
            Op::StackRef(1),   // 6: s
            Op::StackRef(1),   // 7: i
            Op::Add,           // 8
            Op::StackSet(2),   // 9: s = s+i
            Op::Add1,          // 10: i = 1+i
            Op::Goto(2),       // 11: loop
            Op::Pop,           // 12: pop i
            Op::Return,        // 13: return s
        ],
        vec![Value::fixnum(0)],
        6,
    );
    // Permanently `nmjit`-ineligible callee (no loop, simple fixnum add).
    def_add_k(&mut ctx, "pcc-nmjit-cold", 1);
    ctx.obarray.set_symbol_function("pcc-nmjit-hot", f_hot);

    // Driver: (lambda (iters n) (let ((acc 0) (i 0)) (while (< i iters) (pcc-nmjit-cold i) (setq acc (+ acc (pcc-nmjit-hot n)) i (1+ i))) acc))
    // Stack: [iters(3), n(2), acc(1), i(0)]
    let drv = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: acc = 0
            Op::Constant(0),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::StackRef(4),   // 3: iters
            Op::Lss,           // 4
            Op::GotoIfNil(18), // 5: exit
            Op::Constant(1),   // 6: pcc-nmjit-cold
            Op::StackRef(1),   // 7: i
            Op::Call(1),       // 8
            Op::Pop,           // 9
            Op::StackRef(1),   // 10: acc
            Op::Constant(2),   // 11: pcc-nmjit-hot
            Op::StackRef(4),   // 12: n
            Op::Call(1),       // 13
            Op::Add,           // 14
            Op::StackSet(2),   // 15: acc = ...
            Op::Add1,          // 16: i = 1+i
            Op::Goto(2),       // 17: loop
            Op::Pop,           // 18: pop i
            Op::Return,        // 19: return acc
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("pcc-nmjit-cold"),
            Value::symbol("pcc-nmjit-hot"),
        ],
        8,
    );
    ctx.obarray.set_symbol_function("pcc-nmjit-drv", drv);

    // Initialize `VmProcessKnobs` before temporarily forcing JIT off so the
    // process-wide OnceLock captures the real Adaptive policy rather than
    // freezing `InterpreterOnly`.
    let _ = Vm::from_context(&mut ctx);
    // Open the parallel era first so both the `JitOffGuard` population and the
    // subsequent `OpenEraNmjit` run share the EXACT same `function_epoch`.
    ctx.ensure_live_parallel_era()
        .expect("open parallel era for nmjit test");
    ctx.cached_nmjit_era
        .as_deref()
        .expect("open era cache")
        .registry
        .set_bg_mode_for_test(crate::emacs_core::jit::parallel::NmjitBgMode::Sync);

    // 1. Warm under `JitOffGuard` (forces `InterpreterOnly` on this Vm):
    //    populates `PreparedByteCode` with `nmjit_ineligible == false`.
    {
        let _jit_off = JitOffGuard::new();
        assert_eq!(eval_printed(&mut ctx, "(pcc-nmjit-drv 2 10)"), "90");
    }
    let sym_hot = intern("pcc-nmjit-hot");
    let sym_cold = intern("pcc-nmjit-cold");
    let epoch = ctx.obarray.function_epoch();
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_hot, epoch),
        Some((1, 1, false)),
        "JIT=0 run must cache PreparedByteCode with nmjit_ineligible=false"
    );

    // 2. With JIT re-enabled at the EXACT same `function_epoch`: `pcc-nmjit-hot`
    //    MUST NOT stay trapped in `PreparedByteCode(nmjit_ineligible=false)`;
    //    `OpenEraNmjit` must fall through, warm, and dispatch via `nmjit`.
    assert_eq!(eval_printed(&mut ctx, "(pcc-nmjit-drv 1100 10)"), "49500");
    let dispatches = eval_printed(
        &mut ctx,
        "(plist-get (neomacs-parallel-stats) :nmjit-dispatches)",
    );
    let dispatches_n: u64 = dispatches.parse().expect("numeric nmjit-dispatches");
    assert!(
        dispatches_n > 0,
        "PreparedByteCode(nmjit_ineligible=false) must never bypass nmjit in OpenEraNmjit (dispatches={dispatches_n})"
    );
    // Meanwhile `pcc-nmjit-cold` (permanently `nmjit`-ineligible) promoted to
    // `PreparedByteCodeNmjitIneligible` (`nmjit_ineligible == true`).
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_cold, epoch),
        Some((1, 1, true)),
        "permanently ineligible callee must promote to PreparedByteCodeNmjitIneligible"
    );

    ctx.green_teardown();
}

#[test]
fn prepared_call_cache_parallel_era_owners_never_read_and_main_entry_survives_era_open_close() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.gc_collect_exact();
    ctx.start_green_threads().expect("start Green threads");

    def_add_k(&mut ctx, "pcc-era-a", 3);
    def_add_k(&mut ctx, "pcc-era-b", 4);
    def_polymorphic_driver(&mut ctx, "pcc-era-drv", "pcc-era-a", "pcc-era-b");
    def_add_k(&mut ctx, "pcc-era-owner-only", 9);

    // Bytecode worker body: (lambda () (let ((s 0) (i 0)) (while (< i 50) (setq s (+ s (pcc-era-a i) (pcc-era-owner-only i)) i (1+ i))) s))
    let owner_body = make_bc_fn(
        0,
        0,
        vec![
            Op::Constant(0),   // 0: s = 0
            Op::Constant(0),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::Constant(1),   // 3: 50
            Op::Lss,           // 4
            Op::GotoIfNil(18), // 5: exit
            Op::StackRef(1),   // 6: s
            Op::Constant(2),   // 7: pcc-era-a
            Op::StackRef(2),   // 8: i
            Op::Call(1),       // 9
            Op::Add,           // 10
            Op::Constant(3),   // 11: pcc-era-owner-only
            Op::StackRef(2),   // 12: i
            Op::Call(1),       // 13
            Op::Add,           // 14
            Op::StackSet(2),   // 15: s = ...
            Op::Add1,          // 16: i = 1+i
            Op::Goto(2),       // 17: loop
            Op::Pop,           // 18: pop i
            Op::Return,        // 19: return s
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(50),
            Value::symbol("pcc-era-a"),
            Value::symbol("pcc-era-owner-only"),
        ],
        8,
    );
    ctx.obarray
        .set_symbol_value("pcc-era-owner-body", owner_body);

    let sym_a = intern("pcc-era-a");
    let sym_b = intern("pcc-era-b");
    let sym_owner_only = intern("pcc-era-owner-only");

    let _ = Vm::from_context(&mut ctx);
    // 1. Populate Main's `PreparedByteCode` cache BEFORE opening the era.
    {
        #[cfg(feature = "jit")]
        let _jit_off = JitOffGuard::new();
        // Each iter: (1+3) + (10+4) = 18 -> 2 iters = 36.
        assert_eq!(eval_printed(&mut ctx, "(pcc-era-drv 2)"), "36");
    }
    let epoch_pre_open = ctx.obarray.function_epoch();
    assert!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_pre_open)
            .is_some(),
        "Main must hold PreparedByteCode before era open"
    );
    assert!(
        ctx.symbol_bytecode_call_cache.is_empty_at(sym_owner_only),
        "Main cache slot for owner-only symbol must start empty"
    );

    // 2. Open a parallel era (which bumps `function_epoch` to invalidate
    //    pre-era Vm call caches), re-populate Main's cache in the open era,
    //    then run an admitted parallel owner calling `pcc-era-a` and
    //    `pcc-era-owner-only`.
    ctx.ensure_live_parallel_era().expect("open parallel era");
    let epoch_open = ctx.obarray.function_epoch();
    ExpectedPreparedNmjit::assert_era_open_epoch(epoch_pre_open, epoch_open);
    assert_eq!(eval_printed(&mut ctx, "(pcc-era-drv 2)"), "36");
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_open),
        ExpectedPreparedNmjit::PermanentlyIneligible.entry(1, 1),
        "Main must hold PreparedByteCodeNmjitIneligible in open era"
    );

    let owner_out = eval_printed(
        &mut ctx,
        "(let* ((th (neomacs-make-parallel-thread pcc-era-owner-body \"pcc-owner\")) \
                (par (neomacs-thread-parallel-p th)) \
                (val (thread-join th))) \
           (list par val))",
    );
    // Sum_{i=0..49} ((i+3) + (i+9)) = 2*1225 + 50*12 = 2450 + 600 = 3050.
    assert_eq!(owner_out, "(t 3050)");
    // Owner ran detached (`OWNER == true`) via `owner_resolve_call_target` and
    // NEVER touched Main's `symbol_bytecode_call_cache`.
    assert!(
        ctx.symbol_bytecode_call_cache.is_empty_at(sym_owner_only),
        "parallel owner must never populate Main's symbol_bytecode_call_cache"
    );
    assert_eq!(
        ctx.obarray.function_epoch(),
        epoch_open,
        "epoch unchanged across parallel owner execution"
    );
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_open),
        ExpectedPreparedNmjit::PermanentlyIneligible.entry(1, 1),
        "Main's PreparedByteCode entry must survive parallel owner execution"
    );

    // 3. Call on Main while era is open, then close era (`green_teardown`) and
    //    call again: Main's entry must survive open -> active -> close cleanly.
    assert_eq!(eval_printed(&mut ctx, "(pcc-era-drv 2)"), "36");
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_b, epoch_open),
        ExpectedPreparedNmjit::PermanentlyIneligible.entry(1, 1)
    );

    ctx.green_teardown();
    assert_eq!(ctx.obarray.function_epoch(), epoch_open);
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym_a, epoch_open),
        ExpectedPreparedNmjit::PermanentlyIneligible.entry(1, 1),
        "Main's PreparedByteCode entry must survive era close"
    );
    assert_eq!(eval_printed(&mut ctx, "(pcc-era-drv 3)"), "54");
}

#[test]
fn prepared_call_cache_adaptive_pre_era_hits_symbol_cache_without_bypassing_jit_tier() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    def_add_k(&mut ctx, "pcc-adapt-a", 3);
    def_add_k(&mut ctx, "pcc-adapt-b", 4);
    def_polymorphic_driver(&mut ctx, "pcc-adapt-drv", "pcc-adapt-a", "pcc-adapt-b");

    // Driver calling a plain builtin (`symbol-name`, cached as Builtin/BuiltinLeaf)
    // alongside the two bytecode callees under default pre-era Adaptive mode.
    let builtin_drv = make_bc_fn(
        1,
        0,
        vec![Op::Constant(0), Op::StackRef(1), Op::Call(1), Op::Return],
        vec![Value::symbol("symbol-name")],
        4,
    );
    ctx.obarray
        .set_symbol_function("pcc-adapt-builtin-drv", builtin_drv);

    let sym_a = intern("pcc-adapt-a");
    let sym_builtin = intern("symbol-name");

    assert_eq!(eval_printed(&mut ctx, "(pcc-adapt-drv 5)"), "90");
    assert_eq!(
        eval_printed(&mut ctx, "(pcc-adapt-builtin-drv 'foo)"),
        "\"foo\""
    );

    let epoch = ctx.obarray.function_epoch();
    assert!(
        ctx.symbol_bytecode_call_cache.contains(sym_a, epoch),
        "repeated bytecode call under pre-era Adaptive must populate symbol_bytecode_call_cache"
    );
    assert!(
        ctx.symbol_bytecode_call_cache.contains(sym_builtin, epoch),
        "builtin call under pre-era Adaptive must populate symbol_bytecode_call_cache"
    );
    #[cfg(feature = "jit")]
    {
        // Pre-era Adaptive promotes eligible bytecode slots to
        // `PreparedByteCode` so cold/deferred/rejected calls enter the
        // iterative interpreter directly while advancing `jit_runtime().heat()`,
        // and yields `ByteCode` (handing off to `dispatch_bytecode_tier`) as
        // soon as the callee reaches hot threshold or has an armed leaf.
        assert_eq!(
            ctx.symbol_bytecode_call_cache
                .is_prepared_bytecode(sym_a, epoch),
            Some((1, 1, false)),
            "pre-era Adaptive caches iterative-eligible bytecode as PreparedByteCode"
        );
        let callee_a = ctx
            .obarray
            .symbol_function_id(sym_a)
            .expect("pcc-adapt-a defined");
        let heat_before = callee_a
            .get_bytecode_data()
            .expect("pcc-adapt-a is bytecode")
            .jit_runtime()
            .heat();
        let mut vm = Vm::from_context(&mut ctx);
        assert!(matches!(
            vm.resolve_interpreter_stack_call_target_miss(
                Value::from_sym_id(sym_builtin),
                1,
                epoch,
            ),
            ResolvedStackCallTarget::Builtin { .. } | ResolvedStackCallTarget::BuiltinLeaf { .. }
        ));
        // While cold, adaptive resolution returns `Interpreter` and increments heat.
        assert!(matches!(
            vm.resolve_interpreter_stack_call_target_miss(Value::from_sym_id(sym_a), 1, epoch),
            ResolvedStackCallTarget::Interpreter { .. }
        ));
        let heat_after = callee_a
            .get_bytecode_data()
            .expect("pcc-adapt-a is bytecode")
            .jit_runtime()
            .heat();
        assert_eq!(
            heat_after,
            heat_before + 1,
            "adaptive fast-path Interpreter entry must advance JIT heat"
        );
        // Once hot, adaptive resolution hands off to `ByteCode` so JIT tier dispatch runs.
        callee_a
            .get_bytecode_data()
            .expect("pcc-adapt-a is bytecode")
            .jit_runtime()
            .set_hot_for_test();
        assert!(matches!(
            vm.resolve_interpreter_stack_call_target_miss(Value::from_sym_id(sym_a), 1, epoch),
            ResolvedStackCallTarget::ByteCode { .. }
        ));
        assert_eq!(eval_printed(&mut ctx, "(pcc-adapt-drv 5)"), "90");
    }
}

#[test]
fn prepared_call_cache_builtin_fast_path_preserves_open_era_nmjit_routing() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_with_threading(
        crate::emacs_core::eval::ThreadingMode::Green,
        crate::test_utils::unit_runtime(),
    );
    ctx.gc_collect_exact();
    ctx.start_green_threads().expect("start Green threads");
    // Driver that calls `pcc-era-builtin-or-bc` through Op::Call(1).
    let drv = make_bc_fn(
        1,
        0,
        vec![Op::Constant(0), Op::StackRef(1), Op::Call(1), Op::Return],
        vec![Value::symbol("pcc-era-builtin-or-bc")],
        4,
    );
    ctx.obarray.set_symbol_function("pcc-era-builtin-drv", drv);
    let sym = intern("pcc-era-builtin-or-bc");
    let builtin_fn = ctx
        .obarray
        .symbol_function_id(intern("1+"))
        .expect("1+ builtin");
    ctx.obarray
        .set_symbol_function("pcc-era-builtin-or-bc", builtin_fn);

    // Warm the symbol cache as Builtin/BuiltinLeaf before opening the parallel era.
    assert_eq!(eval_printed(&mut ctx, "(pcc-era-builtin-drv 41)"), "42");
    let epoch_pre = ctx.obarray.function_epoch();
    assert!(matches!(
        ctx.symbol_bytecode_call_cache.get(sym, epoch_pre),
        Some(ResolvedStackCallTarget::Builtin { .. } | ResolvedStackCallTarget::BuiltinLeaf { .. })
    ));

    // Open the parallel era: Builtin calls remain tier-invariant and work in the
    // open era, and redefining the symbol to a bytecode function bumps
    // `function_epoch` so the open-era VM routes the new bytecode through
    // `OpenEraNmjit` (never reusing the stale Builtin slot).
    ctx.ensure_live_parallel_era().expect("open parallel era");
    assert_eq!(eval_printed(&mut ctx, "(pcc-era-builtin-drv 41)"), "42");
    let epoch_open_builtin = ctx.obarray.function_epoch();
    assert!(matches!(
        ctx.symbol_bytecode_call_cache.get(sym, epoch_open_builtin),
        Some(ResolvedStackCallTarget::Builtin { .. } | ResolvedStackCallTarget::BuiltinLeaf { .. })
    ));

    def_add_k(&mut ctx, "pcc-era-builtin-or-bc", 10);
    let epoch_redef = ctx.obarray.function_epoch();
    assert!(
        epoch_redef > epoch_open_builtin,
        "fset from builtin to bytecode must bump function_epoch"
    );
    assert_eq!(eval_printed(&mut ctx, "(pcc-era-builtin-drv 32)"), "42");
    assert_eq!(
        ctx.symbol_bytecode_call_cache
            .is_prepared_bytecode(sym, epoch_redef),
        ExpectedPreparedNmjit::PermanentlyIneligible.entry(1, 1),
        "open-era call after builtin->bytecode redefinition must route through OpenEraNmjit"
    );
    ctx.green_teardown();
}
