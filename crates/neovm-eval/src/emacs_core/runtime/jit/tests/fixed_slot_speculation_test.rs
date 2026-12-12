//! Newly fixed native entries must execute through the Op::Call SubrGeneral
//! shim, preserving callbacks, residual roots and signals. GNU31.1 contracts:
//! bytecode.c:795-831, eval.c:3254-3312, lread.c:5150-5169.

use super::*;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::{ByteCodeFunctionExt, Vm};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::subr_abi::SubrFn;
use crate::emacs_core::jit::{cache, test_support};
use neovm_value::error::{EvalResult, FlowKind, FlowResultExt};
use neovm_value::intern::intern;
use neovm_value::value::{LambdaParams, list_to_vec};

struct Policy {
    profit: ProfitGateTestPolicy,
    slow: Option<bool>,
}

impl Policy {
    fn native() -> Self {
        Self {
            profit: replace_profit_gate_for_test(ProfitGateTestPolicy::Bypass),
            slow: FORCE_SLOW_SPEC_TEST_OVERRIDE.with(|slot| slot.replace(Some(false))),
        }
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        replace_profit_gate_for_test(self.profit);
        force_slow_spec_for_test(self.slow);
    }
}

fn code(nargs: usize, ops: Vec<Op>, constants: Vec<Value>) -> ByteCodeFunction {
    let mut f = ByteCodeFunction::new(LambdaParams::simple(
        (0..nargs)
            .map(|i| intern(&format!("fixed-slot-spec-arg-{i}")))
            .collect(),
    ));
    f.set_lexical(true);
    f.set_ops(ops);
    f.set_constants(constants.into());
    f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(16));
    f.seal_hand_assembled_ops();
    f
}

fn compile_target(ctx: &Context, f: &ByteCodeFunction, name: &str, width: usize) -> CompiledLeaf {
    let id = intern(name);
    let binding = ctx.obarray.symbol_function_id(id).expect("native binding");
    let (_, entry) = subr_entry_from_value(binding).expect("native descriptor");
    assert!(matches!(
        entry.function,
        Some(SubrFn::A0(_) | SubrFn::A2(_))
    ));
    assert_eq!(entry.max_args, Some(width as u16));
    let sites = find_spec_sites(f.ops(), f.constants(), &[0], &ctx.obarray, false);
    assert_eq!(sites.len(), 1, "one target Op::Call, no CBSym substitute");
    let site = sites.values().next().unwrap();
    assert_eq!(site.sym, id.to_raw());
    assert_eq!(site.kind, SpecCalleeKind::SubrGeneral);
    let leaf = compile_bytecode_function_with(f, Some(&ctx.obarray)).expect("native caller");
    assert_eq!(leaf.spec_slots.len(), 1);
    assert_eq!(leaf.spec_slot_kinds.as_ref(), &[SpecSlotKind::Subr]);
    assert_eq!(leaf.spec_slots[0].cached_subr_entry(), 0);
    leaf
}

fn roots(ctx: &Context) -> (usize, usize, usize, usize, Option<usize>, usize) {
    (
        ctx.specpdl.len(),
        ctx.bc_buf.len(),
        ctx.eval_temp_roots_for_test().len(),
        ctx.vm_root_frames_len_for_test(),
        ctx.vm_root_frames_last_roots_len_for_test(),
        ctx.depth,
    )
}

fn run(
    ctx: &mut Context,
    f: &ByteCodeFunction,
    leaf: Option<&CompiledLeaf>,
    args: &[Value],
    width: usize,
) -> EvalResult {
    let before = roots(ctx);
    let result = if let Some(leaf) = leaf {
        let fast = subr_spec_fast_count_for_test();
        // SAFETY: this owner-thread Context, live leaf and initialized tagged
        // arguments outlive the synchronous native invocation.
        let result = unsafe { leaf.call(ctx as *mut Context as *mut u8, args) };
        assert!(
            subr_spec_fast_count_for_test() > fast,
            "armed native shim executed"
        );
        let cached = leaf.spec_slots[0].cached_subr_entry();
        assert_ne!(cached, 0, "this target slot screened its native entry");
        assert_eq!(SpecSlot::decode_screened_subr_entry(cached).1, width);
        match result {
            // SAFETY: successful native output contains tagged Value bits.
            NativeRun::Ok(bits) => Ok(unsafe { Value::from_bits(bits) }),
            NativeRun::Signal => Err(take_pending_flow().expect("native signal")),
            other => panic!("the witnessed caller must execute natively: {other:?}"),
        }
    } else {
        let mut vm = Vm::from_context(ctx);
        vm.force_interpreter_only_for_test();
        vm.execute(f, args.to_vec())
    };
    assert_eq!(roots(ctx), before, "restore roots, native frames and depth");
    result
}

#[test]
fn fixed_slot_spec_mapatoms_compiled_callback_sees_original_frame() {
    let _policy = Policy::native();
    for native in [false, true] {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        // The unit harness has native frame inspection but no subr.el load.
        // This is GNU subr.el:6838's wrapper, with its list construction
        // expanded instead of using the bootstrap's backquote macro.
        ctx.eval_str(
            "(progn
          (setq fixed-slot-spec-seen nil)
          (defalias 'backtrace-frame
            (lambda (nframes &optional base)
              (backtrace-frame--internal
                (lambda (evald func args _flags) (cons evald (cons func args)))
                nframes (or base 'backtrace-frame)))))",
        )
        .unwrap();
        let callback = Value::make_bytecode(code(
            1,
            vec![
                Op::Constant(0),
                Op::Constant(1),
                Op::Call(1),
                Op::VarSet(2),
                Op::Nil,
                Op::Return,
            ],
            vec![
                Value::symbol("backtrace-frame"),
                Value::fixnum(2),
                Value::symbol("fixed-slot-spec-seen"),
            ],
        ));
        let callback_id = intern("fixed-slot-spec-callback");
        ctx.obarray.set_symbol_function_id(callback_id, callback);
        if native {
            let body = callback.get_bytecode_data().unwrap();
            // Preparing a cache entry does not heat the normal callback
            // dispatcher. Admit this fixture before observing its execution.
            body.jit_runtime().set_hot_for_test();
            test_support::prepare_entry(&mut ctx, body);
            assert!(
                cache::compiled_leaf_ptr_for_test(body.jit_runtime().compiled_id_or_assign())
                    .is_some()
            );
        }
        let ob = ctx
            .eval_str(
                "(progn
          (setq fixed-slot-spec-ob (make-vector 7 0))
          (intern \"only\" fixed-slot-spec-ob)
          fixed-slot-spec-ob)",
            )
            .unwrap();
        let obarray_id = intern("obarray");
        let old_obarray = ctx.eval_symbol_by_id(obarray_id).unwrap();
        let before_binding = roots(&ctx);
        let binding_floor = ctx.specpdl.len();
        ctx.specbind_resolved(obarray_id, ob)
            .expect("bind singleton default obarray");
        assert_eq!(ctx.eval_symbol_by_id(obarray_id).unwrap(), ob);
        for supplied in [1, 2] {
            // Keep two caller parameters in both controls. The omitted case
            // leaves OB on the caller stack but supplies only CB to mapatoms;
            // the native A2 entry receives NIL in its second physical slot.
            let mut ops = vec![Op::Constant(0), Op::StackRef(2)];
            if supplied == 2 {
                ops.push(Op::StackRef(2));
            }
            ops.extend([Op::Call(supplied), Op::Return]);
            let f = code(2, ops, vec![Value::symbol("mapatoms")]);
            let leaf = native.then(|| compile_target(&ctx, &f, "mapatoms", 2));
            for _ in 0..2 {
                let callback_runs = cache::native_run_counters();
                let callback_heat = callback
                    .get_bytecode_data()
                    .unwrap()
                    .jit_runtime()
                    .peek_heat();
                assert!(
                    run(
                        &mut ctx,
                        &f,
                        leaf.as_ref(),
                        &[Value::from_sym_id(callback_id), ob],
                        2
                    )
                    .unwrap()
                    .is_nil()
                );
                if native {
                    let after = cache::native_run_counters();
                    assert!(
                        after.0 > callback_runs.0,
                        "callback enters its prepared native code: outcomes {callback_runs:?} -> {after:?}, heat {callback_heat} -> {}",
                        callback
                            .get_bytecode_data()
                            .unwrap()
                            .jit_runtime()
                            .peek_heat(),
                    );
                }
                let frame = ctx
                    .eval_symbol_by_id(intern("fixed-slot-spec-seen"))
                    .unwrap();
                let values = list_to_vec(&frame).expect("evaluated mapatoms frame");
                let mut expected = vec![
                    Value::T,
                    Value::symbol("mapatoms"),
                    Value::from_sym_id(callback_id),
                ];
                if supplied == 2 {
                    expected.push(ob);
                }
                assert_eq!(values, expected, "retain {supplied} original operands");
            }
        }
        ctx.unbind_to_result(binding_floor)
            .expect("restore default obarray binding");
        assert_eq!(roots(&ctx), before_binding);
        assert_eq!(ctx.eval_symbol_by_id(obarray_id).unwrap(), old_obarray);
    }
}

#[test]
fn fixed_slot_spec_gc_keeps_only_residual_stack_payload() {
    let _policy = Policy::native();
    for native in [false, true] {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        // The cons is allocated inside this invocation. No constant, Rust
        // argument, global or explicit root retains it across the native GC.
        let f = code(
            0,
            vec![
                Op::Constant(0),
                Op::Constant(1),
                Op::Cons,
                Op::Constant(2),
                Op::Call(0),
                Op::Pop,
                Op::Return,
            ],
            vec![
                Value::fixnum(71),
                Value::fixnum(72),
                Value::symbol("garbage-collect"),
            ],
        );
        let leaf = native.then(|| compile_target(&ctx, &f, "garbage-collect", 0));
        for _ in 0..2 {
            let before = ctx.gc_count;
            let payload = run(&mut ctx, &f, leaf.as_ref(), &[], 0).unwrap();
            assert!(ctx.gc_count > before, "the native target performs exact GC");
            assert!(ctx.tagged_heap.owns_heap_value_for_test(payload));
            assert_eq!(payload.cons_car(), Value::fixnum(71));
            assert_eq!(payload.cons_cdr(), Value::fixnum(72));
        }
    }
}

#[test]
fn fixed_slot_spec_signal_preserves_heap_data_through_collecting_hook() {
    let _policy = Policy::native();
    for native in [false, true] {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        ctx.eval_str(
            "(progn
          (setq fixed-slot-spec-hook-seen nil fixed-slot-spec-hook-frame nil)
          (setq signal-hook-function
            (lambda (kind data)
              (garbage-collect)
              (setq fixed-slot-spec-hook-seen (list kind data))
              (mapbacktrace
                (lambda (evald func args _flags)
                  (if (eq func 'signal)
                      (setq fixed-slot-spec-hook-frame (cons evald (cons func args)))))))))",
        )
        .unwrap();
        // (signal 'error (list (cons 71 72))): the native entry receives
        // freshly allocated heap data, not an error manufactured by Rust.
        let f = code(
            0,
            vec![
                Op::Constant(0),
                Op::Constant(1),
                Op::Constant(2),
                Op::Constant(3),
                Op::Cons,
                Op::List(1),
                Op::Call(2),
                Op::Return,
            ],
            vec![
                Value::symbol("signal"),
                Value::symbol("error"),
                Value::fixnum(71),
                Value::fixnum(72),
            ],
        );
        let leaf = native.then(|| compile_target(&ctx, &f, "signal", 2));
        for _ in 0..2 {
            let before = ctx.gc_count;
            let result = run(&mut ctx, &f, leaf.as_ref(), &[], 2);
            let Err(FlowKind::Signal(signal)) = result.kinded() else {
                panic!("the native signal must retain its condition");
            };
            assert_eq!(signal.symbol_name(), "error");
            assert_eq!(signal.data.len(), 1);
            assert!(ctx.tagged_heap.owns_heap_value_for_test(signal.data[0]));
            assert_eq!(signal.data[0].cons_car(), Value::fixnum(71));
            assert_eq!(signal.data[0].cons_cdr(), Value::fixnum(72));
            assert!(ctx.gc_count > before, "signal hook performs exact GC");
            let seen = ctx
                .eval_symbol_by_id(intern("fixed-slot-spec-hook-seen"))
                .unwrap();
            assert_eq!(
                crate::emacs_core::print::print_value(&seen).into_lisp_text(),
                "(error ((71 . 72)))"
            );
            let frame = ctx
                .eval_symbol_by_id(intern("fixed-slot-spec-hook-frame"))
                .unwrap();
            let values = list_to_vec(&frame).expect("signal frame remains live during the hook");
            assert_eq!(values.len(), 4, "two original signal operands");
            assert_eq!(
                &values[..3],
                &[Value::T, Value::symbol("signal"), Value::symbol("error")]
            );
            assert_eq!(
                crate::emacs_core::print::print_value(&values[3]).into_lisp_text(),
                "((71 . 72))"
            );
        }
        ctx.eval_str("(setq signal-hook-function nil)").unwrap();
    }
}
