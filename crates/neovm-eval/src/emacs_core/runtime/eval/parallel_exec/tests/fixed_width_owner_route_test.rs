//! Production OwnerCode -> VmExec Primitive::Direct -> native adapter.
//!
//! GNU31.1 eval.c:2640-2693 and funcall_subr:3254-3311 distinguish original
//! source counts from the fixed physical slot span; genuine MANY stays exact.
//! The substrate supplies existing poll/escape doubles. Classification and
//! primitive dispatch are the production OwnerCode, and no helper is invoked
//! directly. The probe is scalar: no Lisp, GC, or World heap allocation.
use super::*;
use crate::emacs_core::eval::parallel_exec::fixnum_kernel::PrimitiveArm;
use crate::emacs_core::eval::parallel_exec::owner_ports::{FunctionCellRead, OwnerCode};
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use std::sync::atomic::{AtomicUsize, Ordering};

static PROBE_HITS: AtomicUsize = AtomicUsize::new(0);

fn signature(args: &[Value]) -> Value {
    PROBE_HITS.fetch_add(1, Ordering::Relaxed);
    let mut encoded = args.len() as i64;
    for arg in args {
        encoded = encoded * 16
            + if arg.is_nil() {
                0
            } else {
                arg.as_fixnum().unwrap()
            };
    }
    Value::fixnum(encoded)
}

fn slice_probe(_ctx: &mut Context, args: &[Value]) -> EvalResult {
    Ok(signature(args))
}

fn vec_probe(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    Ok(signature(&args))
}

struct OneFunctionCell {
    symbol: SymId,
    value: Value,
}

impl FunctionCellRead for OneFunctionCell {
    fn function_cell(&self, symbol: SymId) -> Option<Value> {
        (symbol == self.symbol).then_some(self.value)
    }
}

fn run_owner_route(
    function: NativeFn,
    maximum: Option<u16>,
    supplied: &[Value],
    hold_subr_across_fset: bool,
) -> Value {
    let mut ctx = context();
    // This fixture replaces a catalog-admitted scalar entry with another
    // scalar body. It does not add a production admission or convention.
    ctx.register_subr(SubrSpec::new("null", function, SubrArity::new(1, maximum)));
    let symbol = intern("null");
    let frozen = ctx.obarray.symbol_function_id(symbol).unwrap();
    if hold_subr_across_fset {
        ctx.register_subr(SubrSpec::new(
            "identity",
            NativeFn::ContextSlice(slice_probe),
            SubrArity::new(1, Some(1)),
        ));
        let replacement = ctx.obarray.symbol_function_id(intern("identity")).unwrap();
        assert_ne!(replacement, frozen);
        ctx.obarray.set_symbol_function_id(symbol, replacement);
        assert_eq!(ctx.obarray.symbol_function_id(symbol), Some(replacement));
    }
    let designator = if hold_subr_across_fset {
        frozen
    } else {
        Value::from_sym_id(symbol)
    };
    let code = OwnerCode::new(OneFunctionCell {
        symbol,
        value: frozen,
    });
    assert_eq!(
        code.admitted_primitive_arm(symbol),
        Some(PrimitiveArm::Direct)
    );
    let env = CallEnv::default();
    let arena = FrameArena::new(env.depth_limit);
    assert!(matches!(
        code.classify_call(designator, supplied.len() as u16, &env, &arena),
        CallClass::Primitive { subr, arm: PrimitiveArm::Direct } if subr == frozen
    ));

    let mut constants = vec![designator];
    constants.extend_from_slice(supplied);
    let mut ops = vec![Op::Constant(0)];
    for index in 0..supplied.len() {
        ops.push(Op::Constant(index as u16 + 1));
    }
    ops.extend([Op::Call(supplied.len() as u16), Op::Return]);
    let entry = make_v7_bytecode(0, 0, ops, constants, supplied.len() + 1);
    let mut engine = VmExec::new(
        &(),
        RecordingEscape::new(),
        HarnessVmSealed,
        HarnessArith::new(),
        HarnessPlain::new(),
        RecordingPoll::new(),
    );
    let saved_stack = ctx.bc_buf.len();
    PROBE_HITS.store(0, Ordering::Relaxed);
    let outcome = engine.run_with_code(
        &mut ctx,
        &code,
        VmEntry {
            function: entry,
            code: entry,
            frame_bytes: bytecode_frame_bytes(supplied.len() + 1),
        },
    );
    let result = done_value(&mut engine, outcome);
    assert_eq!(
        PROBE_HITS.load(Ordering::Relaxed),
        1,
        "the real native body must run once"
    );
    assert_eq!(
        engine
            .poll_handler()
            .edges
            .iter()
            .filter(|edge| **edge == PollEdge::VmCall)
            .count(),
        1
    );
    assert_eq!(
        engine
            .poll_handler()
            .edges
            .iter()
            .filter(|edge| **edge == PollEdge::SerialRequest)
            .count(),
        0
    );
    assert!(
        engine.escape_handler().requests.is_empty(),
        "the scalar primitive must stay owner-local"
    );
    assert!(engine.call_escapes().is_empty());
    assert_eq!(engine.take_run_counters().1, 0);
    assert_eq!(
        ctx.bc_buf.len(),
        saved_stack,
        "the adapter must retire its staged span"
    );
    assert_clear(&engine);
    result
}

#[test]
fn fixed_width_owner_direct_adapter_pads_legacy_slice_and_vec() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        for supplied in [vec![Value::fixnum(7)], vec![Value::fixnum(7), Value::NIL]] {
            assert_eq!(
                run_owner_route(function, Some(3), &supplied, false),
                Value::fixnum(14_080)
            );
        }
    }
}

#[test]
fn fixed_width_owner_direct_adapter_preserves_many_prefix() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        assert_eq!(
            run_owner_route(function, None, &[Value::fixnum(7)], false),
            Value::fixnum(23)
        );
        assert_eq!(
            run_owner_route(function, None, &[Value::fixnum(7), Value::NIL], false),
            Value::fixnum(624)
        );
    }
}

#[test]
fn fixed_width_owner_direct_adapter_uses_held_subr_width_after_fset() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        run_owner_route(
            NativeFn::ContextSlice(slice_probe),
            Some(3),
            &[Value::fixnum(7)],
            true
        ),
        Value::fixnum(14_080),
    );
}
