//! Physical fixed slots through the inline Generic and generic native routes.
//! GNU31.1 eval.c:2640-2693, funcall_subr:3254-3311, bytecode.c:Bcall.
//! These fixtures use legacy carriers so the pre-padding21e seam is observable.
use super::*;
use crate::emacs_core::eval::{Context, InlineSubrKind, inline_subr};
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use std::sync::atomic::{AtomicUsize, Ordering};

const PROBE_NAME: &str = "fixed-width-inline-generic-route";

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

fn assert_inline_has_no_subr_frame(ctx: &Context) {
    let expected = intern(PROBE_NAME);
    for entry in ctx.specpdl.iter() {
        if let Some((function, _args, _debug, _unevalled)) = ctx.backtrace_entry_values(entry) {
            let symbol = function
                .as_bare_symbol_id()
                .or_else(|| function.as_subr_id());
            assert_ne!(
                symbol,
                Some(expected),
                "an inline opcode must not add a subr frame"
            );
        }
    }
}

fn slice_probe(ctx: &mut Context, args: &[Value]) -> EvalResult {
    assert_inline_has_no_subr_frame(ctx);
    Ok(signature(args))
}

fn vec_probe(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    assert_inline_has_no_subr_frame(ctx);
    Ok(signature(&args))
}

fn register_probe(
    ctx: &mut Context,
    function: NativeFn,
    maximum: Option<u16>,
    shadow: bool,
) -> SymId {
    ctx.register_subr(SubrSpec::new(
        PROBE_NAME,
        function,
        SubrArity::new(1, maximum),
    ));
    let symbol = intern(PROBE_NAME);
    assert!(matches!(inline_subr(symbol).kind, InlineSubrKind::Generic));
    if shadow {
        let original = ctx.obarray.symbol_function_id(symbol).unwrap();
        ctx.register_subr(SubrSpec::new(
            "fixed-width-inline-replacement-route",
            NativeFn::ContextSlice(slice_probe),
            SubrArity::new(1, Some(1)),
        ));
        let replacement = ctx
            .obarray
            .symbol_function_id(intern("fixed-width-inline-replacement-route"))
            .unwrap();
        assert_ne!(replacement, original);
        ctx.obarray.set_symbol_function_id(symbol, replacement);
    }
    symbol
}

fn inline_code(symbol: SymId, supplied: &[Value]) -> ByteCodeFunction {
    let mut code = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let mut ops = Vec::new();
    for value in supplied {
        let index = code.add_constant(*value);
        ops.push(Op::Constant(index));
    }
    ops.extend([Op::CallBuiltinSym(symbol, supplied.len() as u8), Op::Return]);
    code.set_lexical(true);
    code.set_ops(ops);
    code.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(
        supplied.len(),
    ));
    code.seal_hand_assembled_ops();
    code
}

fn interpreted_inline(
    function: NativeFn,
    maximum: Option<u16>,
    supplied: &[Value],
    shadow: bool,
) -> Value {
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let symbol = register_probe(&mut ctx, function, maximum, shadow);
    let code = inline_code(symbol, supplied);
    let stack_before = ctx.bc_buf.len();
    let bindings_before = ctx.specpdl.len();
    PROBE_HITS.store(0, Ordering::Relaxed);
    reset_inline_builtin_direct_count();
    let result = {
        let mut vm = Vm::from_context(&mut ctx);
        #[cfg(feature = "jit")]
        vm.force_interpreter_only_for_test();
        vm.execute(&code, vec![]).unwrap()
    };
    assert_eq!(
        inline_builtin_direct_count(),
        1,
        "the Generic inline stack dispatcher must execute"
    );
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 1);
    assert_eq!(ctx.bc_buf.len(), stack_before);
    assert_eq!(ctx.specpdl.len(), bindings_before);
    result
}

#[test]
fn fixed_width_inline_generic_interpreter_pads_slice_and_vec() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        for supplied in [vec![Value::fixnum(7)], vec![Value::fixnum(7), Value::NIL]] {
            assert_eq!(
                interpreted_inline(function, Some(3), &supplied, false),
                Value::fixnum(14_080)
            );
        }
    }
}

#[test]
fn fixed_width_inline_generic_interpreter_preserves_many_prefix() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        assert_eq!(
            interpreted_inline(function, None, &[Value::fixnum(7)], false),
            Value::fixnum(23)
        );
        assert_eq!(
            interpreted_inline(function, None, &[Value::fixnum(7), Value::NIL], false),
            Value::fixnum(624)
        );
    }
}

#[test]
fn fixed_width_inline_generic_interpreter_keeps_static_width_after_fset() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        interpreted_inline(
            NativeFn::ContextSlice(slice_probe),
            Some(3),
            &[Value::fixnum(7)],
            true
        ),
        Value::fixnum(14_080),
    );
}

#[cfg(feature = "jit")]
fn compile_probe(code: &ByteCodeFunction) -> crate::emacs_core::jit::compile::CompiledLeaf {
    use crate::emacs_core::jit::compile::{
        ProfitGateTestPolicy, compile_bytecode_function_with, replace_profit_gate_for_test,
    };
    let previous = replace_profit_gate_for_test(ProfitGateTestPolicy::Bypass);
    let result = compile_bytecode_function_with(code, None);
    replace_profit_gate_for_test(previous);
    result.expect("the route fixture compiles")
}

#[cfg(feature = "jit")]
fn native_inline(
    function: NativeFn,
    maximum: Option<u16>,
    supplied: &[Value],
    shadow: bool,
) -> Value {
    use crate::emacs_core::jit::compile::{
        NativeRun, cbsym_spec_count_for_test, cbsym_spec_fast_count_for_test,
        cbsym_spec_generic_count_for_test,
    };
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let symbol = register_probe(&mut ctx, function, maximum, false);
    let code = inline_code(symbol, supplied);
    let leaf = compile_probe(&code);
    assert!(
        leaf.spec_slots.is_empty(),
        "CBSym needs no armed function-cell spec slot"
    );
    if shadow {
        // Change the symbol cell after compilation. The inline opcode keeps
        // its registered primitive and physical width on both native paths.
        ctx.register_subr(SubrSpec::new(
            "fixed-width-inline-replacement-route",
            NativeFn::ContextSlice(slice_probe),
            SubrArity::new(1, Some(1)),
        ));
        let replacement = ctx
            .obarray
            .symbol_function_id(intern("fixed-width-inline-replacement-route"))
            .unwrap();
        ctx.obarray.set_symbol_function_id(symbol, replacement);
    }
    let stack_before = ctx.bc_buf.len();
    let bindings_before = ctx.specpdl.len();
    let count_before = cbsym_spec_count_for_test();
    let fast_before = cbsym_spec_fast_count_for_test();
    let generic_before = cbsym_spec_generic_count_for_test();
    PROBE_HITS.store(0, Ordering::Relaxed);
    reset_inline_builtin_direct_count();
    // SAFETY: the live Context outlives this nullary compiled fixture.
    let outcome = unsafe { leaf.call(&mut ctx as *mut Context as *mut u8, &[]) };
    let NativeRun::Ok(bits) = outcome else {
        panic!("native CBSym route: {outcome:?}")
    };
    assert_eq!(cbsym_spec_count_for_test() - count_before, 1);
    assert_eq!(
        cbsym_spec_fast_count_for_test() - fast_before,
        1,
        "the Tier-B CBSym shim must execute"
    );
    assert_eq!(
        cbsym_spec_generic_count_for_test(),
        generic_before,
        "no forced generic bounce is expected"
    );
    assert_eq!(
        inline_builtin_direct_count(),
        1,
        "Generic inline carrier must reach the VM stack dispatcher"
    );
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 1);
    assert_eq!(ctx.bc_buf.len(), stack_before);
    assert_eq!(ctx.specpdl.len(), bindings_before);
    // SAFETY: NativeRun::Ok contains real tagged Value bits.
    unsafe { Value::from_bits(bits) }
}

#[cfg(feature = "jit")]
#[test]
fn fixed_width_inline_generic_jit_tier_b_pads_slice_and_vec() {
    crate::test_utils::init_test_tracing();
    for function in [
        NativeFn::ContextSlice(slice_probe),
        NativeFn::ContextVec(vec_probe),
    ] {
        assert_eq!(
            native_inline(function, Some(3), &[Value::fixnum(7)], false),
            Value::fixnum(14_080)
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn fixed_width_inline_generic_jit_tier_b_preserves_many_and_static_target() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        native_inline(
            NativeFn::ContextSlice(slice_probe),
            None,
            &[Value::fixnum(7), Value::NIL],
            false
        ),
        Value::fixnum(624)
    );
    assert_eq!(
        native_inline(
            NativeFn::ContextSlice(slice_probe),
            Some(3),
            &[Value::fixnum(7)],
            true
        ),
        Value::fixnum(14_080)
    );
}

#[cfg(feature = "jit")]
fn bcall_probe(ctx: &mut Context, args: &[Value]) -> EvalResult {
    let (function, visible, _debug, unevalled) = ctx
        .specpdl
        .iter()
        .rev()
        .find_map(|entry| ctx.backtrace_entry_values(entry))
        .expect("generic Bcall records its callee frame");
    assert_eq!(function, Value::symbol(PROBE_NAME));
    assert_eq!(visible.as_slice(), &[Value::fixnum(7)]);
    assert!(!unevalled);
    Ok(signature(args))
}

#[cfg(feature = "jit")]
fn native_generic_call(maximum: Option<u16>) -> Value {
    use crate::emacs_core::jit::compile::{
        NativeRun, cbsym_spec_count_for_test, spec_call_count_for_test, subr_spec_count_for_test,
    };
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let symbol = register_probe(
        &mut ctx,
        NativeFn::ContextSlice(bcall_probe),
        maximum,
        false,
    );
    let mut code = ByteCodeFunction::new(LambdaParams::simple(vec![
        intern("route-callee"),
        intern("route-argument"),
    ]));
    code.set_lexical(true);
    code.set_ops(vec![
        Op::StackRef(1),
        Op::StackRef(1),
        Op::Call(1),
        Op::Return,
    ]);
    code.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    code.seal_hand_assembled_ops();
    let leaf = compile_probe(&code);
    assert!(
        leaf.spec_slots.is_empty(),
        "a dynamic callee compiled without an obarray has no spec sites"
    );
    let spec_before = spec_call_count_for_test();
    let subr_before = subr_spec_count_for_test();
    let cbsym_before = cbsym_spec_count_for_test();
    let stack_before = ctx.bc_buf.len();
    let bindings_before = ctx.specpdl.len();
    PROBE_HITS.store(0, Ordering::Relaxed);
    // SAFETY: this live Context and two initialized arguments outlive the call.
    let outcome = unsafe {
        leaf.call(
            &mut ctx as *mut Context as *mut u8,
            &[Value::from_sym_id(symbol), Value::fixnum(7)],
        )
    };
    let NativeRun::Ok(bits) = outcome else {
        panic!("generic native Bcall route: {outcome:?}")
    };
    assert_eq!(PROBE_HITS.load(Ordering::Relaxed), 1);
    assert_eq!(spec_call_count_for_test(), spec_before);
    assert_eq!(subr_spec_count_for_test(), subr_before);
    assert_eq!(cbsym_spec_count_for_test(), cbsym_before);
    assert_eq!(ctx.bc_buf.len(), stack_before);
    assert_eq!(ctx.specpdl.len(), bindings_before);
    // SAFETY: NativeRun::Ok contains real tagged Value bits.
    unsafe { Value::from_bits(bits) }
}

#[cfg(feature = "jit")]
#[test]
fn fixed_width_generic_jit_bcall_pads_and_keeps_original_frame_count() {
    crate::test_utils::init_test_tracing();
    assert_eq!(native_generic_call(Some(3)), Value::fixnum(14_080));
}

#[cfg(feature = "jit")]
#[test]
fn fixed_width_generic_jit_bcall_preserves_many_prefix() {
    crate::test_utils::init_test_tracing();
    assert_eq!(native_generic_call(None), Value::fixnum(23));
}
