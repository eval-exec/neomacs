//! Former VM-special names must use their actual registered native entry.
//! GNU31.1 eval.c:3254-3311 pads fixed slots after checking supplied arity;
//! primitive opcodes remain frameless, while Bcall records original operands.
use super::*;
use crate::emacs_core::eval::Context;
use crate::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, SubrSpec};
use neovm_value::error::{FlowKind, FlowResultExt};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const NAME: &str = "garbage-collect";

static HITS: AtomicUsize = AtomicUsize::new(0);
static EXPECT_BCALL: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
enum PrimitiveRoute {
    ByName,
    ById,
    JitFacade,
    CallBuiltin,
    CallBuiltinSym,
}

const ROUTES: [PrimitiveRoute; 5] = [
    PrimitiveRoute::ByName,
    PrimitiveRoute::ById,
    PrimitiveRoute::JitFacade,
    PrimitiveRoute::CallBuiltin,
    PrimitiveRoute::CallBuiltinSym,
];

fn assert_native_frame(ctx: &Context) {
    let symbol = intern(NAME);
    let matching: Vec<_> = ctx
        .specpdl
        .iter()
        .filter_map(|entry| ctx.backtrace_entry_values(entry))
        .filter(|(function, ..)| {
            function
                .as_bare_symbol_id()
                .or_else(|| function.as_subr_id())
                == Some(symbol)
        })
        .collect();
    if EXPECT_BCALL.load(Ordering::Relaxed) {
        assert_eq!(matching.len(), 1, "Bcall owns one native call frame");
        assert_eq!(matching[0].1.as_slice(), &[Value::fixnum(7)]);
        assert!(!matching[0].3, "Bcall arguments are evaluated");
    } else {
        assert!(
            matching.is_empty(),
            "a primitive must not add a native frame"
        );
    }
}

fn collect_native_slots(ctx: &mut Context, args: &[Value]) -> EvalResult {
    assert_native_frame(ctx);
    HITS.fetch_add(1, Ordering::Relaxed);
    let mut encoded = args.len() as i64;
    for value in args {
        let digit = if value.is_nil() {
            0
        } else {
            value
                .as_fixnum()
                .expect("the collector receives fixnums or NIL")
        };
        encoded = encoded * 16 + digit;
    }
    Ok(Value::fixnum(encoded))
}

fn new_context(minimum: u16, maximum: Option<u16>) -> Context {
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let spec = match (minimum, maximum) {
        (min, None) => SubrSpec::variadic(NAME, collect_native_slots, min),
        (0, Some(0)) => SubrSpec::fixed0(NAME, |ctx| collect_native_slots(ctx, &[])),
        (0, Some(1)) => SubrSpec::fixed1(
            NAME,
            |ctx, a0| collect_native_slots(ctx, &[a0]),
            FixedMin1::Zero,
        ),
        (1, Some(1)) => SubrSpec::fixed1(
            NAME,
            |ctx, a0| collect_native_slots(ctx, &[a0]),
            FixedMin1::One,
        ),
        (1, Some(2)) => SubrSpec::fixed2(
            NAME,
            |ctx, a0, a1| collect_native_slots(ctx, &[a0, a1]),
            FixedMin2::One,
        ),
        (1, Some(3)) => SubrSpec::fixed3(
            NAME,
            |ctx, a0, a1, a2| collect_native_slots(ctx, &[a0, a1, a2]),
            FixedMin3::One,
        ),
        (2, Some(3)) => SubrSpec::fixed3(
            NAME,
            |ctx, a0, a1, a2| collect_native_slots(ctx, &[a0, a1, a2]),
            FixedMin3::Two,
        ),
        other => panic!("unsupported test arity {other:?}"),
    };
    ctx.register_subr(spec);
    HITS.store(0, Ordering::Relaxed);
    EXPECT_BCALL.store(false, Ordering::Relaxed);
    ctx
}

fn primitive_code(route: PrimitiveRoute, supplied: &[Value]) -> ByteCodeFunction {
    let mut code = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let mut ops = Vec::new();
    for value in supplied {
        let index = code.add_constant(*value);
        ops.push(Op::Constant(index));
    }
    let opcode = match route {
        PrimitiveRoute::CallBuiltin => {
            let name = code.add_constant(Value::symbol(NAME));
            Op::CallBuiltin(name, supplied.len() as u8)
        }
        PrimitiveRoute::CallBuiltinSym => Op::CallBuiltinSym(intern(NAME), supplied.len() as u8),
        PrimitiveRoute::ByName | PrimitiveRoute::ById | PrimitiveRoute::JitFacade => {
            unreachable!("not an opcode route")
        }
    };
    ops.extend([opcode, Op::Return]);
    code.set_lexical(true);
    code.set_ops(ops);
    code.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(
        supplied.len().max(1),
    ));
    code.seal_hand_assembled_ops();
    code
}

fn primitive_call(ctx: &mut Context, route: PrimitiveRoute, supplied: &[Value]) -> EvalResult {
    let stack = ctx.bc_buf.len();
    let bindings = ctx.specpdl.len();
    let result = {
        let mut vm = Vm::from_context(ctx);
        match route {
            PrimitiveRoute::ByName => vm.dispatch_vm_builtin(NAME, supplied.to_vec()),
            PrimitiveRoute::ById => vm.dispatch_vm_builtin_id(intern(NAME), supplied.to_vec()),
            PrimitiveRoute::JitFacade => {
                vm.callbuiltinsym_for_jit(intern(NAME), supplied.to_vec().into())
            }
            PrimitiveRoute::CallBuiltin | PrimitiveRoute::CallBuiltinSym => {
                #[cfg(feature = "jit")]
                vm.force_interpreter_only_for_test();
                vm.execute(&primitive_code(route, supplied), vec![])
            }
        }
    };
    assert_eq!(
        ctx.bc_buf.len(),
        stack,
        "{route:?}: retire argument staging"
    );
    assert_eq!(
        ctx.specpdl.len(),
        bindings,
        "{route:?}: retire native frames"
    );
    result
}

#[test]
fn fixed_width_vm_special_finite_entry_receives_physical_slots() {
    for route in ROUTES {
        let mut ctx = new_context(1, Some(3));
        let result = primitive_call(&mut ctx, route, &[Value::fixnum(7)])
            .expect("the registered finite native body must run");
        assert_eq!(result, Value::fixnum(14_080), "{route:?}: [7,NIL,NIL]");
        assert_eq!(HITS.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn fixed_width_vm_special_many_entry_preserves_supplied_prefix() {
    for route in ROUTES {
        let mut ctx = new_context(1, None);
        assert_eq!(
            primitive_call(&mut ctx, route, &[Value::fixnum(7)])
                .expect("the registered MANY body must run"),
            Value::fixnum(23),
            "{route:?}: [7]",
        );
        assert_eq!(
            primitive_call(&mut ctx, route, &[Value::fixnum(7), Value::NIL])
                .expect("MANY keeps explicit NIL"),
            Value::fixnum(624),
            "{route:?}: [7,NIL]",
        );
        assert_eq!(HITS.load(Ordering::Relaxed), 2);
    }
}

#[test]
fn fixed_width_vm_special_checks_original_arity_before_padding() {
    // Compiler primitive opcodes deliberately use their existing unchecked
    // protocol. Invalid supplied counts belong to these checked facades.
    for route in [
        PrimitiveRoute::ByName,
        PrimitiveRoute::ById,
        PrimitiveRoute::JitFacade,
    ] {
        let mut ctx = new_context(2, Some(3));
        for supplied in [vec![Value::fixnum(7)], vec![Value::fixnum(7); 4]] {
            let original = supplied.len();
            match primitive_call(&mut ctx, route, &supplied).kinded() {
                Err(FlowKind::Signal(signal)) => {
                    assert_eq!(signal.symbol_name(), "wrong-number-of-arguments");
                    assert_eq!(signal.data.len(), 2);
                    assert_eq!(signal.data[0].as_subr_id(), Some(intern(NAME)));
                    assert_eq!(signal.data[1], Value::fixnum(original as i64));
                }
                result => panic!("{route:?}: original count {original}: {result:?}"),
            }
            assert_eq!(
                HITS.load(Ordering::Relaxed),
                0,
                "invalid calls must not reach native code"
            );
        }
    }
}

fn collect_heap_after_gc(ctx: &mut Context, args: &[Value]) -> EvalResult {
    assert_native_frame(ctx);
    assert_eq!(args.len(), 3);
    assert!(args[1].is_nil() && args[2].is_nil());
    let payload = args[0];
    assert!(payload.is_cons());
    // Allocate while the old Vec still lives, so relocation is guaranteed.
    let mut relocated = Vec::with_capacity(ctx.bc_buf.capacity() + 1);
    relocated.extend_from_slice(&ctx.bc_buf);
    let old = std::mem::replace(&mut ctx.bc_buf, relocated);
    assert_ne!(old.as_ptr(), ctx.bc_buf.as_ptr());
    drop(old);
    ctx.gc_collect_exact_flow()?;
    assert!(ctx.tagged_heap.owns_heap_value_for_test(payload));
    assert_eq!(payload.cons_car(), Value::fixnum(71));
    HITS.fetch_add(1, Ordering::Relaxed);
    Ok(Value::fixnum(371))
}

#[test]
fn fixed_width_vm_special_facades_root_heap_arguments_during_exact_gc() {
    for route in [PrimitiveRoute::ByName, PrimitiveRoute::ById] {
        let mut ctx = new_context(1, Some(3));
        ctx.register_subr(SubrSpec::fixed3(
            NAME,
            |ctx, a0, a1, a2| collect_heap_after_gc(ctx, &[a0, a1, a2]),
            FixedMin3::One,
        ));
        // No quoted constant, global variable or explicit root owns this cons.
        // Only the primitive call's staged supplied span must retain it.
        let payload = Value::cons(Value::fixnum(71), Value::NIL);
        let before = ctx.gc_count;
        let result = primitive_call(&mut ctx, route, &[payload])
            .expect("supplied heap values remain rooted through the native call");
        assert_eq!(result, Value::fixnum(371));
        assert!(ctx.gc_count > before);
        assert_eq!(HITS.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn fixed_width_vm_special_bcall_keeps_original_visible_operands() {
    let mut ctx = new_context(1, Some(3));
    EXPECT_BCALL.store(true, Ordering::Relaxed);
    let mut code = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let callee = code.add_constant(Value::symbol(NAME));
    let argument = code.add_constant(Value::fixnum(7));
    code.set_ops(vec![
        Op::Constant(callee),
        Op::Constant(argument),
        Op::Call(1),
        Op::Return,
    ]);
    code.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    code.seal_hand_assembled_ops();
    let stack = ctx.bc_buf.len();
    let bindings = ctx.specpdl.len();
    let result = {
        let mut vm = Vm::from_context(&mut ctx);
        #[cfg(feature = "jit")]
        vm.force_interpreter_only_for_test();
        vm.execute(&code, vec![])
            .expect("Bcall on the registered native entry")
    };
    assert_eq!(result, Value::fixnum(14_080));
    assert_eq!(HITS.load(Ordering::Relaxed), 1);
    assert_eq!(ctx.bc_buf.len(), stack);
    assert_eq!(ctx.specpdl.len(), bindings);
}

#[test]
fn fixed_width_vm_internal_operations_keep_exact_operands() {
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let variable = Value::symbol("fixed-width-vm-internal-variable");
    {
        let mut vm = Vm::from_context(&mut ctx);
        assert_eq!(
            vm.dispatch_vm_builtin("%%defvar", vec![]).unwrap(),
            Value::NIL
        );
        assert_eq!(
            vm.dispatch_vm_builtin_id(intern("%%defconst"), vec![Value::fixnum(7)])
                .unwrap(),
            Value::NIL,
        );
        assert_eq!(
            vm.dispatch_vm_builtin("%%defvar", vec![Value::fixnum(42), variable])
                .unwrap(),
            variable,
        );
    }
    assert_eq!(
        ctx.eval_str("fixed-width-vm-internal-variable").unwrap(),
        Value::fixnum(42)
    );
    {
        let mut vm = Vm::from_context(&mut ctx);
        assert_eq!(
            vm.dispatch_vm_builtin_id(intern("%%defconst"), vec![Value::fixnum(71), variable])
                .unwrap(),
            variable,
        );
        match vm
            .dispatch_vm_builtin("%%unimplemented-elc-bytecode", vec![])
            .kinded()
        {
            Err(FlowKind::Signal(signal)) => {
                assert_eq!(signal.symbol_name(), "error");
                assert_eq!(
                    signal.data[0]
                        .as_lisp_string()
                        .and_then(|value| value.as_utf8_str()),
                    Some("Compiled .elc bytecode execution is not implemented yet"),
                );
            }
            other => panic!("the internal unsupported opcode keeps its error: {other:?}"),
        }
    }
    assert_eq!(
        ctx.eval_str("fixed-width-vm-internal-variable").unwrap(),
        Value::fixnum(71)
    );
}

fn root_balance(ctx: &Context) -> (usize, usize, usize, usize, Option<usize>) {
    (
        ctx.specpdl.len(),
        ctx.bc_buf.len(),
        ctx.eval_temp_roots_for_test().len(),
        ctx.vm_root_frames_len_for_test(),
        ctx.vm_root_frames_last_roots_len_for_test(),
    )
}

fn expect_invalid_obarray(result: EvalResult) {
    match result.kinded() {
        Err(FlowKind::Signal(signal)) => {
            assert_eq!(signal.symbol_name(), "wrong-type-argument");
            assert_eq!(
                signal.data,
                vec![Value::symbol("obarrayp"), Value::fixnum(7)]
            );
        }
        other => panic!("the invalid obarray must signal before any callback: {other:?}"),
    }
}

#[test]
fn fixed_width_vm_special_untraced_mapatoms_validation_restores_roots() {
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let entry = crate::emacs_core::eval::lookup_global_subr_entry(intern("mapatoms"))
        .expect("the canonical evaluator native entry");
    let before = root_balance(&ctx);
    let start = ctx.bc_buf.len();
    ctx.bc_buf
        .extend([Value::symbol("ignore"), Value::fixnum(7)]);
    // This is the ordinary frameless native seam that the approved migration
    // selects. A traced funcall would hide a leaked root suffix at its pop.
    let result = unsafe {
        // SAFETY: this fixture owns the initialized two-value operand span.
        Vm::dispatch_builtin_subr_from_stack_args_unchecked(
            &mut ctx,
            entry.function.expect("mapatoms native body"),
            entry.max_args,
            start,
            2,
        )
    };
    ctx.bc_buf.truncate(start);
    expect_invalid_obarray(result);
    assert_eq!(
        root_balance(&ctx),
        before,
        "native validation must restore its own root scope"
    );
}

#[test]
fn fixed_width_vm_special_mapatoms_facade_error_preserves_root_balance() {
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    for route in [
        PrimitiveRoute::ByName,
        PrimitiveRoute::ById,
        PrimitiveRoute::JitFacade,
    ] {
        let before = root_balance(&ctx);
        let result = {
            let mut vm = Vm::from_context(&mut ctx);
            let args = vec![Value::symbol("ignore"), Value::fixnum(7)];
            match route {
                PrimitiveRoute::ByName => vm.dispatch_vm_builtin("mapatoms", args),
                PrimitiveRoute::ById => vm.dispatch_vm_builtin_id(intern("mapatoms"), args),
                PrimitiveRoute::JitFacade => {
                    vm.callbuiltinsym_for_jit(intern("mapatoms"), args.into())
                }
                PrimitiveRoute::CallBuiltin | PrimitiveRoute::CallBuiltinSym => unreachable!(),
            }
        };
        expect_invalid_obarray(result);
        assert_eq!(
            root_balance(&ctx),
            before,
            "{route:?}: error cleanup must remain balanced"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn fixed_width_vm_special_generic_native_opcode_uses_registered_entry() {
    use crate::emacs_core::jit::compile::{
        NativeRun, ProfitGateTestPolicy, cbsym_spec_count_for_test, compile_bytecode_function_with,
        replace_profit_gate_for_test, take_pending_flow,
    };
    for maximum in [Some(3), None] {
        let mut ctx = new_context(1, maximum);
        // Op::CallBuiltin always lowers to the NamedBuiltin variant0 shim;
        // this does not depend on the CBSym fast-path name classification.
        let code = primitive_code(PrimitiveRoute::CallBuiltin, &[Value::fixnum(7)]);
        let old_policy = replace_profit_gate_for_test(ProfitGateTestPolicy::Bypass);
        let compiled = compile_bytecode_function_with(&code, None);
        replace_profit_gate_for_test(old_policy);
        let compiled = compiled.expect("the generic named primitive fixture compiles");
        assert!(compiled.spec_slots.is_empty());
        let cbsym_before = cbsym_spec_count_for_test();
        let stack = ctx.bc_buf.len();
        let bindings = ctx.specpdl.len();
        // SAFETY: the live Context and nullary compiled fixture outlive this call.
        let outcome = unsafe { compiled.call(&mut ctx as *mut Context as *mut u8, &[]) };
        let result = match outcome {
            // SAFETY: a successful compiled call returns a real tagged Value.
            NativeRun::Ok(bits) => unsafe { Value::from_bits(bits) },
            NativeRun::Signal => panic!("native primitive signal: {:?}", take_pending_flow()),
            other => panic!("generic primitive native route: {other:?}"),
        };
        assert_eq!(
            result,
            Value::fixnum(if maximum.is_some() { 14_080 } else { 23 })
        );
        assert_eq!(HITS.load(Ordering::Relaxed), 1);
        assert_eq!(cbsym_spec_count_for_test(), cbsym_before);
        assert_eq!(ctx.bc_buf.len(), stack);
        assert_eq!(ctx.specpdl.len(), bindings);
    }
}
