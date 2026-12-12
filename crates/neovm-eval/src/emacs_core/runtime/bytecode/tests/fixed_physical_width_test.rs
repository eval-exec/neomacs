//! Fixed native entries receive their declared physical slots; MANY stays exact.
//! GNU 31.1 eval.c:3254-3311 and bytecode.c:792-822 retain original frame counts.
use super::*;
use crate::emacs_core::eval::Context;
use crate::emacs_core::subr::{SubrArity, SubrSpec};

fn collect_vec(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    Ok(Value::list(args))
}

fn collect_slice(_ctx: &mut Context, args: &[Value]) -> EvalResult {
    Ok(Value::list(args.to_vec()))
}

fn collect_without_context(args: Vec<Value>) -> EvalResult {
    Ok(Value::list(args))
}

fn call_staged(ctx: &mut Context, spec: SubrSpec, supplied: &[Value]) -> Value {
    let name = spec.name();
    ctx.register_subr(spec);
    let value = ctx.obarray.symbol_function_id(intern(name)).unwrap();
    let callee = ResolvedBuiltinCallee::from_subr_value(value).unwrap();
    let start = ctx.bc_buf.len();
    ctx.bc_buf.extend_from_slice(supplied);
    // SAFETY: this call owns the initialized staged argument span.
    let result = unsafe {
        Vm::call_resolved_builtin_from_stack_args(ctx, value, start, supplied.len(), callee)
    };
    ctx.bc_buf.truncate(start);
    result.unwrap()
}

#[test]
fn fixed_physical_width_legacy_entries_receive_all_slots() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    for function in [
        SubrFn::Many(collect_vec),
        SubrFn::ManySlice(collect_slice),
        SubrFn::ManyNoContext(collect_without_context),
    ] {
        for width in 0..=8 {
            let spec = SubrSpec::native(
                "physical-width-fixed-probe",
                function,
                SubrArity::new(0, Some(width)),
            );
            for supplied in [vec![], vec![Value::fixnum(71)]] {
                if supplied.len() > width as usize {
                    continue;
                }
                let actual = call_staged(&mut ctx, spec, &supplied);
                let mut expected = supplied;
                expected.resize(width as usize, Value::NIL);
                assert_eq!(
                    crate::emacs_core::print::print_value(&actual).into_lisp_text(),
                    crate::emacs_core::print::print_value(&Value::list(expected)).into_lisp_text(),
                    "fixed physical width {width} must be independent of omission",
                );
            }
        }
    }
}

#[test]
fn fixed_physical_width_many_entries_keep_exact_supplied_values() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    for function in [
        SubrFn::Many(collect_vec),
        SubrFn::ManySlice(collect_slice),
        SubrFn::ManyNoContext(collect_without_context),
    ] {
        let spec = SubrSpec::native(
            "physical-width-many-probe",
            function,
            SubrArity::new(0, None),
        );
        for supplied in [
            vec![],
            vec![Value::fixnum(71)],
            vec![Value::fixnum(71), Value::NIL],
        ] {
            let actual = call_staged(&mut ctx, spec, &supplied);
            assert_eq!(
                crate::emacs_core::print::print_value(&actual).into_lisp_text(),
                crate::emacs_core::print::print_value(&Value::list(supplied)).into_lisp_text(),
            );
        }
    }
}

#[test]
fn fixed_physical_width_uses_resolved_entry_after_function_cell_replacement() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    ctx.register_subr(SubrSpec::native(
        "physical-width-frozen-probe",
        SubrFn::Many(collect_vec),
        SubrArity::new(0, Some(3)),
    ));
    ctx.register_subr(SubrSpec::native(
        "physical-width-replacement-probe",
        SubrFn::Many(collect_vec),
        SubrArity::new(0, Some(1)),
    ));
    let symbol = intern("physical-width-frozen-probe");
    let frozen = ctx.obarray.symbol_function_id(symbol).unwrap();
    let callee = ResolvedBuiltinCallee::from_subr_value(frozen).unwrap();
    let replacement = ctx
        .obarray
        .symbol_function_id(intern("physical-width-replacement-probe"))
        .unwrap();
    ctx.obarray.set_symbol_function_id(symbol, replacement);
    let start = ctx.bc_buf.len();
    ctx.bc_buf.push(Value::fixnum(71));
    // SAFETY: this call owns one initialized staged argument.
    let result = unsafe {
        Vm::call_resolved_builtin_from_stack_args(
            &mut ctx,
            Value::from_sym_id(symbol),
            start,
            1,
            callee,
        )
    }
    .unwrap();
    ctx.bc_buf.truncate(start);
    assert_eq!(
        crate::emacs_core::print::print_value(&result).into_lisp_text(),
        "(71 nil nil)"
    );
}

#[test]
fn fixed_physical_width_finite_slice_does_not_take_many_arithmetic_shortcut() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    // The legacy constructor still accepts a finite slice entry. Its name
    // cannot authorize the genuine-MANY integer shortcut past that contract.
    let result = call_staged(
        &mut ctx,
        SubrSpec::native(
            "+",
            SubrFn::ManySlice(collect_slice),
            SubrArity::new(1, Some(3)),
        ),
        &[Value::fixnum(71)],
    );
    assert_eq!(
        crate::emacs_core::print::print_value(&result).into_lisp_text(),
        "(71 nil nil)"
    );
}

fn collect_slice_after_reentry(ctx: &mut Context, args: &[Value]) -> EvalResult {
    let payload = args[0];
    // Force the operand Vec to move, then run Lisp and an exact collection.
    // The adapter's local slice must not rely on a pointer into that Vec.
    let old_stack = std::mem::take(&mut ctx.bc_buf);
    let new_stack = old_stack.clone();
    assert_ne!(new_stack.as_ptr(), old_stack.as_ptr());
    ctx.bc_buf = new_stack;
    drop(old_stack);
    ctx.eval_str("(list 'nested-native-call)")
        .expect("nested Lisp evaluation");
    ctx.gc_collect_exact();
    assert!(ctx.tagged_heap.owns_heap_value_for_test(payload));
    Ok(Value::list(args.to_vec()))
}

#[test]
fn fixed_physical_width_slice_survives_reentry_stack_growth_and_exact_gc() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let before = ctx.gc_count;
    let payload = Value::cons(Value::fixnum(71), Value::NIL);
    let result = call_staged(
        &mut ctx,
        SubrSpec::native(
            "physical-width-reentry-probe",
            SubrFn::ManySlice(collect_slice_after_reentry),
            SubrArity::new(1, Some(3)),
        ),
        &[payload],
    );
    assert!(ctx.gc_count > before);
    assert_eq!(
        crate::emacs_core::print::print_value(&result).into_lisp_text(),
        "((71) nil nil)"
    );
}

#[cfg(feature = "jit")]
fn collect_with_original_frame(
    ctx: &mut Context,
    first: Value,
    second: Value,
    third: Value,
) -> EvalResult {
    let (function, visible, _debug, unevalled) = ctx
        .specpdl
        .iter()
        .rev()
        .find_map(|entry| ctx.backtrace_entry_values(entry))
        .expect("the armed subr call records its frame");
    assert_eq!(function.as_bare_symbol_id(), Some(intern("intern-soft")));
    assert!(!unevalled);
    assert_eq!(visible.as_slice(), &[Value::fixnum(71)]);
    Ok(Value::list(vec![first, second, third]))
}

#[cfg(feature = "jit")]
#[test]
fn fixed_physical_width_armed_typed_spec_keeps_original_frame_count() {
    use crate::emacs_core::jit::compile::{
        NativeRun, ProfitGateTestPolicy, SpecSlotKind, compile_bytecode_function_with,
        replace_profit_gate_for_test, subr_spec_fast_count_for_test,
        subr_spec_generic_count_for_test,
    };
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    // Ordinary Op::Call speculation now accepts typed fixed entries. Legacy
    // count-bearing overrides stay generic; the tests above retain their
    // padding coverage. This armed site must receive three physical values
    // while its frame exposes only the single original operand.
    ctx.register_subr(SubrSpec::fixed3(
        "intern-soft",
        collect_with_original_frame,
        crate::emacs_core::subr::FixedMin3::One,
    ));
    let mut code = ByteCodeFunction::new(LambdaParams::simple(vec![intern("physical-width-arg")]));
    code.set_lexical(true);
    code.set_ops(vec![
        Op::Constant(0),
        Op::StackRef(1),
        Op::Call(1),
        Op::Return,
    ]);
    code.set_constants(vec![Value::symbol("intern-soft")].into());
    code.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    code.seal_hand_assembled_ops();
    let old_policy = replace_profit_gate_for_test(ProfitGateTestPolicy::Bypass);
    let compilation = compile_bytecode_function_with(&code, Some(&ctx.obarray));
    replace_profit_gate_for_test(old_policy);
    let leaf = compilation.expect("the armed typed fixed site compiles");
    assert_eq!(leaf.spec_slots.len(), 1, "one armed Op::Call site");
    assert_eq!(leaf.spec_slot_kinds.as_ref(), &[SpecSlotKind::Subr]);
    let fast_before = subr_spec_fast_count_for_test();
    let generic_before = subr_spec_generic_count_for_test();
    // SAFETY: the live Context and one tagged argument outlive this leaf call.
    let result = unsafe { leaf.call(&mut ctx as *mut Context as *mut u8, &[Value::fixnum(71)]) };
    let NativeRun::Ok(bits) = result else {
        panic!("the armed site must return natively: {result:?}");
    };
    // SAFETY: NativeRun::Ok contains real tagged Value bits.
    let value = unsafe { Value::from_bits(bits) };
    assert!(
        subr_spec_fast_count_for_test() > fast_before,
        "the armed shim must actually execute"
    );
    assert_eq!(
        subr_spec_generic_count_for_test(),
        generic_before,
        "the test must not bounce to generic"
    );
    assert_eq!(
        crate::emacs_core::print::print_value(&value).into_lisp_text(),
        "(71 nil nil)"
    );
}
