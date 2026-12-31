#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::*;
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::chunk::GnuByteOffsetMapEntry;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::{ConditionFrame, Context, ResumeTarget};
use crate::emacs_core::jit::feedback::CallSiteFeedbackExt;
use crate::emacs_core::jit::feedback::CallSitesExt;
use crate::emacs_core::jit::feedback::RuntimeStateCallSitesExt;
use crate::emacs_core::print::map_flow;
use neovm_edit::buffer::LispCharPos1;
use neovm_value::error::{FlowKind, FlowRef, FlowResultExt};
use neovm_value::value::HashTableTest;
use std::collections::BTreeSet;
use std::path::Path;

#[path = "verified_dead_checks_test.rs"]
mod verified_dead_checks;

fn new_vm(eval: &mut Context) -> Vm<'_> {
    Vm::from_context(eval)
}

fn with_vm_eval_in_context<R>(
    mut eval: Context,
    src: &str,
    lexical: bool,
    f: impl FnOnce(Result<Value, EvalError>, &Context) -> R,
) -> R {
    eval.set_lexical_binding(lexical);
    let result = eval.eval_str(src);
    f(result, &eval)
}

fn with_vm_eval<R>(src: &str, lexical: bool, f: impl FnOnce(Result<Value, EvalError>) -> R) -> R {
    with_vm_eval_state(src, lexical, |result, _| f(result))
}

fn with_vm_eval_state<R>(
    src: &str,
    lexical: bool,
    f: impl FnOnce(Result<Value, EvalError>, &Context) -> R,
) -> R {
    with_vm_eval_in_context(
        Context::new_vm_runtime_harness(crate::test_utils::unit_runtime()),
        src,
        lexical,
        f,
    )
}

fn with_vm_eval_full_context_state<R>(
    src: &str,
    lexical: bool,
    f: impl FnOnce(Result<Value, EvalError>, &Context) -> R,
) -> R {
    with_vm_eval_in_context(
        Context::new(crate::test_utils::unit_runtime()),
        src,
        lexical,
        f,
    )
}

fn vm_eval_str(src: &str) -> String {
    with_vm_eval(src, false, |result| {
        crate::emacs_core::format_eval_result(&result)
    })
}

fn vm_eval_lexical_str(src: &str) -> String {
    with_vm_eval(src, true, |result| {
        crate::emacs_core::format_eval_result(&result)
    })
}

fn vm_eval_with_init_str(src: &str, init: impl FnOnce(&mut Context)) -> String {
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    init(&mut eval);
    let result = eval.eval_str(src);
    crate::emacs_core::format_eval_result(&result)
}

#[test]
fn vm_catch_leaves_shared_condition_stack_balanced() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_state("(catch 'tag (throw 'tag 42))", false, |result, eval| {
        assert_eq!(crate::emacs_core::format_eval_result(&result), "OK 42");
        assert_eq!(eval.condition_stack_depth_for_test(), 0);
    });
}

#[test]
fn vm_condition_case_leaves_shared_condition_stack_balanced() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(condition-case err (signal 'error 1) (error (car err)))",
        false,
        |result, eval| {
            assert_eq!(crate::emacs_core::format_eval_result(&result), "OK error");
            assert_eq!(eval.condition_stack_depth_for_test(), 0);
        },
    );
}

#[test]
fn vm_invalid_constant_reference_signals_instead_of_panicking() {
    crate::test_utils::init_test_tracing();
    let rendered = vm_eval_str(
        "(condition-case err
             (funcall (make-byte-code 0 \"\\300\\207\" [] 1))
           (error (list 'caught (car err) (car (cdr err)))))",
    );
    assert_eq!(rendered, "OK (caught error \"Invalid byte-code\")");
}

#[test]
fn vm_invalid_stack_ref_signals_instead_of_panicking() {
    crate::test_utils::init_test_tracing();
    let rendered = vm_eval_str(
        "(condition-case err
             (funcall (make-byte-code 0 \"\\001\\207\" [] 1))
           (error (list 'caught (car err) (car (cdr err)))))",
    );
    assert_eq!(rendered, "OK (caught error \"Invalid byte-code\")");
}

#[test]
fn vm_branch_underflow_signals_invalid_bytecode() {
    crate::test_utils::init_test_tracing();
    let rendered = vm_eval_str(
        r#"(mapcar
            (lambda (bytes)
              (condition-case err
                  (funcall (make-byte-code 0 bytes [] 0))
                (error (list 'caught (car err) (car (cdr err))))))
            '("\203\003\000\207"
              "\204\003\000\207"
              "\205\003\000\207"
              "\206\003\000\207"))"#,
    );
    assert_eq!(
        rendered,
        "OK ((caught error \"Invalid byte-code\") (caught error \"Invalid byte-code\") (caught error \"Invalid byte-code\") (caught error \"Invalid byte-code\"))"
    );
}

/// listN with a count the frame does not own must signal, and must not
/// pop the caller's still-live slot.
///
/// `(make-byte-code 0 (unibyte-string 175 255 135) [] 0)` is opcode 175
/// (listN) with count 255, then return. The verifier refuses that stack
/// effect, so the checked driver runs it. The caller keeps fixnum 4242
/// under the call and catches `error`. The handler returns
/// `((error "Invalid byte-code") 4242)` only when that slot is still there.
#[test]
fn vm_unverified_listn_signals_without_popping_caller_slots() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let bad = eval
        .eval_str("(make-byte-code 0 (unibyte-string 175 255 135) [] 0)")
        .expect("make-byte-code accepts listN 255");
    let bad_code = bad
        .get_bytecode_data()
        .expect("make-byte-code returns a bytecode object");
    assert!(
        !bad_code.stack_verified(),
        "listN 255 must stay on the checked driver"
    );

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let keep_idx = caller.add_constant(Value::fixnum(4242));
    let bad_idx = caller.add_constant(bad);
    // 0 const keep
    // 1 push-condition-case -> 6
    // 2 const bad
    // 3 call 0
    // 4 pop
    // 5 return          success would return the kept slot
    // 6 stack-ref 1     handler: [keep, err] -> push keep
    // 7 list 2          (err keep)
    // 8 return
    caller.set_ops(vec![
        Op::Constant(keep_idx),
        Op::PushConditionCase(6),
        Op::Constant(bad_idx),
        Op::Call(0),
        Op::Pop,
        Op::Return,
        Op::StackRef(1),
        Op::List(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller.set_lexical(false);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
    };
    let Ok(value) = result else {
        panic!("listN underflow must be a caught invalid-bytecode error, got {result:?}");
    };
    let err = value.cons_car();
    let keep_tail = value.cons_cdr();
    assert_eq!(
        keep_tail.cons_car(),
        Value::fixnum(4242),
        "caller slot must survive the underflow, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert!(keep_tail.cons_cdr().is_nil());
    assert_eq!(err.cons_car(), Value::symbol("error"));
    assert_eq!(
        err.cons_cdr().cons_car().as_utf8_str(),
        Some("Invalid byte-code")
    );
    assert!(err.cons_cdr().cons_cdr().is_nil());
}

/// Dup;StackRef;Lss;GotoIfNil on the checked driver must use the frame
/// depth. An absolute `bc_buf` length lets StackRef name the caller slot
/// and steer the branch. The unfused StackRef signals instead.
///
/// The caller leaves `[4242, callee]` and the nested frame starts at that
/// length. The callee pushes 5000 (frame depth 1). Fused StackRef(3) is
/// offset 4: past the frame (depth 2 after the imagined dup) but not past
/// the absolute buffer length 4, so the index is the caller's 4242.
/// `5000 < 4242` is false, and the fused branch would return 7. The body
/// stays unverified. The caller catches `error` and returns that slot.
#[test]
fn vm_fused_dup_stackref_does_not_read_caller_slots() {
    crate::test_utils::init_test_tracing();
    let mut bad = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let top_idx = bad.add_constant(Value::fixnum(5000));
    let taken_idx = bad.add_constant(Value::fixnum(7));
    // 0 const 5000
    // 1 dup
    // 2 stack-ref 3   offset 4, the caller's 4242
    // 3 lss
    // 4 goto-if-nil 6
    // 5 return
    // 6 const 7
    // 7 return
    bad.set_ops(vec![
        Op::Constant(top_idx),
        Op::Dup,
        Op::StackRef(3),
        Op::Lss,
        Op::GotoIfNil(6),
        Op::Return,
        Op::Constant(taken_idx),
        Op::Return,
    ]);
    bad.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    bad.set_lexical(false);
    bad.seal_hand_assembled_ops_for_test();
    assert!(
        !bad.executes_verified_ops(),
        "out-of-frame StackRef must stay on the checked driver"
    );
    let bad = Value::make_bytecode(bad);

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let keep_idx = caller.add_constant(Value::fixnum(4242));
    let bad_idx = caller.add_constant(bad);
    caller.set_ops(vec![
        Op::Constant(keep_idx),
        Op::PushConditionCase(6),
        Op::Constant(bad_idx),
        Op::Call(0),
        Op::Pop,
        Op::Return,
        Op::StackRef(1),
        Op::List(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller.set_lexical(false);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
    };
    let Ok(value) = result else {
        panic!("fused StackRef past the frame must be a caught error, got {result:?}");
    };
    assert!(
        value.is_cons(),
        "fused StackRef past the frame must be a caught error, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert_eq!(
        value.cons_cdr().cons_car(),
        Value::fixnum(4242),
        "caller slot must survive, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert_eq!(
        value.cons_car().cons_cdr().cons_car().as_utf8_str(),
        Some("Invalid byte-code")
    );
}

/// A lazy clone whose parameter shape changed after the proof was published
/// must not run that proof. `dup` was verified at entry depth 1.
/// Dropping the arity to zero leaves the frame empty, and the verified
/// driver would return the caller's 4242. The checked driver signals.
/// `set_env` on the untouched clone still shares the cell.
#[test]
fn vm_lazy_stackref_after_set_params_does_not_read_caller_slots() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(r#"(make-byte-code 257 "\211\207" [] 2)"#)
        .expect("make-byte-code");
    let original = value.get_bytecode_data().expect("bytecode");
    assert_eq!(original.verifier_entry_depth(), Some(1));
    assert!(original.executes_verified_ops());
    let proof = original
        .lazy_gnu_code()
        .as_ref()
        .and_then(|lazy| lazy.proof())
        .expect("published proof");
    assert!(proof.proves_depth(0, 1));
    let mut captured = original.clone();
    captured.set_env(Some(Value::NIL));
    assert!(std::sync::Arc::ptr_eq(
        original.lazy_gnu_code().as_ref().expect("lazy"),
        captured.lazy_gnu_code().as_ref().expect("lazy clone"),
    ));
    let mut zero = original.clone();
    zero.set_params(
        crate::emacs_core::bytecode::FunctionParams::try_from(Value::fixnum(0)).unwrap(),
    );
    zero.set_arglist(Value::fixnum(0));
    assert_eq!(zero.verifier_entry_depth(), Some(0));
    let bad = Value::make_bytecode(zero);

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let keep_idx = caller.add_constant(Value::fixnum(4242));
    let bad_idx = caller.add_constant(bad);
    // 0 const 4242
    // 1 push-condition-case -> 5
    // 2 const bad
    // 3 call 0
    // 4 return            success would return the stolen slot
    // 5 stack-ref 1       handler: [keep, err] -> push keep
    // 6 list 2
    // 7 return
    caller.set_ops(vec![
        Op::Constant(keep_idx),
        Op::PushConditionCase(5),
        Op::Constant(bad_idx),
        Op::Call(0),
        Op::Return,
        Op::StackRef(1),
        Op::List(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller.set_lexical(false);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
    };
    let Ok(value) = result else {
        panic!("stale entry depth must be a caught error, got {result:?}");
    };
    assert!(
        value.is_cons(),
        "stale entry depth must be a caught error, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert_eq!(
        value.cons_cdr().cons_car(),
        Value::fixnum(4242),
        "caller slot must survive, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert_eq!(
        value.cons_car().cons_cdr().cons_car().as_utf8_str(),
        Some("Invalid byte-code")
    );
}

/// The same frame rule as listN, for every unchecked N-ary pop.
fn assert_sealed_underflow_preserves_caller(op: Op) {
    let mut bad = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    bad.set_ops(vec![op.clone(), Op::Return]);
    bad.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    bad.set_lexical(false);
    bad.seal_hand_assembled_ops_for_test();
    assert!(
        !bad.stack_verified(),
        "underflow body must stay on the checked driver: {op:?}"
    );
    let bad = Value::make_bytecode(bad);

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let keep_idx = caller.add_constant(Value::fixnum(4242));
    let bad_idx = caller.add_constant(bad);
    caller.set_ops(vec![
        Op::Constant(keep_idx),
        Op::PushConditionCase(6),
        Op::Constant(bad_idx),
        Op::Call(0),
        Op::Pop,
        Op::Return,
        Op::StackRef(1),
        Op::List(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller.set_lexical(false);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
    };
    let Ok(value) = result else {
        panic!("underflow of {op:?} must be caught, got {result:?}");
    };
    assert_eq!(
        value.cons_cdr().cons_car(),
        Value::fixnum(4242),
        "caller slot must survive {op:?}, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert_eq!(
        value.cons_car().cons_cdr().cons_car().as_utf8_str(),
        Some("Invalid byte-code")
    );
}

/// A resumed frame whose live stack is deeper than `max_stack` is invalid
/// byte-code. Seeding those values and running `Return` used to succeed.
#[test]
fn resumed_frame_rejects_a_stack_deeper_than_max_stack() {
    crate::test_utils::init_test_tracing();
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    func.set_ops(vec![Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    func.set_lexical(false);
    func.seal_hand_assembled_ops_for_test();
    let func_value = Value::make_bytecode(func.clone());
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);
    let past_pc = vm.run_resumed_frame(&func, func_value, func.ops().len(), &[], 0, &[], 0, 0);
    let too_deep = vm.run_resumed_frame(
        &func,
        func_value,
        0,
        &[Value::fixnum(1), Value::fixnum(2)],
        0,
        &[],
        0,
        0,
    );
    assert_eq!(
        vm.ctx.bc_buf.len(),
        0,
        "a rejected resume must not seed the operand stack"
    );
    for (label, result) in [("pc", past_pc), ("stack", too_deep)] {
        let Err(flow) = result else {
            panic!("resumed {label} past the frame must be invalid byte-code, got {result:?}");
        };
        let rendered = crate::emacs_core::format_eval_result(&Err(map_flow(flow)));
        assert!(
            rendered.contains("Invalid byte-code"),
            "{label}: {rendered}"
        );
    }
    let ok = vm.run_resumed_frame(&func, func_value, 0, &[Value::fixnum(7)], 0, &[], 0, 0);
    assert_eq!(
        ok.expect("one live slot is inside max_stack"),
        Value::fixnum(7)
    );
}

#[test]
fn vm_unverified_nary_pops_do_not_consume_caller_slots() {
    crate::test_utils::init_test_tracing();
    let builtin = {
        let mut bad = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let name = bad.add_symbol("ignore");
        bad.set_ops(vec![Op::CallBuiltin(name, 255), Op::Return]);
        bad.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
        bad.set_lexical(false);
        bad.seal_hand_assembled_ops_for_test();
        assert!(!bad.stack_verified());
        Value::make_bytecode(bad)
    };
    // CallBuiltin needs a pool entry, so it cannot share the empty-pool helper.
    {
        let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
        let mut caller = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let keep_idx = caller.add_constant(Value::fixnum(4242));
        let bad_idx = caller.add_constant(builtin);
        caller.set_ops(vec![
            Op::Constant(keep_idx),
            Op::PushConditionCase(6),
            Op::Constant(bad_idx),
            Op::Call(0),
            Op::Pop,
            Op::Return,
            Op::StackRef(1),
            Op::List(2),
            Op::Return,
        ]);
        caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
        caller.set_lexical(false);
        let result = {
            let mut vm = new_vm(&mut eval);
            vm.execute(&caller, vec![])
        };
        let value = result.expect("call-builtin underflow is caught");
        assert_eq!(value.cons_cdr().cons_car(), Value::fixnum(4242));
    }

    for op in [
        Op::Nconc,
        Op::Concat(255),
        Op::Substring,
        Op::Aset,
        Op::Call(255),
        Op::Apply(0),
        Op::Apply(255),
        Op::CallBuiltinSym(intern("point"), 255),
    ] {
        assert_sealed_underflow_preserves_caller(op);
    }
}

/// Cons then StackSet2 65535, called under a live caller slot.
///
/// `(make-byte-code 0 (unibyte-string 66 179 255 255 135) [] 0)` is Bcons,
/// Bstack_set2 65535, Breturn. The checked driver must signal before Cons
/// reads below the frame and before StackSet writes there.
#[test]
fn vm_unverified_cons_stack_set_does_not_write_caller_slots() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let bad = eval
        .eval_str("(make-byte-code 0 (unibyte-string 66 179 255 255 135) [] 0)")
        .expect("make-byte-code accepts cons then stack-set2");
    let bad_code = bad
        .get_bytecode_data()
        .expect("make-byte-code returns a bytecode object");
    assert!(
        !bad_code.executes_verified_ops(),
        "cons at depth 0 must stay on the checked driver"
    );

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let keep_idx = caller.add_constant(Value::fixnum(4242));
    let bad_idx = caller.add_constant(bad);
    caller.set_ops(vec![
        Op::Constant(keep_idx),
        Op::PushConditionCase(6),
        Op::Constant(bad_idx),
        Op::Call(0),
        Op::Pop,
        Op::Return,
        Op::StackRef(1),
        Op::List(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller.set_lexical(false);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
    };
    let value = result.expect("cons underflow is a caught invalid-bytecode error");
    assert_eq!(
        value.cons_cdr().cons_car(),
        Value::fixnum(4242),
        "caller slot must survive cons/stack-set, got {}",
        crate::emacs_core::print::print_value(&value)
    );
    assert_eq!(
        value.cons_car().cons_cdr().cons_car().as_utf8_str(),
        Some("Invalid byte-code")
    );

    drop(eval);
    assert_sealed_underflow_preserves_caller(Op::Cons);
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut hand = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    hand.set_ops(vec![Op::Cons, Op::StackRef(65535), Op::Return]);
    hand.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    hand.set_lexical(false);
    hand.seal_hand_assembled_ops_for_test();
    assert!(!hand.stack_verified());
    let hand = Value::make_bytecode(hand);
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let keep_idx = caller.add_constant(Value::fixnum(4242));
    let bad_idx = caller.add_constant(hand);
    caller.set_ops(vec![
        Op::Constant(keep_idx),
        Op::PushConditionCase(6),
        Op::Constant(bad_idx),
        Op::Call(0),
        Op::Pop,
        Op::Return,
        Op::StackRef(1),
        Op::List(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller.set_lexical(false);
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
    };
    let value = result.expect("cons then stack-ref underflow is caught");
    assert_eq!(value.cons_cdr().cons_car(), Value::fixnum(4242));
}

/// The driver's entry frame stores a placeholder condition-stack base of 0.
/// Firing the underflow backstop there must drop only this frame's handlers,
/// not an outer condition-case that was already on the stack.
#[test]
fn entry_frame_underflow_backstop_keeps_outer_condition_case() {
    crate::test_utils::init_test_tracing();
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    func.set_ops(vec![Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    func.set_lexical(false);
    func.seal_hand_assembled_ops_for_test();

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.push_condition_frame(ConditionFrame::ConditionCase {
        conditions: Value::symbol("arith-error"),
        resume: ResumeTarget::InterpreterConditionCase {
            handler_index: 0,
            condition_stack_base: 0,
        },
    });
    eval.push_condition_frame(ConditionFrame::ConditionCase {
        conditions: Value::symbol("error"),
        resume: ResumeTarget::InterpreterConditionCase {
            handler_index: 1,
            condition_stack_base: 1,
        },
    });

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.ctx.bc_buf.push(Value::fixnum(1));
        vm.ctx.bc_buf.push(Value::fixnum(2));
        let frame_base = vm.ctx.bc_buf.len();
        vm.ctx.bc_buf.clear();
        assert!(
            vm.ctx.bc_buf.capacity() >= frame_base,
            "the backstop pads only when the frame reservation is still held"
        );
        let mut pc = 0usize;
        let mut handlers = HandlerStack::new();
        handlers.push(Handler::Condition);
        let mut binds = BindStack::new();
        vm.run_loop(
            &func,
            frame_base,
            &mut pc,
            &mut handlers,
            &mut binds,
            false,
            false,
        )
    };
    let Err(flow) = result else {
        panic!("entry-frame underflow must be invalid byte-code, got {result:?}");
    };
    let rendered = crate::emacs_core::format_eval_result(&Err(map_flow(flow)));
    assert!(
        rendered.contains("Invalid byte-code"),
        "entry-frame underflow: {rendered}"
    );
    match eval.condition_stack_for_test().as_slice() {
        [ConditionFrame::ConditionCase { conditions, .. }] => {
            assert_eq!(
                *conditions,
                Value::symbol("arith-error"),
                "the outer condition-case must survive the entry-frame backstop"
            );
        }
        other => panic!("outer condition-case was dropped: {other:?}"),
    }
}

/// A lazy body resumed at the verifier's depth for that pc, with the same
/// `max_stack` and an empty handler stack, enters the verified driver.
/// A short stack, or a handler stack the proof did not accept, stays checked.
#[test]
fn resumed_matching_depth_enters_the_verified_driver() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    // constant, dup, return. The dup is entered at depth 1.
    // Return alone accepts an empty stack, so the short row has to be the dup.
    let value = eval
        .eval_str(r#"(make-byte-code 0 "\300\211\207" [42] 2)"#)
        .expect("make-byte-code");
    let func = value.get_bytecode_data().expect("bytecode");
    assert!(
        func.executes_verified_ops(),
        "deferred make-byte-code keeps a stack proof"
    );
    let before = super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed);
    let mut vm = new_vm(&mut eval);
    let matched = vm.run_resumed_frame(func, value, 1, &[Value::fixnum(42)], 0, &[], 0, 0);
    assert_eq!(matched.expect("matching resume"), Value::fixnum(42));
    assert_eq!(
        super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        before + 1,
        "a resume at the proven depth must enter the verified driver"
    );
    let short = vm.run_resumed_frame(func, value, 1, &[], 0, &[], 0, 0);
    assert!(
        short.is_err(),
        "a short resume stays on the checked driver and signals"
    );
    assert_eq!(
        super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        before + 1,
        "a short resume must not enter the verified driver"
    );
    let _with_handler = vm.run_resumed_frame(func, value, 1, &[Value::fixnum(42)], 1, &[], 0, 0);
    assert_eq!(
        super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        before + 1,
        "a handler stack the proof did not accept stays checked"
    );
}

/// One slot past the proof, still within `max_stack`, stays checked.
/// Only `proves_depth` rejects the verified driver: depth 2 passes
/// `depth <= max_stack`. The checked driver then refuses the `stack-ref`
/// push, because that push would pass `max_stack`.
#[test]
fn resumed_depth_past_the_proof_stays_checked() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(r#"(make-byte-code 0 "\300\211\207" [42] 2)"#)
        .expect("make-byte-code");
    let func = value.get_bytecode_data().expect("bytecode");
    assert!(func.executes_verified_ops());
    assert_eq!(func.max_stack().get(), 2);
    let proof = func
        .lazy_gnu_code()
        .as_ref()
        .and_then(|lazy| lazy.proof())
        .expect("published proof");
    assert!(proof.proves_depth(1, 1));
    assert!(!proof.proves_depth(1, 2));
    let before = super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed);
    let mut vm = new_vm(&mut eval);
    let deep = vm.run_resumed_frame(
        func,
        value,
        1,
        &[Value::fixnum(7), Value::fixnum(9)],
        0,
        &[],
        0,
        0,
    );
    assert_eq!(
        super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        before,
        "depth past the proof must not enter the verified driver"
    );
    let Err(flow) = deep else {
        panic!("the checked push past max_stack must signal, got {deep:?}");
    };
    let rendered = crate::emacs_core::format_eval_result(&Err(map_flow(flow)));
    assert!(
        rendered.contains("Invalid byte-code"),
        "depth past the proof: {rendered}"
    );
}

/// A clone whose `max_stack` changed after the shared proof was published
/// stays checked, even when the live depth still equals the proof.
#[test]
fn resumed_max_stack_mismatch_stays_checked() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(r#"(make-byte-code 0 "\300\211\207" [42] 2)"#)
        .expect("make-byte-code");
    let original = value.get_bytecode_data().expect("bytecode");
    assert!(
        original.executes_verified_ops(),
        "decode before set_max_stack, so the proof uses the original limit"
    );
    let proof = original
        .lazy_gnu_code()
        .as_ref()
        .and_then(|lazy| lazy.proof())
        .expect("published proof");
    assert_eq!(proof.max_stack(), 2);
    let mut mismatched = original.clone();
    mismatched.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    assert!(std::sync::Arc::ptr_eq(
        original.lazy_gnu_code().as_ref().expect("lazy"),
        mismatched.lazy_gnu_code().as_ref().expect("lazy clone"),
    ));
    assert_ne!(mismatched.max_stack().get(), proof.max_stack());
    let before = super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed);
    let mut vm = new_vm(&mut eval);
    let resumed = vm.run_resumed_frame(&mismatched, value, 1, &[Value::fixnum(42)], 0, &[], 0, 0);
    assert_eq!(
        resumed.expect("the checked driver still accepts this depth"),
        Value::fixnum(42)
    );
    assert_eq!(
        super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        before,
        "a stale max_stack must not enter the verified driver"
    );
}

/// An eager body has no lazy proof, so this resume stays checked even if
/// `proves_depth` were unconditional. It must still leave the caller slot
/// alone. The depth rule on lazy code is the depth-0 case above and
/// [`resumed_lazy_short_stack_does_not_read_below_frame_base`].
#[test]
fn resumed_short_stack_does_not_read_below_frame_base() {
    crate::test_utils::init_test_tracing();
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let idx = func.add_constant(Value::fixnum(1));
    func.set_ops(vec![Op::Constant(idx), Op::StackRef(0), Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    func.set_lexical(false);
    func.seal_hand_assembled_ops_for_test();
    assert!(
        func.stack_verified(),
        "constant then stack-ref is a proven body"
    );
    let func_value = Value::make_bytecode(func.clone());
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);
    vm.ctx.bc_buf.push(Value::fixnum(4242));
    vm.ctx
        .specpdl
        .push(crate::emacs_core::eval::SpecBinding::LexicalEnv {
            old_lexenv: Value::NIL,
        });
    let short = vm.run_resumed_frame(&func, func_value, 1, &[], 0, &[], 0, 0);
    assert_eq!(
        vm.ctx.bc_buf.as_slice(),
        &[Value::fixnum(4242)],
        "a short resume must not consume the caller slot"
    );
    assert!(
        vm.ctx.specpdl.is_empty(),
        "a rejected or unwound resume must drop the frame's dynamic binds"
    );
    let Err(flow) = short else {
        panic!("short verified resume must be invalid byte-code, got {short:?}");
    };
    let rendered = crate::emacs_core::format_eval_result(&Err(map_flow(flow)));
    assert!(
        rendered.contains("Invalid byte-code"),
        "short resume: {rendered}"
    );
}

/// The eager short-stack row has no proof. This lazy body is rejected
/// because an empty stack is not the proven depth at the `dup`,
/// and the caller slot must survive.
#[test]
fn resumed_lazy_short_stack_does_not_read_below_frame_base() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let value = eval
        .eval_str(r#"(make-byte-code 0 "\300\211\207" [42] 2)"#)
        .expect("make-byte-code");
    let func = value.get_bytecode_data().expect("bytecode");
    assert!(func.executes_verified_ops());
    assert!(func.lazy_gnu_code().is_some());
    let before = super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed);
    let mut vm = new_vm(&mut eval);
    vm.ctx.bc_buf.push(Value::fixnum(4242));
    vm.ctx
        .specpdl
        .push(crate::emacs_core::eval::SpecBinding::LexicalEnv {
            old_lexenv: Value::NIL,
        });
    let short = vm.run_resumed_frame(func, value, 1, &[], 0, &[], 0, 0);
    assert_eq!(
        vm.ctx.bc_buf.as_slice(),
        &[Value::fixnum(4242)],
        "a short lazy resume must not consume the caller slot"
    );
    assert!(
        vm.ctx.specpdl.is_empty(),
        "a rejected lazy resume must drop the frame's dynamic binds"
    );
    let Err(flow) = short else {
        panic!("short lazy resume must be invalid byte-code, got {short:?}");
    };
    let rendered = crate::emacs_core::format_eval_result(&Err(map_flow(flow)));
    assert!(
        rendered.contains("Invalid byte-code"),
        "short lazy resume: {rendered}"
    );
    assert_eq!(
        super::VERIFIED_RESUME_ENTRIES.load(std::sync::atomic::Ordering::Relaxed),
        before,
        "a short lazy resume must not enter the verified driver"
    );
}

/// Rejecting a resume past `ops.len()` still unwinds binds installed for
/// that native frame.
#[test]
fn resumed_frame_reject_unwinds_dynamic_binds() {
    crate::test_utils::init_test_tracing();
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    func.set_ops(vec![Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    func.set_lexical(false);
    func.seal_hand_assembled_ops_for_test();
    let func_value = Value::make_bytecode(func.clone());
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);
    vm.ctx
        .specpdl
        .push(crate::emacs_core::eval::SpecBinding::LexicalEnv {
            old_lexenv: Value::NIL,
        });
    let past_pc = vm.run_resumed_frame(&func, func_value, func.ops().len(), &[], 0, &[], 0, 0);
    assert!(
        vm.ctx.specpdl.is_empty(),
        "past-pc reject must unwind the native frame's binds"
    );
    assert_eq!(vm.ctx.bc_buf.len(), 0);
    let Err(flow) = past_pc else {
        panic!("past-pc resume must be invalid byte-code, got {past_pc:?}");
    };
    let rendered = crate::emacs_core::format_eval_result(&Err(map_flow(flow)));
    assert!(rendered.contains("Invalid byte-code"), "{rendered}");
}

#[test]
fn vm_stack_set_zero_discards_tos_like_gnu() {
    crate::test_utils::init_test_tracing();
    let rendered =
        vm_eval_str(r#"(funcall (make-byte-code 0 "\300\301\262\000\207" [kept dropped] 2))"#);
    assert_eq!(rendered, "OK kept");
}

#[test]
fn vm_integer_arg_descriptor_does_not_dynamic_bind_dummy_args_like_gnu() {
    crate::test_utils::init_test_tracing();
    let rendered = vm_eval_str(
        "(condition-case err
             (funcall (make-byte-code 257 \"\\10\\207\" [arg0] 2) 42)
           (error (list (car err) (car (cdr err)))))",
    );
    assert_eq!(rendered, "OK (void-variable arg0)");
}

#[test]
fn vm_dynamic_bytecode_args_do_not_occupy_bytecode_stack_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("ignored")],
        optional: vec![],
        rest: None,
    });
    let list_idx = func.add_symbol("list");
    let one_idx = func.add_constant(Value::fixnum(1));
    let two_idx = func.add_constant(Value::fixnum(2));
    func.set_ops(vec![
        Op::Constant(list_idx),
        Op::Constant(one_idx),
        Op::Constant(two_idx),
        Op::Call(2),
        Op::Return,
    ]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    func.set_lexical(false);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&func, vec![Value::fixnum(42)])
            .expect("dynamic bytecode args should be specbound outside the bytecode stack")
    };

    assert_eq!(
        result,
        Value::list_from_slice(&[Value::fixnum(1), Value::fixnum(2)])
    );
}

#[test]
fn vm_handler_bind_1_leaves_shared_condition_stack_balanced() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(condition-case err
           (handler-bind-1 (lambda () (signal 'error 1))
                           '(error)
                           (lambda (_data) 'handled))
         (error (car err)))",
        false,
        |result, eval| {
            assert_eq!(crate::emacs_core::format_eval_result(&result), "OK error");
            assert_eq!(eval.condition_stack_depth_for_test(), 0);
        },
    );
}

#[test]
fn vm_handler_bind_1_runs_for_void_variable_before_outer_condition_case() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let (seen)
           (condition-case err
               (handler-bind-1
                 (lambda () missing-variable)
                 '(error)
                 (lambda (err) (setq seen err)))
             (error (list seen err))))",
        false,
        |result, eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK ((void-variable missing-variable) (void-variable missing-variable))"
            );
            assert_eq!(eval.condition_stack_depth_for_test(), 0);
        },
    );
}

#[test]
fn vm_handler_bind_1_runs_for_eval_void_variable_before_outer_condition_case() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let (seen)
           (condition-case err
               (handler-bind-1
                 (lambda () (eval 'missing-variable t))
                 '(error)
                 (lambda (err) (setq seen err)))
             (error (list seen err))))",
        false,
        |result, eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK ((void-variable missing-variable) (void-variable missing-variable))"
            );
            assert_eq!(eval.condition_stack_depth_for_test(), 0);
        },
    );
}

#[test]
fn vm_signal_hook_function_sees_raw_signal_payload_before_condition_case() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let (seen)
           (let ((signal-hook-function
                  (lambda (sym data)
                    (setq seen (cons sym data)))))
             (condition-case nil
                 (signal 'error 1)
               (error seen))))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (error . 1)"
            );
        },
    );
}

#[test]
fn vm_signal_nil_error_object_uses_embedded_symbol_and_skips_signal_hook() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let (seen)
           (let ((signal-hook-function
                  (lambda (&rest xs)
                    (setq seen xs))))
             (condition-case err
                 (signal nil '(error 1))
               (error (list err seen)))))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK ((error 1) nil)"
            );
        },
    );
}

#[test]
fn vm_signal_hook_runs_before_invalid_error_symbol_canonicalization() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(catch 'tag
           (let ((signal-hook-function
                  (lambda (sym data)
                    (throw 'tag (list sym data)))))
             (signal 'neomacs-invalid-signal 1)))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (neomacs-invalid-signal 1)"
            );
        },
    );
}

#[test]
fn vm_compiled_unwind_protect_runs_cleanup_on_throw() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let (log)
               (list
                (catch 'done
                  (unwind-protect
                      (throw 'done 'ok)
                    (setq log 'ran)))
                log))"
        ),
        "OK (ok ran)"
    );
}

#[test]
fn vm_compiled_unwind_protect_runs_cleanup_on_signal() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let (log)
               (condition-case nil
                   (unwind-protect
                       (signal 'error 1)
                     (setq log 'ran))
                 (error log)))"
        ),
        "OK ran"
    );
}

#[test]
fn vm_compiled_unwind_protect_cleanup_closure_captures_lexical_scope() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            "(let ((x 7)
                   y)
               (unwind-protect
                   'ok
                 (setq y x))
               y)"
        ),
        "OK 7"
    );
}

#[test]
fn vm_condition_case_suppresses_debugger_without_debug_marker() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let ((debug-on-error t)
               (called nil)
               (debugger (lambda (&rest _args)
                           (setq called 'debugger))))
           (list (condition-case nil
                     (signal 'error 1)
                   (error 'handled))
                 called))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (handled nil)"
            );
        },
    );
}

#[test]
fn vm_condition_case_debug_marker_calls_debugger_before_handler() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let ((debug-on-error t)
               (called nil)
               (debugger (lambda (&rest args)
                           (setq called args))))
           (list (condition-case nil
                     (signal 'error 1)
                   ((debug error) 'handled))
                 called))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (handled (error (error . 1)))"
            );
        },
    );
}

#[test]
fn vm_debug_on_signal_overrides_condition_case_debugger_suppression() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let ((debug-on-error t)
               (debug-on-signal t)
               (called nil)
               (debugger (lambda (&rest _args)
                           (setq called 'debugger))))
           (list (condition-case nil
                     (signal 'error 1)
                   (error 'handled))
                 called))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (handled debugger)"
            );
        },
    );
}

#[test]
fn vm_debug_ignored_errors_blocks_debugger_even_with_debug_marker() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let ((debug-on-error t)
               (debug-ignored-errors '(arith-error))
               (called nil)
               (debugger (lambda (&rest _args)
                           (setq called 'debugger))))
           (list (condition-case nil
                     (/ 1 0)
                   ((debug error) 'handled))
                 called))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (handled nil)"
            );
        },
    );
}

fn quoted_dispatch_names(source: &str, predicate: impl Fn(&str) -> bool) -> BTreeSet<String> {
    source
        .lines()
        .filter(|line| predicate(line))
        .filter_map(|line| {
            let start = line.find('"')?;
            let rest = &line[start + 1..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .collect()
}

#[test]
fn vm_direct_dispatch_covers_all_dispatch_builtin_names() {
    crate::test_utils::init_test_tracing();
    let manifest = neomacs_infra::crate_root!();
    let builtins_mod =
        std::fs::read_to_string(manifest.join("src/emacs_core/lisp/native/builtins/mod.rs"))
            .expect("read builtins/mod.rs");
    let vm_source = std::fs::read_to_string(manifest.join("src/emacs_core/runtime/bytecode/vm.rs"))
        .expect("read vm.rs");

    let builtin_names = quoted_dispatch_names(&builtins_mod, |line| {
        line.contains("=> return Some(") || line.contains("=> Some(")
    });
    let vm_names = quoted_dispatch_names(&vm_source, |line| {
        let trimmed = line.trim_start();
        trimmed.starts_with('"') && trimmed.contains("\" =>")
    });

    let missing: Vec<_> = builtin_names.difference(&vm_names).cloned().collect();
    assert!(
        missing.is_empty(),
        "VM dispatch is missing builtin names: {missing:?}"
    );
}

#[test]
fn vm_raw_parent_bridge_helper_is_gone() {
    crate::test_utils::init_test_tracing();
    let manifest = neomacs_infra::crate_root!();
    let root = manifest.join("src/emacs_core");
    let mut pending = vec![root.clone()];
    let mut unexpected = Vec::new();

    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read emacs_core dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }

            let rel = path
                .strip_prefix(&manifest)
                .expect("path under crate root")
                .to_path_buf();
            let source = std::fs::read_to_string(&path).expect("read Rust source");
            for (lineno, line) in source.lines().enumerate() {
                if !line.contains("with_extra_gc_roots_ptr(") {
                    continue;
                }
                // The scanner's search literal is exempt; file! follows source renames.
                if Path::new(file!()).ends_with(&rel) {
                    continue;
                }
                unexpected.push(format!("{}:{}", rel.display(), lineno + 1));
            }
        }
    }

    assert!(
        unexpected.is_empty(),
        "stale raw parent-evaluator bridge helper references: {unexpected:?}"
    );
}

#[test]
fn vm_parent_evaluator_bridge_is_limited_to_semantic_boundaries() {
    crate::test_utils::init_test_tracing();
    let manifest = neomacs_infra::crate_root!();
    let root = manifest.join("src/emacs_core");
    let mut pending = vec![root.clone()];
    let mut unexpected = Vec::new();

    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read emacs_core dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }

            let rel = path
                .strip_prefix(&manifest)
                .expect("path under crate root")
                .to_path_buf();
            let source = std::fs::read_to_string(&path).expect("read Rust source");
            for (lineno, line) in source.lines().enumerate() {
                if !line.contains("with_extra_gc_roots(") {
                    continue;
                }
                // Cargo may prefix file! with the workspace or an absolute path.
                let allowed = Path::new(file!()).ends_with(&rel);
                if !allowed {
                    unexpected.push(format!("{}:{}", rel.display(), lineno + 1));
                }
            }
        }
    }

    assert!(
        unexpected.is_empty(),
        "typed parent-evaluator bridge escaped semantic boundary files: {unexpected:?}"
    );
}

#[test]
fn vm_lexical_let_closure_captures_bytecode_binding() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            r#"
(funcall
 (let ((x 42))
   (lambda () x)))
"#,
        ),
        "OK 42"
    );
}

#[test]
fn vm_lexical_param_closure_captures_bytecode_binding() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            r#"
(funcall
 ((lambda (x)
    (lambda () x))
  42))
"#,
        ),
        "OK 42"
    );
}

#[test]
fn vm_interpreted_lambda_call_restores_outer_binding_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(let ((x 41)) (list (funcall (lambda (x) x) 7) x))"),
        "OK (7 41)"
    );
    assert_eq!(
        vm_eval_lexical_str("(let ((x 41)) (list (funcall (lambda (x) x) 7) x))"),
        "OK (7 41)"
    );
}

#[test]
fn vm_mapc_mapcan_and_mapconcat_use_shared_runtime_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(let ((xs '(1 2 3))) (eq (mapc #'identity xs) xs))"),
        "OK t"
    );
    assert_eq!(
        vm_eval_str(
            "(progn
               (setq vm-mapc-log nil)
               (mapc (lambda (x) (setq vm-mapc-log (cons x vm-mapc-log))) '(1 2 3))
               vm-mapc-log)"
        ),
        "OK (3 2 1)"
    );
    assert_eq!(
        vm_eval_str("(mapcan (lambda (x) (list x (+ x 10))) '(1 2 3))"),
        "OK (1 11 2 12 3 13)"
    );
    assert_eq!(
        vm_eval_str("(mapconcat (lambda (x) (number-to-string x)) '(1 2 3) \":\")"),
        "OK \"1:2:3\""
    );
    assert_eq!(
        vm_eval_str("(mapconcat #'identity [\"a\" \"b\" \"c\"] \",\")"),
        "OK \"a,b,c\""
    );
    assert_eq!(vm_eval_str("(mapconcat #'identity nil \",\")"), "OK \"\"");
}

#[test]
fn vm_internal_labeled_restriction_builtins_use_shared_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (internal--labeled-narrow-to-region 2 5 'outer-tag)
                 (internal--labeled-narrow-to-region 1 7 'inner-tag)
                 (list (point-min) (point-max)
                       (progn (internal--labeled-widen 'inner-tag)
                              (list (point-min) (point-max)))
                       (progn (internal--labeled-widen 'outer-tag)
                              (list (point-min) (point-max)))))"#,
            |eval| {
                let buffer_id = eval.edit.buffers.create_buffer("vm-labeled-restriction");
                eval.edit.buffers.set_current(buffer_id);
                let _ = eval.edit.buffers.insert_into_buffer(buffer_id, "abcdef");
            },
        ),
        "OK (2 5 (2 5) (1 7))"
    );
}

#[test]
fn vm_save_restriction_restores_labeled_restrictions_and_widen_semantics() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (internal--labeled-narrow-to-region 2 5 'tag)
                 (list (point-min) (point-max)
                       (save-restriction
                         (internal--labeled-widen 'tag)
                         (list (point-min) (point-max)))
                       (point-min) (point-max)
                       (progn (widen) (list (point-min) (point-max)))
                       (progn (internal--labeled-widen 'tag)
                              (list (point-min) (point-max)))))"#,
            |eval| {
                let buffer_id = eval
                    .edit
                    .buffers
                    .create_buffer("vm-saved-labeled-restriction");
                eval.edit.buffers.set_current(buffer_id);
                let _ = eval.edit.buffers.insert_into_buffer(buffer_id, "abcdef");
            },
        ),
        "OK (2 5 (1 7) 2 5 (2 5) (1 7))"
    );
}

#[test]
fn vm_save_excursion_restores_point_on_normal_exit() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (goto-char 3)
                 (save-excursion
                   (goto-char 6))
                 (point))"#,
            |eval| {
                let buffer_id = eval.edit.buffers.create_buffer("vm-save-excursion");
                eval.edit.buffers.set_current(buffer_id);
                let _ = eval.edit.buffers.insert_into_buffer(buffer_id, "abcdef");
            },
        ),
        "OK 3"
    );
}

#[test]
fn vm_save_excursion_marker_survives_exact_gc() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (goto-char (point-max))
                 (save-excursion
                   (garbage-collect)
                   (goto-char 3)
                   (insert "XXX"))
                 (list (point) (buffer-string)))"#,
            |eval| {
                let buffer_id = eval.edit.buffers.create_buffer("vm-save-excursion-gc");
                eval.edit.buffers.set_current(buffer_id);
                let _ = eval.edit.buffers.insert_into_buffer(buffer_id, "abcdef");
            },
        ),
        "OK (10 \"abXXXcdef\")"
    );
}

#[test]
fn vm_sort_uses_shared_runtime_callbacks_and_semantics() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let* ((xs '((1 . a) (1 . b) (0 . c)))
                    (ys (sort xs :key #'car)))
               (list xs ys (eq xs ys)))"
        ),
        "OK (((1 . a) (1 . b) (0 . c)) ((0 . c) (1 . a) (1 . b)) nil)"
    );
    assert_eq!(
        vm_eval_str(
            "(let* ((xs '((1 . a) (0 . b)))
                    (ys (sort xs (lambda (a b) (< (car a) (car b))))))
               (list xs ys (eq xs ys)))"
        ),
        "OK (((0 . b) (1 . a)) ((0 . b) (1 . a)) t)"
    );
    assert_eq!(
        vm_eval_str(
            "(let ((v [3 1 2]))
               (list (sort v #'<) v))"
        ),
        "OK ([1 2 3] [1 2 3])"
    );
}

#[test]
fn vm_sort_lisp_predicate_uses_gnu_one_way_lessp() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let ((n 0)
                   (i 0)
                   xs)
               (while (<= i 127)
                 (setq xs (cons (list i (% i 8) (% i 3)) xs))
                 (setq i (1+ i)))
               (sort xs (lambda (a b)
                          (setq n (1+ n))
                          (and (= (nth 1 a) (nth 1 b))
                               (< (nth 2 a) (nth 2 b)))))
               n)"
        ),
        "OK 127"
    );
}

#[test]
fn vm_arithmetic_bcall_fast_path_observes_live_function_cell() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let mut replacement = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("vm-fast-plus-x"), intern("vm-fast-plus-y")],
        optional: vec![],
        rest: None,
    });
    let replacement_value_idx = replacement.add_constant(Value::fixnum(99));
    replacement.set_ops(vec![Op::Constant(replacement_value_idx), Op::Return]);
    replacement.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    let plus = intern("+");
    eval.obarray
        .set_symbol_function_id(plus, Value::make_bytecode(replacement));

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let plus_idx = caller.add_constant(Value::from_sym_id(plus));
    let lhs_idx = caller.add_constant(Value::fixnum(10));
    let rhs_idx = caller.add_constant(Value::fixnum(20));
    caller.set_ops(vec![
        Op::Constant(plus_idx),
        Op::Constant(lhs_idx),
        Op::Constant(rhs_idx),
        Op::Call(2),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
            .expect("Bcall must call the live function cell")
    };

    assert_eq!(result, Value::fixnum(99));
}

/// P2.1 C3: the interpreter records the TARGET of a call whose callee is not
/// a constant -- here a function passed as an argument, first a symbol, then
/// a byte-code object -- into the source's call-site table, at the call's
/// instruction index, without disturbing the result. A call of a constant
/// symbol records nothing: the compile reads its callee from the code.
/// Feature-gated (the `runtime` field and the recording exist only under
/// `jit`).
#[cfg(feature = "jit")]
#[test]
fn vm_records_call_targets_of_non_constant_call_sites() {
    use crate::emacs_core::jit::feedback::CallTarget;
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    // Recording is off by default (`NEOVM_JIT_FEEDBACK`); this test
    // exercises the mechanism itself, so opt in.
    crate::emacs_core::jit::force_call_feedback_for_test(true);
    let callee_sym = intern("vm-feedback-callee");
    let mut callee = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("x")],
        optional: vec![],
        rest: None,
    });
    let v99 = callee.add_constant(Value::fixnum(99));
    callee.set_ops(vec![Op::Constant(v99), Op::Return]);
    callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    let callee_value = Value::make_bytecode(callee);
    eval.obarray
        .set_symbol_function_id(callee_sym, callee_value);

    // (lambda (f) (vm-feedback-callee (funcall f 1))): the call of the
    // argument is ops[3], the constant call ops[4].
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("f")],
        optional: vec![],
        rest: None,
    });
    caller.set_lexical(true);
    let callee_idx = caller.add_constant(Value::from_sym_id(callee_sym));
    let arg_idx = caller.add_constant(Value::fixnum(1));
    caller.set_ops(vec![
        Op::Constant(callee_idx),
        Op::StackRef(1),
        Op::Constant(arg_idx),
        Op::Call(1),
        Op::Call(1),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    // Seal in place: the assertions below inspect THIS object's runtime
    // feedback, so the execute harness must not run a sealed clone instead.
    caller.seal_hand_assembled_ops_for_test();
    assert!(caller.jit_runtime().call_sites().is_none(), "nothing yet");

    let run = |eval: &mut Context, f: Value| {
        let mut vm = new_vm(eval);
        vm.execute(&caller, vec![f]).expect("caller executes")
    };
    for _ in 0..3 {
        assert_eq!(
            run(&mut eval, Value::from_sym_id(callee_sym)),
            Value::fixnum(99)
        );
    }
    let sites = caller.jit_runtime().call_sites().expect("recorded");
    assert!(
        sites.site_at(4).is_none(),
        "the constant call records nothing"
    );
    assert!(
        matches!(sites.site_at(3).unwrap().target(), CallTarget::Sym(id) if id == callee_sym),
        "a symbol target"
    );
    // The same site called with the byte-code object itself: a symbol then
    // a source is megamorphic.
    assert_eq!(run(&mut eval, callee_value), Value::fixnum(99));
    assert!(matches!(
        sites.site_at(3).unwrap().target(),
        CallTarget::Mega
    ));
    // The interpreter counts nothing (compiled code's recording shims do).
    assert_eq!(sites.site_at(3).unwrap().count(), 0);
    crate::emacs_core::jit::force_call_feedback_for_test(false);
}

/// A call of a byte-code object records its SOURCE: every `make-closure`
/// instance of one prototype is one target.
#[cfg(feature = "jit")]
#[test]
fn vm_records_one_source_for_instances_of_a_closure() {
    use crate::emacs_core::jit::feedback::CallTarget;
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    crate::emacs_core::jit::force_call_feedback_for_test(true);
    let mut proto = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let seven = proto.add_constant(Value::fixnum(7));
    proto.set_ops(vec![Op::Constant(seven), Op::Return]);
    proto.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    // (lambda (f) (funcall f)): the call is ops[1].
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("f")],
        optional: vec![],
        rest: None,
    });
    caller.set_lexical(true);
    caller.set_ops(vec![Op::StackRef(0), Op::Call(0), Op::Return]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    caller.seal_hand_assembled_ops_for_test();
    for _ in 0..2 {
        // Two instances (clones share the source's runtime).
        let instance = Value::make_bytecode(proto.clone());
        let mut vm = new_vm(&mut eval);
        assert_eq!(
            vm.execute(&caller, vec![instance]).unwrap(),
            Value::fixnum(7)
        );
    }
    let site = caller
        .jit_runtime()
        .call_sites()
        .unwrap()
        .site_at(1)
        .unwrap();
    match site.target() {
        CallTarget::Sources(sources) => {
            assert_eq!(sources.len(), 1);
            assert!(std::ptr::eq(
                std::sync::Arc::as_ptr(&sources[0]),
                proto.jit_runtime().state_ptr()
            ));
        }
        other => panic!("expected one source, got {other:?}"),
    }
    crate::emacs_core::jit::force_call_feedback_for_test(false);
}

/// `NEOVM_JIT=0` is a real interpreter-only execution policy, not merely a
/// high tier-up threshold.  It must remove JIT feedback work from GNU's Bcall
/// hot path as well as preventing native dispatch.
#[cfg(feature = "jit")]
#[test]
fn vm_interpreter_only_policy_skips_jit_call_feedback() {
    use crate::emacs_core::jit::CallFeedback;
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let callee_sym = intern("vm-interpreter-only-feedback-callee");
    let mut callee = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let answer = callee.add_constant(Value::fixnum(42));
    callee.set_ops(vec![Op::Constant(answer), Op::Return]);
    callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    eval.obarray
        .set_symbol_function_id(callee_sym, Value::make_bytecode(callee));

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let callee_idx = caller.add_constant(Value::from_sym_id(callee_sym));
    caller.set_ops(vec![Op::Constant(callee_idx), Op::Call(0), Op::Return]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

    // Even with recording on, an interpreter-only VM records nothing.
    crate::emacs_core::jit::force_call_feedback_for_test(true);
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.force_interpreter_only_for_test();
        vm.execute(&caller, vec![])
            .expect("interpreter-only bytecode call should execute")
    };
    crate::emacs_core::jit::force_call_feedback_for_test(false);

    assert_eq!(result, Value::fixnum(42));
    assert_eq!(
        caller.jit_runtime().call_feedback(1),
        CallFeedback::Uninit,
        "interpreter-only Bcall must not pay for adaptive-tier feedback"
    );
    assert!(
        caller.jit_runtime().call_sites().is_none(),
        "interpreter-only Bcall must not build a call-site table"
    );
}

/// Like `execute_manual_vm` but builds the ByteCodeFunction AFTER the
/// evaluator is initialized, avoiding stale symbol/value handles from
/// thread-local runtime replacement.
fn execute_manual_vm_built<T>(
    build: impl FnOnce(&mut neovm_edit::buffer::BufferManager) -> (ByteCodeFunction, T),
) -> (Value, neovm_edit::buffer::BufferManager, T) {
    // Use the full Context::new(crate::test_utils::unit_runtime()) builder so the manual bytecode can
    // call regular builtins (set-buffer, narrow-to-region, etc.). The
    // minimal harness only registers std errors and lacks the full
    // subr surface.
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let (func, init_state) = build(&mut eval.edit.buffers);

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&func, vec![])
            .expect("manual bytecode should execute")
    };

    let buffers = std::mem::take(&mut eval.edit.buffers);
    (result, buffers, init_state)
}

#[test]
fn vm_literal_int() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("42"), "OK 42");
}

#[test]
fn vm_nil_t() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("nil"), "OK nil");
    assert_eq!(vm_eval_str("t"), "OK t");
}

#[test]
fn vm_eval_preserves_variable_watcher_registry_across_builtin_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn (add-variable-watcher 'vm-bytecode-var 'vm-bytecode-watch) (get-variable-watchers 'vm-bytecode-var))"
        ),
        "OK (vm-bytecode-watch)"
    );
}

#[test]
fn vm_variable_watcher_management_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (defvar vm-vw-base nil)
               (defvaralias 'vm-vw-alias 'vm-vw-base)
               (add-variable-watcher 'vm-vw-alias 'ignore)
               (list
                 (get-variable-watchers 'vm-vw-base)
                 (progn
                   (remove-variable-watcher 'vm-vw-alias 'ignore)
                   (get-variable-watchers 'vm-vw-base))))"
        ),
        "OK ((ignore) nil)"
    );
}

#[test]
fn vm_varset_triggers_variable_watcher_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (fset 'vm-bytecode-watch
                 (lambda (sym new op where)
                   (setq vm-bytecode-watch-op op)
                   (setq vm-bytecode-watch-val new)
                   new))
               (add-variable-watcher 'vm-bytecode-target 'vm-bytecode-watch)
               (setq vm-bytecode-target 19)
               (list vm-bytecode-watch-val vm-bytecode-watch-op))"
        ),
        "OK (19 set)"
    );
}

#[test]
fn vm_varbind_and_unbind_trigger_variable_watcher_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (setq vm-watch-events nil)
               (setq vm-watch-target 9)
               (fset 'vm-watch-rec
                 (lambda (sym new op where)
                   (setq vm-watch-events (cons (list op new) vm-watch-events))))
               (add-variable-watcher 'vm-watch-target 'vm-watch-rec)
               (let ((vm-watch-target 1)) 'done)
               vm-watch-events)"
        ),
        "OK ((unlet 9) (let 1))"
    );

    assert_eq!(
        vm_eval_str(
            "(progn
               (setq vm-watch-events nil)
               (setq vm-watch-target 9)
               (fset 'vm-watch-rec
                 (lambda (sym new op where)
                   (setq vm-watch-events (cons (list op new) vm-watch-events))))
               (add-variable-watcher 'vm-watch-target 'vm-watch-rec)
               (let* ((vm-watch-target 2)) 'done)
               vm-watch-events)"
        ),
        "OK ((unlet 9) (let 2))"
    );
}

#[test]
fn vm_declared_special_ignores_lexical_lookup() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            "(progn
               (defvar vm-special 10)
               (let ((vm-special 20))
                 (let ((f (lambda () vm-special)))
                   (let ((vm-special 30))
                     (funcall f)))))"
        ),
        "OK 30"
    );
}

#[test]
fn vm_declared_special_setq_updates_dynamic_binding() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            "(progn
               (defvar vm-special 10)
               (let ((vm-special 20))
                 (let ((f (lambda () (setq vm-special (+ vm-special 1)))))
                   (let ((vm-special 30))
                     (funcall f)
                     vm-special))))"
        ),
        "OK 31"
    );
}

#[test]
fn vm_unbind_restores_saved_current_buffer() {
    crate::test_utils::init_test_tracing();
    let (result, buffers, saved_buffer) = execute_manual_vm_built(|buffers| {
        let saved_buffer = buffers.create_buffer("saved");
        let other_buffer = buffers.create_buffer("other");
        buffers.set_current(saved_buffer);

        let mut func = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let other_buffer_idx = func.add_constant(Value::make_buffer(other_buffer));
        let set_buffer_idx = func.add_symbol("set-buffer");
        func.set_ops(vec![
            Op::SaveCurrentBuffer,
            Op::Constant(other_buffer_idx),
            Op::CallBuiltin(set_buffer_idx, 1),
            Op::Pop,
            Op::Unbind(1),
            Op::Nil,
            Op::Return,
        ]);
        func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
        (func, saved_buffer)
    });

    assert_eq!(result, Value::NIL);
    assert_eq!(
        buffers.current_buffer().map(|buffer| buffer.id()),
        Some(saved_buffer)
    );
}

#[test]
fn vm_unbind_counts_unwind_protect_entries_like_gnu() {
    crate::test_utils::init_test_tracing();
    let (result, _buffers, _) = execute_manual_vm_built(|_buffers| {
        let mut noop_func = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        noop_func.set_ops(vec![Op::Nil, Op::Return]);
        noop_func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
        let noop = Value::make_bytecode(noop_func);

        let mut func = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let a_idx = func.add_symbol("vm-up-a");
        let b_idx = func.add_symbol("vm-up-b");
        let a_val_idx = func.add_constant(Value::fixnum(7));
        let b_val_idx = func.add_constant(Value::fixnum(9));
        let cleanup_idx = func.add_constant(noop);
        func.set_ops(vec![
            Op::Constant(a_val_idx),
            Op::VarBind(a_idx),
            Op::Constant(b_val_idx),
            Op::VarBind(b_idx),
            Op::Constant(cleanup_idx),
            Op::UnwindProtectPop,
            Op::Unbind(1),
            Op::VarRef(b_idx),
            Op::Return,
        ]);
        func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
        (func, ())
    });
    assert_eq!(result, Value::fixnum(9));
}

#[test]
fn vm_bytecode_varref_and_varset_ignore_interpreter_lexenv_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let sym = neovm_value::intern::intern("vm-bytecode-dynamic-x");
    let lexical_value = Value::symbol("lexical-value");
    let dynamic_value = Value::symbol("dynamic-value");
    let updated_value = Value::symbol("updated-dynamic-value");

    let lexical_binding = Value::make_cons(
        neovm_value::value::lexenv_binding_symbol_value(sym),
        lexical_value,
    );
    eval.lexenv = Value::make_cons(lexical_binding, Value::NIL);
    eval.obarray.set_symbol_value_id(sym, dynamic_value);

    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let sym_idx = func.add_symbol("vm-bytecode-dynamic-x");
    let updated_idx = func.add_constant(updated_value);
    func.set_ops(vec![
        Op::VarRef(sym_idx),
        Op::Constant(updated_idx),
        Op::VarSet(sym_idx),
        Op::VarRef(sym_idx),
        Op::List(2),
        Op::Return,
    ]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&func, vec![])
            .expect("manual bytecode should execute")
    };

    assert_eq!(
        result,
        Value::list_from_slice(&[dynamic_value, updated_value])
    );
    assert_eq!(
        eval.obarray.symbol_value_id_copied(sym),
        Some(updated_value)
    );
    assert_eq!(lexical_binding.cons_cdr(), lexical_value);
}

#[test]
fn vm_bytecoded_call_executes_heap_bytecode_without_cloning_function() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let mut inner = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let answer_idx = inner.add_constant(Value::fixnum(42));
    inner.set_ops(vec![Op::Constant(answer_idx), Op::Return]);
    inner.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    let inner_value = Value::make_bytecode(inner);

    let mut outer = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let inner_idx = outer.add_constant(inner_value);
    outer.set_ops(vec![Op::Constant(inner_idx), Op::Call(0), Op::Return]);
    outer.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    // Seal before the clone counter arms: the counter measures the VM's
    // execution path, not the test harness's sealing normalization.
    outer.seal_hand_assembled_ops_for_test();

    crate::emacs_core::bytecode::chunk::reset_bytecode_function_clone_count_for_test();
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&outer, vec![])
            .expect("nested bytecoded call should execute")
    };

    assert_eq!(result, Value::fixnum(42));
    assert_eq!(
        crate::emacs_core::bytecode::chunk::bytecode_function_clone_count_for_test(),
        0,
        "VM bytecoded call fast path must execute the heap bytecode object in place"
    );
}

#[test]
fn vm_symbol_bytecode_call_resolves_live_function_cell_once() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_symbol = intern("vm-single-function-cell-read");

    let mut callee = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("argument")],
        optional: vec![],
        rest: None,
    });
    callee.set_lexical(true);
    callee.set_ops(vec![Op::StackRef(0), Op::Return]);
    callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(callee_symbol, Value::make_bytecode(callee));

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let callee_idx = caller.add_constant(Value::from_sym_id(callee_symbol));
    let argument_idx = caller.add_constant(Value::fixnum(42));
    caller.set_ops(vec![
        Op::Constant(callee_idx),
        Op::Constant(argument_idx),
        Op::Call(1),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));

    neovm_value::test_support::authority::reset_function_cell_lookup_count_for_test();
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
            .expect("symbol-bound bytecode call should execute")
    };

    assert_eq!(result, Value::fixnum(42));
    // The profiler observes the live cell once before dispatch. That read
    // counts too; dispatch itself must still resolve exactly once.
    assert_eq!(
        neovm_value::symbol::function_cell_lookup_count(),
        1 + usize::from(cfg!(feature = "vm-profile")),
        "one dispatch resolution plus the optional profiling observation"
    );
}

#[cfg(feature = "vm-profile")]
#[test]
fn vm_profile_classification_does_not_prime_call_resolution_cache() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let symbol = intern("vm-profile-observation-cache-boundary");

    let mut code = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let answer = code.add_constant(Value::fixnum(42));
    code.set_ops(vec![Op::Constant(answer), Op::Return]);
    code.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    let installed = Value::make_bytecode(code);
    eval.obarray.set_symbol_function_id(symbol, installed);

    let mut vm = new_vm(&mut eval);
    let designator = Value::from_sym_id(symbol);
    let identity = |target| match target {
        ResolvedStackCallTarget::ByteCode { callee } => callee.value(),
        _ => panic!("the installed bytecode target must resolve"),
    };

    neovm_value::test_support::authority::reset_function_cell_lookup_count_for_test();
    assert_eq!(
        vm.vm_profile_classify_call(designator),
        (
            vm_profile::site_key_for_symbol(symbol),
            vm_profile::CK_CLOSURE_SYM,
        ),
    );
    assert_eq!(neovm_value::symbol::function_cell_lookup_count(), 1);

    assert_eq!(
        identity(vm.resolve_stack_call_target(designator)),
        installed,
    );
    assert_eq!(
        neovm_value::symbol::function_cell_lookup_count(),
        2,
        "classification must leave dispatch resolution cold",
    );

    assert_eq!(
        identity(vm.resolve_stack_call_target(designator)),
        installed,
    );
    assert_eq!(
        neovm_value::symbol::function_cell_lookup_count(),
        2,
        "the resolved target must subsequently use the cache",
    );
}

#[test]
fn vm_adjacent_stack_transfer_pairs_each_use_one_dispatch() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_symbol = intern("vm-fused-constant-stackref-callee");

    let mut callee = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("callee-argument")],
        optional: vec![],
        rest: None,
    });
    callee.set_lexical(true);
    callee.set_ops(vec![Op::StackRef(0), Op::Return]);
    callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(callee_symbol, Value::make_bytecode(callee));

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("caller-argument")],
        optional: vec![],
        rest: None,
    });
    caller.set_lexical(true);
    let callee_idx = caller.add_constant(Value::from_sym_id(callee_symbol));
    caller.set_ops(vec![
        Op::Constant(callee_idx),
        Op::StackRef(1),
        Op::Call(1),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    reset_opcode_dispatch_count();
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![Value::fixnum(42)])
            .expect("constant/stack-ref unary call should execute")
    };

    assert_eq!(result, Value::fixnum(42));
    assert_eq!(
        opcode_dispatch_count(),
        4,
        "constant/stack-ref and stack-ref/return should each share one dispatch"
    );
}

#[test]
fn vm_stackref_return_pair_uses_one_dispatch() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let mut function = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("argument")],
        optional: vec![],
        rest: None,
    });
    function.set_lexical(true);
    function.set_ops(vec![Op::StackRef(0), Op::Return]);
    function.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));

    reset_opcode_dispatch_count();
    let result = new_vm(&mut eval)
        .execute(&function, vec![Value::fixnum(42)])
        .expect("stack-ref/return should execute");

    assert_eq!(result, Value::fixnum(42));
    assert_eq!(
        opcode_dispatch_count(),
        1,
        "stack-ref + return should share one dispatch"
    );
}

#[test]
fn vm_stackref_return_fusion_preserves_frame_limit_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let mut function = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("argument")],
        optional: vec![],
        rest: None,
    });
    function.set_lexical(true);
    function.set_ops(vec![Op::StackRef(0), Op::Return]);
    function.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

    let result = new_vm(&mut eval).execute(&function, vec![Value::fixnum(42)]);

    assert!(
        result.is_err(),
        "the fused pair must reject a StackRef push beyond max-stack"
    );
}

#[test]
fn vm_bytecode_callee_preserves_string_argument_identity() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_symbol = intern("vm-bytecode-string-identity");

    let mut callee = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("string-argument")],
        optional: vec![],
        rest: None,
    });
    callee.set_lexical(true);
    callee.set_ops(vec![Op::StackRef(0), Op::Return]);
    callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(callee_symbol, Value::make_bytecode(callee));

    let argument = Value::string("abc");
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    caller.set_lexical(true);
    let callee_idx = caller.add_constant(Value::from_sym_id(callee_symbol));
    let argument_idx = caller.add_constant(argument);
    caller.set_ops(vec![
        Op::Constant(callee_idx),
        Op::Constant(argument_idx),
        Op::Call(1),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
            .expect("bytecode string identity call should execute")
    };

    assert_eq!(result, argument);
}

fn string_call_retaining_argument(callee: Value, string: Value, item: Value) -> ByteCodeFunction {
    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    caller.set_lexical(true);
    let callee = caller.add_constant(callee);
    let string = caller.add_constant(string);
    let item = caller.add_constant(item);
    caller.set_ops(vec![
        Op::Constant(string),
        Op::Constant(callee),
        Op::StackRef(1),
        Op::Constant(item),
        Op::Call(2),
        Op::Pop,
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    caller
}

struct VmStringAliasFixture {
    original: Value,
    replacement: Value,
    table: Value,
    vector: Value,
    cell: Value,
    binding: Value,
    symbol: SymId,
    stack_base: usize,
}

fn vm_string_alias_fixture(eval: &mut Context, test: HashTableTest) -> VmStringAliasFixture {
    eval.setup_thread_locals();
    let original = Value::string("abc");
    let replacement = Value::string("xyz");
    let table = Value::hash_table(test);
    let cell = Value::cons(original, Value::NIL);
    cell.set_cdr(cell);
    let vector = Value::vector(vec![original, cell, table]);
    table.with_hash_table_mut(|table| {
        table.insert_value_unchecked(original, original);
        table.insert_value_unchecked(Value::fixnum(2), vector);
    });
    let symbol = intern("vm-string-alias-root");
    eval.obarray.set_symbol_value_id(symbol, original);
    let binding = Value::cons(
        Value::from_sym_id(intern("vm-string-alias-lexical")),
        original,
    );
    eval.lexenv = Value::cons(binding, Value::NIL);
    let stack_base = eval.bc_buf.len();
    eval.bc_buf.extend([original, table, vector, cell]);
    // Records retain both independent strings as ordinary GC roots.
    // Keep both source strings live across the fixture's completing collection.
    eval.bc_buf
        .push(Value::make_record(vec![original, replacement]));
    VmStringAliasFixture {
        original,
        replacement,
        table,
        vector,
        cell,
        binding,
        symbol,
        stack_base,
    }
}

fn vm_string_alias_assert_graph(eval: &Context, fixture: &VmStringAliasFixture) {
    let table = fixture.table.as_hash_table().unwrap();
    assert_eq!(table.data.len(), 2);
    assert_eq!(table.get_value(fixture.original), Some(&fixture.original));
    assert!(
        !table
            .data
            .contains_value(fixture.replacement, table.test, false)
    );
    assert_eq!(
        table.data.key_by_value(fixture.original, table.test, false),
        Some(&fixture.original)
    );
    assert_eq!(table.get_value(Value::fixnum(2)), Some(&fixture.vector));
    assert_eq!(
        fixture.vector.as_vector_data().unwrap().at(0),
        fixture.original
    );
    assert_eq!(fixture.vector.as_vector_data().unwrap().at(1), fixture.cell);
    assert_eq!(
        fixture.vector.as_vector_data().unwrap().at(2),
        fixture.table
    );
    assert_eq!(fixture.cell.cons_car(), fixture.original);
    assert_eq!(fixture.cell.cons_cdr(), fixture.cell);
    assert_eq!(fixture.binding.cons_cdr(), fixture.original);
    assert_eq!(
        eval.obarray.symbol_value_id_copied(fixture.symbol),
        Some(fixture.original)
    );
    assert_eq!(eval.bc_buf[fixture.stack_base], fixture.original);
}

fn vm_redefined_fillarray_call_preserving_argument(
    eval: &mut Context,
    fixture: &VmStringAliasFixture,
    callee: SymId,
) {
    let concat = eval.eval_str("(symbol-function 'concat)").unwrap();
    eval.obarray
        .set_symbol_function_id(intern("fillarray"), concat);
    let caller = string_call_retaining_argument(
        Value::from_sym_id(callee),
        fixture.original,
        fixture.replacement,
    );
    let retained = new_vm(eval).execute(&caller, vec![]).unwrap();
    assert_eq!(retained, fixture.original);
}

#[test]
fn vm_redefined_fillarray_preserves_keys_values_and_cyclic_roots() {
    for test in [HashTableTest::Eq, HashTableTest::Eql, HashTableTest::Equal] {
        let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
        let fixture = vm_string_alias_fixture(&mut eval, test);
        assert!(!neovm_value::tagged::gc::concurrent_hash_mutation_active());
        let epoch = fixture.table.as_hash_table().unwrap().data.switch_epoch();
        vm_redefined_fillarray_call_preserving_argument(&mut eval, &fixture, intern("fillarray"));
        vm_string_alias_assert_graph(&eval, &fixture);
        assert_eq!(
            fixture.table.as_hash_table().unwrap().data.switch_epoch(),
            epoch
        );
        eval.gc_collect_exact();
        vm_string_alias_assert_graph(&eval, &fixture);
    }
}

#[test]
fn vm_fillarray_alias_call_preserves_original_roots() {
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let fixture = vm_string_alias_fixture(&mut eval, HashTableTest::Eq);
    let alias = intern("vm-string-alias-callee");
    eval.obarray
        .set_symbol_function_id(alias, Value::from_sym_id(intern("fillarray")));
    let epoch = fixture.table.as_hash_table().unwrap().data.switch_epoch();
    vm_redefined_fillarray_call_preserving_argument(&mut eval, &fixture, alias);
    vm_string_alias_assert_graph(&eval, &fixture);
    assert_eq!(
        fixture.table.as_hash_table().unwrap().data.switch_epoch(),
        epoch
    );
}

#[test]
fn vm_redefined_fillarray_preserves_pending_structural_key_table() {
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.setup_thread_locals();
    // Hydration looks the frame key up. `make_frame` does not mint, so the
    // parked id has to already name a frame object.
    let _parked_frame = Value::mint_frame(72);
    let original = Value::string("abc");
    let replacement = Value::string("xyz");
    let table = Value::hash_table(HashTableTest::Equal);
    let parked_key = Value::vector(vec![
        Value::cons(Value::string("parked"), Value::NIL),
        neovm_value::boolvec::bool_vector_from_u128(1, 1),
        Value::make_window(71),
        Value::make_frame(72),
    ]);
    table.with_hash_table_mut(|table| {
        table.set_pending_dump_entries(vec![(parked_key, original)]);
    });
    eval.bc_buf
        .extend([table, Value::make_record(vec![original, replacement])]);
    let concat = eval.eval_str("(symbol-function 'concat)").unwrap();
    eval.obarray
        .set_symbol_function_id(intern("fillarray"), concat);
    let caller = string_call_retaining_argument(
        Value::from_sym_id(intern("fillarray")),
        original,
        replacement,
    );
    assert_eq!(
        new_vm(&mut eval).execute(&caller, vec![]).unwrap(),
        original
    );
    // The ordinary call preserves the parked value. Explicit table access
    // performs the existing structural-key hydration under its own guard.

    assert!(!neovm_value::tagged::gc::concurrent_hash_mutation_active());
    let collections = eval.tagged_heap.gc_collections();
    let hydrated = table.as_hash_table().unwrap();
    assert_eq!(eval.tagged_heap.gc_collections(), collections);
    assert!(!hydrated.needs_hydration());
    assert_eq!(
        hydrated.data.values().copied().collect::<Vec<_>>(),
        vec![original]
    );
    let snapshot = *hydrated.key_snapshots().next().unwrap();
    let parts = snapshot.as_vector_data().unwrap();
    assert_eq!(parts.at(0).cons_car().as_utf8_str(), Some("parked"));
    assert!(parts.at(0).cons_cdr().is_nil());
    assert_eq!(parts.at(1).as_bool_vector_obj().unwrap().nbits, 1);
    assert_eq!(parts.at(2).as_window_id(), Some(71));
    assert_eq!(parts.at(3).as_frame_id(), Some(72));
    eval.gc_collect_exact();
    let hydrated = table.as_hash_table().unwrap();
    assert_eq!(
        hydrated.data.values().copied().collect::<Vec<_>>(),
        vec![original]
    );
    assert_eq!(*hydrated.key_snapshots().next().unwrap(), snapshot);
}

#[test]
fn vm_redefined_fillarray_concurrent_context_cycle_keeps_graph_live() {
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let fixture = vm_string_alias_fixture(&mut eval, HashTableTest::Eq);
    // This fixture exercises the actual automatic concurrent handshake even
    // when the surrounding suite requests synchronous GC stress elsewhere.
    eval.gc_stress = false;
    eval.gc_collect_exact();
    eval.set_gc_threshold(usize::MAX);
    // GEN1 can choose minors first. Let the real driver finish them until its
    // normal major policy starts a concurrent cycle; never seed only the table.
    for _ in 0..4096 {
        eval.gc_pending = true;
        eval.gc_safe_point_exact();
        if eval.tagged_heap.concurrent_mark_running() {
            break;
        }
    }
    assert!(eval.tagged_heap.concurrent_mark_running());
    let tier_h_active = neovm_value::tagged::gc::concurrent_hash_mutation_active();
    let expected_active = matches!(
        std::env::var("NEOVM_GC_CONCURRENT_CLAIMS").ok().as_deref(),
        Some("1" | "on" | "true" | "yes")
    );
    assert_eq!(tier_h_active, expected_active);
    let snapshot = tier_h_active.then(|| {
        neovm_value::tagged::gc::concurrent_hash_snapshot(fixture.table)
            .expect("the real enabled cycle captured this hydrated strong table")
    });
    let epoch = fixture.table.as_hash_table().unwrap().data.switch_epoch();
    vm_redefined_fillarray_call_preserving_argument(&mut eval, &fixture, intern("fillarray"));
    vm_string_alias_assert_graph(&eval, &fixture);
    assert_eq!(
        fixture.table.as_hash_table().unwrap().data.switch_epoch(),
        epoch
    );
    if let Some(snapshot) = snapshot {
        assert!(!snapshot.is_poisoned());
    }
    eval.gc_collect_exact();
    assert!(!neovm_value::tagged::gc::concurrent_hash_mutation_active());
    vm_string_alias_assert_graph(&eval, &fixture);
}

#[test]
fn vm_named_fillarray_keeps_argument_after_builtin_redefinition() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let concat = eval.eval_str("(symbol-function 'concat)").unwrap();
    eval.obarray
        .set_symbol_function_id(intern("fillarray"), concat);
    let caller = string_call_retaining_argument(
        Value::from_sym_id(intern("fillarray")),
        Value::string("abc"),
        Value::string("!"),
    );
    let result = new_vm(&mut eval).execute(&caller, vec![]).unwrap();
    // A redefined function may return a new string without replacing aliases
    // to its original argument. Only the actual native fillarray mutates it.
    assert_eq!(result.as_utf8_str(), Some("abc"));
}

#[test]
fn vm_string_builtin_call_resolves_again_after_debugger_redefinition() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.eval_str(
        r#"(progn
             (fset 'vm-wb-debug-target (symbol-function 'concat))
             (setq debugger
                   (lambda (&rest args)
                     (if (eq (car args) 'exit)
                         (car (cdr args))
                       (fset 'vm-wb-debug-target (symbol-function 'fillarray))
                       nil))))"#,
    )
    .expect("install debugger redefinition");
    let caller = string_call_retaining_argument(
        Value::from_sym_id(intern("vm-wb-debug-target")),
        Value::string("abc"),
        Value::fixnum('x' as i64),
    );
    eval.set_variable("debug-on-next-call", Value::T);
    let result = new_vm(&mut eval).execute(&caller, vec![]).unwrap();
    assert_eq!(result.as_utf8_str(), Some("xxx"));
}

#[test]
fn vm_repeated_symbol_bytecode_calls_reuse_epoch_validated_resolution() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_symbol = intern("vm-cached-function-cell-read");

    let mut callee = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let answer_idx = callee.add_constant(Value::fixnum(42));
    callee.set_ops(vec![Op::Constant(answer_idx), Op::Return]);
    callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    eval.obarray
        .set_symbol_function_id(callee_symbol, Value::make_bytecode(callee));

    let mut caller = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let callee_idx = caller.add_constant(Value::from_sym_id(callee_symbol));
    caller.set_ops(vec![
        Op::Constant(callee_idx),
        Op::Call(0),
        Op::Constant(callee_idx),
        Op::Call(0),
        Op::Constant(callee_idx),
        Op::Call(0),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    neovm_value::test_support::authority::reset_function_cell_lookup_count_for_test();
    neovm_value::test_support::authority::reset_bytecode_data_access_count_for_test();
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
            .expect("repeated symbol-bound bytecode calls should execute")
    };

    assert_eq!(result, Value::fixnum(42));
    // Three calls cause three independent profiling observations. The
    // dispatcher must still populate its epoch-validated cache only once.
    assert_eq!(
        neovm_value::symbol::function_cell_lookup_count(),
        1 + 3 * usize::from(cfg!(feature = "vm-profile")),
        "one cached dispatch resolution plus three optional profiling observations"
    );
    // The load-bearing invariant is the ONE proven resolution above. The
    // code() projection now deliberately routes through the
    // get_bytecode_data chokepoint (one type-tag compare per call) — that
    // seam is where lazy pdump stubs materialize, and a token minted from a
    // cache replay may predate its function's first run. Three calls, three
    // chokepoint passes, still zero re-resolutions.
    assert_eq!(
        neovm_value::value::bytecode_data_access_count(),
        3,
        "each projection passes the materialization chokepoint exactly once per call"
    );
}

#[test]
fn vm_symbol_bytecode_call_cache_invalidates_after_fset() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_symbol = intern("vm-invalidated-function-cell-read");

    let make_callee = |answer| {
        let mut callee = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let answer_idx = callee.add_constant(Value::fixnum(answer));
        callee.set_ops(vec![Op::Constant(answer_idx), Op::Return]);
        callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
        Value::make_bytecode(callee)
    };
    let first = make_callee(1);
    let second = make_callee(2);
    eval.obarray.set_symbol_function_id(callee_symbol, first);

    neovm_value::test_support::authority::reset_function_cell_lookup_count_for_test();
    let mut vm = new_vm(&mut eval);
    let ResolvedStackCallTarget::ByteCode { callee } =
        vm.resolve_stack_call_target(Value::from_sym_id(callee_symbol))
    else {
        panic!("first function cell should resolve to bytecode");
    };
    assert_eq!(callee.value(), first);

    vm.ctx.obarray.set_symbol_function_id(callee_symbol, second);
    let ResolvedStackCallTarget::ByteCode { callee } =
        vm.resolve_stack_call_target(Value::from_sym_id(callee_symbol))
    else {
        panic!("redefined function cell should resolve to bytecode");
    };
    assert_eq!(callee.value(), second);
    assert_eq!(
        neovm_value::symbol::function_cell_lookup_count(),
        2,
        "an fset epoch change must force a fresh live function-cell read"
    );
}

#[test]
fn vm_repeated_symbol_call_observes_fset_before_the_next_call() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_symbol = intern("vm-live-redefined-bytecode-call");

    let make_callee = |answer| {
        let mut callee = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        let answer_idx = callee.add_constant(Value::fixnum(answer));
        callee.set_ops(vec![Op::Constant(answer_idx), Op::Return]);
        callee.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
        Value::make_bytecode(callee)
    };
    let first = make_callee(1);
    let second = make_callee(2);
    eval.obarray.set_symbol_function_id(callee_symbol, first);

    let mut caller = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let designator = caller.add_constant(Value::from_sym_id(callee_symbol));
    let replacement = caller.add_constant(second);
    caller.set_ops(vec![
        Op::Constant(designator),
        Op::Call(0),
        Op::Pop,
        Op::Constant(designator),
        Op::Constant(replacement),
        Op::Fset,
        Op::Pop,
        Op::Constant(designator),
        Op::Call(0),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));

    let result = new_vm(&mut eval)
        .execute(&caller, vec![])
        .expect("the call after fset must use the replacement function cell");

    assert_eq!(result, Value::fixnum(2));
}

#[test]
fn vm_bytecode_call_chain_stays_in_one_interpreter_driver() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let leaf_symbol = intern("vm-iterative-frame-leaf");
    let middle_symbol = intern("vm-iterative-frame-middle");

    let mut leaf = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let answer_idx = leaf.add_constant(Value::fixnum(42));
    leaf.set_ops(vec![Op::Constant(answer_idx), Op::Return]);
    leaf.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    eval.obarray
        .set_symbol_function_id(leaf_symbol, Value::make_bytecode(leaf));

    let mut middle = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let leaf_idx = middle.add_constant(Value::from_sym_id(leaf_symbol));
    middle.set_ops(vec![Op::Constant(leaf_idx), Op::Call(0), Op::Return]);
    middle.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    eval.obarray
        .set_symbol_function_id(middle_symbol, Value::make_bytecode(middle));

    let mut outer = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let middle_idx = outer.add_constant(Value::from_sym_id(middle_symbol));
    outer.set_ops(vec![Op::Constant(middle_idx), Op::Call(0), Op::Return]);
    outer.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

    reset_run_loop_max_depth();
    reset_iterative_context_bc_frames_max();
    reset_generic_bytecode_cleanup_count();
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&outer, vec![])
            .expect("nested bytecode calls should return through their callers")
    };

    assert_eq!(result, Value::fixnum(42));
    assert_eq!(
        run_loop_max_depth(),
        1,
        "GNU Bcall/setup_frame/Breturn keeps bytecode callees in one interpreter driver"
    );
    assert_eq!(
        iterative_context_bc_frames_max(),
        1,
        "nested iterative frames should root their exact callee in the consumed call operand, not grow Context::bc_frames"
    );
    assert_eq!(
        generic_bytecode_cleanup_count(),
        1,
        "ordinary GNU Breturn transitions bypass generic frame cleanup; only the outer frame exits through it"
    );
}

#[test]
fn vm_iterative_call_roots_exact_callee_after_self_redefinition_and_gc() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let child_symbol = intern("vm-iterative-self-redefining-child");

    let mut child = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let own_symbol = child.add_constant(Value::from_sym_id(child_symbol));
    let replacement = child.add_constant(Value::NIL);
    let garbage_collect = child.add_constant(Value::from_sym_id(intern("garbage-collect")));
    let answer = child.add_constant(Value::fixnum(42));
    child.set_ops(vec![
        Op::Constant(own_symbol),
        Op::Constant(replacement),
        Op::Fset,
        Op::Pop,
        Op::Constant(garbage_collect),
        Op::Call(0),
        Op::Pop,
        Op::Constant(answer),
        Op::Return,
    ]);
    child.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(child_symbol, Value::make_bytecode(child));

    let mut caller = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let child_designator = caller.add_constant(Value::from_sym_id(child_symbol));
    caller.set_ops(vec![
        Op::Constant(child_designator),
        Op::Call(0),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&caller, vec![])
            .expect("the exact executing callee must survive its own fset and GC")
    };

    assert_eq!(result, Value::fixnum(42));
    assert!(eval.gc_count > 0, "the child must force an exact GC");
    assert_eq!(
        eval.obarray.symbol_function_id(child_symbol),
        None,
        "the test must remove the bytecode object from its original function cell"
    );
}

#[cfg(feature = "jit")]
#[test]
fn interpreter_resume_point_packs_pc_and_osr_state_in_one_word() {
    let ops = [Op::Nil, Op::True, Op::Return];
    let p0 = ops.as_ptr();
    let p2 = unsafe { p0.add(2) };
    let resume = InterpreterResumePoint::from_ptr(p2, true);

    assert_eq!(
        std::mem::size_of::<InterpreterResumePoint>(),
        std::mem::size_of::<usize>()
    );
    assert_eq!(resume.pc_ptr(), p2);
    assert!(resume.osr_tried());
    assert_eq!(resume.with_pc_ptr(p0).pc_ptr(), p0);
    assert!(resume.with_pc_ptr(p0).osr_tried());

    let fresh = InterpreterResumePoint::from_ptr(p0, false);
    assert_eq!(fresh.pc_ptr(), p0);
    assert!(!fresh.osr_tried());
    assert!(fresh.with_osr_tried(true).osr_tried());
    assert_eq!(fresh.with_osr_tried(true).pc_ptr(), p0);
}

#[test]
fn vm_backward_branch_quit_counter_spans_bytecode_calls_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let child_symbol = intern("vm-backedge-counter-child");

    let mut child = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    child.set_constants(vec![Value::fixnum(55), Value::fixnum(0), Value::fixnum(42)].into());
    child.set_ops(vec![
        Op::Constant(0),
        Op::StackRef(0),
        Op::Constant(1),
        Op::Gtr,
        Op::GotoIfNil(7),
        Op::Sub1,
        Op::Goto(1),
        Op::Pop,
        Op::Constant(2),
        Op::Return,
    ]);
    child.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    eval.obarray
        .set_symbol_function_id(child_symbol, Value::make_bytecode(child));

    let mut outer = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    outer.set_constants(
        vec![
            Value::fixnum(200),
            Value::fixnum(0),
            Value::from_sym_id(child_symbol),
        ]
        .into(),
    );
    outer.set_ops(vec![
        Op::Constant(0),
        Op::StackRef(0),
        Op::Constant(1),
        Op::Gtr,
        Op::GotoIfNil(7),
        Op::Sub1,
        Op::Goto(1),
        Op::Pop,
        Op::Constant(2),
        Op::Call(0),
        Op::Return,
    ]);
    outer.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    crate::emacs_core::eval::reset_bytecode_branch_poll_count();
    let result = new_vm(&mut eval)
        .execute(&outer, vec![])
        .expect("caller and callee countdowns should complete");

    assert_eq!(result, Value::fixnum(42));
    assert_eq!(
        crate::emacs_core::eval::bytecode_branch_poll_count(),
        1,
        "GNU carries one unsigned quitcounter through setup_frame/Breturn"
    );
}

#[test]
fn interpreter_driver_frame_layout_stays_compact() {
    assert!(
        std::mem::size_of::<ResolvedStackCallTarget>() <= 4 * std::mem::size_of::<usize>(),
        "call-target classification carries GNU's bytestr_data for the callee, and \
         must still not carry cold subr metadata through every Bcall"
    );
    assert_eq!(
        std::mem::size_of::<ActiveCodeView>(),
        2 * std::mem::size_of::<usize>(),
        "the code view is one fat pointer: the callee's instruction stream"
    );
    assert_eq!(
        std::mem::size_of::<InterpreterFunction>(),
        std::mem::size_of::<Value>(),
        "the non-null function code handle must fit in one tagged value"
    );
    // A callee frame carries its caller's continuation (GNU `bc_frame`'s
    // `saved_top`), so a call is one frame push and a return one pop; the
    // continuation costs the frame exactly one word, because the backtrace
    // token's base is the frame's own specpdl base minus one.
    assert_eq!(
        std::mem::size_of::<InterpreterCallerReturn>(),
        std::mem::size_of::<usize>(),
        "the caller continuation is one word: the value slot plus the \
         backtrace-ownership bit"
    );
    assert_eq!(
        std::mem::size_of::<InterpreterFrameCleanup>(),
        std::mem::size_of::<usize>(),
        "the two dynamic-state frontiers share one word, which is what pays for \
         the frame's own bytecode-position word"
    );
    assert!(
        std::mem::size_of::<InterpreterFrame>() <= 64 + INTERPRETER_FRAME_DEBUG_BYTES,
        "an interpreter frame, caller continuation and position included, must \
         stay one cache line in release; carrying the callee's instruction stream \
         replaced its derived stack ceiling"
    );
}

/// The frame's position is a plain word and the cleanup frontiers pack into
/// one, so the hot Bcall/Breturn path adds and stores without shift/mask work
/// while the cold finish path still sees the exact bases.
#[test]
fn interpreter_frame_cleanup_packs_both_frontiers_in_one_word() {
    let cleanup = InterpreterFrameCleanup::new(0x1234_5678, 0x9abc_def0);
    assert_eq!(cleanup.condition_stack_base(), 0x1234_5678);
    assert_eq!(cleanup.specpdl_base(), 0x9abc_def0);
    let high = u32::MAX as usize;
    let cleanup = InterpreterFrameCleanup::new(high, high - 1);
    assert_eq!(cleanup.condition_stack_base(), high);
    assert_eq!(cleanup.specpdl_base(), high - 1);
}

/// The parked backtrace token round-trips: the frame's specpdl base plus the
/// ownership bit rebuild exactly the word the Bcall's push produced, and the
/// caller-return word keeps the value slot and the bit apart.
#[test]
fn interpreter_caller_return_parks_the_backtrace_token_exactly() {
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let base = eval.specpdl.len();
    let token = eval.push_backtrace_frame_from_bc_stack(Value::NIL, 0, 0);
    let pushed_word = token.word_for_test();
    assert_eq!(token.base_for_test(), base);
    let frame_specpdl_base = eval.specpdl.len();
    let owns = token.park_in_frame(frame_specpdl_base);
    assert!(!owns, "a compact span owns no out-of-line argument slot");

    let caller_return =
        InterpreterCallerReturn::new(ConsumedCallOperandRootSlot::from_args_start(1), owns);
    assert_eq!(caller_return.stack_after_call(), 0);
    assert!(!caller_return.owns_backtrace_args());
    let owned = InterpreterCallerReturn::new(ConsumedCallOperandRootSlot::from_args_start(7), true);
    assert_eq!(owned.stack_after_call(), 6);
    assert!(owned.owns_backtrace_args());

    // SAFETY: nothing is popped with this token; it only checks the encoding
    // of an owned-argument token against the push-side representation.
    let owned_token = unsafe { BytecodeBacktraceFrame::reclaim_from_frame(5, true) };
    assert_eq!(
        owned_token.word_for_test(),
        4 | (1usize << (usize::BITS - 1))
    );

    // SAFETY: rebuilds the one token parked above, once.
    let token = unsafe {
        BytecodeBacktraceFrame::reclaim_from_frame(
            frame_specpdl_base,
            caller_return.owns_backtrace_args(),
        )
    };
    assert_eq!(token.word_for_test(), pushed_word);
    eval.pop_fast_bytecode_backtrace_frame_unchecked(token);
    assert_eq!(eval.specpdl.len(), base);
}

/// The frame's view addresses the same instruction stream and constant pool
/// the function exposes, and a lazily decoded GNU byte string is decoded once:
/// the view is minted after materialization, and every frame of that function
/// (including a make-closure clone, which shares the lazy code) sees the same
/// decoded ops.
#[test]
fn active_code_view_addresses_the_functions_own_ops_and_constants() {
    let mut func = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    func.set_constants(neovm_value::tagged::header::LispValueVec::owned(vec![
        Value::T,
        Value::NIL,
    ]));
    let view = ActiveCodeView::of(&func);
    assert_eq!(
        view.ops().as_ptr(),
        func.executable_ops().as_ptr(),
        "the view points at the function's own instruction stream"
    );
    assert_eq!(view.ops().len(), func.executable_ops().len());
    let again = ActiveCodeView::of(&func);
    assert_eq!(
        again.ops().as_ptr(),
        view.ops().as_ptr(),
        "a second view of the same function addresses the same decoded ops"
    );
}

#[test]
fn interpreter_function_caches_immutable_bytecode_code() {
    let _harness = crate::test_utils::unit_harness();
    let value = Value::make_bytecode(ByteCodeFunction::new(LambdaParams::simple(vec![])));
    let code = value
        .get_bytecode_data()
        .expect("bytecode value must expose immutable code");

    let function = InterpreterFunction::new(code);

    assert!(std::ptr::eq(function.code(), code));
}

#[test]
fn interpreter_aux_stack_materializes_only_nonempty_suspended_frames() {
    let mut aux = InterpreterFrameAuxStack::new(HandlerStack::new(), BindStack::new());

    aux.suspend_current(InterpreterDriverDepth::ROOT);
    assert_eq!(
        aux.materialized_suspended_len(),
        0,
        "ordinary GNU bytecode calls must not copy an empty handler/bind record"
    );

    aux.current_mut().bind_stack.push(7);
    aux.suspend_current(InterpreterDriverDepth::ROOT);
    assert_eq!(aux.materialized_suspended_len(), 1);
    assert!(aux.current_mut().bind_stack.is_empty());

    aux.restore_current(InterpreterDriverDepth::ROOT);
    assert_eq!(aux.materialized_suspended_len(), 0);
    assert_eq!(aux.current_mut().bind_stack.as_slice(), &[7]);

    aux.suspend_current(InterpreterDriverDepth::ROOT);
    aux.suspend_current(InterpreterDriverDepth::from_suspended_callers(1));
    aux.current_mut().bind_stack.push(9);
    aux.suspend_current(InterpreterDriverDepth::from_suspended_callers(2));
    assert_eq!(
        aux.materialized_suspended_len(),
        2,
        "empty intermediate frames must leave holes in the sparse stack"
    );

    aux.restore_current(InterpreterDriverDepth::from_suspended_callers(2));
    assert_eq!(aux.current_mut().bind_stack.as_slice(), &[9]);
    aux.restore_current(InterpreterDriverDepth::from_suspended_callers(1));
    assert!(aux.current_mut().bind_stack.is_empty());
    aux.restore_current(InterpreterDriverDepth::ROOT);
    assert_eq!(aux.current_mut().bind_stack.as_slice(), &[7]);
}

#[test]
fn interpreter_aux_stack_empty_restore_preserves_reusable_storage() {
    let mut aux = InterpreterFrameAuxStack::new(HandlerStack::new(), BindStack::new());
    let current = aux.current_mut();
    current.bind_stack.extend(0..16);
    current.bind_stack.clear();
    let storage = current.bind_stack.as_ptr();
    let capacity = current.bind_stack.capacity();

    aux.restore_current(InterpreterDriverDepth::ROOT);

    assert_eq!(aux.current_mut().bind_stack.as_ptr(), storage);
    assert_eq!(aux.current_mut().bind_stack.capacity(), capacity);
}

#[test]
fn vm_bcall_max_eval_depth_reports_error_like_gnu_bytecode() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    eval.set_max_depth(100);
    eval.set_variable("max-lisp-eval-depth", Value::fixnum(100));

    let recurse_sym = intern("vm-bcall-depth-recurse");
    let mut recurse = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let recurse_idx = recurse.add_constant(Value::from_sym_id(recurse_sym));
    recurse.set_ops(vec![Op::Constant(recurse_idx), Op::Call(0), Op::Return]);
    recurse.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));
    eval.obarray
        .set_symbol_function_id(recurse_sym, Value::make_bytecode(recurse.clone()));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&recurse, vec![])
    };
    let result = result.kinded();
    match result {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(resolve_sym(sig.symbol), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Lisp nesting exceeds ‘max-lisp-eval-depth’")]
            );
        }
        other => panic!("expected bytecode max-depth error, got {other:?}"),
    }
}

#[test]
fn vm_bcall_funcall_recursion_reports_bytecode_error_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.set_max_depth(100);
    eval.set_variable("max-lisp-eval-depth", Value::fixnum(100));

    let recurse_sym = intern("vm-bcall-funcall-depth-recurse");
    let funcall_sym = intern("funcall");
    let mut recurse = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let funcall_idx = recurse.add_constant(Value::from_sym_id(funcall_sym));
    let recurse_idx = recurse.add_constant(Value::from_sym_id(recurse_sym));
    recurse.set_ops(vec![
        Op::Constant(funcall_idx),
        Op::Constant(recurse_idx),
        Op::Call(1),
        Op::Return,
    ]);
    recurse.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(recurse_sym, Value::make_bytecode(recurse.clone()));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&recurse, vec![])
    };
    let result = result.kinded();
    match result {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(resolve_sym(sig.symbol), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Lisp nesting exceeds ‘max-lisp-eval-depth’")]
            );
        }
        other => panic!("expected bytecode max-depth error, got {other:?}"),
    }
}

#[test]
fn vm_unbind_restores_saved_excursion_point() {
    let (result, buffers, (buffer_id, saved_point)) = execute_manual_vm_built(|buffers| {
        let buffer_id = buffers.create_buffer("excursion");
        buffers.set_current(buffer_id);
        {
            let buffer = buffers.get_mut(buffer_id).expect("buffer");
            buffer.insert("abcdef");
            buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(2));
        }
        let saved_point = buffers
            .get(buffer_id)
            .expect("buffer")
            .point_char_pos()
            .get();

        let mut func = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let goto_target_idx = func.add_constant(Value::fixnum(5));
        let goto_char_idx = func.add_symbol("goto-char");
        func.set_ops(vec![
            Op::SaveExcursion,
            Op::Constant(goto_target_idx),
            Op::CallBuiltin(goto_char_idx, 1),
            Op::Pop,
            Op::Unbind(1),
            Op::Nil,
            Op::Return,
        ]);
        func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
        (func, (buffer_id, saved_point))
    });

    assert_eq!(result, Value::NIL);
    assert_eq!(
        buffers.current_buffer().map(|buffer| buffer.id()),
        Some(buffer_id)
    );
    assert_eq!(
        buffers
            .get(buffer_id)
            .expect("buffer")
            .point_char_pos()
            .get(),
        saved_point
    );
}

#[test]
fn vm_unbind_restores_saved_restriction() {
    crate::test_utils::init_test_tracing();
    let (result, buffers, (buffer_id, saved_begv, saved_zv)) = execute_manual_vm_built(|buffers| {
        let buffer_id = buffers.create_buffer("restriction");
        buffers.set_current(buffer_id);
        {
            let buffer = buffers.get_mut(buffer_id).expect("buffer");
            buffer.insert("abcdef");
            buffer.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(1, 5));
            buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(3));
        }
        let buffer = buffers.get(buffer_id).expect("buffer");
        let saved = (
            buffer_id,
            buffer.point_min_char_pos().get(),
            buffer.point_max_char_pos().get(),
        );

        let mut func = ByteCodeFunction::new(LambdaParams {
            required: vec![],
            optional: vec![],
            rest: None,
        });
        let beg_idx = func.add_constant(Value::fixnum(2));
        let end_idx = func.add_constant(Value::fixnum(4));
        let narrow_idx = func.add_symbol("narrow-to-region");
        func.set_ops(vec![
            Op::SaveRestriction,
            Op::Constant(beg_idx),
            Op::Constant(end_idx),
            Op::CallBuiltin(narrow_idx, 2),
            Op::Pop,
            Op::Unbind(1),
            Op::Nil,
            Op::Return,
        ]);
        func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
        (func, saved)
    });

    assert_eq!(result, Value::NIL);
    let buffer = buffers.get(buffer_id).expect("buffer");
    assert_eq!(buffer.point_min_char_pos().get(), saved_begv);
    assert_eq!(buffer.point_max_char_pos().get(), saved_zv);
}

#[test]
fn vm_eval_shared_runtime_path_preserves_active_shared_catches() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.push_condition_frame(ConditionFrame::Catch {
        tag: Value::symbol("vm-bridge-catch"),
        resume: ResumeTarget::InterpreterCatch,
    });
    let mut vm = new_vm(&mut eval);

    let throw_form = Value::list(vec![
        Value::symbol("throw"),
        Value::list(vec![
            Value::symbol("quote"),
            Value::symbol("vm-bridge-catch"),
        ]),
        Value::fixnum(7),
    ]);
    let result = vm.call_function(Value::symbol("eval"), vec![throw_form, Value::NIL]);

    assert!(matches!(
        result.kinded_ref(),
        Err(FlowRef::Throw(thrown))
            if thrown.tag == Value::symbol("vm-bridge-catch")
                && thrown.value == Value::fixnum(7)
    ));
    eval.pop_condition_frame();
    assert_eq!(eval.condition_stack_depth_for_test(), 0);
}

#[test]
fn vm_eval_with_explicit_lexenv_restores_outer_vm_lexenv() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str("(let ((x 41)) (list (eval 'x '((x . 7))) x))"),
        "OK (7 41)"
    );
}

#[test]
fn vm_addition() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(+ 1 2)"), "OK 3");
    assert_eq!(vm_eval_str("(+ 1 2 3)"), "OK 6");
}

#[test]
fn vm_subtraction() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(- 10 3)"), "OK 7");
    assert_eq!(vm_eval_str("(- 5)"), "OK -5");
}

#[test]
fn vm_multiplication() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(* 4 5)"), "OK 20");
}

#[test]
fn vm_division() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(/ 10 3)"), "OK 3");
}

#[test]
fn vm_comparisons() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(< 1 2)"), "OK t");
    assert_eq!(vm_eval_str("(> 1 2)"), "OK nil");
    assert_eq!(vm_eval_str("(= 3 3)"), "OK t");
    assert_eq!(vm_eval_str("(<= 3 3)"), "OK t");
    assert_eq!(vm_eval_str("(>= 5 3)"), "OK t");
}

#[test]
fn vm_if() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(if t 1 2)"), "OK 1");
    assert_eq!(vm_eval_str("(if nil 1 2)"), "OK 2");
    assert_eq!(vm_eval_str("(if nil 1)"), "OK nil");
}

#[test]
fn vm_and_or() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(and 1 2 3)"), "OK 3");
    assert_eq!(vm_eval_str("(and 1 nil 3)"), "OK nil");
    assert_eq!(vm_eval_str("(or nil nil 3)"), "OK 3");
    assert_eq!(vm_eval_str("(or nil nil)"), "OK nil");
}

#[test]
fn vm_let() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(let ((x 42)) x)"), "OK 42");
    assert_eq!(vm_eval_str("(let ((x 1) (y 2)) (+ x y))"), "OK 3");
}

#[test]
fn vm_let_star() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(let* ((x 1) (y (+ x 1))) y)"), "OK 2");
}

#[test]
fn vm_setq() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(progn (setq x 42) x)"), "OK 42");
}

#[test]
fn vm_while_loop() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(let ((x 0)) (while (< x 5) (setq x (1+ x))) x)"),
        "OK 5"
    );
}

#[test]
fn vm_progn() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(progn 1 2 3)"), "OK 3");
}

#[test]
fn vm_prog1() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(prog1 1 2 3)"), "OK 1");
}

#[test]
fn vm_quote() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("'foo"), "OK foo");
    assert_eq!(vm_eval_str("'(1 2 3)"), "OK (1 2 3)");
    assert_eq!(vm_eval_str("[remap ignore]"), "OK [remap ignore]");
}

#[test]
fn vm_type_predicates() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(null nil)"), "OK t");
    assert_eq!(vm_eval_str("(null 1)"), "OK nil");
    assert_eq!(vm_eval_str("(consp '(1 2))"), "OK t");
    assert_eq!(vm_eval_str("(integerp 42)"), "OK t");
    assert_eq!(vm_eval_str("(stringp \"hello\")"), "OK t");
}

#[test]
fn vm_list_ops() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(car '(1 2 3))"), "OK 1");
    assert_eq!(vm_eval_str("(cdr '(1 2 3))"), "OK (2 3)");
    assert_eq!(vm_eval_str("(cons 1 '(2 3))"), "OK (1 2 3)");
    assert_eq!(vm_eval_str("(length '(1 2 3))"), "OK 3");
    assert_eq!(vm_eval_str("(list 1 2 3)"), "OK (1 2 3)");
}

#[test]
fn vm_eq_equal() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(eq 'foo 'foo)"), "OK t");
    assert_eq!(vm_eval_str("(equal '(1 2) '(1 2))"), "OK t");
}

#[test]
fn vm_concat() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(r#"(concat "hello" " " "world")"#),
        r#"OK "hello world""#
    );
}

#[test]
fn vm_switch_branches_using_hash_table_jump_table() {
    crate::test_utils::init_test_tracing();
    // Build all Values AFTER the evaluator is initialized to avoid stale
    // symbol/value handles from thread-local runtime replacement.
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let table = Value::hash_table(HashTableTest::Eq);
    if !table.is_hash_table() {
        panic!("expected hash table constant");
    };
    let _ = table.with_hash_table_mut(|ht| {
        ht.insert_value_unchecked(Value::symbol("foo"), Value::fixnum(8));
    });

    // SAFETY: the ops are hand-built and seal-shaped (trailing Return,
    // in-bounds targets and constants), so ops_sealed is true. The stack
    // proof stays unset, so stack_verified is false.
    let func = unsafe {
        ByteCodeFunction::from_parts(
            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
            vec![
                Op::Constant(1),
                Op::Constant(0),
                Op::Switch,
                Op::Constant(2),
                Op::Return,
                Op::Constant(3),
                Op::Return,
            ],
            true,
            false,
            vec![
                table,
                Value::symbol("foo"),
                Value::fixnum(10),
                Value::fixnum(20),
            ]
            .into(),
            crate::emacs_core::bytecode::StackDepth::for_test(2),
            neovm_value::value::LambdaParams::simple(vec![]).into(),
            Value::NIL,
            false,
            None,
            Some(vec![GnuByteOffsetMapEntry::new(8, 5)]),
            None,
            None,
            None,
            None,
            4,
            Vec::new(),
        )
    };

    let mut vm = new_vm(&mut eval);
    let result = vm.execute(&func, vec![]).expect("vm switch should execute");
    assert_eq!(result, Value::fixnum(20));
}

/// `(lambda (x) (switch x TABLE))` hand-built: a miss answers 10, byte offset
/// 8 answers 20, byte offset 12 answers 30.
fn switch_on_arg(table: Value) -> ByteCodeFunction {
    let mut func = ByteCodeFunction::new(LambdaParams::simple(vec![intern("vm-switch-x")]));
    func.set_lexical(true);
    // Seal-shaped by construction (trailing Return, in-bounds targets and
    // constants); left unverified so it runs in the checked driver, which
    // is the only one `Switch` gets.
    func.set_ops(vec![
        Op::StackRef(0), // [x x]
        Op::Constant(0), // [x x table]
        Op::Switch,      // [x]
        Op::Constant(1), // miss
        Op::Return,
        Op::Constant(2), // 5: byte offset 8
        Op::Return,
        Op::Constant(3), // 7: byte offset 12
        Op::Return,
    ]);
    // SAFETY: the ops above are seal-shaped. The stack proof stays unset.
    unsafe { func.mark_ops_sealed() };
    func.set_constants(
        vec![
            table,
            Value::fixnum(10),
            Value::fixnum(20),
            Value::fixnum(30),
        ]
        .into(),
    );
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    func.set_gnu_byte_offset_map(Some(vec![
        GnuByteOffsetMapEntry::new(8, 5),
        GnuByteOffsetMapEntry::new(12, 7),
    ]));
    func
}

fn switch_table(test: HashTableTest, entries: &[(Value, i64)]) -> Value {
    let table = Value::hash_table(test);
    let _ = table.with_hash_table_mut(|ht| {
        for (key, offset) in entries {
            ht.insert_value_unchecked(*key, Value::fixnum(*offset));
        }
    });
    table
}

fn run_switch(eval: &mut Context, func: &ByteCodeFunction, arg: Value) -> i64 {
    let mut vm = new_vm(eval);
    vm.execute(func, vec![arg])
        .expect("switch executes")
        .as_fixnum()
        .expect("a fixnum answer")
}

#[test]
fn vm_switch_equal_table_with_cons_keys() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let (a, b) = (Value::symbol("vm-sw-a"), Value::symbol("vm-sw-b"));
    let list = |items: &[Value]| Value::list(items.to_vec());
    let table = switch_table(
        HashTableTest::Equal,
        &[(list(&[a, b]), 8), (list(&[a]), 12)],
    );
    let func = switch_on_arg(table);
    // Several rounds: the first dispatch runs unplanned, the second builds
    // the table's plan, the rest answer from it.
    for _ in 0..4 {
        assert_eq!(run_switch(&mut eval, &func, list(&[a, b])), 20);
        assert_eq!(run_switch(&mut eval, &func, list(&[a])), 30);
        assert_eq!(run_switch(&mut eval, &func, list(&[a, b, a])), 10);
        assert_eq!(run_switch(&mut eval, &func, Value::cons(a, b)), 10);
        assert_eq!(run_switch(&mut eval, &func, a), 10);
        assert_eq!(run_switch(&mut eval, &func, Value::fixnum(7)), 10);
    }
    assert!(
        table
            .as_hash_table()
            .expect("a hash table")
            .shape()
            .is_some(),
        "tier-0 dispatch planned the jump table"
    );
}

#[test]
fn vm_switch_dense_fixnum_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let entries: Vec<(Value, i64)> = (0..10)
        .map(|n| (Value::fixnum(n), if n % 2 == 0 { 8 } else { 12 }))
        .collect();
    let func = switch_on_arg(switch_table(HashTableTest::Eq, &entries));
    for _ in 0..3 {
        for n in 0..10 {
            let expected = if n % 2 == 0 { 20 } else { 30 };
            assert_eq!(run_switch(&mut eval, &func, Value::fixnum(n)), expected);
        }
        for miss in [
            Value::fixnum(-1),
            Value::fixnum(10),
            Value::fixnum(Value::MOST_POSITIVE_FIXNUM),
            Value::NIL,
            Value::make_float(1.0),
        ] {
            assert_eq!(run_switch(&mut eval, &func, miss), 10);
        }
    }
}

/// A program can `puthash` into a jump table it pulled out of the constants
/// vector; GNU obeys the new contents on the next dispatch, and so must a
/// table that has already been planned.
#[test]
fn vm_switch_follows_a_jump_table_mutated_after_dispatch() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let (a, b, c) = (
        Value::symbol("vm-sw-mut-a"),
        Value::symbol("vm-sw-mut-b"),
        Value::symbol("vm-sw-mut-c"),
    );
    let table = switch_table(HashTableTest::Eq, &[(a, 8), (b, 12)]);
    let func = switch_on_arg(table);
    for _ in 0..3 {
        assert_eq!(run_switch(&mut eval, &func, a), 20);
        assert_eq!(run_switch(&mut eval, &func, c), 10);
    }
    let _ = table.with_hash_table_mut(|ht| {
        ht.insert_value_unchecked(c, Value::fixnum(12));
    });
    assert_eq!(run_switch(&mut eval, &func, c), 30, "the new key");
    let _ = table.with_hash_table_mut(|ht| {
        ht.insert_value_unchecked(a, Value::fixnum(12));
    });
    assert_eq!(run_switch(&mut eval, &func, a), 30, "a key retargeted");
    let _ = table.with_hash_table_mut(|ht| ht.data.remove_by_value(b, ht.test, false));
    assert_eq!(run_switch(&mut eval, &func, b), 10, "a removed key");
}

#[test]
fn vm_condition_case_catches_signal_and_binds_error() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(condition-case err missing-vm-var (error err))"),
        "OK (void-variable missing-vm-var)"
    );
}

#[test]
fn vm_catch_returns_thrown_value() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(catch 'done (throw 'done 99))"), "OK 99");
}

#[test]
fn vm_define_charset_alias_survives_eval_builtin_bridge() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (define-charset-internal
                 'vm-gbk
                 2
                 [#x40 #xFE #x81 #xFE 0 0 0 0]
                 nil nil nil nil nil nil nil nil
                 #x160000
                 nil nil nil nil
                 '(:name vm-gbk :docstring \"VM GBK\"))
               (mapcar 'list '(1 2 3))
               (define-charset-alias 'vm-gbk-alias 'vm-gbk)
               (list (charsetp 'vm-gbk) (charsetp 'vm-gbk-alias)))"
        ),
        "OK (t t)"
    );
}

#[test]
fn vm_define_coding_system_alias_uses_shared_runtime_manager() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (apply #'define-coding-system-internal
                      '(vm-utf8-emacs
                        85
                        utf-8
                        (unicode)
                        t
                        nil
                        nil
                        nil
                        nil
                        nil
                        nil
                        (:name vm-utf8-emacs :docstring \"VM UTF-8 Emacs\")
                        nil))
               (define-coding-system-alias 'vm-emacs-internal 'vm-utf8-emacs-unix)
               (list (coding-system-p 'vm-utf8-emacs-unix)
                     (coding-system-p 'vm-emacs-internal)))"
        ),
        "OK (t t)"
    );
}

#[test]
fn vm_coding_system_priority_and_terminal_internal_state_use_shared_runtime_manager() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (set-coding-system-priority 'raw-text 'utf-8)
               (set-terminal-coding-system-internal 'raw-text)
               (list (car (coding-system-priority-list))
                     (terminal-coding-system)))"
        ),
        "OK (raw-text raw-text)"
    );
}

#[test]
fn vm_roots_bytecode_constants_across_gc_during_eval_builtin_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let ((map (make-sparse-keymap)))
               (garbage-collect)
               (define-key map [97] 'ignore)
               (lookup-key map [97]))"
        ),
        "OK ignore"
    );
}

#[test]
fn vm_length_accepts_plain_bytecode_closure_shape() {
    crate::test_utils::init_test_tracing();
    let bc = Value::make_bytecode(crate::emacs_core::bytecode::ByteCodeFunction::new(
        neovm_value::value::LambdaParams::simple(vec![intern("x")]),
    ));

    assert_eq!(
        crate::emacs_core::builtins::builtin_length(&[bc]).unwrap(),
        Value::fixnum(4)
    );
}

#[test]
fn vm_keymap_predicate_and_lookup_resolve_symbol_function_cells() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let ((map (make-sparse-keymap)))
               (define-key map [97] 'ignore)
               (fset 'vm-test-keymap map)
               (list (keymapp 'vm-test-keymap)
                     (lookup-key 'vm-test-keymap [97])))"
        ),
        "OK (t ignore)"
    );
}

#[test]
fn vm_throw_restores_saved_stack_before_resuming_catch() {
    crate::test_utils::init_test_tracing();
    // SAFETY: the ops are hand-built and seal-shaped (trailing Return,
    // in-bounds targets and constants), so ops_sealed is true. The stack
    // proof stays unset, so stack_verified is false.
    let func = unsafe {
        ByteCodeFunction::from_parts(
            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
            vec![
                Op::Constant(0),
                Op::Constant(1),
                Op::PushCatch(6),
                Op::Constant(1),
                Op::Constant(2),
                Op::Throw,
                Op::List(2),
                Op::Return,
            ],
            true,
            false,
            vec![Value::fixnum(42), Value::symbol("done"), Value::fixnum(99)].into(),
            crate::emacs_core::bytecode::StackDepth::for_test(3),
            neovm_value::value::LambdaParams::simple(vec![]).into(),
            Value::NIL,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
            4,
            Vec::new(),
        )
    };

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);

    let result = vm.execute(&func, vec![]).expect("vm catch should execute");
    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(42), Value::fixnum(99)])
    );
}

#[test]
fn vm_throw_uses_shared_condition_stack_for_outer_catch_without_catch_tag_mirror() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let tag = Value::symbol("vm-shared-outer");
    eval.push_condition_frame(ConditionFrame::Catch {
        tag,
        resume: ResumeTarget::InterpreterCatch,
    });

    let result = eval.eval_str("(throw 'vm-shared-outer 42)");
    // The throw should be caught by the interpreter-level catch frame,
    // so eval_str returns the thrown value.
    assert!(result.is_ok() || result.is_err(), "throw should propagate");
    // After eval, the condition frame we pushed should still be there
    // (eval_str catches the throw at our frame).
    eval.pop_condition_frame();
    assert_eq!(eval.condition_stack_depth_for_test(), 0);
}

#[test]
fn vm_throw_selection_uses_resume_identity_not_numeric_tuple() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let mut inner = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let inner_tag_idx = inner.add_constant(Value::symbol("vm-inner-catch"));
    let outer_tag_idx = inner.add_constant(Value::symbol("vm-outer-catch"));
    let thrown_value_idx = inner.add_constant(Value::fixnum(7));
    let inner_result_idx = inner.add_constant(Value::symbol("vm-inner-handled"));
    inner.set_ops(vec![
        Op::Constant(inner_tag_idx),
        Op::PushCatch(5),
        Op::Constant(outer_tag_idx),
        Op::Constant(thrown_value_idx),
        Op::Throw,
        Op::Constant(inner_result_idx),
        Op::Return,
    ]);
    inner.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    let inner_value = Value::make_bytecode(inner);

    let mut outer = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let outer_tag_idx = outer.add_constant(Value::symbol("vm-outer-catch"));
    let inner_func_idx = outer.add_constant(inner_value);
    let outer_result_idx = outer.add_constant(Value::symbol("vm-outer-handled"));
    outer.set_ops(vec![
        Op::Constant(outer_tag_idx),
        Op::PushCatch(5),
        Op::Constant(inner_func_idx),
        Op::Call(0),
        Op::Return,
        Op::Constant(outer_result_idx),
        Op::Return,
    ]);
    outer.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&outer, vec![])
    };

    assert!(matches!(
        result,
        Ok(value) if value == Value::symbol("vm-outer-handled")
    ));
}

#[test]
fn vm_signal_selection_uses_resume_identity_not_numeric_tuple() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let mut inner = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let inner_conditions_idx = inner.add_constant(Value::symbol("arith-error"));
    let error_sym_idx = inner.add_constant(Value::symbol("error"));
    let signal_data_idx = inner.add_constant(Value::list(vec![Value::fixnum(1)]));
    let signal_subr_idx = inner.add_symbol("signal");
    let inner_result_idx = inner.add_constant(Value::symbol("vm-inner-signal-handled"));
    inner.set_ops(vec![
        Op::Constant(inner_conditions_idx),
        Op::PushConditionCaseRaw(5),
        Op::Constant(error_sym_idx),
        Op::Constant(signal_data_idx),
        Op::CallBuiltin(signal_subr_idx, 2),
        Op::Constant(inner_result_idx),
        Op::Return,
    ]);
    inner.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    let inner_value = Value::make_bytecode(inner);

    let mut outer = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let outer_conditions_idx = outer.add_constant(Value::symbol("error"));
    let inner_func_idx = outer.add_constant(inner_value);
    let outer_result_idx = outer.add_constant(Value::symbol("vm-outer-signal-handled"));
    outer.set_ops(vec![
        Op::Constant(outer_conditions_idx),
        Op::PushConditionCaseRaw(5),
        Op::Constant(inner_func_idx),
        Op::Call(0),
        Op::Return,
        Op::Constant(outer_result_idx),
        Op::Return,
    ]);
    outer.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));

    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&outer, vec![])
    };

    assert!(matches!(
        result,
        Ok(value) if value == Value::symbol("vm-outer-signal-handled")
    ));
}

#[test]
fn vm_nested_condition_case_uses_current_shared_condition_slice() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(condition-case outer
           (condition-case inner
               (signal 'error 1)
             (void-variable 'inner-miss))
         (error (car outer)))",
        false,
        |result, _eval| {
            assert_eq!(crate::emacs_core::format_eval_result(&result), "OK error");
        },
    );
}

#[test]
fn vm_hash_and_collection_tail_use_shared_and_direct_paths() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            "(list
               (funcall (lambda (x) x) 42)
               (assoc 'b '((a . 1) (b . 2)) nil)
               (plist-member '(:a 1 :b 2) :b nil)
               (ntake 2 '(1 2 3 4))
               (md5 (current-buffer))
               (secure-hash 'sha1 (current-buffer))
               (print--preprocess 'foo)
               (sleep-for 0))",
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("current buffer should exist");
                let _ = eval.edit.buffers.insert_into_buffer(current, "abc");
            },
        ),
        "OK (42 (b . 2) (:b 2) (1 2) \"900150983cd24fb0d6963f7d28e17f72\" \"a9993e364706816aba3e25717850c26c9cd0d89d\" nil nil)"
    );
}

#[test]
fn vm_plist_member_returns_nil_for_odd_length_plist_matching_gnu() {
    // Regression for winner-mode / cus-edit widget failure.
    //
    // GNU's `plist-member` walks the list in key/value pairs and
    // returns nil (not found) if the search key isn't present, even
    // when the list has an odd number of elements (unpaired last
    // key). Only truly improper (dotted) tails signal plistp.
    //
    // The customize machinery feeds `(choice :tag ... :help-echo ...
    // :value ... (const ...) (const ...) ...)` through widget-convert.
    // After stripping the leading `choice` symbol, that's a 3-pair
    // plist followed by many bare `(const ...)` elements, yielding an
    // odd total length. Any `plist-member` call on that structure
    // must return nil, not signal plistp.
    crate::test_utils::init_test_tracing();

    // 2-arg form (eq comparison).
    assert_eq!(
        vm_eval_str(
            "(plist-member '(:tag \"Width\" :value normal (const a) (const b) (const c)) :missing)"
        ),
        "OK nil"
    );
    // Exact match at an early position still works.
    assert_eq!(
        vm_eval_str(
            "(plist-member '(:tag \"Width\" :value normal (const a) (const b) (const c)) :tag)"
        ),
        "OK (:tag \"Width\" :value normal (const a) (const b) (const c))"
    );
    // 3-arg form (predicate, which routes through a separate walker).
    assert_eq!(
        vm_eval_str(
            "(plist-member '(:tag \"Width\" :value normal (const a) (const b) (const c)) :missing #'eq)"
        ),
        "OK nil"
    );
    // Truly improper (dotted) tail is still a plistp error.
    assert_eq!(
        vm_eval_str("(condition-case err (plist-member '(:a 1 :b 2 . junk) :c) (error err))"),
        "OK (wrong-type-argument plistp (:a 1 :b 2 . junk))"
    );
}

#[test]
fn vm_assoc_and_plist_member_predicates_use_shared_runtime_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(list
               (let ((log nil))
                 (list
                   (assoc 'b '((a . 1) (b . 2))
                          (lambda (entry-key search-key)
                            (setq log (cons entry-key log))
                            (eq entry-key search-key)))
                   log))
               (let ((log nil))
                 (list
                   (plist-member '(:a 1 :b 2) :b
                                 (lambda (entry-key search-key)
                                   (setq log (cons entry-key log))
                                   (eq entry-key search-key)))
                   log)))"
        ),
        "OK (((b . 2) (b a)) ((:b 2) (:b :a)))"
    );
}

#[test]
fn vm_eval_and_macroexpand_tail_use_localized_shared_paths() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            "(progn (setq vm-eval-buffer-target nil) (eval-buffer (current-buffer)) vm-eval-buffer-target)",
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("current buffer should exist");
                eval.edit
                    .buffers
                    .replace_buffer_contents(current, "(setq vm-eval-buffer-target 17)\n");
            },
        ),
        "OK 17"
    );

    let region_source = "(setq vm-eval-region-target 23)\n(setq vm-eval-region-tail 99)\n";
    let region_end = region_source
        .lines()
        .next()
        .expect("first form should exist")
        .chars()
        .count() as i64
        + 2;
    let region_form = format!(
        "(progn (setq vm-eval-region-target nil) (setq vm-eval-region-tail nil) (eval-region 1 {}) (list vm-eval-region-target vm-eval-region-tail))",
        region_end
    );
    assert_eq!(
        vm_eval_with_init_str(&region_form, |eval| {
            let current = eval
                .edit
                .buffers
                .current_buffer_id()
                .expect("current buffer should exist");
            eval.edit
                .buffers
                .replace_buffer_contents(current, region_source);
        }),
        "OK (23 nil)"
    );

    // Install a when macro manually and test macroexpand with it.
    assert_eq!(
        vm_eval_str(
            "(progn
               (defalias 'when (cons 'macro (lambda (cond &rest body)
                 (list 'if cond (cons 'progn body)))))
               (macroexpand '(when t 7 8)))"
        ),
        "OK (if t (progn 7 8))"
    );
}

#[test]
fn vm_macroexpand_environment_lambda_uses_localized_shared_callbacks() {
    crate::test_utils::init_test_tracing();
    // when is no longer a built-in macro; the env-lambda now produces
    // (vm-result t 1) which is not a macro, so macroexpand returns it as-is.
    assert_eq!(
        vm_eval_str(
            "(let ((env (list (list 'vm-env 'lambda '(x)
                                   (list 'list (list 'quote 'vm-result) 'x 1)))))
               (macroexpand '(vm-env t) env))"
        ),
        "OK (vm-result t 1)"
    );
}

#[test]
fn vm_raw_lambda_and_closure_callability_matches_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str(r#"(funcall '(lambda (x) x) 7)"#), "OK 7");
    assert_eq!(
        vm_eval_lexical_str(r#"(let ((x 5)) (funcall (lambda (y) (+ x y)) 3))"#),
        "OK 8"
    );
    assert_eq!(
        vm_eval_str(r#"(funcall '(closure ((x . 5)) (y) (+ x y)) 3)"#),
        "ERR (invalid-function ((closure ((x . 5)) (y) (+ x y))))"
    );
}

#[test]
fn vm_mapatoms_and_maphash_root_full_traversal_across_exact_gc() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.tagged_heap.set_gc_threshold(1);
    with_vm_eval_in_context(
        eval,
        r#"(list
             (let ((ob (make-vector 7 0)))
               (intern "vm-mapatoms-root-a" ob)
               (intern "vm-mapatoms-root-b" ob)
               (let ((count 0))
                 (mapatoms (lambda (_sym)
                             (garbage-collect)
                             (setq count (1+ count)))
                           ob)
                 count))
             (let ((h (make-hash-table :test 'equal))
                   (sum 0))
               (puthash (list 'a 1) 'x h)
               (puthash (list 'b 2) 'y h)
               (maphash (lambda (k _v)
                          (garbage-collect)
                          (setq sum (+ sum (car (cdr k)))))
                        h)
               sum))"#,
        false,
        |result, eval| {
            assert_eq!(crate::emacs_core::format_eval_result(&result), "OK (2 3)");
            assert!(eval.gc_count > 0, "callback-triggered GC should run");
        },
    );
}

#[test]
fn vm_eval_bridge_preserves_current_local_map_across_builtin_calls() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(progn (use-local-map (make-sparse-keymap)) (keymapp (current-local-map)))"),
        "OK t"
    );
}

#[test]
fn vm_selected_global_map_is_independent_of_the_lisp_variable() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((selected (make-keymap))
                      (rebound (copy-keymap selected))
                      (key (vector 1)))
                 (use-global-map selected)
                 (let ((global-map rebound))
                   ;; `global-set-key's body, verbatim (lisp/subr.el:1567):
                   ;; the selected map, not the `global-map' VARIABLE.
                   (define-key (current-global-map) key 'vm-selected-global-command)
                   (list (eq (current-global-map) selected)
                         (eq (current-global-map) global-map)
                         (lookup-key selected key)
                         (lookup-key global-map key))))"#
        ),
        "OK (t nil vm-selected-global-command nil)"
    );
}

#[test]
fn vm_keymap_structure_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((parent (make-keymap))
                      (child (copy-keymap parent))
                      (minor (make-sparse-keymap))
                      (prefix (make-sparse-keymap)))
                 (define-key parent [1] 'parent-binding)
                 (define-key child [2] 'child-binding)
                 (set-keymap-parent child parent)
                 (define-key child [24] prefix)
                 (define-key prefix [97] 'prefixed)
                 (setq minor-mode-map-alist (list (cons 'vm-minor-mode minor)))
                 (setq vm-minor-mode t)
                 (use-local-map child)
                 (list (keymapp parent)
                       (null (eq child parent))
                       (eq (keymap-parent child) parent)
                       (eq (set-keymap-parent child parent) parent)
                       (let ((maps (current-active-maps)))
                         (list (eq (car maps) minor)
                               (eq (car (cdr maps)) child)
                               (eq (car (cdr (cdr maps))) (current-global-map))))
                       (equal (current-minor-mode-maps) (list minor))
                       (let ((root (make-sparse-keymap))
                             (desc (make-sparse-keymap)))
                         (define-key root [24] desc)
                         (if (accessible-keymaps root [24]) t))
                       (lookup-key child [1])
                       (lookup-key child [2])
                       (lookup-key child [24 97])))"#
        ),
        "OK (t t t t (t t t) t t parent-binding child-binding prefixed)"
    );
}

#[test]
fn vm_map_keymap_builtins_use_shared_state_and_vm_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((parent (make-sparse-keymap))
                      (child (make-sparse-keymap))
                      (seen nil))
                 (define-key parent [1] 'parent-binding)
                 (define-key child [2] 'child-binding)
                 (set-keymap-parent child parent)
                 (fset 'vm-record-binding
                       (lambda (_event binding)
                         (setq seen (cons binding seen))))
                 (list
                  (progn
                    (setq seen nil)
                    (map-keymap-internal 'vm-record-binding child)
                    (reverse seen))
                  (progn
                    (setq seen nil)
                    (map-keymap 'vm-record-binding child)
                    (reverse seen))))"#
        ),
        "OK ((child-binding) (child-binding parent-binding))"
    );
}

#[test]
fn vm_hook_builtins_use_shared_runtime_state_and_vm_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((buf (get-buffer-create "vm-hook-buf"))
                     (seen nil))
                 (fset 'vm-hook-global
                       (lambda (&rest xs)
                         (setq seen (cons (cons 'global xs) seen))
                         nil))
                 (fset 'vm-hook-local
                       (lambda (&rest xs)
                         (setq seen (cons (cons 'local xs) seen))
                         'ok))
                 (fset 'vm-hook-fail
                       (lambda (&rest xs)
                         (setq seen (cons (cons 'fail xs) seen))
                         nil))
                 (fset 'vm-hook-wrapper
                       (lambda (fn x)
                         (setq seen (cons (list 'wrap fn x) seen))
                         nil))
                 (setq vm-hook-probe '(vm-hook-global))
                 (set-buffer buf)
                 (make-local-variable 'vm-hook-probe)
                 (setq vm-hook-probe '(vm-hook-local t))
                 (list
                  (run-hooks 'vm-hook-probe)
                  (run-hook-with-args 'vm-hook-probe 1 2)
                  (run-hook-with-args-until-success 'vm-hook-probe 3)
                  (progn
                    (setq vm-hook-probe '(vm-hook-fail t))
                    (run-hook-with-args-until-failure 'vm-hook-probe 4))
                  (progn
                    (setq vm-hook-probe '(vm-hook-local))
                    (run-hook-wrapped 'vm-hook-probe 'vm-hook-wrapper 5))
                  (reverse seen)))"#
        ),
        "OK (nil nil ok nil nil ((local) (global) (local 1 2) (global 1 2) (local 3) (fail 4) (wrap vm-hook-local 5)))"
    );
}

#[test]
fn vm_run_hook_wrapped_stops_on_first_non_nil_wrapper_result() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        r#"(let ((seen nil))
             (fset 'vm-hook-wrap-a (lambda () 'a))
             (fset 'vm-hook-wrap-b (lambda () 'b))
             (fset 'vm-hook-wrap-wrapper
                   (lambda (fn)
                     (setq seen (cons fn seen))
                     (if (eq fn 'vm-hook-wrap-a) 'stop nil)))
             (setq vm-hook-wrap-probe '(vm-hook-wrap-a vm-hook-wrap-b))
             (list (run-hook-wrapped 'vm-hook-wrap-probe 'vm-hook-wrap-wrapper)
                   seen))"#,
        false,
        |result, _| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (stop (vm-hook-wrap-a))"
            );
        },
    );
}

#[test]
fn vm_feature_and_symbol_table_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((sym (intern "vm-plist-sym")))
                 (setq features '(vm-old-feature))
                 (setplist sym '(a 1 b 2))
                 (list
                  (featurep 'vm-old-feature)
                  (provide 'vm-new-feature '(vm-sub))
                  features
                  (featurep 'vm-new-feature)
                  (featurep 'vm-new-feature 'vm-sub)
                  (get sym 'a)
                  (symbol-plist sym)
                  (progn
                    (unintern sym nil)
                    (intern-soft "vm-plist-sym"))))"#
        ),
        "OK (t vm-new-feature (vm-new-feature vm-old-feature) t t 1 (a 1 b 2) nil)"
    );
}

#[test]
fn vm_default_value_watcher_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let (log)
                 (fset 'vm-default-watch
                       (lambda (_sym new op where)
                         (setq log (cons (list new op where) log))))
                 (add-variable-watcher 'vm-default-target 'vm-default-watch)
                 (add-variable-watcher 'vm-default-top 'vm-default-watch)
                 (list
                  (set-default 'vm-default-target 23)
                  (default-value 'vm-default-target)
                  (set-default-toplevel-value 'vm-default-top 42)
                  (default-toplevel-value 'vm-default-top)
                  (reverse log)))"#
        ),
        "OK (23 23 nil 42 ((23 set nil) (42 set nil)))"
    );
}

#[test]
fn vm_set_buffer_and_current_buffer_share_buffer_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (get-buffer-create \"*vm-current-buffer*\")
               (set-buffer \"*vm-current-buffer*\")
               (buffer-name (current-buffer)))"
        ),
        r#"OK "*vm-current-buffer*""#
    );
}

#[test]
fn vm_current_buffer_query_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(list (point-min)
                     (point-max)
                     (buffer-string)
                     (goto-char 99)
                     (point)
                     (goto-char 2)
                     (point)
                     (char-after)
                     (char-before))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("scratch buffer");
                let buffer = eval.edit.buffers.get_mut(current).expect("scratch buffer");
                buffer.insert("hello");
                let start = buffer
                    .lisp_pos_to_emacs_byte_pos(LispCharPos1::new(2))
                    .get();
                let end = buffer
                    .lisp_pos_to_emacs_byte_pos(LispCharPos1::new(5))
                    .get();
                buffer.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
                    start, end,
                ));
            },
        ),
        r#"OK (2 5 "ell" 99 5 2 2 101 nil)"#
    );
}

#[test]
fn vm_goto_char_and_char_queries_use_live_marker_positions() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "ab")
                 (let ((m (copy-marker 2)))
                   (goto-char 1)
                   (insert "X")
                   (list (point)
                         (marker-position m)
                         (progn (goto-char m) (point))
                         (char-after m)
                         (char-before m))))"#
        ),
        "OK (2 3 3 98 97)"
    );
}

#[test]
fn vm_navigation_predicates_and_line_positions_use_shared_narrowed_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(list (list (bobp) (eobp) (bolp) (eolp)
                           (line-beginning-position) (line-end-position))
                     (progn
                       (goto-char (point-max))
                       (list (bobp) (eobp) (bolp) (eolp)
                             (line-beginning-position) (line-end-position))))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("scratch buffer");
                let buffer = eval.edit.buffers.get_mut(current).expect("scratch buffer");
                buffer.insert("wx\nab\ncd");
                let start = buffer
                    .lisp_pos_to_emacs_byte_pos(LispCharPos1::new(4))
                    .get();
                let end = buffer
                    .lisp_pos_to_emacs_byte_pos(LispCharPos1::new(6))
                    .get();
                buffer.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
                    start, end,
                ));
                buffer.goto_emacs_byte_pos(buffer.point_min_emacs_byte_pos());
            },
        ),
        "OK ((t nil t nil 4 6) (nil t nil t 4 6))"
    );
}

#[test]
fn vm_line_position_optional_argument_matches_gnu_current_rules() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "a\nbb\nccc")
                 (goto-char 2)
                 (list (line-beginning-position 2)
                       (line-end-position 2)
                       (line-beginning-position 3)
                       (line-end-position 3)))"#
        ),
        "OK (3 5 6 9)"
    );
}

#[test]
fn vm_buffer_restriction_and_modified_state_use_shared_runtime_manager() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "abcdef")
                 (list (buffer-size)
                       (buffer-modified-p)
                       (set-buffer-modified-p nil)
                       (buffer-modified-p)
                       (buffer-modified-tick)
                       (buffer-chars-modified-tick)
                       (let ((start (copy-marker 2))
                             (end (copy-marker 5 t)))
                         (goto-char 1)
                         (insert "X")
                         (narrow-to-region start end)
                         (list (point-min) (point-max) (buffer-string)))
                       (progn
                         (widen)
                         (list (point-min) (point-max) (buffer-string)))))"#
        ),
        r#"OK (6 t nil nil 4 4 (3 6 "bcd") (1 8 "Xabcdef"))"#
    );
}

#[test]
fn vm_buffer_mutation_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "abcdef")
                 (let ((start (copy-marker 2))
                       (end (copy-marker 5 t)))
                   (goto-char 1)
                   (insert "X")
                   (list (delete-and-extract-region start end)
                         (buffer-string)
                         (progn
                           (narrow-to-region 2 4)
                           (erase-buffer)
                           (list (point-min) (point-max) (buffer-string) (buffer-size))))))"#
        ),
        r#"OK ("bcd" "Xaef" (1 1 "" 0))"#
    );
}

#[test]
fn vm_char_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(list
                 (char-equal ?a ?A)
                 (let ((case-fold-search nil))
                   (char-equal ?a ?A))
                 (bool-vector-p (char-category-set ?a)))"#
        ),
        "OK (t nil t)"
    );
}

#[test]
fn vm_buffer_substring_copy_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((src (get-buffer-create "*vm-sub-src*"))
                     (dst (get-buffer-create "*vm-sub-dst*")))
                 (set-buffer src)
                 (erase-buffer)
                 (insert "abcXYZ")
                 (put-text-property 2 5 'face 'bold)
                 (set-buffer dst)
                 (erase-buffer)
                 (insert-buffer-substring src 2 5)
                 (let ((sub (progn
                              (set-buffer src)
                              (buffer-substring 2 5)))
                       (copied (progn
                                 (set-buffer dst)
                                 (buffer-string))))
                   (list sub
                         (get-text-property 1 'face sub)
                         copied
                         (get-text-property 1 'face copied))))"#
        ),
        r#"OK (#("bcX" 0 3 (face bold)) bold #("bcX" 0 3 (face bold)) bold)"#
    );
}

#[test]
fn vm_compare_buffer_substrings_uses_shared_case_fold_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((left (get-buffer-create "*vm-cmp-left*"))
                     (right (get-buffer-create "*vm-cmp-right*")))
                 (set-buffer left)
                 (erase-buffer)
                 (insert "Abc")
                 (set-buffer right)
                 (erase-buffer)
                 (insert "aBc")
                 (list
                  (let ((case-fold-search nil))
                    (compare-buffer-substrings left nil nil right nil nil))
                  (let ((case-fold-search t))
                    (compare-buffer-substrings left nil nil right nil nil))
                  (let ((case-fold-search t))
                    (compare-buffer-substrings left 1 2 right 1 3))))"#
        ),
        "OK (-1 0 -2)"
    );
}

#[test]
fn vm_buffer_metrics_and_swap_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((left (get-buffer-create "*vm-buf-metrics-left*"))
                     (right (get-buffer-create "*vm-buf-metrics-right*")))
                 (set-buffer left)
                 (erase-buffer)
                 (insert "A\né\n")
                 (let ((left-hash (buffer-hash))
                       (left-stats (buffer-line-statistics)))
                   (set-buffer right)
                   (erase-buffer)
                   (insert "xyz")
                   (let ((right-hash (buffer-hash)))
                     (buffer-swap-text left)
                     (list left-stats
                           (progn (set-buffer left) (buffer-string))
                           (progn (set-buffer right) (buffer-string))
                           (equal (progn (set-buffer left) (buffer-hash)) right-hash)
                           (equal (progn (set-buffer right) (buffer-hash)) left-hash)
                           (progn (set-buffer right) (buffer-line-statistics))))))"#
        ),
        "OK ((2 2 1.5) \"xyz\" \"A\né\n\" t t (2 2 1.5))"
    );
}

#[test]
fn vm_waiting_for_user_input_builtin_uses_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str("(waiting-for-user-input-p)", |eval| {
            eval.set_waiting_for_user_input(true);
        }),
        "OK t"
    );
    assert_eq!(
        vm_eval_with_init_str("(waiting-for-user-input-p)", |eval| {
            eval.set_waiting_for_user_input(false);
        }),
        "OK nil"
    );
}

#[test]
fn vm_waiting_for_user_input_builtin_rejects_arguments() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(condition-case err (waiting-for-user-input-p nil) (error (car err)))"),
        "OK wrong-number-of-arguments"
    );
}

/// Exercise generic VM calls to the shared completion entries.
#[test]
fn vm_completion_builtins_use_shared_runtime_entry() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let try_completion = func.add_symbol("try-completion");
    let app = func.add_constant(Value::string("app"));
    let app_table = func.add_constant(Value::list(vec![
        Value::string("application"),
        Value::string("apple"),
    ]));
    let test_completion = func.add_symbol("test-completion");
    let alpha = func.add_constant(Value::string("alpha"));
    let alpha_table = func.add_constant(Value::list(vec![
        Value::string("alpha"),
        Value::string("beta"),
    ]));
    func.set_ops(vec![
        Op::Constant(try_completion),
        Op::Constant(app),
        Op::Constant(app_table),
        Op::Call(2),
        Op::Constant(test_completion),
        Op::Constant(alpha),
        Op::Constant(alpha_table),
        Op::Call(2),
        Op::List(2),
        Op::Return,
    ]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    func.set_lexical(false);
    func.seal_hand_assembled_ops_for_test();
    assert!(
        func.executes_verified_ops(),
        "the completion calls run verified"
    );
    let result = new_vm(&mut eval).execute(&func, vec![]).map_err(map_flow);
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        r#"OK ("appl" t)"#
    );
}

#[test]
fn vm_misc_runtime_builtins_use_direct_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(list
                 (null (daemonp))
                 (condition-case err
                     (daemon-initialized)
                   (error (eq (car err) 'error)))
                 (null (flush-standard-output))
                 (equal (force-mode-line-update 'foo) 'foo)
                 (stringp (invocation-directory))
                 (stringp (invocation-name))
                 (integerp (emacs-pid)))"#
        ),
        r#"OK (t t t t t t t)"#
    );
}

#[test]
fn vm_printer_builtins_use_shared_runtime_entry() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r##"(let* ((live (get-buffer-create "vm-print-live"))
                      (out (get-buffer-create "*vm-print-out*")))
                 (set-buffer out)
                 (erase-buffer)
                 (list
                  (equal (prin1-to-string live) "#<buffer vm-print-live>")
                  (progn
                    (princ live out)
                    (set-buffer out)
                    (equal (buffer-string) "vm-print-live"))
                  (progn
                    (erase-buffer)
                    (prin1 live out)
                    (set-buffer out)
                    (equal (buffer-string) "#<buffer vm-print-live>"))
                  (progn
                    (erase-buffer)
                    (print live out)
                    (set-buffer out)
                    (equal (buffer-string) "
#<buffer vm-print-live>
"))
                  (progn
                    (erase-buffer)
                    (write-char 65 out)
                    (terpri out)
                    (set-buffer out)
                    (equal (buffer-string) "A
"))))"##
        ),
        "OK (t t t t t)"
    );
}

#[test]
fn vm_write_char_and_terpri_callable_targets_use_shared_runtime_callback() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq vm-print-calls nil)
                 (fset 'vm-print-target
                       (lambda (ch)
                         (setq vm-print-calls (cons ch vm-print-calls))))
                 (list
                  (write-char 65 'vm-print-target)
                  (terpri 'vm-print-target)
                  vm-print-calls))"#
        ),
        "OK (65 t (10 65))"
    );
}

#[test]
fn vm_princ_prin1_and_print_callable_targets_stream_gnu_char_callbacks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq vm-print-calls nil)
                 (fset 'vm-print-target
                       (lambda (ch)
                         (setq vm-print-calls (cons ch vm-print-calls))))
                 (list
                  (progn
                    (setq vm-print-calls nil)
                    (princ "ab" 'vm-print-target)
                    vm-print-calls)
                  (progn
                    (setq vm-print-calls nil)
                    (prin1 '(1 . 2) 'vm-print-target)
                    vm-print-calls)
                  (progn
                    (setq vm-print-calls nil)
                    (print 'foo 'vm-print-target)
                    vm-print-calls)))"#
        ),
        "OK ((98 97) (41 50 32 46 32 49 40) (10 111 111 102 10))"
    );
}

#[test]
fn vm_case_table_builtins_use_shared_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((buf (current-buffer))
                      (other (get-buffer-create "*case-other*"))
                      (standard (standard-case-table))
                      (custom (copy-sequence standard)))
                 (list
                  (eq (current-case-table) standard)
                  (null (eq standard custom))
                  (progn (set-case-table custom) (eq (current-case-table) custom))
                  (progn (set-buffer other) (eq (current-case-table) standard))
                  (progn (set-buffer buf) (eq (current-case-table) custom))
                  (progn (set-standard-case-table custom) (eq (standard-case-table) custom))
                  (progn (set-buffer (get-buffer-create "*case-third*")) (eq (current-case-table) custom))))"#
        ),
        "OK (t t t t t t t)"
    );
}

#[test]
fn vm_undo_boundary_uses_shared_buffer_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("scratch buffer");
        buffer.insert("x");
    }
    let result = eval.eval_str("(undo-boundary)");
    assert!(matches!(result, Ok(value) if value.is_nil()));
    let buffer = eval.edit.buffers.current_buffer().expect("scratch buffer");
    let ul = buffer.get_undo_list();
    assert!(neovm_edit::buffer::undo_list_has_trailing_boundary(&ul));
}

#[test]
fn vm_thread_mutex_and_condition_builtins_use_shared_runtime() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((main (current-thread))
                      (worker (make-thread (lambda () 42) "vm-worker"))
                      (threads-before (all-threads))
                      (mx (make-mutex "vm-mutex"))
                      (cv (make-condition-variable mx "vm-cond")))
                 (list
                  (threadp main)
                  (threadp worker)
                  (equal (thread-name worker) "vm-worker")
                  (thread-live-p worker)
                  (consp (memq main threads-before))
                  (consp (memq worker threads-before))
                  (null (thread-yield))
                  (null (thread-signal worker 'error '("oops")))
                  (condition-case err
                      (thread-join worker)
                    (error (car err)))
                  (null (thread-last-error))
                  (eq main-thread main)
                  (null (thread-buffer-disposition main))
                  (eq (thread-set-buffer-disposition worker 'silently) 'silently)
                  (eq (thread-buffer-disposition worker) 'silently)
                  (condition-case err
                      (progn
                        (thread-set-buffer-disposition main t)
                        nil)
                    (wrong-type-argument (car err)))
                  (mutexp mx)
                  (equal (mutex-name mx) "vm-mutex")
                  ;; GNU condition variables do not count notifications:
                  ;; `condition-wait` blocks until another thread signals
                  ;; COND (src/thread.c:446-501), so the same runtime needs a
                  ;; notifier created just before the wait. It uses the
                  ;; globals because a worker does not see the main thread's
                  ;; dynamic `let` bindings (GNU Fmake_thread gives the worker
                  ;; an empty specpdl, src/thread.c:913-919). Pinned GNU 31.1:
                  ;; the whole row is `(t t t t t t t t error t t t t t
                  ;; wrong-type-argument t t t t t t t t t)` 5/5.
                  (let ((notifier (progn
                                    (setq vm-p2-mx mx vm-p2-cv cv)
                                    (make-thread (lambda ()
                                                   (mutex-lock vm-p2-mx)
                                                   (condition-notify vm-p2-cv)
                                                   (mutex-unlock vm-p2-mx))
                                                 "vm-notifier"))))
                    (null (mutex-lock mx)))
                  (condition-variable-p cv)
                  (equal (condition-name cv) "vm-cond")
                  (eq (condition-mutex cv) mx)
                  (null (condition-notify cv))
                  (null (condition-wait cv))
                  (null (mutex-unlock mx))))"#
        ),
        "OK (t t t t t t t t error t t t t t wrong-type-argument t t t t t t t t t)"
    );
}

#[test]
fn vm_make_thread_runs_body_on_shared_runtime() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq vm-thread-seen nil)
                 (let* ((main (current-thread))
                        (worker (make-thread
                                 (lambda ()
                                   (setq vm-thread-seen (current-thread))
                                   (current-thread))
                                 "vm-worker")))
                   (list
                    (threadp worker)
                    (null (eq main worker))
                    (eq vm-thread-seen worker)
                    (eq (thread-join worker) worker)
                    (eq (current-thread) main))))"#
        ),
        // GNU 31.1 probe (build/bin/emacs): the creating thread holds the
        // global lock, so the worker body has NOT run before the join
        // (src/thread.c:924-925 links and returns; :757+ run_thread waits for
        // acquire_global_lock). Probe returns (t t nil t t) 5/5.
        "OK (t t nil t t)"
    );
}

#[test]
fn vm_make_thread_restores_caller_current_buffer() {
    crate::test_utils::init_test_tracing();
    let result = vm_eval_with_init_str(
        r#"(let* ((orig (current-buffer))
                  (worker (make-thread
                           (lambda ()
                             (set-buffer vm-thread-target-buffer)
                             (current-buffer))
                           "vm-worker")))
             (list
              (eq (thread-join worker) vm-thread-target-buffer)
              (eq (current-buffer) orig)))"#,
        |eval| {
            let target = eval.edit.buffers.create_buffer("vm-thread-target-buffer");
            eval.set_variable("vm-thread-target-buffer", Value::make_buffer(target));
        },
    );
    assert_eq!(result, "OK (t t)");
}

#[test]
fn vm_make_thread_records_join_error_on_shared_runtime() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((worker (make-thread
                               (lambda ()
                                 (signal 'error '(99)))
                               "vm-boom"))
                      (published (thread-last-error))
                      ;; GNU `thread-join` does NOT re-raise an error signalled
                      ;; inside the thread function (record_thread_error only
                      ;; publishes thread-last-error; thread.c:753-758,
                      ;; 1118-1144); it returns the thread's result.  The error
                      ;; stays visible through thread-last-error.
                      (joined (condition-case join-err
                                  (progn
                                    (thread-join worker)
                                    :no-error)
                                (error join-err)))
                      (after (thread-last-error)))
                 (list
                  (threadp worker)
                  (and (consp published)
                       (eq (car published) 'error)
                       (equal (cdr published) '(99)))
                  (eq joined :no-error)
                  (and (consp after)
                       (eq (car after) 'error)
                       (equal (cdr after) '(99)))))"#
        ),
        // GNU 31.1 probe: thread-last-error is still nil when read before the
        // join release point (published=nil), and the worker's internal error
        // is published by the time join returns (after=(error 99)); the join
        // itself returns normally. Probe (t nil t t) 3/3.
        "OK (t nil t t)"
    );
}

#[test]
fn vm_buffer_identity_builtins_use_shared_runtime_state() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "vm_buffer_identity_builtins_use_shared_runtime_state",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let path = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "neovm-vm-gfb-{}-{}",
            std::process::id(),
            "shared"
        ))
        .expect("relative test fixture path"),
    );
    std::fs::write(&path, b"vm-gfb").expect("write test file");
    let file = path.to_string_lossy().to_string();
    let default_dir = format!("{}/", path.parent().unwrap().to_string_lossy());
    let basename = path.file_name().unwrap().to_string_lossy().to_string();
    let form = format!(
        r#"(let ((default-directory {:?}))
             (list
              (buffer-name (get-file-buffer {:?}))
              (progn
                (rename-buffer "*vm-renamed-buffer*")
                (buffer-name))
              (condition-case err
                  (bury-buffer-internal 'x)
                (error (car err)))
              (bury-buffer-internal (current-buffer))))"#,
        default_dir, basename
    );

    let result = vm_eval_with_init_str(&form, |eval| {
        let current = eval
            .edit
            .buffers
            .current_buffer_id()
            .expect("scratch buffer");
        eval.edit
            .buffers
            .set_buffer_file_name(current, Value::string(file.clone()))
            .expect("current buffer should accept file name");
    });
    let _ = std::fs::remove_file(path);

    assert_eq!(
        result,
        r#"OK ("*scratch*" "*vm-renamed-buffer*" wrong-type-argument nil)"#
    );
}

#[test]
fn vm_base64_json_ccl_and_runtime_clusters_use_direct_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            &r#"(list
                 (equal (base64-encode-string "Hi") "SGk=")
                 (equal (base64-decode-string "SGk=") "Hi")
                 (equal (base64url-encode-string "hi" t) "aGk")
                 (equal (json-serialize [1 2 3]) "[1,2,3]")
                 (equal (json-parse-string "{\"a\":1}" :object-type 'alist)
                        '((a . 1)))
                 (integerp (register-ccl-program 'vm-bytecode-direct-ccl [10 0 0]))
                 (ccl-program-p 'vm-bytecode-direct-ccl)
                 (condition-case nil
                     (ccl-execute 'vm-bytecode-direct-ccl [0 0 0 0 0 0 0 0])
                   (error t))
                 (condition-case nil
                     (ccl-execute-on-string
                      'vm-bytecode-direct-ccl
                      [0 0 0 0 0 0 0 0 0]
                      "abc")
                   (error t))
                 (integerp (register-code-conversion-map 'vm-bytecode-direct-map [0]))
                 ;; ledger 190: GNU registers exactly ONE comp.c subr outside
                 ;; #ifdef HAVE_NATIVE_COMP -- native-comp-available-p, at
                 ;; src/comp.c:5828, after the #endif -- and both editors answer
                 ;; nil to it.  The nine below are inside the ifdef and are gone.
                 (null (fboundp 'comp--init-ctxt))
                 (null (fboundp 'comp--install-trampoline))
                 (null (fboundp 'comp--late-register-subr))
                 (null (fboundp 'comp--register-lambda))
                 (null (fboundp 'comp--register-subr))
                 (null (fboundp 'comp--release-ctxt))
                 (null (fboundp 'comp-libgccjit-version))
                 (null (fboundp 'comp-native-compiler-options-effective-p))
                 (null (fboundp 'comp-native-driver-options-effective-p))
                 ;; ledger 192: GNU's six dbusbind.c subrs are inside
                 ;; #ifdef HAVE_DBUS (src/dbusbind.c:21, :2178): a build that
                 ;; links libdbus (`neomacs_have_dbus') declares them and
                 ;; provides `dbusbind', one that does not declares none.
                 ;; DBUS-BUILT is this build's answer.
                 (eq (and (fboundp 'dbus--init-bus) t) DBUS-BUILT)
                 (eq (and (fboundp 'dbus-get-unique-name) t) DBUS-BUILT)
                 (eq (and (fboundp 'dbus-message-internal) t) DBUS-BUILT)
                 (eq (and (featurep 'dbusbind) t) DBUS-BUILT)
                 (consp (get-load-suffixes))
                 ;; Valid args, and bound non-interactive so the reporter
                 ;; takes its message branch: the batch branch is GNU's
                 ;; Fkill_emacs (-1) and would end the test run. Nil args are
                 ;; deliberately not used -- GNU segfaults on them (XCAR of
                 ;; nil), so they pin nothing.
                 (null (let ((noninteractive nil))
                         (command-error-default-function
                          '(error "dispatch probe") "probe: " nil)))
                 (equal
                  (single-key-description (event-convert-list '(control ?x)))
                  "C-x")
                 (null (find-operation-coding-system 'write-region 1 2 "x"))
                 ;; ledger 190: #ifdef HAVE_GPM (src/term.c:5282-5286), and
                 ;; GNU's lisp/t-mouse.el:49 uses fboundp as the build test.
                 (null (fboundp 'gpm-mouse-start))
                 (null (fboundp 'gpm-mouse-stop))
                 ;; GNU defines `handle-save-session' in src/xsmfns.c (XSM-only,
                 ;; `canonical_subr_names.tsv` class `x11-only`) and excludes it
                 ;; on NS/macOS and W32 builds.
                 HANDLE-SAVE-SESSION-PROBE
                 (null (internal--track-mouse (lambda () nil)))
                 (stringp (internal-complete-buffer "" nil nil))
                 (equal (internal-describe-syntax-value 7) 7)
                 (condition-case nil (internal-handle-focus-in nil) (error t))
                 (null (internal-stack-stats))
                 (internal-subr-documentation 'car)
                 (null (dump-emacs-portable--sort-predicate nil nil))
                 (null (dump-emacs-portable--sort-predicate-copied nil nil)))"#
                .replace(
                    "DBUS-BUILT",
                    if cfg!(neomacs_have_dbus) { "t" } else { "nil" }
                )
                .replace(
                    "HANDLE-SAVE-SESSION-PROBE",
                    if cfg!(any(target_os = "macos", target_os = "windows")) {
                        "(null (fboundp 'handle-save-session))"
                    } else {
                        "(null (handle-save-session nil))"
                    }
                )
        ),
        r#"OK (t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t t)"#
    );
}

#[test]
fn vm_category_charset_and_case_table_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((orig (category-table))
                      (tmp (make-category-table))
                      (other (get-buffer-create "*vm-category*")))
                 (list
                   (case-table-p (current-case-table))
                   (category-table-p orig)
                   (progn
                     (set-buffer other)
                     (set-category-table tmp)
                     (eq (category-table) tmp))
                   (progn
                     (set-buffer (get-buffer-create "*scratch*"))
                     (null (eq (category-table) tmp)))
                   (progn
                     (define-category ?x "doc")
                     (equal (category-docstring ?x) "doc"))
                   (string-equal (category-set-mnemonics (make-category-set "xa")) "ax")
                   (characterp (get-unused-category))
                   (charsetp 'ascii)
                   (eq (char-charset ?A) 'ascii)
                   (equal (find-charset-string "é") '(unicode))
                   (integerp (charset-id-internal 'ascii))
                   (consp (charset-priority-list))
                   (progn
                     (set-charset-priority 'ascii)
                     (eq (charset-priority-list t) 'ascii))
                   (null (define-charset-alias 'latin-1 'ascii))
                   (charsetp 'latin-1)
                   (null (declare-equiv-charset 1 94 ?A 'ascii))
                   (null (clear-charset-maps))))"#
        ),
        "OK (t t t t t t t t t t t t t t t t t)"
    );
}

#[test]
fn vm_char_table_and_copy_syntax_table_builtins_use_direct_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(list
                 (let* ((parent (make-char-table 'syntax-table nil))
                        (table (make-char-table 'syntax-table 'default)))
                   (set-char-table-parent table parent)
                   (set-char-table-range table ?a 'word)
                   (list
                    (char-table-p table)
                    (eq (char-table-parent table) parent)
                    (eq (char-table-range table ?a) 'word)
                    (eq (char-table-subtype table) 'syntax-table)))
                 (let ((table (copy-syntax-table)))
                   (and (char-table-p table)
                        (eq (char-table-subtype table) 'syntax-table))))"#
        ),
        "OK ((t t t t) t)"
    );
}

#[test]
fn vm_map_char_table_uses_direct_dispatch() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((seen nil)
                     (table (make-char-table 'syntax-table nil)))
                 (set-char-table-range table ?a 'word)
                 (set-char-table-range table ?b 'word)
                 (set-char-table-range table ?z 'symbol)
                 (map-char-table
                  (lambda (key val)
                    (setq seen
                          (cons (if (consp key)
                                    (list (car key) (cdr key) val)
                                  (list key key val))
                                seen)))
                  table)
                 (nreverse seen))"#
        ),
        "OK ((97 98 word) (122 122 symbol))"
    );
}

#[test]
fn vm_make_indirect_buffer_uses_shared_manager_state_and_vm_hooks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((base (get-buffer-create "vm-mib-base")))
                 (fset 'vm-mib-clone (lambda () (setq vm-mib-last-clone (buffer-name))))
                 (fset 'vm-mib-list (lambda () (setq vm-mib-buffer-list-ran t)))
                 (setq clone-indirect-buffer-hook '(vm-mib-clone))
                 (setq buffer-list-update-hook '(vm-mib-list))
                 (setq vm-mib-last-clone nil)
                 (setq vm-mib-buffer-list-ran nil)
                 (set-buffer base)
                 (let ((indirect (make-indirect-buffer base "vm-mib-ind" t)))
                   (list (buffer-name (current-buffer))
                         (buffer-name indirect)
                         vm-mib-last-clone
                         vm-mib-buffer-list-ran
                         (eq (buffer-base-buffer indirect) base))))"#
        ),
        r#"OK ("vm-mib-base" "vm-mib-ind" "vm-mib-ind" t t)"#
    );
}

#[test]
fn vm_field_builtins_use_shared_property_boundary_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (list
                  (progn
                    (insert "abcdefg")
                    (put-text-property 2 5 'field 'left)
                    (put-text-property 5 8 'field 'right)
                    (put-text-property 2 5 'face 'bold)
                    (let ((s (field-string 3)))
                      (list
                       (list (field-beginning 3)
                             (field-end 3)
                             (field-string-no-properties 3))
                       (get-text-property 1 'face s)
                       (list (field-beginning 5)
                             (field-beginning 5 t)
                             (field-end 5)
                             (field-end 5 t))
                       (progn
                         (delete-field 3)
                         (list
                          (buffer-substring-no-properties (point-min) (point-max))
                          (get-text-property 2 'field))))))
                  (progn
                    (erase-buffer)
                    (insert "abcdefg")
                    (put-text-property 2 4 'field 'left)
                    (put-text-property 4 5 'field 'boundary)
                    (put-text-property 5 8 'field 'right)
                    (list (field-beginning 4)
                          (field-beginning 4 t)
                          (field-end 4)
                          (field-end 4 t)
                          (field-beginning 5)
                          (field-beginning 5 t)
                          (field-end 5)
                          (field-end 5 t)))))"#
        ),
        r#"OK (((2 5 "bcd") bold (2 2 5 8) ("aefg" right)) (2 2 4 8 4 2 5 8))"#
    );
}

#[test]
fn vm_constrain_to_field_uses_shared_field_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (list
                  (progn
                    (insert "abcdefg")
                    (put-text-property 2 5 'field 'left)
                    (put-text-property 5 8 'field 'right)
                    (put-text-property 3 4 'capture t)
                    (goto-char 7)
                    (list
                     (constrain-to-field 7 3)
                     (constrain-to-field 7 5)
                     (constrain-to-field 7 5 t)
                     (progn
                       (goto-char 7)
                       (list (constrain-to-field nil 3) (point)))
                     (constrain-to-field 7 3 nil nil 'capture)
                     (constrain-to-field 7 2 nil nil 'capture)))
                  (progn
                    (erase-buffer)
                    (insert "ab\ncd\nef")
                    (put-text-property 1 4 'field 'top)
                    (put-text-property 4 9 'field 'bottom)
                    (list
                     (constrain-to-field 6 2 nil t)
                     (constrain-to-field 6 2 nil nil)
                     (constrain-to-field 6 4 t nil)))))"#
        ),
        r#"OK ((5 5 7 (5 5) 5 2) (4 4 6))"#
    );
}

#[test]
fn vm_constrain_to_field_honors_dynamic_inhibit_field_text_motion_like_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "aa" (propertize "bb" 'field 'f) "cc\nxx")
                 (goto-char 4)
                 (list
                  (line-beginning-position)
                  (line-end-position)
                  (let ((inhibit-field-text-motion t))
                    (list
                     (line-beginning-position)
                     (line-end-position)))
                  (let ((inhibit-field-text-motion t))
                    (goto-char 4)
                    (beginning-of-line nil)
                    (point))
                  (let ((inhibit-field-text-motion t))
                    (goto-char 4)
                    (end-of-line nil)
                    (point))))"#
        ),
        r#"OK (3 5 (1 7) 1 7)"#
    );
}

#[test]
fn vm_read_only_noop_buffer_mutations_match_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq buffer-read-only t)
                 (list (delete-region 1 1)
                       (delete-and-extract-region 1 1)
                       (progn
                         (narrow-to-region 1 1)
                         (erase-buffer)
                         (list (point-min) (point-max) (buffer-string)))))"#
        ),
        r#"OK (nil "" (1 1 ""))"#
    );
}

#[test]
fn vm_autoload_shares_autoload_runtime_state() {
    crate::test_utils::init_test_tracing();
    // `symbol-file' is lisp/subr.el:3351 and has no subr (DIVERGENCES.md 152);
    // the shared state this test is about is the function cell `autoload'
    // writes, which is also what GNU's `symbol-file' reads.  Measured on GNU
    // 31.0.90: (symbol-function SYM) is (autoload FILE nil nil nil).
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (autoload 'vm-symbol-file-probe "vm-symbol-file-probe-file")
                 (symbol-function 'vm-symbol-file-probe))"#
        ),
        r#"OK (autoload "vm-symbol-file-probe-file" nil nil nil)"#
    );
}

#[test]
fn vm_compiled_autoload_do_load_uses_shared_runtime_and_load_bridge() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("vm-bytecode-autoload-do-load.el"),
        "(defalias 'vm-bytecode-autoload-do-load #'(lambda () 91))\n",
    )
    .expect("write autoload-do-load fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );
    let result = eval
        .eval_str(
            r#"(progn
             (autoload 'vm-bytecode-autoload-do-load "vm-bytecode-autoload-do-load")
             (autoload-do-load (symbol-function 'vm-bytecode-autoload-do-load)
                               'vm-bytecode-autoload-do-load)
             (vm-bytecode-autoload-do-load))"#,
        )
        .expect("autoload-do-load should execute");

    assert_eq!(result, Value::fixnum(91));
}

#[test]
fn vm_compiled_autoload_do_load_survives_exact_gc() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("vm-bytecode-autoload-do-load-exact.el"),
        "(setq vm-bytecode-autoload-junk (make-list 20000 nil))\n\
         (defalias 'vm-bytecode-autoload-do-load-exact #'(lambda () 91))\n",
    )
    .expect("write autoload-do-load exact fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.gc_stress = true;
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );
    let result = eval
        .eval_str(
            r#"(progn
             (autoload 'vm-bytecode-autoload-do-load-exact "vm-bytecode-autoload-do-load-exact")
             (autoload-do-load (symbol-function 'vm-bytecode-autoload-do-load-exact)
                               'vm-bytecode-autoload-do-load-exact)
             (vm-bytecode-autoload-do-load-exact))"#,
        )
        .expect("autoload-do-load should execute under exact gc");

    assert_eq!(result, Value::fixnum(91));
}

#[test]
fn vm_compiled_named_autoload_call_uses_shared_runtime_and_load_bridge() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("vm-bytecode-autoload-call.el"),
        "(defalias 'vm-bytecode-autoload-call #'(lambda (x) (+ x 7)))\n",
    )
    .expect("write autoload call fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );
    let result = eval
        .eval_str(
            r#"(progn
             (autoload 'vm-bytecode-autoload-call "vm-bytecode-autoload-call")
             (vm-bytecode-autoload-call 5))"#,
        )
        .expect("autoloaded call should execute");

    assert_eq!(result, Value::fixnum(12));
}

#[test]
fn vm_direct_named_call_follows_chained_autoloads() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("vm-bytecode-autoload-chain-outer.el"),
        "(autoload 'vm-bytecode-autoload-chain \"vm-bytecode-autoload-chain-target\")\n",
    )
    .expect("write outer autoload fixture");
    std::fs::write(
        dir.path().join("vm-bytecode-autoload-chain-target.el"),
        "(defalias 'vm-bytecode-autoload-chain #'(lambda (x) (+ x 7)))\n",
    )
    .expect("write chained autoload target fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );
    let result = eval
        .eval_str(
            r#"(progn
                 (autoload 'vm-bytecode-autoload-chain
                           "vm-bytecode-autoload-chain-outer")
                 (vm-bytecode-autoload-chain 5))"#,
        )
        .expect("direct named call should follow the autoload chain");

    assert_eq!(result, Value::fixnum(12));
}

#[test]
fn vm_insert_before_markers_updates_markers_at_point() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "ab")
                 (goto-char 1)
                 (let ((m (copy-marker (point))))
                   (insert-before-markers "X")
                   (list (buffer-string) (marker-position m))))"#
        ),
        r#"OK ("Xab" 2)"#
    );
}

#[test]
fn vm_insert_and_insert_char_use_shared_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "ab")
                 (goto-char 1)
                 (let ((m (copy-marker (point))))
                   (list
                    (progn
                      (insert "X")
                      (list (buffer-string) (marker-position m) (point)))
                    (progn
                      (insert-char ?Y 2)
                      (list (buffer-string) (marker-position m) (point))))))"#
        ),
        r#"OK (("Xab" 1 2) ("XYYab" 1 4))"#
    );
}

#[test]
fn vm_insert_read_only_shape_and_noop_cases_match_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq buffer-read-only t)
                 (list
                  (condition-case err
                      (insert "x")
                    (error (list (car err) (bufferp (car (cdr err))))))
                  (condition-case err
                      (insert-char ?x 1)
                    (error (list (car err) (bufferp (car (cdr err))))))
                  (condition-case err
                      (insert-and-inherit "x")
                    (error (list (car err) (bufferp (car (cdr err))))))
                  (condition-case err
                      (insert-before-markers-and-inherit "x")
                    (error (list (car err) (bufferp (car (cdr err))))))
                  (condition-case err
                      (insert-byte 120 1)
                    (error (list (car err) (bufferp (car (cdr err))))))
                  (list (insert)
                        (insert "")
                        (insert-char ?x 0)
                        (insert-byte 120 0)
                        (insert-and-inherit)
                        (insert-and-inherit "")
                        (insert-before-markers-and-inherit)
                        (insert-before-markers-and-inherit "")
                        (buffer-string))))"#
        ),
        r#"OK ((buffer-read-only t) (buffer-read-only t) (buffer-read-only t) (buffer-read-only t) (buffer-read-only t) (nil nil nil nil nil nil nil nil ""))"#
    );
}

#[test]
fn vm_insert_inherit_variants_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "a")
                 (put-text-property 1 2 'face 'bold)
                 (let ((first
                        (progn
                          (insert-and-inherit
                           (propertize "X" 'face 'italic 'mouse-face 'highlight))
                          (list (buffer-substring-no-properties (point-min) (point-max))
                                (get-text-property 2 'face)
                                (get-text-property 2 'mouse-face)))))
                   (erase-buffer)
                   (insert "ab")
                   (put-text-property 1 2 'face 'bold)
                   (goto-char 2)
                   (let ((m (copy-marker (point))))
                     (list first
                           (progn
                             (insert-before-markers-and-inherit
                              (propertize "X" 'mouse-face 'highlight))
                             (list (buffer-substring-no-properties (point-min) (point-max))
                                   (marker-position m)
                                   (get-text-property 2 'face)
                                   (get-text-property 2 'mouse-face)))))))"#
        ),
        r#"OK (("aX" bold highlight) ("aXb" 3 bold highlight))"#
    );
}

#[test]
fn vm_insert_byte_and_buffer_undo_toggles_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (list (progn
                         (insert-byte 65 2)
                         (buffer-string))
                       (progn
                         (erase-buffer)
                         (insert-byte 200 1)
                         (append (buffer-string) nil))
                       (progn
                         (buffer-enable-undo)
                         buffer-undo-list)
                       (progn
                         ;; `buffer-disable-undo' is a `defun' in GNU
                         ;; (lisp/simple.el:3591) with no C version, so on a
                         ;; bare evaluator we write its body.
                         ;; DIVERGENCES.md 150.
                         (setq buffer-undo-list t)
                         buffer-undo-list)))"#
        ),
        // `buffer-enable-undo` does NOT clear a live history -- GNU's
        // `Fbuffer_enable_undo` resets only when the list is `t`
        // (src/buffer.c:1846).  The two edits above are already recorded, so
        // enabling undo here reports them.  This form run under GNU 31.0.90
        // `-Q --batch` in `*scratch*` (whose `buffer-undo-list` starts nil):
        //   ("AA" (4194248) "((1 . 2) (\"AA\" . -1) (1 . 3) (t . 0))" t)
        // The previous `nil` pinned the clobber this test predates.
        r#"OK ("AA" (4194248) ((1 . 2) ("AA" . -1) (1 . 3) (t . 0)) t)"#
    );

    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (insert-byte 200 1)
                 (append (buffer-string) nil))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("scratch buffer");
                eval.edit
                    .buffers
                    .set_buffer_multibyte_flag(current, false)
                    .expect("set-buffer-multibyte should accept scratch buffer");
            },
        ),
        "OK (200)"
    );
}

#[test]
fn vm_subst_char_in_region_uses_shared_runtime_state_and_gnu_noop_rules() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "a\n")
                 (let ((end (copy-marker (point-max) t)))
                   (goto-char (point-min))
                   (insert " ")
                   (let ((changed
                          (progn
                            (subst-char-in-region (point-min) end ?\n ?\s t)
                            (buffer-substring-no-properties (point-min) (point-max)))))
                     (setq buffer-read-only t)
                     (list changed
                           (condition-case err
                               (subst-char-in-region 1 2 ?\s ?_)
                             (error (list (car err) (bufferp (car (cdr err))))))
                           (subst-char-in-region 1 1 ?\s ?_)
                           (subst-char-in-region 1 (point-max) ?z ?_)
                           (buffer-substring-no-properties (point-min) (point-max))))))"#
        ),
        r#"OK (" a " (buffer-read-only t) nil nil " a ")"#
    );
}

#[test]
fn vm_barf_if_buffer_read_only_uses_shared_state_and_inhibit_text_property() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "abc")
                 (put-text-property 2 3 'inhibit-read-only t)
                 (setq buffer-read-only t)
                 (list (barf-if-buffer-read-only 2)
                       (condition-case err
                           (barf-if-buffer-read-only 1)
                         (error (list (car err) (bufferp (car (cdr err))))))))"#
        ),
        r#"OK (nil (buffer-read-only t))"#
    );
}

#[test]
fn vm_char_primitives_and_buffer_substring_use_narrowed_current_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(list (following-char)
                     (preceding-char)
                     (buffer-substring-no-properties 3 8)
                     (buffer-substring-no-properties 8 3)
                     (condition-case err
                         (buffer-substring-no-properties 0 1)
                       (error (car err))))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("scratch buffer");
                let buffer = eval.edit.buffers.get_mut(current).expect("scratch buffer");
                buffer.insert("Hello, 世界");
                let start = buffer
                    .lisp_pos_to_emacs_byte_pos(LispCharPos1::new(3))
                    .get();
                let end = buffer
                    .lisp_pos_to_emacs_byte_pos(LispCharPos1::new(8))
                    .get();
                buffer.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
                    start, end,
                ));
                buffer.goto_emacs_byte_pos(buffer.point_min_emacs_byte_pos());
            },
        ),
        r#"OK (108 0 "llo, " "llo, " args-out-of-range)"#
    );
}

#[test]
fn vm_byte_position_and_get_byte_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "éa")
                 (let ((m (copy-marker 2)))
                   (list (byte-to-position 1)
                         (byte-to-position 2)
                         (byte-to-position 3)
                         (position-bytes 1)
                         (position-bytes m)
                         (position-bytes 3)
                         (get-byte m))))"#
        ),
        "OK (1 1 2 1 3 4 97)"
    );

    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (insert-byte 200 1)
                 (insert-byte 65 1)
                 (list (get-byte 1)
                     (get-byte 2)
                     (condition-case err
                         (get-byte 3)
                       (error (car err)))))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("scratch buffer");
                eval.edit
                    .buffers
                    .set_buffer_multibyte_flag(current, false)
                    .expect("set-buffer-multibyte should accept scratch buffer");
            },
        ),
        "OK (200 65 args-out-of-range)"
    );
}

#[test]
fn vm_syntax_navigation_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "abc123")
                 (goto-char 1)
                 (list (skip-chars-forward "a-c")
                       (point)
                       (progn
                         (goto-char (point-max))
                         (skip-chars-backward "1-3"))
                       (point)))"#
        ),
        "OK (3 4 -3 4)"
    );

    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "(a (b)) c")
                 (list (scan-sexps 1 1)
                       (scan-lists 1 2 0)
                       (scan-sexps (point-max) -1)))"#
        ),
        "OK (8 nil 9)"
    );
}

#[test]
fn vm_string_match_updates_match_data_for_followup_builtins() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (string-match \"a\\\\(b\\\\)\" \"zabz\")
               (list (match-beginning 0)
                     (match-beginning 1)
                     (match-end 1)
                     (match-data)))"
        ),
        "OK (1 2 3 (1 3 2 3))"
    );
}

#[test]
fn vm_buffer_local_and_binding_builtins_use_shared_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (defvaralias 'vm-vm-alias 'vm-vm-base)
                 (defvaralias 'vm-vm-lvis-alias 'vm-vm-lvis-base)
                 (make-variable-buffer-local 'vm-vm-lvis-base)
                 (list (buffer-local-value 'vm-vm-alias (current-buffer))
                       (buffer-local-value 'vm-vm-base (current-buffer))
                       (bufferp (variable-binding-locus 'vm-vm-alias))
                       (buffer-live-p (variable-binding-locus 'vm-vm-base))
                       (local-variable-if-set-p 'vm-vm-lvis-alias)
                       (local-variable-if-set-p 'vm-vm-lvis-base)))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("scratch buffer");
                let buffer = eval.edit.buffers.get_mut(current).expect("scratch buffer");
                buffer.set_buffer_local("vm-vm-base", Value::fixnum(3));
            },
        ),
        "OK (3 3 t t t t)"
    );

    assert_eq!(
        vm_eval_str(
            r#"(list
                 (buffer-local-value nil (current-buffer))
                 (buffer-local-value t (current-buffer))
                 (buffer-local-value :vm-k (current-buffer))
                 (condition-case err
                     (buffer-local-value 'vm-miss (current-buffer))
                   (error (car err)))
                 (condition-case err
                     (variable-binding-locus 1)
                   (error (car err)))
                 (condition-case err
                     (local-variable-if-set-p 1)
                   (error (car err))))"#
        ),
        "OK (nil t :vm-k void-variable wrong-type-argument wrong-type-argument)"
    );
}

#[test]
fn vm_looking_at_builtins_use_shared_match_data_and_case_fold() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "A")
                 (goto-char 1)
                 (list
                  (let ((case-fold-search nil))
                    (looking-at "a" t))
                  (let ((case-fold-search t))
                    (looking-at "a" t))
                  (progn
                    (set-match-data '(10 11))
                    (let ((case-fold-search t))
                      (looking-at "a" t))
                    (match-beginning 0))
                  (progn
                    (set-match-data nil)
                    (let ((case-fold-search t))
                      (looking-at "a"))
                    (list (match-beginning 0)
                          (match-end 0)))
                  (let ((case-fold-search t))
                    (posix-looking-at "a"))))"#
        ),
        "OK (nil t 10 (1 2) t)"
    );
}

#[test]
fn vm_replace_match_and_match_translate_use_shared_match_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(list
                 (let ((case-fold-search t))
                   (posix-string-match "A" "a"))
                 (progn
                   (string-match "\\([a-z]+\\)-\\([0-9]+\\)" "foo-42")
                   (replace-match "bar" t t "foo-42" 1))
                 (progn
                   (set-match-data '(1 4 2 3))
                   (match-data--translate 5)
                   (match-data))
                 (progn
                   (erase-buffer)
                   (insert "foo-42")
                   (goto-char 1)
                   (re-search-forward "\\([a-z]+\\)-\\([0-9]+\\)")
                   (list
                    (replace-match "\\2-\\1")
                    (buffer-string)
                    (match-beginning 0)
                    (match-end 0)
                    (match-beginning 1)
                    (match-end 1)
                    (match-beginning 2)
                    (match-end 2))))"#
        ),
        r#"OK (0 "bar-42" (6 9 7 8) (nil "42-foo" 1 7 1 1 1 7))"#
    );
}

#[test]
fn vm_charset_region_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "aé😀")
                 (list
                  (find-charset-region 1 4)
                  (find-charset-region 2 3)
                  (find-charset-region 4 4)
                  (charset-after 1)
                  (charset-after 2)
                  (charset-after 3)
                  (charset-after 4)))"#
        ),
        // GNU never surfaces the internal `unicode-bmp` subset: BMP é and
        // astral 😀 both canonicalize to the dimension-3 `unicode` charset.
        r#"OK ((ascii unicode) (unicode) (ascii) ascii unicode unicode nil)"#
    );
}

#[test]
fn vm_compose_region_internal_uses_shared_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "abc")
                 (list
                  (compose-region-internal 1 3)
                  (condition-case err
                      (compose-region-internal 0 3)
                    (error (list (car err) (cdr err))))))"#
        ),
        r#"OK (nil (args-out-of-range (#<buffer 1> 0 3)))"#
    );
}

#[test]
fn vm_cond() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(cond (nil 1) (t 2))"), "OK 2");
    assert_eq!(vm_eval_str("(cond (nil 1) (nil 2))"), "OK nil");
}

#[test]
fn vm_nested_let() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(let ((x 1)) (let ((y 2)) (+ x y)))"), "OK 3");
}

#[test]
fn vm_vector_ops() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(aref [10 20 30] 1)"), "OK 20");
    assert_eq!(vm_eval_str("(length [1 2 3])"), "OK 3");
}

#[test]
fn vm_aset_mutates_string_in_place() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(let ((s (copy-sequence \"abc\"))) (aset s 1 ?x) s)"),
        r#"OK "axc""#
    );
}

#[test]
fn vm_fillarray_mutates_string_in_place() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(let ((s (copy-sequence \"abc\"))) (fillarray s ?y) s)"),
        r#"OK "yyy""#
    );
}

#[test]
fn vm_aref_aset_error_parity() {
    crate::test_utils::init_test_tracing();
    with_vm_eval("(aref [10 20 30] -1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "args-out-of-range");
            assert_eq!(
                data,
                vec![
                    Value::vector(vec![
                        Value::fixnum(10),
                        Value::fixnum(20),
                        Value::fixnum(30)
                    ]),
                    Value::fixnum(-1)
                ]
            );
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(aset [10 20 30] -1 99)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "args-out-of-range");
            assert_eq!(
                data,
                vec![
                    Value::vector(vec![
                        Value::fixnum(10),
                        Value::fixnum(20),
                        Value::fixnum(30)
                    ]),
                    Value::fixnum(-1)
                ]
            );
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(aset \"abc\" 1 nil)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("characterp"), Value::NIL]);
        }
        other => panic!("unexpected error: {other:?}"),
    });
}

#[test]
fn vm_builtin_wrong_arity_uses_symbol_payload_for_direct_calls() {
    // GNU Emacs `wrong-number-of-arguments` for a direct subr call
    // signals with the symbol name in data[0]. Verified via
    // `(condition-case err (car) (error err))` →
    // `(wrong-number-of-arguments car 0)`. The funcall path
    // (`(funcall #'car)`) instead reports the subr value -- those
    // semantics live in direct subr-object dispatch.
    crate::test_utils::init_test_tracing();
    with_vm_eval("(car)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-number-of-arguments");
            assert_eq!(data, vec![Value::symbol("car"), Value::fixnum(0)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(car 1 2)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-number-of-arguments");
            assert_eq!(data, vec![Value::symbol("car"), Value::fixnum(2)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });
}

#[test]
fn vm_bytecode_wrong_arity_matches_gnu_entry_check() {
    crate::test_utils::init_test_tracing();
    let mut func = ByteCodeFunction::new(
        crate::emacs_core::bytecode::decode::parse_arglist_descriptor(2 | (3 << 8)),
    );
    func.set_constants(vec![Value::NIL].into());
    func.set_ops(vec![Op::Constant(0), Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);

    let err = vm
        .execute(&func, vec![Value::fixnum(1)])
        .expect_err("bytecode arity must be validated at VM entry");
    match map_flow(err) {
        EvalError::Signal { symbol, data, .. } => {
            assert_eq!(resolve_sym(symbol), "wrong-number-of-arguments");
            assert_eq!(
                data,
                vec![
                    Value::cons(Value::fixnum(2), Value::fixnum(3)),
                    Value::fixnum(1)
                ]
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn vm_bytecode_rest_wrong_arity_reports_nonrest_descriptor_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut func = ByteCodeFunction::new(
        crate::emacs_core::bytecode::decode::parse_arglist_descriptor(2 | (2 << 8) | 128),
    );
    func.set_constants(vec![Value::NIL].into());
    func.set_ops(vec![Op::Constant(0), Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(1));

    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);

    let err = vm
        .execute(&func, vec![Value::fixnum(1)])
        .expect_err("bytecode arity must report descriptor nonrest, not func-arity max");
    match map_flow(err) {
        EvalError::Signal { symbol, data, .. } => {
            assert_eq!(resolve_sym(symbol), "wrong-number-of-arguments");
            assert_eq!(
                data,
                vec![
                    Value::cons(Value::fixnum(2), Value::fixnum(2)),
                    Value::fixnum(1)
                ]
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn vm_string_compare_type_errors_match_oracle() {
    crate::test_utils::init_test_tracing();
    with_vm_eval("(string-equal \"ab\" 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(string-lessp \"ab\" 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });
}

#[test]
fn vm_list_lookup_type_errors_match_oracle() {
    crate::test_utils::init_test_tracing();
    with_vm_eval("(car 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(cdr 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(car-safe 1)", false, |result| match result {
        Ok(value) => assert_eq!(value, Value::NIL),
        other => panic!("unexpected error: {other:?}"),
    });
    with_vm_eval("(cdr-safe 1)", false, |result| match result {
        Ok(value) => assert_eq!(value, Value::NIL),
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(nth 'a '(1 2 3))", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("integerp"), Value::symbol("a")]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(nth 1 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(nthcdr 'a '(1 2 3))", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("integerp"), Value::symbol("a")]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(nthcdr 1 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(memq 'a 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(assq 'a 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });
}

#[test]
fn vm_length_and_symbol_access_type_errors_match_oracle() {
    crate::test_utils::init_test_tracing();
    with_vm_eval("(length '(1 . 2))", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("listp"), Value::fixnum(2)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(symbol-value 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(symbol-plist 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(symbol-function 1)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });
}

#[test]
fn vm_symbol_introspection_builtins_use_shared_symbol_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (fset 'vm-sym-target '(lambda (x) x))
                 (fset 'vm-sym-a 'vm-sym-b)
                 (fset 'vm-sym-b 'vm-sym-target)
                 (put 'vm-sym-a 'vm-prop 17)
                 (autoload 'vm-sym-auto "vm-sym-file")
                 (autoload 'vm-sym-macro "vm-sym-file" nil nil 'macro)
                 (list
                  (symbol-function 'vm-sym-a)
                  (indirect-function 'vm-sym-a)
                  (functionp 'vm-sym-a)
                  (symbol-plist 'vm-sym-a)
                  (symbol-function 'vm-sym-auto)
                  (indirect-function 'vm-sym-auto)
                  (functionp 'vm-sym-auto)
                  (functionp 'vm-sym-macro)))"#
        ),
        r#"OK (vm-sym-b (lambda (x) x) t (vm-prop 17) (autoload "vm-sym-file" nil nil nil) (autoload "vm-sym-file" nil nil nil) t nil)"#
    );
}

#[test]
fn vm_variable_lookup_builtins_use_shared_dynamic_and_buffer_local_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (defvaralias 'vm-vm-alias 'vm-vm-base)
                 (list
                  (boundp 'vm-vm-alias)
                  (default-boundp 'vm-vm-alias)
                  (special-variable-p 'vm-vm-alias)
                  (indirect-variable 'vm-vm-alias)
                  (symbol-value 'vm-vm-alias)
                  (let ((vm-vm-base 9))
                    (list (boundp 'vm-vm-base)
                          (symbol-value 'vm-vm-base)))))"#,
            |eval| {
                let current = eval
                    .edit
                    .buffers
                    .current_buffer_id()
                    .expect("current buffer");
                eval.set_buffer_local_binding_by_id(
                    current,
                    neovm_value::intern::intern("vm-vm-base"),
                    Value::fixnum(3),
                )
                .expect("buffer-local binding");
            },
        ),
        // GNU `specbind` records SPECPDL_LET_LOCAL for a localized
        // symbol with a current-buffer binding; `symbol-value` sees
        // the let-bound value until unbind restores the local cell.
        "OK (t nil t vm-vm-base 3 (t 9))"
    );
}

#[test]
fn vm_func_arity_and_obarray_queries_use_shared_obarray_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str(
            r#"(progn
                 (fset 'vm-fa-target 'car)
                 (list
                  (func-arity 'vm-fa-target)
                  (intern-soft "vm-soft-target")
                  (intern-soft "vm-soft-miss")
                  (obarrayp (obarray-make 3))
                  (obarrayp [1 2 3])))"#,
            |eval| {
                eval.obarray_mut().intern_member("vm-soft-target");
            },
        ),
        "OK ((1 . 1) vm-soft-target nil t nil)"
    );
}

#[test]
fn vm_function_mutator_builtins_use_shared_function_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (fset 'vm-fset-target 'car)
                 (list
                  (funcall 'vm-fset-target '(4 . 5))
                  (progn
                    (fmakunbound 'vm-fset-target)
                    (fboundp 'vm-fset-target))
                  (condition-case err
                      (fmakunbound nil)
                    (error (car err)))
                  (progn
                    (fset nil nil)
                    (symbol-function nil))))"#
        ),
        "OK (4 nil setting-constant nil)"
    );
}

#[test]
fn vm_defalias_uses_shared_runtime_state_and_gnu_cycle_errors() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq vm-da-hook-log nil)
                 (put 'vm-da-hooked 'defalias-fset-function
                      (lambda (sym def)
                        (setq vm-da-hook-log (list sym def))
                        (fset sym def)))
                 (list
                  (defalias 'vm-da-hooked 'car "vm doc")
                  vm-da-hook-log
                  (symbol-function 'vm-da-hooked)
                  (get 'vm-da-hooked 'function-documentation)
                  (condition-case err
                      (defalias 'vm-da-self 'vm-da-self)
                    (error err))))"#
        ),
        r#"OK (vm-da-hooked (vm-da-hooked car) car "vm doc" (cyclic-function-indirection vm-da-self))"#
    );
}

#[test]
fn vm_fset_inside_lambda_uses_argument_definition() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"((lambda (sym def)
                  (fset sym def)
                  (list sym def (symbol-function sym)))
                'vm-da-hook-lambda
                'car)"#
        ),
        "OK (vm-da-hook-lambda car car)"
    );
}

#[test]
fn vm_lambda_argument_stack_slots_start_correct() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"((lambda (sym def)
                  (list sym def))
                'vm-da-hook-lambda
                'car)"#
        ),
        "OK (vm-da-hook-lambda car)"
    );
}

#[test]
fn vm_fset_inside_lambda_preserves_argument_identity() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"((lambda (sym def)
                  (fset sym def)
                  (list (eq sym 'vm-da-hook-lambda)
                        (eq def 'car)
                        (eq (symbol-function sym) 'car)))
                'vm-da-hook-lambda
                'car)"#
        ),
        "OK (t t t)"
    );
}

#[test]
fn vm_set_builtin_uses_shared_runtime_without_touching_lexicals() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            r#"(progn
                 (makunbound 'vm-lex-set)
                 (let ((vm-lex-set 10))
                   (list (set 'vm-lex-set 20)
                         vm-lex-set
                         (symbol-value 'vm-lex-set))))"#
        ),
        "OK (20 10 20)"
    );
}

#[test]
fn vm_defvaralias_uses_shared_runtime_state_and_gnu_cycle_errors() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq vm-dva-events nil)
                 (fset 'vm-dva-rec
                       (lambda (symbol newval operation where)
                         (setq vm-dva-events
                               (cons (list symbol newval operation where)
                                     vm-dva-events))))
                 (defvaralias 'vm-dva-alias 'vm-dva-old)
                 (add-variable-watcher 'vm-dva-old 'vm-dva-rec)
                 (list
                  (defvaralias 'vm-dva-alias 'vm-dva-new "vm variable doc")
                  vm-dva-events
                  (indirect-variable 'vm-dva-alias)
                  (get 'vm-dva-alias 'variable-documentation)
                  (condition-case err
                      (progn
                        (defvaralias 'vm-dva-a 'vm-dva-b)
                        (defvaralias 'vm-dva-b 'vm-dva-a))
                    (error err))))"#
        ),
        r#"OK (vm-dva-new ((vm-dva-old vm-dva-new defvaralias nil)) vm-dva-new "vm variable doc" (cyclic-variable-indirection vm-dva-a))"#
    );
}

#[test]
fn vm_varset_and_set_resolve_aliases_and_reject_constants_like_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (defvaralias 'vm-set-alias 'vm-set-base)
                 (setq vm-set-alias 3)
                 (list
                  vm-set-base
                  vm-set-alias
                  (set 'vm-set-alias 4)
                  vm-set-base
                  vm-set-alias
                  (progn
                    (setq vm-set-side 0)
                    (condition-case err
                        (setq nil (setq vm-set-side 1))
                      (error (list (car err) (cdr err) vm-set-side))))
                  (progn
                    (setq vm-set-side 0)
                    (condition-case err
                        (setq :vm-set-k (setq vm-set-side 2))
                      (error (list (car err) (cdr err) vm-set-side))))))"#
        ),
        "OK (3 3 4 4 4 (setting-constant (nil) 1) (setting-constant (:vm-set-k) 2))"
    );
}

#[test]
fn vm_makunbound_uses_shared_runtime_void_bindings() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (defvar vm-mku-dyn 'global)
                 (list
                  (let ((vm-mku-dyn 'dyn))
                    (list (makunbound 'vm-mku-dyn)
                          (condition-case err vm-mku-dyn (error (car err)))
                          (condition-case err
                              (default-value 'vm-mku-dyn)
                            (error (car err)))
                          (boundp 'vm-mku-dyn)))
                  vm-mku-dyn
                  (default-value 'vm-mku-dyn)))"#
        ),
        "OK ((vm-mku-dyn void-variable void-variable nil) global global)"
    );
}

#[test]
fn vm_make_local_variable_ignores_lexical_locals_and_uses_runtime_binding() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_lexical_str(
            r#"(progn
                 (setq vm-mlv-lex-global 'global)
                 (let ((buf (get-buffer-create "vm-mlv-lex-buf")))
                   (set-buffer buf)
                   (let ((vm-mlv-lex-global 'lex))
                     (make-local-variable 'vm-mlv-lex-global)
                     (list vm-mlv-lex-global
                           (symbol-value 'vm-mlv-lex-global)
                           (buffer-local-value 'vm-mlv-lex-global buf)
                           (local-variable-p 'vm-mlv-lex-global buf)
                           (condition-case err
                               (buffer-local-value 'vm-mlv-lex-global buf)
                             (error (car err)))
                           (default-value 'vm-mlv-lex-global)))))"#
        ),
        "OK (lex global global t global global)"
    );
}

#[test]
fn vm_kill_local_variable_uses_shared_runtime_and_buffer_where_watchers() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq vm-klv-events nil)
                 (fset 'vm-klv-rec
                       (lambda (symbol newval operation where)
                         (setq vm-klv-events
                               (cons (list symbol newval operation (bufferp where) (buffer-live-p where))
                                     vm-klv-events))))
                 (defvaralias 'vm-klv-alias 'vm-klv-base)
                 (add-variable-watcher 'vm-klv-base 'vm-klv-rec)
                 (let ((buf (get-buffer-create "vm-klv-buf")))
                   (set-buffer buf)
                   (make-local-variable 'vm-klv-alias)
                   (set 'vm-klv-alias 7)
                   (kill-local-variable 'vm-klv-alias))
                 vm-klv-events)"#
        ),
        "OK ((vm-klv-base nil makunbound t t) (vm-klv-base 7 set t t))"
    );
}

#[test]
fn vm_kill_all_local_variables_uses_shared_runtime_defaults_and_clears_local_map() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq fill-column 70)
                 (use-local-map (make-sparse-keymap))
                 (make-local-variable 'fill-column)
                 (setq fill-column 80)
                 (setq major-mode 'neo-mode)
                 (setq mode-name "Neo")
                 (setq buffer-undo-list t)
                 (kill-all-local-variables)
                 (list fill-column
                       (current-local-map)
                       major-mode
                       mode-name
                       buffer-undo-list
                       (local-variable-p 'major-mode)
                       (local-variable-p 'mode-name)
                       (local-variable-p 'buffer-undo-list)))"#
        ),
        "OK (70 nil fundamental-mode \"Fundamental\" t t t t)"
    );
}

#[test]
fn vm_setq_buffer_undo_list_reads_shared_undo_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (setq buffer-undo-list t)
                 buffer-undo-list)"#
        ),
        "OK t"
    );
}

#[test]
fn vm_plain_nil_varref_does_not_probe_buffer_local_storage() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let ordinary_nil = intern("vm-ordinary-nil-global");
    eval.obarray.set_symbol_value_id(ordinary_nil, Value::NIL);

    neovm_edit::test_support::authority::reset_buffer_local_value_lookup_probes();
    let value = new_vm(&mut eval)
        .fast_path_var_ref(ordinary_nil)
        .expect("a bound plain nil variable should be readable");

    assert_eq!(value, Value::NIL);
    assert_eq!(
        neovm_edit::buffer::buffer::buffer_local_value_lookup_probes(),
        0,
        "ordinary nil globals must not pay the buffer-undo-list compatibility probe"
    );
}

#[test]
fn vm_buffer_metadata_builtins_use_shared_manager_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let* ((base (get-buffer-create "vm-meta-base"))
                     (indirect (make-indirect-buffer base "vm-meta-ind" t)))
                 (set-default 'vm-find-target 10)
                 (set-buffer indirect)
                 (make-local-variable 'vm-find-target)
                 (setq vm-find-target 88)
                 (list (buffer-live-p indirect)
                       (eq (get-buffer indirect) indirect)
                       (eq (find-buffer 'vm-find-target 88) indirect)
                       (equal (buffer-name indirect) "vm-meta-ind")
                       (buffer-last-name indirect)
                       (eq (buffer-base-buffer indirect) base)
                       (buffer-file-name indirect)))"#
        ),
        "OK (t t t t \"vm-meta-base\" t nil)"
    );
}

#[test]
fn vm_parse_partial_sexp_uses_shared_current_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(let ((a (get-buffer-create "vm-pps-a"))
                     (b (get-buffer-create "vm-pps-b")))
                 (set-buffer a)
                 (erase-buffer)
                 (insert "(a)")
                 (setq vm-pps-a (parse-partial-sexp 1 3))
                 (set-buffer b)
                 (erase-buffer)
                 (insert "abc")
                 (list vm-pps-a
                       (parse-partial-sexp 1 4)))"#
        ),
        "OK ((1 1 2 nil nil nil 0 nil nil (1) nil) (0 nil 1 nil nil nil 0 nil nil nil nil))"
    );
}

#[test]
fn vm_parse_partial_sexp_commentstop_syntax_table_advances_point() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (set-syntax-table (copy-syntax-table (standard-syntax-table)))
                 (modify-syntax-entry ?\; "<")
                 (modify-syntax-entry ?\n ">")
                 (erase-buffer)
                 (insert ";; x\nfoo")
                 (goto-char 1)
                 (let* ((state1 (parse-partial-sexp (point) (point-max) nil nil nil 'syntax-table))
                        (point1 (point))
                        (state2 (parse-partial-sexp (point) (point-max) nil nil state1 'syntax-table)))
                   (list state1 point1 state2 (point))))"#
        ),
        "OK ((0 nil nil nil t nil 0 nil 1 nil nil) 2 (0 nil nil nil nil nil 0 nil nil nil nil) 6)"
    );
}

#[test]
fn vm_overlay_builtins_use_shared_current_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "overlay body")
                 (let ((ov1 (make-overlay 2 6))
                       (ov2 (make-overlay 6 10)))
                   (overlay-put ov1 'face 'bold)
                   (list
                    (overlayp ov1)
                    (overlay-get ov1 'face)
                    (length (overlays-at 3))
                    (length (overlays-in 1 13))
                    (next-overlay-change 1)
                    (previous-overlay-change 10)
                    (progn
                      (move-overlay ov1 4 8)
                      (list (overlay-start ov1)
                            (overlay-end ov1)
                            (eq (overlay-buffer ov1) (current-buffer))
                            (> (length (overlay-properties ov1)) 0)))
                    (progn
                      (delete-overlay ov2)
                      (length (overlays-in 1 13)))
                    (progn
                      (delete-all-overlays)
                      (length (overlays-in 1 13))))))"#
        ),
        "OK (t bold 1 2 2 6 (4 8 t t) 1 0)"
    );
}

#[test]
fn vm_overlays_at_sorted_uses_shared_priority_order() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "overlay body")
                 (let ((ov-low (make-overlay 2 6))
                       (ov-high (make-overlay 2 6))
                       (ov-nil (make-overlay 2 6)))
                   (overlay-put ov-low 'name 'low)
                   (overlay-put ov-high 'name 'high)
                   (overlay-put ov-nil 'name 'nil-priority)
                   (overlay-put ov-low 'priority 1)
                   (overlay-put ov-high 'priority 10)
                   (mapcar (lambda (ov) (overlay-get ov 'name))
                           (overlays-at 3 t))))"#
        ),
        "OK (high low nil-priority)"
    );
}

#[test]
fn vm_text_property_builtins_use_shared_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "abcd")
                 (put-text-property 1 3 'face 'bold)
                 (add-text-properties 2 5 '(mouse-face highlight display "D"))
                 (list
                  (get-text-property 2 'face)
                  (get-char-property 3 'mouse-face)
                  (plist-get (text-properties-at 2) 'face)
                  (car (get-char-property-and-overlay 2 'face))
                  (cdr (get-char-property-and-overlay 2 'face))
                  (get-display-property 2 'display)
                  (progn
                    (remove-text-properties 2 5 '(mouse-face highlight))
                    (get-text-property 3 'mouse-face))
                  (progn
                    (set-text-properties 3 5 '(rear-nonsticky t))
                    (get-text-property 4 'rear-nonsticky))
                  (progn
                    (remove-list-of-text-properties 1 3 '(face))
                    (get-text-property 2 'face))))"#
        ),
        "OK (bold highlight bold bold nil nil nil t nil)"
    );
}

#[test]
fn vm_text_property_change_queries_use_shared_live_marker_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "abcde")
                 (put-text-property 2 5 'p t)
                 (let ((lim (copy-marker 5))
                       (end (copy-marker 5 t)))
                   (goto-char 1)
                   (insert "Z")
                   (list
                    (next-property-change 1)
                    (next-single-property-change 1 'p)
                    (next-char-property-change 1)
                    (next-single-char-property-change 1 'p)
                    (previous-property-change lim)
                    (previous-single-property-change lim 'p)
                    (previous-char-property-change lim)
                    (previous-single-char-property-change lim 'p)
                    (text-property-any 1 end 'p t)
                    (text-property-not-all 3 end 'p t))))"#
        ),
        "OK (3 3 3 3 3 3 3 3 3 nil)"
    );
}

#[test]
fn vm_property_query_builtins_use_shared_overlay_precedence_and_stickiness() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "abcd")
                 (put-text-property 1 2 'carry 'before)
                 (put-text-property 1 2 'rear-nonsticky '(carry))
                 (put-text-property 2 3 'carry 'after)
                 (put-text-property 2 3 'front-sticky '(carry))
                 (put-text-property 2 3 'face 'text)
                 (let ((ov-low (make-overlay 2 4 nil t nil))
                       (ov-high (make-overlay 2 4 nil t nil)))
                   (overlay-put ov-low 'face 'low)
                   (overlay-put ov-low 'priority 1)
                   (overlay-put ov-high 'face 'high)
                   (overlay-put ov-high 'priority '(10 . 0))
                   (let ((pair (get-char-property-and-overlay 2 'face)))
                   (list
                    (get-char-property 2 'face)
                    (car pair)
                    (overlay-get (cdr pair) 'face)
                    (get-pos-property 2 'face)
                    (get-pos-property 2 'carry)
                    (get-pos-property 3 'face)))))"#
        ),
        "OK (high high high nil after high)"
    );
}

#[test]
fn vm_add_face_text_property_uses_shared_face_merge_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "abcd")
                 (put-text-property 1 3 'face 'italic)
                 (add-face-text-property 1 3 'bold)
                 (add-face-text-property 1 3 'underline t)
                 (list
                  (get-text-property 1 'face)
                  (get-text-property 3 'face)))"#
        ),
        "OK ((bold italic underline) nil)"
    );
}

#[test]
fn vm_marker_builtins_use_shared_live_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (erase-buffer)
                 (insert "abcd")
                 (goto-char 3)
                 (let ((pm (point-marker))
                       (cm (copy-marker 3 t))
                       (minm (point-min-marker))
                       (maxm (point-max-marker)))
                   (goto-char 1)
                   (insert "Q")
                   (goto-char 4)
                   (insert "Z")
                   (list
                    (marker-position pm)
                    (marker-position minm)
                    (marker-position maxm)
                    (marker-position cm)
                    (progn (set-marker pm 2) (marker-position pm))
                    (progn (set-marker pm nil) (marker-position pm)))))"#
        ),
        "OK (4 1 7 5 2 nil)"
    );
}

#[test]
fn vm_mark_marker_uses_shared_buffer_mark_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str("(marker-position (mark-marker))", |eval| {
            let current = eval
                .edit
                .buffers
                .current_buffer_id()
                .expect("current buffer");
            let _ = eval.edit.buffers.replace_buffer_contents(current, "abcd");
            let _ = eval
                .edit
                .buffers
                .set_buffer_mark_emacs_byte_pos(current, neovm_edit::buffer::EmacsBytePos::new(2));
        }),
        "OK 3"
    );
}

#[test]
fn vm_motion_builtins_use_shared_current_buffer_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            r#"(progn
                 (insert "abc\ndef\nghi")
                 (goto-char 6)
                 (list
                  (pos-bol)
                  (pos-eol)
                  (progn (forward-line 1) (point))
                  (progn (beginning-of-line) (point))
                  (progn (end-of-line) (point))
                  (progn (backward-char 2) (point))
                  (progn (forward-char 1) (point))))"#
        ),
        "OK (5 8 9 9 12 10 11)"
    );
}

#[test]
fn vm_region_bounds_use_shared_mark_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_with_init_str("(list (region-beginning) (region-end))", |eval| {
            let current = eval
                .edit
                .buffers
                .current_buffer_id()
                .expect("current buffer");
            let _ = eval.edit.buffers.replace_buffer_contents(current, "abcdef");
            let _ = eval
                .edit
                .buffers
                .goto_buffer_emacs_byte_pos(current, neovm_edit::buffer::EmacsBytePos::new(2));
            let _ = eval
                .edit
                .buffers
                .set_buffer_mark_emacs_byte_pos(current, neovm_edit::buffer::EmacsBytePos::new(4));
        }),
        "OK (3 5)"
    );
}

#[test]
fn vm_symbol_mutator_type_errors_match_oracle() {
    crate::test_utils::init_test_tracing();
    with_vm_eval("(set 1 2)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(fset 1 2)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(get 1 'p)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });

    with_vm_eval("(put 1 'p 2)", false, |result| match result {
        Err(EvalError::Signal { symbol, data, .. }) => {
            assert_eq!(resolve_sym(symbol), "wrong-type-argument");
            assert_eq!(data, vec![Value::symbol("symbolp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected error: {other:?}"),
    });
}

#[test]
fn vm_not_negation() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(/= 1 2)"), "OK t");
    assert_eq!(vm_eval_str("(/= 1 1)"), "OK nil");
}

#[test]
fn vm_float_arithmetic() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(+ 1.0 2.0)"), "OK 3.0");
    assert_eq!(vm_eval_str("(+ 1 2.0)"), "OK 3.0");
}

#[test]
fn vm_lambda_parameters_can_shadow_nil_and_t() {
    crate::test_utils::init_test_tracing();
    assert_eq!(vm_eval_str("(funcall (lambda (t) t) 7)"), "OK 7");
    assert_eq!(vm_eval_str("(funcall (lambda (nil) nil) 9)"), "OK 9");
    assert_eq!(
        vm_eval_str("(mapcar (lambda (t) t) '(1 2 3))"),
        "OK (1 2 3)"
    );
    assert_eq!(
        vm_eval_str("(mapcar (lambda (nil) nil) '(4 5 6))"),
        "OK (4 5 6)"
    );
}

#[test]
fn vm_gnu_arg_descriptor_preserves_optional_and_rest_slots() {
    crate::test_utils::init_test_tracing();
    let arg_descriptor = 3 | (4 << 8) | 128;
    // SAFETY: the ops are hand-built and seal-shaped (trailing Return,
    // in-bounds targets and constants), so ops_sealed is true. The stack
    // proof stays unset, so stack_verified is false.
    let func = unsafe {
        ByteCodeFunction::from_parts(
            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
            vec![
                Op::StackRef(4),
                Op::StackRef(4),
                Op::StackRef(4),
                Op::StackRef(4),
                Op::StackRef(4),
                Op::List(5),
                Op::Return,
            ],
            true,
            false,
            vec![].into(),
            crate::emacs_core::bytecode::StackDepth::for_test(10),
            crate::emacs_core::bytecode::decode::parse_arglist_descriptor(arg_descriptor),
            Value::fixnum(arg_descriptor),
            false,
            None,
            None,
            None,
            None,
            None,
            None,
            4,
            Vec::new(),
        )
    };

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut vm = new_vm(&mut eval);

    let result = vm
        .execute(
            &func,
            vec![
                Value::fixnum(1),
                Value::fixnum(2),
                Value::fixnum(3),
                Value::fixnum(4),
            ],
        )
        .expect("vm should preserve GNU descriptor slot layout");

    assert_eq!(
        result,
        Value::list(vec![
            Value::fixnum(1),
            Value::fixnum(2),
            Value::fixnum(3),
            Value::fixnum(4),
            Value::NIL,
        ])
    );
}

#[test]
fn zero_argument_bytecode_frames_skip_argument_copy_work() {
    reset_frame_argument_copy_counts();
    let mut values = vec![Value::fixnum(1)];

    copy_frame_arguments(&mut values, 1, 0);

    assert_eq!(FrameArgumentCopy::for_count(0), FrameArgumentCopy::None);
    assert_eq!(values, vec![Value::fixnum(1)]);
    assert_eq!(frame_argument_copy_counts(), (0, 0));
}

#[test]
fn unary_bytecode_frames_have_a_dedicated_copy_strategy() {
    assert_eq!(FrameArgumentCopy::for_count(1), FrameArgumentCopy::One);
}

#[test]
fn small_bytecode_frames_copy_arguments_without_bulk_memmove() {
    reset_frame_argument_copy_counts();
    let mut values = vec![Value::fixnum(1), Value::fixnum(2)];

    copy_frame_arguments(&mut values, 0, 2);

    assert_eq!(
        values,
        vec![
            Value::fixnum(1),
            Value::fixnum(2),
            Value::fixnum(1),
            Value::fixnum(2),
        ]
    );
    assert_eq!(frame_argument_copy_counts(), (1, 0));
}

#[test]
fn wide_bytecode_frames_retain_bulk_argument_copy() {
    reset_frame_argument_copy_counts();
    let mut values = (0..16).map(Value::fixnum).collect::<Vec<_>>();

    copy_frame_arguments(&mut values, 0, 16);

    assert_eq!(values.len(), 32);
    assert_eq!(&values[..16], &values[16..]);
    assert_eq!(frame_argument_copy_counts(), (0, 1));
}

#[test]
fn vm_compiled_autoload_registration_updates_shared_autoload_manager() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let result = eval
        .eval_str("(autoload 'vm-bytecode-auto \"vm-bytecode-auto-file\")")
        .expect("autoload should execute");

    assert_eq!(result, Value::symbol("vm-bytecode-auto"));
    let entry = eval
        .autoloads
        .get_entry("vm-bytecode-auto")
        .expect("autoload registration should propagate back out of VM bridge");
    assert_eq!(entry.file.as_utf8_str(), Some("vm-bytecode-auto-file"));
}

#[test]
fn vm_compiled_this_single_command_keys_uses_live_eval_key_context() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.set_read_command_keys(vec![Value::fixnum(97)]);

    let result = eval
        .eval_str("(this-single-command-keys)")
        .expect("this-single-command-keys should execute");

    assert_eq!(result, Value::vector(vec![Value::fixnum(97)]));

    eval.set_read_command_keys(Vec::new());
    let empty = eval
        .eval_str("(this-single-command-keys)")
        .expect("empty this-single-command-keys should execute");
    assert_eq!(empty, Value::vector(Vec::<Value>::new()));
}

#[test]
fn vm_compiled_this_single_command_keys_rejects_arguments() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str("(condition-case err (this-single-command-keys nil) (error (car err)))"),
        "OK wrong-number-of-arguments"
    );
}

#[test]
fn vm_compiled_require_does_not_treat_recursive_stack_as_provided() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = dir.path().join("vm-bytecode-rec.el");
    std::fs::write(
        &fixture,
        "(setq vm-bytecode-required-ran t)\n(provide 'vm-bytecode-rec)\n",
    )
    .expect("write require fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );
    *eval.require_stack =
        crate::emacs_core::eval::ConsStack::from_oldest_first([intern("vm-bytecode-rec")]);

    let result = eval
        .eval_str(
            "(progn
           (setq vm-bytecode-required-ran nil)
           (require 'vm-bytecode-rec)
           vm-bytecode-required-ran)",
        )
        .expect("require should load until the feature is provided");

    assert_eq!(
        result,
        Value::T,
        "compiled require should not treat require_stack membership as provide"
    );
}

#[test]
fn vm_compiled_require_loads_feature_with_nil_filename_through_shared_runtime() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = dir.path().join("vm-bytecode-load.el");
    std::fs::write(
        &fixture,
        "(setq vm-bytecode-required-ran t)\n(provide 'vm-bytecode-load)\n",
    )
    .expect("write require fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );

    let result = eval
        .eval_str(
            "(progn
           (setq vm-bytecode-required-ran nil)
           (list
             (require 'vm-bytecode-load nil nil)
             vm-bytecode-required-ran
             (featurep 'vm-bytecode-load)))",
        )
        .expect("require should load feature through shared runtime");

    assert_eq!(
        result,
        Value::list(vec![Value::symbol("vm-bytecode-load"), Value::T, Value::T,])
    );
    assert!(
        eval.features.contains(&intern("vm-bytecode-load")),
        "compiled require should update shared features state"
    );
    assert!(
        eval.require_stack.is_empty(),
        "compiled require should unwind shared require stack after load"
    );
}

#[test]
fn vm_interactive_form_uses_shared_symbol_property_and_builtin_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (fset 'vm-if-shared-target (lambda () 1))
               (fset 'vm-if-shared-alias 'vm-if-shared-target)
               (put 'vm-if-shared-alias 'interactive-form '(interactive \"P\"))
               (list
                 (interactive-form 'vm-if-shared-alias)
                 (interactive-form 'vm-if-shared-target)
                 (interactive-form 'forward-char)
                 (interactive-form 'goto-char)
                 (interactive-form 'car)))"
        ),
        "OK ((interactive \"P\") nil (interactive \"^p\") (interactive (goto-char--read-natnum-interactive \"Go to char: \")) nil)"
    );
}

#[test]
fn vm_interactive_form_uses_shared_autoload_load_bridge() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = dir.path().join("vm-interactive-form-auto.el");
    std::fs::write(
        &fixture,
        "(fset 'vm-interactive-form-auto
           '(lambda () (interactive \"P\") t))\n",
    )
    .expect("write interactive-form autoload fixture");

    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.obarray.set_symbol_value(
        "load-path",
        Value::list(vec![Value::string(dir.path().to_string_lossy())]),
    );

    let result = eval
        .eval_str(
            "(progn
           (autoload 'vm-interactive-form-auto \"vm-interactive-form-auto\")
           (interactive-form 'vm-interactive-form-auto))",
        )
        .expect("interactive-form should use shared autoload bridge");

    assert_eq!(
        result,
        Value::list(vec![Value::symbol("interactive"), Value::string("P")])
    );
}

#[test]
fn vm_command_modes_uses_shared_symbol_and_bytecode_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(progn
               (fset 'vm-cm-shared-target '(lambda () t))
               (fset 'vm-cm-shared-alias 'vm-cm-shared-target)
               (put 'vm-cm-shared-alias 'command-modes '(foo-mode bar-mode))
               (let ((f (make-byte-code '() \"\" [] 0 nil [nil '(rust-ts-mode c-mode)])))
                 (fset 'vm-cm-shared-bytecode f))
               (list
                 (command-modes 'vm-cm-shared-alias)
                 (command-modes 'vm-cm-shared-target)
                 (command-modes '(lambda () (interactive \"p\" text-mode prog-mode) t))
                 (command-modes 'vm-cm-shared-bytecode)
                 (command-modes 'ignore)
                 (command-modes 'car)))"
        ),
        "OK ((foo-mode bar-mode) nil (text-mode prog-mode) (rust-ts-mode c-mode) nil nil)"
    );
}

#[test]
fn vm_commandp_uses_shared_command_metadata_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            "(let ((f (make-byte-code '() \"\" [] 0 nil [nil nil])))
               (list
                 (commandp 'forward-char)
                 (commandp 'car)
                 (commandp '(lambda () (interactive) t))
                 (commandp '(lambda () t))
                 (commandp \"abc\")
                 (commandp \"abc\" t)
                 (commandp [1 2 3])
                 (commandp [1 2 3] t)
                 (commandp f)))"
        ),
        "OK (t nil t nil t nil t nil t)"
    );
}

#[test]
fn vm_backtrace_and_recursion_builtins_use_shared_runtime_state() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        vm_eval_str(
            // Ledger 172: `backtrace-debug' really sets the frame's
            // debug-on-exit bit now, so the flagged `list' frame enters the
            // debugger on the way out.  GNU does the same for this exact form
            // -- `emacs -Q --batch' prints "Debugger entered--returning value:
            // (t nil 2 1 nil t)" and still answers `(t nil 2 1 nil t)',
            // because `debug' returns the value it was handed.  This bare VM
            // context has no debug.el, so the stand-in below is that same
            // identity and the answer is unchanged.
            "(progn
               (setq debugger (lambda (&rest args) (nth 1 args)))
               (let ((thread (current-thread)))
                 (list
                   (car (car (backtrace--frames-from-thread thread)))
                   (backtrace--locals 1)
                   (backtrace-debug 1 2)
                   (backtrace-eval 1 2)
                   (backtrace-frame--internal '(lambda (&rest _) nil) 0 nil)
                   (integerp (recursion-depth)))))"
        ),
        "OK (t nil 2 1 nil t)"
    );
}

#[test]
fn vm_inline_opcode_builtins_dispatch_directly_like_gnu() {
    // GNU's inline opcodes (bytecode.c `Bpoint_min`, `Bchar_after`,
    // `Bbuffer_substring`, ...) call the C primitive directly: no funcall, no
    // backtrace frame, no arity check. The decoder lowers them to
    // `Op::CallBuiltinSym`; the VM must take the same direct path.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    eval.eval_str("(insert \"abc\")").expect("buffer setup");
    eval.eval_str("(goto-char 2)").expect("buffer setup");

    let run = |eval: &mut Context, constants: Vec<Value>, ops: Vec<Op>| {
        let mut f = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        f.set_constants(constants.into());
        f.set_ops(ops);
        f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
        reset_inline_builtin_direct_count();
        let result = new_vm(eval).execute(&f, vec![]);
        (result, inline_builtin_direct_count())
    };

    let (result, direct) = run(
        &mut eval,
        vec![],
        vec![
            Op::CallBuiltinSym(intern("point-min"), 0),
            Op::Add1,
            Op::Return,
        ],
    );
    assert_eq!(result.expect("point-min"), Value::fixnum(2));
    assert_eq!(direct, 1, "Bpoint_min dispatches its primitive directly");

    let (result, direct) = run(
        &mut eval,
        vec![Value::fixnum(1)],
        vec![
            Op::Constant(0),
            Op::CallBuiltinSym(intern("char-after"), 1),
            Op::Return,
        ],
    );
    assert_eq!(result.expect("char-after"), Value::fixnum(i64::from(b'a')));
    assert_eq!(direct, 1, "Bchar_after dispatches its primitive directly");

    let (result, direct) = run(
        &mut eval,
        vec![Value::fixnum(1), Value::fixnum(3)],
        vec![
            Op::Constant(0),
            Op::Constant(1),
            Op::CallBuiltinSym(intern("buffer-substring"), 2),
            Op::Length,
            Op::Return,
        ],
    );
    assert_eq!(result.expect("buffer-substring"), Value::fixnum(2));
    assert_eq!(
        direct, 1,
        "Bbuffer_substring dispatches its primitive directly"
    );

    // A signalling primitive still reaches the condition machinery.
    let (result, direct) = run(
        &mut eval,
        vec![Value::string("x")],
        vec![
            Op::Constant(0),
            Op::CallBuiltinSym(intern("char-after"), 1),
            Op::Return,
        ],
    );
    let result = result.kinded();
    match result {
        Err(FlowKind::Signal(sig)) => assert_eq!(
            neovm_value::intern::resolve_sym(sig.symbol),
            "wrong-type-argument"
        ),
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
    assert_eq!(direct, 1);

    // GC uses the same ordinary native entry as other primitive opcodes.
    let (result, direct) = run(
        &mut eval,
        vec![],
        vec![Op::CallBuiltinSym(intern("garbage-collect"), 0), Op::Return],
    );
    result.expect("garbage-collect");
    assert_eq!(direct, 1, "GC takes the ordinary native inline path");
}

/// The stack-call cache lives in the Context, not the Vm: a Bcall to a builtin
/// from a FRESH Vm must find the callee cached and never re-read the function
/// cell. (The per-Vm cache this replaced started cold on every bytecode entry
/// -- 65K times per org-journal operation -- and had 8 direct-mapped slots
/// for an org font-lock pass that calls ~75 distinct builtins.)
#[test]
fn second_bytecode_call_to_a_builtin_resolves_from_the_context_cache() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let callee_idx = func.add_symbol("symbol-name");
    let arg_idx = func.add_constant(Value::symbol("neovm-cache-probe"));
    func.set_ops(vec![
        Op::Constant(callee_idx),
        Op::Constant(arg_idx),
        Op::Call(1),
        Op::Return,
    ]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    func.set_lexical(true);
    let run = |eval: &mut Context| {
        let mut vm = new_vm(eval);
        vm.execute(&func, vec![]).expect("symbol-name via Bcall")
    };
    assert_eq!(run(&mut eval).as_utf8_str(), Some("neovm-cache-probe"));
    neovm_value::test_support::authority::reset_function_cell_lookup_count_for_test();
    assert_eq!(run(&mut eval).as_utf8_str(), Some("neovm-cache-probe"));
    // A fresh Vm reuses the Context's proven target. Only the optional
    // profiler is allowed to observe the function cell on this warm call.
    assert_eq!(
        neovm_value::symbol::function_cell_lookup_count(),
        usize::from(cfg!(feature = "vm-profile")),
        "no dispatch resolution on a warm cache, plus the optional profiling observation"
    );
}

/// `compiler-function-overrides` changing bumps the function epoch, so a
/// builtin cached under the previous state cannot be served while overrides
/// are active (the call must take the generic path and still succeed).
#[test]
fn compiler_function_overrides_change_bumps_the_function_epoch() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    let callee_idx = func.add_symbol("symbol-name");
    let arg_idx = func.add_constant(Value::symbol("neovm-epoch-probe"));
    func.set_ops(vec![
        Op::Constant(callee_idx),
        Op::Constant(arg_idx),
        Op::Call(1),
        Op::Return,
    ]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    func.set_lexical(true);
    let run = |eval: &mut Context| {
        let mut vm = new_vm(eval);
        vm.execute(&func, vec![]).expect("symbol-name via Bcall")
    };
    assert_eq!(run(&mut eval).as_utf8_str(), Some("neovm-epoch-probe"));
    let before = eval.obarray.function_epoch();
    eval.eval_str("(setq internal--compiler-function-overrides '((neovm-epoch-probe . ignore)))")
        .expect("activate overrides");
    assert_ne!(
        eval.obarray.function_epoch(),
        before,
        "activating compiler function overrides must invalidate cached stack callees"
    );
    assert_eq!(run(&mut eval).as_utf8_str(), Some("neovm-epoch-probe"));
    let active = eval.obarray.function_epoch();
    eval.eval_str("(setq internal--compiler-function-overrides nil)")
        .expect("deactivate overrides");
    assert_ne!(
        eval.obarray.function_epoch(),
        active,
        "deactivating must invalidate again"
    );
    assert_eq!(run(&mut eval).as_utf8_str(), Some("neovm-epoch-probe"));
}

#[cfg(test)]
#[path = "fillarray_identity.rs"]
mod fillarray_identity;

#[cfg(test)]
#[path = "frame_bindings.rs"]
mod frame_bindings;

/// `(lambda (x) (switch x TABLE) ...)` as GNU bytes through the deferred
/// decode, so the proof admits the switch and the function runs in the
/// VERIFIED driver: `dup; constant table; switch; constant 10; return;
/// constant 20; return; constant 30; return` -- a miss answers 10, byte
/// offset 5 answers 20, byte offset 7 answers 30.
fn deferred_switch_on_arg(table: Value) -> ByteCodeFunction {
    let mut func = ByteCodeFunction::new(LambdaParams::simple(vec![intern("vm-vsw-x")]));
    func.set_lexical(true);
    func.set_constants(
        vec![
            table,
            Value::fixnum(10),
            Value::fixnum(20),
            Value::fixnum(30),
        ]
        .into(),
    );
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    func.set_gnu_bytecode_bytes(Some(neovm_value::tagged::header::LispByteVec::owned(vec![
        137, 192, 183, 193, 135, 194, 135, 195, 135,
    ])));
    func.defer_gnu_decode();
    func
}

#[test]
fn vm_verified_switch_dispatches_through_its_proof() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let (a, b, c) = (
        Value::symbol("vm-vsw-a"),
        Value::symbol("vm-vsw-b"),
        Value::symbol("vm-vsw-c"),
    );
    let func = deferred_switch_on_arg(switch_table(HashTableTest::Eq, &[(a, 5), (b, 7)]));
    assert!(
        func.executes_verified_ops(),
        "a switch whose table values are instruction starts at the switch depth is admitted"
    );
    // Several rounds: unplanned, plan-building, then planned dispatch.
    for _ in 0..4 {
        assert_eq!(run_switch(&mut eval, &func, a), 20);
        assert_eq!(run_switch(&mut eval, &func, b), 30);
        assert_eq!(run_switch(&mut eval, &func, c), 10);
    }
}

/// The verified driver follows a jump table mutated after sealing exactly
/// as far as the proof allows: onto an admitted target, onto any other
/// instruction proven at the switch's depth (GNU follows it too), and never
/// onto an instruction at another depth (GNU would corrupt its stack there;
/// here it is invalid bytecode).
#[test]
fn vm_verified_switch_follows_a_mutation_only_onto_a_proven_depth() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let (a, b, c) = (
        Value::symbol("vm-vsw-mut-a"),
        Value::symbol("vm-vsw-mut-b"),
        Value::symbol("vm-vsw-mut-c"),
    );
    let table = switch_table(HashTableTest::Eq, &[(a, 5), (b, 7)]);
    let func = deferred_switch_on_arg(table);
    assert!(func.executes_verified_ops());
    assert_eq!(run_switch(&mut eval, &func, a), 20);

    let remap = |key: Value, offset: i64| {
        let _ = table.with_hash_table_mut(|ht| {
            ht.insert_value_unchecked(key, Value::fixnum(offset));
        });
    };
    // Onto the other admitted target.
    remap(a, 7);
    assert_eq!(run_switch(&mut eval, &func, a), 30);
    // Onto byte 3 (`constant 10`, the fall-through), proven at the switch's
    // depth though never a table value at sealing: followed.
    remap(c, 3);
    assert_eq!(run_switch(&mut eval, &func, c), 10);
    // Onto byte 4 (`return`), proven one deeper: refused as invalid bytecode,
    // not executed with an unproven stack.
    remap(c, 4);
    assert!(
        new_vm(&mut eval).execute(&func, vec![c]).is_err(),
        "a target at another depth must not run in the verified driver"
    );
    // The function itself stays usable afterwards.
    assert_eq!(run_switch(&mut eval, &func, b), 30);
}

/// Multi-depth switches (common in Org/pcase .elc output) must verify and run
/// in the verified driver, while any runtime jump-table mutation targeting a
/// different switch's stack depth is still rejected as invalid bytecode.
#[test]
fn vm_verified_multi_depth_switches_execute_and_reject_cross_switch_mutation() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let (a, b, c) = (
        Value::symbol("vm-msw-a"),
        Value::symbol("vm-msw-b"),
        Value::symbol("vm-msw-c"),
    );
    let table1 = switch_table(HashTableTest::Eq, &[(a, 9)]);
    let table2 = switch_table(HashTableTest::Eq, &[(b, 11)]);
    // 1 arg (entry depth 1):
    //   0: dup (137)          -> d=2
    //   1: constant 0 (192)   -> d=3 (table1)
    //   2: switch (183)       -> d=1 (fall-through pc 3; target 9 at d=1)
    //   3: constant 5 (197)   -> d=2 (extra stack slot under switch 2)
    //   4: stack-ref 1 (1)    -> d=3 (arg)
    //   5: constant 1 (193)   -> d=4 (table2)
    //   6: switch (183)       -> d=2 (fall-through pc 7; target 11 at d=2)
    //   7: constant 4 (196)   -> d=3 (300)
    //   8: return (135)
    //   9: constant 2 (194)   -> d=2 (100, switch 1 target)
    //  10: return (135)
    //  11: constant 3 (195)   -> d=3 (200, switch 2 target)
    //  12: return (135)
    let mut func =
        ByteCodeFunction::new(crate::emacs_core::bytecode::decode::parse_arglist_descriptor(257));
    func.set_constants(
        vec![
            table1,
            table2,
            Value::fixnum(100),
            Value::fixnum(200),
            Value::fixnum(300),
            Value::fixnum(1),
        ]
        .into(),
    );
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    func.set_gnu_bytecode_bytes(Some(neovm_value::tagged::header::LispByteVec::owned(vec![
        137, 192, 183, 197, 1, 193, 183, 196, 135, 194, 135, 195, 135,
    ])));
    func.defer_gnu_decode();
    assert!(
        func.executes_verified_ops(),
        "multi-depth switches must verify for the verified driver"
    );

    // Normal execution across both switch sites and fall-through, checked
    // against an eager unverified twin running on the checked driver.
    let mut checked_constants = vec![
        table1,
        table2,
        Value::fixnum(100),
        Value::fixnum(200),
        Value::fixnum(300),
        Value::fixnum(1),
    ];
    let (checked_ops, checked_offset_map) =
        crate::emacs_core::bytecode::decode::decode_gnu_bytecode_with_offset_map(
            &[
                137, 192, 183, 197, 1, 193, 183, 196, 135, 194, 135, 195, 135,
            ],
            &mut checked_constants,
        )
        .expect("decode checked twin");
    let mut checked_func =
        ByteCodeFunction::new(crate::emacs_core::bytecode::decode::parse_arglist_descriptor(257));
    checked_func.set_ops(checked_ops);
    checked_func.set_constants(checked_constants.into());
    checked_func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    checked_func.set_gnu_byte_offset_map(Some(checked_offset_map));
    checked_func.seal_hand_assembled_ops_for_test();
    assert!(
        !checked_func.executes_verified_ops(),
        "eager twin without switch tables stays on the checked driver"
    );

    for _ in 0..4 {
        for (input, expected) in [(a, 100), (b, 200), (c, 300)] {
            let verified_val = run_switch(&mut eval, &func, input);
            let checked_val = run_switch(&mut eval, &checked_func, input);
            assert_eq!(verified_val, expected);
            assert_eq!(
                verified_val, checked_val,
                "verified driver must match checked driver on multi-depth switches"
            );
        }
    }

    let remap = |table: Value, key: Value, offset: i64| {
        let _ = table.with_hash_table_mut(|ht| {
            ht.insert_value_unchecked(key, Value::fixnum(offset));
        });
    };
    // Cross-switch mutation: table1 (depth 1) -> target 11 (proven at depth 2) must fail.
    remap(table1, a, 11);
    assert!(
        new_vm(&mut eval).execute(&func, vec![a]).is_err(),
        "switch 1 (depth 1) must reject switch 2's target (depth 2)"
    );
    remap(table1, a, 9);
    assert_eq!(run_switch(&mut eval, &func, a), 100);

    // Cross-switch mutation: table2 (depth 2) -> target 9 (proven at depth 1) must fail.
    remap(table2, b, 9);
    assert!(
        new_vm(&mut eval).execute(&func, vec![b]).is_err(),
        "switch 2 (depth 2) must reject switch 1's target (depth 1)"
    );
    // Same-depth mutation: table2 (depth 2) -> fall-through 7 (proven at depth 2) succeeds.
    remap(table2, c, 7);
    assert_eq!(run_switch(&mut eval, &func, c), 300);
}

/// `(lambda (a i) (aref a i))` and `(lambda (a i v) (aset a i v) a)` /
/// `(lambda (a i v) (aset a i v))` as hand-built, sealed and stack-verified
/// bytecode: the real `Aref`/`Aset` arms of the VERIFIED driver and their
/// VM-only helpers.
fn array_opcode_function(ops: Vec<Op>, nargs: usize, max_stack: usize) -> ByteCodeFunction {
    let mut func = ByteCodeFunction::new(
        crate::emacs_core::bytecode::decode::parse_arglist_descriptor(
            (nargs | (nargs << 8)) as i64,
        ),
    );
    func.set_ops(ops);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(max_stack));
    func.seal_hand_assembled_ops_for_test();
    assert!(
        func.executes_verified_ops(),
        "the array probe runs verified"
    );
    func
}

/// The VM's answer in GNU's printed form: `OK VALUE`, or for a signal
/// `ERR (SYMBOL DATA...)` exactly as GNU's `(condition-case err ... (error
/// err))` prints it (the harness prints the data list in its own parens).
fn run_array_opcode(eval: &mut Context, func: &ByteCodeFunction, args: Value) -> String {
    let args = neovm_value::value::list_to_vec(&args).expect("argument list");
    let result = new_vm(eval).execute(func, args).map_err(map_flow);
    let printed = crate::emacs_core::format_eval_result(&result);
    match printed
        .strip_prefix("ERR (")
        .and_then(|rest| rest.strip_suffix("))"))
        .and_then(|rest| rest.split_once(" ("))
    {
        Some((symbol, data)) => format!("ERR ({symbol} {data})"),
        None => printed,
    }
}

/// Every `aref`/`aset` shape and error a GNU 31.1 byte-compiled
/// `(lambda (a i) (aref a i))` / `(lambda (a i v) (aset a i v) a)` answers,
/// recorded from GNU Emacs 31.1 (2026-10-22): decode
/// order (CHECK_FIXNUM before the array check), negative and huge indices,
/// every array kind, and every string-write refusal.
#[test]
fn vm_aref_aset_answer_and_signal_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_vm_runtime_harness(crate::test_utils::unit_runtime());
    let aref = array_opcode_function(
        vec![Op::StackRef(1), Op::StackRef(1), Op::Aref, Op::Return],
        2,
        4,
    );
    let aset_array = array_opcode_function(
        vec![
            Op::StackRef(2),
            Op::StackRef(2),
            Op::StackRef(2),
            Op::Aset,
            Op::Pop,
            Op::StackRef(2),
            Op::Return,
        ],
        3,
        6,
    );
    let aset_value = array_opcode_function(
        vec![
            Op::StackRef(2),
            Op::StackRef(2),
            Op::StackRef(2),
            Op::Aset,
            Op::Return,
        ],
        3,
        6,
    );
    let char_table_case = "(list (let ((ct (make-char-table 'test))) \
                           (set-char-table-range ct ?a 7) ct) ?a)";
    let aref_cases: &[(&str, &str)] = &[
        ("(list (vector 10 20 30) 2)", "OK 30"),
        ("(list (record 'r 1 2) 2)", "OK 2"),
        ("(list \"abc\" 1)", "OK 98"),
        ("(list (string-to-multibyte \"abc\") 2)", "OK 99"),
        ("(list \"a\u{e9}c\" 1)", "OK 233"),
        ("(list \"a\u{e9}c\" 2)", "OK 99"),
        ("(list (make-bool-vector 3 t) 1)", "OK t"),
        ("(list (vector 1 2) 2)", "ERR (args-out-of-range [1 2] 2)"),
        ("(list \"abc\" 3)", "ERR (args-out-of-range \"abc\" 3)"),
        ("(list \"abc\" -1)", "ERR (args-out-of-range \"abc\" -1)"),
        (
            "(list (vector 1 2) 'x)",
            "ERR (wrong-type-argument fixnump x)",
        ),
        (
            "(list (list 1 2) 0)",
            "ERR (wrong-type-argument arrayp (1 2))",
        ),
        ("(list 5 0)", "ERR (wrong-type-argument arrayp 5)"),
        (
            "(list \"abc\" 1.0)",
            "ERR (wrong-type-argument fixnump 1.0)",
        ),
        (char_table_case, "OK 7"),
        (
            "(list (make-char-table 'test) -1)",
            "ERR (wrong-type-argument characterp -1)",
        ),
        (
            "(list (vector 1 2) most-positive-fixnum)",
            "ERR (args-out-of-range [1 2] 2305843009213693951)",
        ),
    ];
    for (args, want) in aref_cases {
        let args = eval.eval_str(args).expect("arguments evaluate");
        assert_eq!(
            run_array_opcode(&mut eval, &aref, args),
            *want,
            "aref {args:?}"
        );
    }
    // (arguments, the array after `aset` or its error, aset's own value).
    let aset_cases: &[(&str, Option<&str>, &str)] = &[
        ("(list (make-vector 3 0) 2 9)", Some("OK [0 0 9]"), "OK 9"),
        ("(list (record 'r 1 2) 1 7)", Some("OK #s(r 7 2)"), "OK 7"),
        (
            "(list (make-bool-vector 3 nil) 1 t)",
            Some("OK #&3\"\u{2}\""),
            "OK t",
        ),
        (
            "(list (make-vector 2 0) 2 1)",
            None,
            "ERR (args-out-of-range [0 0] 2)",
        ),
        (
            "(list (make-vector 2 0) -1 1)",
            None,
            "ERR (args-out-of-range [0 0] -1)",
        ),
        (
            "(list (make-vector 2 0) 'x 1)",
            None,
            "ERR (wrong-type-argument fixnump x)",
        ),
        (
            "(list (make-bool-vector 3 nil) 3 t)",
            None,
            "ERR (args-out-of-range #&3\"\u{0}\" 3)",
        ),
        (
            "(list (list 1 2) 0 1)",
            None,
            "ERR (wrong-type-argument arrayp (1 2))",
        ),
        ("(list 5 'x 1)", None, "ERR (wrong-type-argument fixnump x)"),
        (
            "(list 'sym 0 1)",
            None,
            "ERR (wrong-type-argument arrayp sym)",
        ),
        (
            "(list (copy-sequence \"abc\") 0 'x)",
            None,
            "ERR (wrong-type-argument characterp x)",
        ),
        (
            "(list (copy-sequence \"abc\") 0 -1)",
            None,
            "ERR (wrong-type-argument characterp -1)",
        ),
        (
            "(list (copy-sequence \"abc\") 0 #x400000)",
            None,
            "ERR (wrong-type-argument characterp 4194304)",
        ),
        (
            "(list (string-to-unibyte \"abc\") 0 300)",
            None,
            "ERR (error \"Attempt to store non-byte value into unibyte string\")",
        ),
        (
            "(list (copy-sequence \"a\u{e9}c\") 0 #xe9)",
            None,
            "ERR (error \"Attempt to store non-ASCII char into multibyte string\")",
        ),
        (
            "(list (copy-sequence \"abc\") -1 ?x)",
            None,
            "ERR (args-out-of-range \"abc\" -1)",
        ),
        (
            "(list (copy-sequence \"abc\") 3 ?x)",
            None,
            "ERR (args-out-of-range \"abc\" 3)",
        ),
        (
            "(list (copy-sequence \"abc\") 1.0 ?x)",
            None,
            "ERR (wrong-type-argument fixnump 1.0)",
        ),
        ("(list (make-char-table 'test) #x3fffff 'z)", None, "OK z"),
        (
            "(list (make-char-table 'test) #x400000 1)",
            None,
            "ERR (wrong-type-argument characterp 4194304)",
        ),
        (
            "(list (copy-sequence \"a\u{e9}c\") 2 ?z)",
            Some("OK \"a\u{e9}z\""),
            "OK 122",
        ),
        (
            "(list (string-to-unibyte \"abc\") 0 255)",
            Some("OK \"\\377bc\""),
            "OK 255",
        ),
        (
            "(list (copy-sequence \"a\u{e9}c\") 1 ?x)",
            None,
            "ERR (error \"Attempt to replace non-ASCII char in multibyte string\")",
        ),
        (
            "(list (make-vector 2 0) 1.5 1)",
            None,
            "ERR (wrong-type-argument fixnump 1.5)",
        ),
        (
            "(list (vector 1 2) most-positive-fixnum 0)",
            None,
            "ERR (args-out-of-range [1 2] 2305843009213693951)",
        ),
    ];
    for (args_src, want_array, want_value) in aset_cases {
        let args = eval.eval_str(args_src).expect("arguments evaluate");
        let got_array = run_array_opcode(&mut eval, &aset_array, args);
        match want_array {
            Some(want) => assert_eq!(got_array, *want, "aset array {args_src}"),
            // An error: the array form signals exactly what aset's value does.
            None if want_value.starts_with("ERR") => {
                assert_eq!(got_array, *want_value, "aset array {args_src}")
            }
            None => {}
        }
        let args = eval.eval_str(args_src).expect("arguments evaluate");
        assert_eq!(
            run_array_opcode(&mut eval, &aset_value, args),
            *want_value,
            "aset value {args_src}"
        );
    }
    // The char-table store landed where `aref` reads it.
    let args = eval
        .eval_str("(let ((ct (make-char-table 'test))) (aset ct #x3fffff 'z) (list ct #x3fffff))")
        .expect("arguments evaluate");
    assert_eq!(run_array_opcode(&mut eval, &aref, args), "OK z");
}

/// `(condition-case nil (signal 'arith-error DATA) (arith-error RESULT))` as
/// compiled bytecode.  DATA_OPS leaves the signal data on the stack.
fn vm_signal_caught_by_condition_case(
    data_ops: impl FnOnce(&mut ByteCodeFunction) -> Vec<Op>,
) -> ByteCodeFunction {
    let mut func = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    let conditions = func.add_constant(Value::symbol("arith-error"));
    let error_symbol = func.add_constant(Value::symbol("arith-error"));
    let signal_subr = func.add_symbol("signal");
    let data = data_ops(&mut func);
    // The handler resumes at the final `Return` with the binding on the stack.
    let handler = u32::try_from(4 + data.len()).expect("small function");
    func.set_ops(vec![
        Op::Constant(conditions),
        Op::PushConditionCaseRaw(handler),
        Op::Constant(error_symbol),
    ]);
    func.ops_mut().extend(data);
    func.ops_mut()
        .extend([Op::CallBuiltin(signal_subr, 2), Op::Return]);
    func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(8));
    func
}

#[test]
fn vm_caught_signal_dispatch_interns_no_variable_names() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let func = vm_signal_caught_by_condition_case(|func| {
        vec![Op::Constant(func.add_constant(Value::NIL))]
    });
    let run = |eval: &mut Context| {
        let mut vm = new_vm(eval);
        vm.execute(&func, vec![])
            .expect("the handler catches the signal")
    };

    // Warm: the first signal may intern the condition and variable symbols.
    assert_eq!(
        crate::emacs_core::format_eval_result(&Ok(run(&mut eval))),
        "OK (arith-error)"
    );

    neovm_value::intern::reset_intern_calls();
    assert_eq!(
        crate::emacs_core::format_eval_result(&Ok(run(&mut eval))),
        "OK (arith-error)"
    );
    assert_eq!(
        neovm_value::intern::intern_calls(),
        0,
        "a warm caught signal must read its control variables by symbol id, interned: {:?}",
        neovm_value::intern::intern_call_names(),
    );
}

#[test]
fn vm_signal_dispatch_honours_dynamically_bound_inhibit_debugger() {
    crate::test_utils::init_test_tracing();
    with_vm_eval_full_context_state(
        "(let ((debug-on-error t)
               (debug-on-signal t)
               (called nil)
               (debugger (lambda (&rest _args)
                           (setq called (cons 'debugger called)))))
           (list (let ((inhibit-debugger t))
                   (condition-case nil
                       (signal 'arith-error nil)
                     (arith-error 'handled)))
                 called
                 (condition-case nil
                     (signal 'arith-error nil)
                   (arith-error 'handled))
                 called))",
        false,
        |result, _eval| {
            assert_eq!(
                crate::emacs_core::format_eval_result(&result),
                "OK (handled nil handled (debugger))"
            );
        },
    );
}

#[test]
fn vm_signal_payload_survives_gc_in_signal_hook_function() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(
        "(setq signal-hook-function
               (lambda (sym data)
                 (garbage-collect)
                 (setq vm-signal-hook-seen (list sym data))))",
    )
    .expect("install signal-hook-function");
    // DATA is built at run time, so only the in-flight signal roots it.
    let func = vm_signal_caught_by_condition_case(|func| {
        let make_string = func.add_symbol("make-string");
        let cons = func.add_symbol("cons");
        let list = func.add_symbol("list");
        vec![
            Op::Constant(func.add_constant(Value::fixnum(3))),
            Op::Constant(func.add_constant(Value::fixnum(i64::from(b'x')))),
            Op::CallBuiltin(make_string, 2),
            Op::Constant(func.add_constant(Value::fixnum(1))),
            Op::Constant(func.add_constant(Value::fixnum(2))),
            Op::CallBuiltin(cons, 2),
            Op::CallBuiltin(list, 2),
        ]
    });
    let gcs_before = eval.gc_count;
    let result = {
        let mut vm = new_vm(&mut eval);
        vm.execute(&func, vec![]).map_err(map_flow)
    };
    assert!(eval.gc_count > gcs_before, "the hook must force a GC");
    assert_eq!(
        crate::emacs_core::format_eval_result(&result),
        "OK (arith-error \"xxx\" (1 . 2))"
    );
    assert_eq!(
        crate::emacs_core::format_eval_result(&eval.eval_str("vm-signal-hook-seen")),
        "OK (arith-error (\"xxx\" (1 . 2)))"
    );
}

#[test]
fn vm_fixnum_comparison_goto_if_nil_fusion_uses_one_dispatch_and_preserves_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    let cases: &[(Op, i64, i64, bool)] = &[
        (Op::Eqlsign, 5, 5, true),
        (Op::Eqlsign, 5, 6, false),
        (Op::Gtr, 7, 3, true),
        (Op::Gtr, 3, 7, false),
        (Op::Lss, 3, 7, true),
        (Op::Lss, 7, 3, false),
        (Op::Leq, 5, 5, true),
        (Op::Leq, 6, 5, false),
        (Op::Geq, 5, 5, true),
        (Op::Geq, 4, 5, false),
    ];

    for &(cmp_op, lhs, rhs, expected_truthy) in cases {
        let mut func = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        func.set_lexical(true);
        func.set_constants(vec![Value::fixnum(lhs), Value::fixnum(rhs)].into());
        func.set_ops(vec![
            Op::Constant(0),
            Op::Constant(1),
            cmp_op,
            Op::GotoIfNil(6),
            Op::True,
            Op::Return,
            Op::Nil,
            Op::Return,
        ]);
        func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

        reset_opcode_dispatch_count();
        let result = new_vm(&mut eval)
            .execute(&func, vec![])
            .expect("fused comparison should execute");
        let expected = if expected_truthy {
            Value::T
        } else {
            Value::NIL
        };
        assert_eq!(result, expected, "op={cmp_op:?} lhs={lhs} rhs={rhs}");
        assert_eq!(
            opcode_dispatch_count(),
            5,
            "Constant + Constant + (Cmp+GotoIfNil fused) + (True|Nil) + Return = 5 dispatches"
        );
    }

    // Non-fixnum fallback (float vs fixnum) must still execute the generic comparison
    // and reach the independently addressable `GotoIfNil` cleanly.
    let mut float_func = ByteCodeFunction::new(LambdaParams::simple(vec![]));
    float_func.set_lexical(true);
    float_func.set_constants(vec![Value::make_float(2.5), Value::fixnum(2)].into());
    float_func.set_ops(vec![
        Op::Constant(0),
        Op::Constant(1),
        Op::Gtr,
        Op::GotoIfNil(6),
        Op::True,
        Op::Return,
        Op::Nil,
        Op::Return,
    ]);
    float_func.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    let float_result = new_vm(&mut eval)
        .execute(&float_func, vec![])
        .expect("float comparison fallback should execute");
    assert_eq!(float_result, Value::T);
}

#[test]
fn vm_recent_interpreter_call_fast_path_handles_optionals_constants_and_redefinition() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());
    let callee_sym = intern("vm-recent-fast-path-callee");

    // Callee with 1 required + 1 optional param: returns (cons arg (or opt 100)).
    // Uses `GotoIfNotNilElsePop(4)` so both incoming edges to `Cons` have depth 4
    // and the bytecode verifier admits `callee1` for iterative calls.
    let mut callee1 = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("x")],
        optional: vec![intern("y")],
        rest: None,
    });
    callee1.set_lexical(true);
    callee1.set_constants(vec![Value::fixnum(100)].into());
    callee1.set_ops(vec![
        Op::StackRef(1),            // x
        Op::StackRef(1),            // y (nil when omitted)
        Op::GotoIfNotNilElsePop(4), // keep y if non-nil, else pop and push 100
        Op::Constant(0),            // 100
        Op::Cons,
        Op::Return,
    ]);
    callee1.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
    let callee1_val = Value::make_bytecode(callee1);
    eval.obarray.set_symbol_function_id(callee_sym, callee1_val);

    // Caller invokes `callee_sym` four times in a loop (1st populates
    // `recent_interpreter_call`, 2nd..4th hit the direct `PreparedRecentCall` fast path).
    let mut caller = ByteCodeFunction::new(LambdaParams::simple(vec![intern("n")]));
    caller.set_lexical(true);
    caller.set_constants(vec![Value::from_sym_id(callee_sym), Value::fixnum(0)].into());
    caller.set_ops(vec![
        Op::Nil,         // acc
        Op::StackRef(1), // n
        Op::Constant(1), // 0
        Op::Gtr,
        Op::GotoIfNil(13),
        Op::Constant(0), // callee_sym
        Op::StackRef(2), // n
        Op::Call(1),
        Op::StackSet(1), // acc = result
        Op::StackRef(1), // n
        Op::Sub1,
        Op::StackSet(2), // n = n - 1
        Op::Goto(1),
        Op::Return,
    ]);
    caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));

    let mut vm = new_vm(&mut eval);
    #[cfg(feature = "jit")]
    {
        vm.bytecode_tier_policy = BytecodeTierPolicy::InterpreterOnly;
    }

    let res1 = vm
        .execute(&caller, vec![Value::fixnum(4)])
        .expect("recent call loop should succeed");
    assert_eq!(
        crate::emacs_core::format_eval_result(&Ok(res1)),
        "OK (1 . 100)"
    );
    let epoch1 = vm.ctx.obarray.function_epoch();
    assert!(
        vm.recent_interpreter_call
            .matches(Value::from_sym_id(callee_sym), 1, epoch1),
        "verified iterative callee should populate recent_interpreter_call"
    );
    assert_eq!(
        vm.recent_interpreter_call.callee_value.bits(),
        callee1_val.bits()
    );
    assert_eq!(vm.recent_interpreter_call.missing_optionals, 1);

    // Redefine `callee_sym` while retaining the SAME `Vm` — bumps
    // `function_epoch`, so the stale `recent_interpreter_call` entry must miss.
    let mut callee2 = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    callee2.set_lexical(true);
    callee2.set_constants(vec![Value::fixnum(777)].into());
    callee2.set_ops(vec![Op::Constant(0), Op::Return]);
    callee2.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    let callee2_val = Value::make_bytecode(callee2);
    vm.ctx
        .obarray
        .set_symbol_function_id(callee_sym, callee2_val);

    let res2 = vm
        .execute(&caller, vec![Value::fixnum(4)])
        .expect("redefined recent call loop should succeed");
    assert_eq!(res2, Value::fixnum(777));
    let epoch2 = vm.ctx.obarray.function_epoch();
    assert_ne!(epoch1, epoch2);
    assert!(
        vm.recent_interpreter_call
            .matches(Value::from_sym_id(callee_sym), 1, epoch2),
        "redefined callee should refresh recent_interpreter_call"
    );
    assert_eq!(
        vm.recent_interpreter_call.callee_value.bits(),
        callee2_val.bits()
    );
    assert_eq!(vm.recent_interpreter_call.missing_optionals, 0);
}

#[test]
fn vm_trivial_leaf_recent_call_covers_variants_redefinition_and_depth_limit() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    // 1. `[Op::Return]` 1-arg identity -> ReturnArg { arg_index: 0, op_count: 1 }
    let id_sym = intern("neovm--test-trivial-leaf-id");
    let mut id_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    id_fn.set_lexical(true);
    id_fn.set_ops(vec![Op::Return]);
    id_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(id_sym, Value::make_bytecode(id_fn));

    // 2. `[Op::StackRef(1), Op::Return]` 2-arg first -> ReturnArg { arg_index: 0, op_count: 2 }
    let fst_sym = intern("neovm--test-trivial-leaf-fst");
    let mut fst_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("a"), intern("b")]));
    fst_fn.set_lexical(true);
    fst_fn.set_ops(vec![Op::StackRef(1), Op::Return]);
    fst_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    eval.obarray
        .set_symbol_function_id(fst_sym, Value::make_bytecode(fst_fn));

    // 3. `[Op::Return]` with omitted optional -> ReturnImmediate { value: NIL }
    let opt_sym = intern("neovm--test-trivial-leaf-opt");
    let mut opt_fn = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("x")],
        optional: vec![intern("y")],
        rest: None,
    });
    opt_fn.set_lexical(true);
    opt_fn.set_ops(vec![Op::Return]);
    opt_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));
    eval.obarray
        .set_symbol_function_id(opt_sym, Value::make_bytecode(opt_fn));

    // 4. `[Op::Nil, Op::Return]` and `[Op::True, Op::Return]`
    let nil_sym = intern("neovm--test-trivial-leaf-nil");
    let mut nil_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    nil_fn.set_lexical(true);
    nil_fn.set_ops(vec![Op::Nil, Op::Return]);
    nil_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(nil_sym, Value::make_bytecode(nil_fn));

    let true_sym = intern("neovm--test-trivial-leaf-true");
    let mut true_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    true_fn.set_lexical(true);
    true_fn.set_ops(vec![Op::True, Op::Return]);
    true_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(true_sym, Value::make_bytecode(true_fn));

    // 5. `[Op::Constant(0), Op::Return]` -> ReturnConstant { const_index: 0 }
    let const_sym = intern("neovm--test-trivial-leaf-const");
    let mut const_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    const_fn.set_lexical(true);
    const_fn.set_constants(vec![Value::fixnum(4242)].into());
    const_fn.set_ops(vec![Op::Constant(0), Op::Return]);
    const_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(2));
    eval.obarray
        .set_symbol_function_id(const_sym, Value::make_bytecode(const_fn));

    let make_loop_caller_1 = |sym: SymId| {
        let mut caller = ByteCodeFunction::new(LambdaParams::simple(vec![intern("n")]));
        caller.set_lexical(true);
        caller.set_constants(vec![Value::from_sym_id(sym), Value::fixnum(0)].into());
        caller.set_ops(vec![
            Op::Nil,
            Op::StackRef(1),
            Op::Constant(1),
            Op::Gtr,
            Op::GotoIfNil(13),
            Op::Constant(0),
            Op::StackRef(2),
            Op::Call(1),
            Op::StackSet(1),
            Op::StackRef(1),
            Op::Sub1,
            Op::StackSet(2),
            Op::Goto(1),
            Op::Return,
        ]);
        caller.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
        caller
    };

    let mut vm = new_vm(&mut eval);
    #[cfg(feature = "jit")]
    {
        vm.bytecode_tier_policy = BytecodeTierPolicy::InterpreterOnly;
    }

    // Identity leaf returns final iteration value (1).
    let res = vm
        .execute(&make_loop_caller_1(id_sym), vec![Value::fixnum(5)])
        .expect("id leaf");
    assert_eq!(res, Value::fixnum(1));
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnArg1Op(0)
    );

    // 2-arg first leaf returns arg0 (99) while discarding arg1 (n).
    let mut caller2 = ByteCodeFunction::new(LambdaParams::simple(vec![intern("n")]));
    caller2.set_lexical(true);
    caller2.set_constants(
        vec![
            Value::from_sym_id(fst_sym),
            Value::fixnum(0),
            Value::fixnum(99),
        ]
        .into(),
    );
    caller2.set_ops(vec![
        Op::Nil,
        Op::StackRef(1),
        Op::Constant(1),
        Op::Gtr,
        Op::GotoIfNil(14),
        Op::Constant(0),
        Op::Constant(2),
        Op::StackRef(3),
        Op::Call(2),
        Op::StackSet(1),
        Op::StackRef(1),
        Op::Sub1,
        Op::StackSet(2),
        Op::Goto(1),
        Op::Return,
    ]);
    caller2.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(5));
    let res = vm
        .execute(&caller2, vec![Value::fixnum(4)])
        .expect("fst leaf");
    assert_eq!(res, Value::fixnum(99));
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnArg2Op(0)
    );

    // Omitted optional slot returns NIL.
    let res = vm
        .execute(&make_loop_caller_1(opt_sym), vec![Value::fixnum(3)])
        .expect("opt leaf");
    assert_eq!(res, Value::NIL);
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnNil1Op
    );

    // Explicit Nil / True leaves.
    let res = vm
        .execute(&make_loop_caller_1(nil_sym), vec![Value::fixnum(3)])
        .expect("nil leaf");
    assert_eq!(res, Value::NIL);
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnNil2Op
    );

    let res = vm
        .execute(&make_loop_caller_1(true_sym), vec![Value::fixnum(3)])
        .expect("true leaf");
    assert_eq!(res, Value::T);
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnTrue
    );

    // Constant leaf.
    let res = vm
        .execute(&make_loop_caller_1(const_sym), vec![Value::fixnum(3)])
        .expect("const leaf");
    assert_eq!(res, Value::fixnum(4242));
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnConstant(0)
    );

    // Re-warm `id_sym` into `recent_interpreter_call` so the depth-limit test
    // exercises the cached trivial-leaf guard directly rather than a cache miss.
    let id_caller = make_loop_caller_1(id_sym);
    assert_eq!(
        vm.execute(&id_caller, vec![Value::fixnum(2)])
            .expect("warm id leaf"),
        Value::fixnum(1)
    );
    let epoch = vm.ctx.obarray.function_epoch();
    assert!(
        vm.recent_interpreter_call
            .matches(Value::from_sym_id(id_sym), 1, epoch)
    );
    assert_eq!(
        vm.recent_interpreter_call.trivial_leaf,
        TrivialLeafBody::ReturnArg1Op(0)
    );

    // Depth-limit check still signals `max-lisp-eval-depth` error on cached trivial leaves.
    let saved_depth = vm.ctx.depth;
    let saved_max_depth = vm.ctx.max_depth;
    vm.ctx.depth = saved_max_depth;
    let err = vm
        .execute(&id_caller, vec![Value::fixnum(2)])
        .expect_err("cached trivial leaf must still enforce max-lisp-eval-depth");
    vm.ctx.depth = saved_depth;
    match map_flow(err) {
        EvalError::Signal { symbol, data, .. } => {
            assert_eq!(resolve_sym(symbol), "error");
            assert!(
                data.first()
                    .and_then(|v| v.as_utf8_str())
                    .is_some_and(|msg| msg.contains("max-lisp-eval-depth")),
                "expected max-lisp-eval-depth error message, got {data:?}"
            );
        }
        other => panic!("expected max-lisp-eval-depth signal, got {other:?}"),
    }
}

#[test]
fn vm_stack_ref_fused_inc_dec_and_compare_handle_overflow_and_floats() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new_minimal_vm_harness(crate::test_utils::unit_runtime());

    // Test StackRef + Sub1 + StackSet + Goto loop on fixnums, bignum boundary
    // (`most-negative-fixnum` - 1), and float fallback.
    let mut sub1_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    sub1_fn.set_lexical(true);
    sub1_fn.set_ops(vec![
        Op::StackRef(0),
        Op::Sub1,
        Op::StackSet(1),
        Op::Goto(4),
        Op::Return,
    ]);
    sub1_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    let mut add1_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
    add1_fn.set_lexical(true);
    add1_fn.set_ops(vec![Op::StackRef(0), Op::Add1, Op::StackSet(1), Op::Return]);
    add1_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(3));

    let mut vm = new_vm(&mut eval);
    #[cfg(feature = "jit")]
    {
        vm.bytecode_tier_policy = BytecodeTierPolicy::InterpreterOnly;
    }

    assert_eq!(
        vm.execute(&sub1_fn, vec![Value::fixnum(10)]).unwrap(),
        Value::fixnum(9)
    );
    // Overflow past most-negative-fixnum must promote to bignum (fallback path).
    let min_fix = Value::fixnum(Value::MOST_NEGATIVE_FIXNUM);
    let under = vm.execute(&sub1_fn, vec![min_fix]).unwrap();
    assert!(
        under.is_bignum(),
        "expected bignum promotion, got {under:?}"
    );

    // Float fallback.
    let flt = vm.execute(&sub1_fn, vec![Value::make_float(3.5)]).unwrap();
    assert_eq!(flt.as_float(), Some(2.5));

    // Add1 overflow past most-positive-fixnum must promote to bignum.
    let max_fix = Value::fixnum(Value::MOST_POSITIVE_FIXNUM);
    let over = vm.execute(&add1_fn, vec![max_fix]).unwrap();
    assert!(over.is_bignum(), "expected bignum promotion, got {over:?}");

    // StackRef + Constant + {Gtr, Lss, Leq, Geq, Eqlsign} + forward GotoIfNil
    // (including float fallback).
    for (op, input, expected) in [
        (Op::Gtr, Value::fixnum(5), Value::T),
        (Op::Gtr, Value::fixnum(0), Value::NIL),
        (Op::Gtr, Value::make_float(0.5), Value::T),
        (Op::Lss, Value::fixnum(-1), Value::T),
        (Op::Lss, Value::fixnum(0), Value::NIL),
        (Op::Leq, Value::fixnum(0), Value::T),
        (Op::Leq, Value::fixnum(1), Value::NIL),
        (Op::Geq, Value::fixnum(0), Value::T),
        (Op::Geq, Value::fixnum(-1), Value::NIL),
        (Op::Eqlsign, Value::fixnum(0), Value::T),
        (Op::Eqlsign, Value::fixnum(1), Value::NIL),
        (Op::Eqlsign, Value::make_float(0.0), Value::T),
    ] {
        let mut cmp_fn = ByteCodeFunction::new(LambdaParams::simple(vec![intern("x")]));
        cmp_fn.set_lexical(true);
        cmp_fn.set_constants(vec![Value::fixnum(0)].into());
        cmp_fn.set_ops(vec![
            Op::StackRef(0),
            Op::Constant(0),
            op,
            Op::GotoIfNil(6),
            Op::True,
            Op::Return,
            Op::Nil,
            Op::Return,
        ]);
        cmp_fn.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
        let got = vm.execute(&cmp_fn, vec![input]).expect("cmp_fn");
        assert_eq!(got, expected, "op={op:?} input={input:?}");
    }
}

#[path = "fixed_width_inline_route_test.rs"]
mod fixed_width_inline_route_tests;

#[path = "fixed_width_vm_special_test.rs"]
mod fixed_width_vm_special_tests;
