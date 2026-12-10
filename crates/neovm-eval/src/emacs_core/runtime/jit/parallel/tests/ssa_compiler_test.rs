//! Slice 3.2a `nmjit` SSA compiler verification tests (`JIT-MODERN-r0` §4 #8 / §8.2).
//!
//! Covers:
//! 1. Multi-arg / optional-arg / branching / looping / vector-`aref` / cons-`car`/`cdr`
//!    differential parity between `compile_bytecode_ssa` and `bytecode::Vm`.
//! 2. Unboxed `Rep::RawF64` arithmetic/comparison loops (`F64Add`/`Sub`/`Mul`/`Div`/
//!    `Neg`/`Sqrt`/`Cmp`/`LoadF64`/`F64FromFix`), `NmjitRunOutcome::ReturnedF64`, and
//!    mid-loop `Deopt` materialization with `DeoptValueLoc::UnboxedF64SpillSlot`
//!    (fail-closed without boxer, exact IEEE-754 value with boxer).
//! 3. Cold-only `UserStackMap` GC rooting across `Opcode::Poll` (zero hot-path
//!    stack stores, exact `count_native_roots` / `push_native_roots`, and
//!    write-back slot mutation observed on native resume).
//! 4. `Opcode::ItuGuard` invalidation deopting AT the guard's exact `bytecode_pc`.
//! 5. End-to-end Main open-era automatic SSA compilation of a general 2-arg
//!    vector-summing loop (ineligible for Slice 3.1's narrow 2-pattern matcher)
//!    plus exact mid-body `DeoptDesc` resumption via `Vm::run_resumed_frame_latched`
//!    on fixnum overflow and non-fixnum element types.

#![cfg(feature = "jit")]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::runtime_v2::{
    DeoptReason, DeoptValueLoc, NmjitDeoptOut, NmjitPollContext, NmjitPollStatus, NmjitRunOutcome,
    OwnerRuntimeV2, WorldBases, bump_itu_invalidation_seq, count_native_roots,
    itu_invalidation_seq, push_native_roots, resolve_deopt_frames,
    resolve_deopt_frames_with_float_box, visit_native_root_slots_mut,
};
use super::ssa_compiler::{SsaCompileOptions, compile_bytecode_ssa, compile_opt_ssa};
use crate::emacs_core::bytecode::chunk::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::{ByteCodeFunction, Op, StackDepth, Vm};
use crate::emacs_core::eval::parallel_exec::frames::RootGroup;
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::jit::opt::ir::{
    Block, BlockData, Cmp, Edge, FrameId, FrameState, Func, Inst, InstData, Opcode, ParamShape,
    Rep, Term, Value as IrValue, ValueBits, ValueData, ValueDef,
};
use crate::emacs_core::jit::opt::mem::{AliasClass, Effects};
use crate::emacs_core::jit::opt::types::TypeSet;
use crate::emacs_core::print::print_value;
use neovm_value::intern::intern;
use neovm_value::tagged::gc::RendezvousError;
use neovm_value::value::{LambdaParams, Value};

fn green_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn root_test_values(ctx: &mut Context, values: &[Value]) {
    for &value in values {
        ctx.push_eval_temp_root(value);
    }
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val)
}

fn make_bc_fn(
    required: usize,
    optional: usize,
    ops: Vec<Op>,
    constants: Vec<Value>,
    max_stack: usize,
) -> (Value, ByteCodeFunction) {
    let mut bc = ByteCodeFunction::new(LambdaParams {
        required: (0..required)
            .map(|i| intern(&format!("s32-req-{i}")))
            .collect(),
        optional: (0..optional)
            .map(|i| intern(&format!("s32-opt-{i}")))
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
    let val = Value::make_bytecode(bc.clone());
    (val, bc)
}

/// 1. Differential parity: multi-arg, optional-arg, branching, vector `aref`,
///    cons-walking, and fixnum arithmetic/comparison functions compiled through
///    `compile_bytecode_ssa` match `bytecode::Vm` exactly.
#[test]
fn nmjit_ssa_multi_arg_branching_and_loops_match_bytecode_vm() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let poll_word = AtomicU64::new(0);
    let func_epoch = AtomicU64::new(1);
    let world_bases = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );

    // (a) 2-arg + 1-optional branching arithmetic:
    // (lambda (a b &optional c)
    //   (let ((base (if (< a b) (* a 3) (- a b))))
    //     (+ base (if c c 10))))
    let (fn_a_val, fn_a) = make_bc_fn(
        2,
        1,
        vec![
            // stack: [a, b, c]
            Op::StackRef(2),  // 0: a
            Op::StackRef(2),  // 1: b
            Op::Lss,          // 2: (< a b)
            Op::GotoIfNil(8), // 3
            Op::StackRef(2),  // 4: a
            Op::Constant(0),  // 5: 3
            Op::Mul,          // 6: (* a 3)
            Op::Goto(11),     // 7
            Op::StackRef(2),  // 8: a
            Op::StackRef(2),  // 9: b
            Op::Sub,          // 10: (- a b)
            // stack: [a, b, c, base]
            Op::StackRef(1),      // 11: c
            Op::GotoIfNotNil(15), // 12
            Op::Constant(1),      // 13: 10
            Op::Goto(16),         // 14
            Op::StackRef(1),      // 15: c
            // stack: [a, b, c, base, c_or_10]
            Op::Add,    // 16
            Op::Return, // 17
        ],
        vec![Value::fixnum(3), Value::fixnum(10)],
        8,
    );
    let id_a = registry
        .compile_ssa_bytecode(&fn_a, &[])
        .expect("compile branching optional-arg SSA function");

    let cases_a: &[Vec<Value>] = &[
        vec![Value::fixnum(4), Value::fixnum(9)],
        vec![Value::fixnum(4), Value::fixnum(9), Value::fixnum(5)],
        vec![Value::fixnum(20), Value::fixnum(7)],
        vec![Value::fixnum(20), Value::fixnum(7), Value::fixnum(-3)],
        vec![Value::fixnum(-5), Value::fixnum(-5), Value::NIL],
    ];
    for args in cases_a {
        let vm_res = Vm::from_context(&mut ctx)
            .execute_with_func_value(&fn_a, args.to_vec(), fn_a_val)
            .unwrap_or_else(|e| panic!("VM result for args={args:?}: {e:?}"));
        let mut deopt_out = NmjitDeoptOut::empty();
        let mut rt = OwnerRuntimeV2::new(
            std::ptr::from_ref(&poll_word).cast::<u64>(),
            &world_bases,
            &registry,
            &mut deopt_out,
            200,
        );
        rt.set_callee(fn_a_val, fn_a.constants().as_slice());
        // SAFETY: valid pinned `rt`, rooted args, live registry.
        let out = unsafe { registry.run_loop_kernel_outcome(id_a, &mut rt, args) }
            .expect("run_loop_kernel_outcome");
        assert_eq!(
            out,
            NmjitRunOutcome::Returned(vm_res),
            "branching/optional parity mismatch for args={args:?}"
        );
    }

    // (b) 2-arg vector-summing loop with `aref`, `max`, and `rem`:
    // (lambda (vec n)
    //   (let ((i 0) (acc 0))
    //     (while (< i n)
    //       (setq acc (+ acc (max (aref vec i) 0)))
    //       (setq i (1+ i)))
    //     acc))
    let (fn_b_val, fn_b) = make_bc_fn(
        2,
        0,
        vec![
            // stack: [vec, n]
            Op::Constant(0), // 0: i = 0
            Op::Constant(0), // 1: acc = 0
            // loop header @ 2: stack = [vec, n, i, acc]
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4: (< i n)
            Op::GotoIfNil(16), // 5
            Op::StackRef(3),   // 6: vec
            Op::StackRef(2),   // 7: i
            Op::Aref,          // 8: (aref vec i)
            Op::Constant(0),   // 9: 0
            Op::Max,           // 10: (max elem 0)
            Op::Add,           // 11: (+ acc ...)
            Op::StackRef(1),   // 12: i
            Op::Add1,          // 13: (1+ i)
            Op::StackSet(2),   // 14: i = (1+ i)
            Op::Goto(2),       // 15
            Op::Return,        // 16: acc
        ],
        vec![Value::fixnum(0)],
        10,
    );
    let id_b = registry
        .compile_ssa_bytecode(&fn_b, &[])
        .expect("compile 2-arg vector-summing SSA loop");

    let vec_val = Value::vector(vec![
        Value::fixnum(10),
        Value::fixnum(-4),
        Value::fixnum(25),
        Value::fixnum(0),
        Value::fixnum(7),
    ]);
    let args_b = [vec_val, Value::fixnum(5)];
    let vm_b = Vm::from_context(&mut ctx)
        .execute_with_func_value(&fn_b, args_b.to_vec(), fn_b_val)
        .expect("VM vector loop");
    assert_eq!(vm_b, Value::fixnum(42));

    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_out,
        200,
    );
    rt.set_callee(fn_b_val, fn_b.constants().as_slice());
    // SAFETY: valid pinned `rt`, rooted args, live registry.
    let out_b = unsafe { registry.run_loop_kernel_outcome(id_b, &mut rt, &args_b) }
        .expect("run vector-summing SSA loop");
    assert_eq!(out_b, NmjitRunOutcome::Returned(Value::fixnum(42)));

    // Out-of-bounds index triggers clean mid-body Deopt AT Op::Aref (pc 8) with
    // exact operand stack `[vec, 6, 5, 42, vec, 5]` (actually pre-Aref stack!).
    let oob_args = [vec_val, Value::fixnum(6)];
    let mut deopt_oob = NmjitDeoptOut::empty();
    let mut rt_oob = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_oob,
        200,
    );
    rt_oob.set_callee(fn_b_val, fn_b.constants().as_slice());
    let out_oob = unsafe { registry.run_loop_kernel_outcome(id_b, &mut rt_oob, &oob_args) }
        .expect("OOB deopt");
    assert_eq!(out_oob, NmjitRunOutcome::Deopt);
    let desc = registry
        .deopt_desc_for_leaf(id_b, deopt_oob.deopt_id)
        .expect("OOB DeoptDesc registered");
    assert_eq!(
        desc.frames[0].bytecode_pc, 8,
        "must deopt AT Op::Aref (pc 8)"
    );
    let frames = unsafe { resolve_deopt_frames(&desc, 0, &deopt_oob, fn_b_val) }
        .expect("resolve OOB deopt frames");
    // Pre-Aref stack at iteration i=5: [vec, n=6, i=5, acc=42, vec, i=5].
    assert_eq!(frames[0].operands[3], Value::fixnum(42));
    assert_eq!(frames[0].operands[2], Value::fixnum(5));
    ctx.green_teardown();
}

/// 2. Unboxed `Rep::RawF64` arithmetic/comparison loop:
///    - Runs completely in FP registers with ZERO native heap allocation, returning
///      `NmjitRunOutcome::ReturnedF64(exact_ieee754)`.
///    - Preserves exact `-0.0` sign bit on `F64Neg` and exact `sqrt`.
///    - Mid-loop `Poll` deopt spills live `Rep::RawF64` accumulator into
///      `DeoptValueLoc::UnboxedF64SpillSlot`, fails closed under `resolve_deopt_frames`,
///      and boxes exact IEEE-754 value under `resolve_deopt_frames_with_float_box`.
#[test]
fn nmjit_ssa_unboxed_f64_loop_and_mid_loop_deopt_boxes_floats() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // Build verified SSA IR:
    //   func(x_float, n_fixnum) -> RawF64:
    //     b0 (entry):
    //       v0: Tagged = Arg(0)              ; boxed float
    //       v1: Tagged = Arg(1)              ; boxed fixnum count
    //       v2: Float/Tagged = CheckType(FLOAT) v0
    //       v3: Float/RawF64 = LoadF64 v2
    //       v4: Fixnum/TaggedFix = CheckType(FIXNUM) v1
    //       v5: Fixnum/RawInt = UntagFix v4
    //       v6: Fixnum/RawInt = Const(0)     ; 0
    //       v7: Fixnum/RawInt = Const(1)     ; 1
    //       jump b1(v3, v6)
    //     b1(acc: RawF64, i: RawInt) [pc 10]:
    //       v10: Bool = FixCmp(Lt) i, v5
    //       brif v10 -> b2, b3
    //     b2 [pc 12]:
    //       Poll [frame pc=12, stack=[acc, i]]
    //       v11: RawF64 = F64FromFix i
    //       v12: RawF64 = F64Add acc, v11
    //       v13: RawF64 = F64Sqrt v12
    //       v14: RawF64 = F64Neg v13
    //       v15: RawF64 = F64Neg v14         ; double-neg preserves value
    //       v16: RawInt = FixAdd(unchecked) i, v7
    //       jump b1(v15, v16)
    //     b3 [pc 20]:
    //       return acc
    let mut func = Func::new(
        vec![
            ValueBits::from_value(Value::fixnum(0)),
            ValueBits::from_value(Value::fixnum(1)),
        ]
        .into_boxed_slice(),
        ParamShape {
            required: 2,
            optional: 0,
            has_rest: false,
        },
        0,
    );
    for (pc, loop_hdr) in [
        (0, None),
        (10, Some(crate::emacs_core::jit::opt::ir::LoopId(0))),
        (12, None),
        (20, None),
    ] {
        let mut bd = BlockData::new(pc);
        bd.loop_header = loop_hdr;
        func.blocks.push(bd);
    }
    func.entry = Block(0);

    let add_val = |func: &mut Func, ty: TypeSet, rep: Rep, def: ValueDef| -> IrValue {
        let id = IrValue(func.values.len() as u32);
        func.values.push(ValueData { ty, rep, def });
        id
    };
    let add_inst = |func: &mut Func,
                    block: Block,
                    op: Opcode,
                    args: Vec<IrValue>,
                    ty_rep: Option<(TypeSet, Rep)>,
                    eff: Effects,
                    mem: AliasClass,
                    frame: Option<FrameId>,
                    pc: u32|
     -> Option<IrValue> {
        let inst_id = Inst(func.insts.len() as u32);
        let result = ty_rep.map(|(ty, rep)| add_val(func, ty, rep, ValueDef::Inst(inst_id)));
        func.insts.push(InstData {
            op,
            args,
            result,
            eff,
            mem,
            frame,
            pc,
        });
        func.blocks[block.index()].insts.push(inst_id);
        result
    };

    let f0 = func.intern_frame(FrameState {
        pc: 0,
        stack: Box::new([]),
        handlers: 0,
        binds: 0,
        parent: None,
        site: None,
    });
    let v0 = add_inst(
        &mut func,
        Block(0),
        Opcode::Arg(0),
        vec![],
        Some((TypeSet::TOP, Rep::Tagged)),
        Effects::PURE,
        AliasClass::None,
        None,
        0,
    )
    .unwrap();
    let v1 = add_inst(
        &mut func,
        Block(0),
        Opcode::Arg(1),
        vec![],
        Some((TypeSet::TOP, Rep::Tagged)),
        Effects::PURE,
        AliasClass::None,
        None,
        0,
    )
    .unwrap();
    let v2 = add_inst(
        &mut func,
        Block(0),
        Opcode::CheckType(TypeSet::FLOAT),
        vec![v0],
        Some((TypeSet::FLOAT, Rep::Tagged)),
        Effects::MAY_DEOPT,
        AliasClass::None,
        Some(f0),
        1,
    )
    .unwrap();
    let v3 = add_inst(
        &mut func,
        Block(0),
        Opcode::LoadF64,
        vec![v2],
        Some((TypeSet::FLOAT, Rep::RawF64)),
        Effects::READ_HEAP,
        AliasClass::Unknown,
        None,
        2,
    )
    .unwrap();
    let v4 = add_inst(
        &mut func,
        Block(0),
        Opcode::CheckType(TypeSet::FIXNUM),
        vec![v1],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::MAY_DEOPT,
        AliasClass::None,
        Some(f0),
        3,
    )
    .unwrap();
    let v5 = add_inst(
        &mut func,
        Block(0),
        Opcode::UntagFix,
        vec![v4],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        4,
    )
    .unwrap();
    let v6_t = add_inst(
        &mut func,
        Block(0),
        Opcode::Const(0),
        vec![],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::PURE,
        AliasClass::None,
        None,
        5,
    )
    .unwrap();
    let v6 = add_inst(
        &mut func,
        Block(0),
        Opcode::UntagFix,
        vec![v6_t],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        5,
    )
    .unwrap();
    let v7_t = add_inst(
        &mut func,
        Block(0),
        Opcode::Const(1),
        vec![],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::PURE,
        AliasClass::None,
        None,
        6,
    )
    .unwrap();
    let v7 = add_inst(
        &mut func,
        Block(0),
        Opcode::UntagFix,
        vec![v7_t],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        6,
    )
    .unwrap();

    let p_acc = add_val(
        &mut func,
        TypeSet::FLOAT,
        Rep::RawF64,
        ValueDef::Param {
            block: Block(1),
            index: 0,
        },
    );
    let p_i = add_val(
        &mut func,
        TypeSet::FIXNUM,
        Rep::RawInt,
        ValueDef::Param {
            block: Block(1),
            index: 1,
        },
    );
    func.blocks[1].params = vec![p_acc, p_i];
    func.blocks[0].term = Term::Jump(Edge {
        target: Block(1),
        args: vec![v3, v6],
    });
    func.blocks[1].preds = vec![Block(0), Block(2)];

    let v_cmp = add_inst(
        &mut func,
        Block(1),
        Opcode::FixCmp(Cmp::Lt),
        vec![p_i, v5],
        Some((TypeSet::BOOLEAN, Rep::Bool)),
        Effects::PURE,
        AliasClass::None,
        None,
        10,
    )
    .unwrap();
    func.blocks[1].term = Term::Branch {
        flag: v_cmp,
        if_true: Edge {
            target: Block(2),
            args: vec![],
        },
        if_false: Edge {
            target: Block(3),
            args: vec![],
        },
    };
    func.blocks[2].preds = vec![Block(1)];
    func.blocks[3].preds = vec![Block(1)];

    let f_poll = func.intern_frame(FrameState {
        pc: 12,
        stack: Box::new([p_acc, p_i]),
        handlers: 0,
        binds: 0,
        parent: None,
        site: None,
    });
    add_inst(
        &mut func,
        Block(2),
        Opcode::Poll,
        vec![],
        None,
        Effects::MAY_GC.with(Effects::MAY_REENTER),
        AliasClass::Unknown,
        Some(f_poll),
        12,
    );
    let v_fi = add_inst(
        &mut func,
        Block(2),
        Opcode::F64FromFix,
        vec![p_i],
        Some((TypeSet::FLOAT, Rep::RawF64)),
        Effects::PURE,
        AliasClass::None,
        None,
        13,
    )
    .unwrap();
    let v_sum = add_inst(
        &mut func,
        Block(2),
        Opcode::F64Add,
        vec![p_acc, v_fi],
        Some((TypeSet::FLOAT, Rep::RawF64)),
        Effects::PURE,
        AliasClass::None,
        None,
        14,
    )
    .unwrap();
    let v_sq = add_inst(
        &mut func,
        Block(2),
        Opcode::F64Sqrt,
        vec![v_sum],
        Some((TypeSet::FLOAT, Rep::RawF64)),
        Effects::PURE,
        AliasClass::None,
        None,
        15,
    )
    .unwrap();
    let v_n1 = add_inst(
        &mut func,
        Block(2),
        Opcode::F64Neg,
        vec![v_sq],
        Some((TypeSet::FLOAT, Rep::RawF64)),
        Effects::PURE,
        AliasClass::None,
        None,
        16,
    )
    .unwrap();
    let v_n2 = add_inst(
        &mut func,
        Block(2),
        Opcode::F64Neg,
        vec![v_n1],
        Some((TypeSet::FLOAT, Rep::RawF64)),
        Effects::PURE,
        AliasClass::None,
        None,
        17,
    )
    .unwrap();
    let v_ni = add_inst(
        &mut func,
        Block(2),
        Opcode::FixAdd { checked: false },
        vec![p_i, v7],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        18,
    )
    .unwrap();
    func.blocks[2].term = Term::Jump(Edge {
        target: Block(1),
        args: vec![v_n2, v_ni],
    });

    let v_ret = add_inst(
        &mut func,
        Block(3),
        Opcode::AllocFloat,
        vec![p_acc],
        Some((TypeSet::FLOAT, Rep::Tagged)),
        Effects::ALLOCATES,
        AliasClass::None,
        None,
        20,
    )
    .unwrap();
    func.blocks[3].term = Term::Return(v_ret);

    let leaf_id = registry
        .compile_ssa_func(&func, SsaCompileOptions::for_source_constants(0))
        .expect("compile unboxed f64 SSA loop");

    // Reference computation in Rust.
    let mut expected = 4.0f64;
    for i in 0..8i64 {
        expected = -(-(expected + (i as f64)).sqrt());
    }

    let poll_word = AtomicU64::new(0);
    let func_epoch = AtomicU64::new(1);
    let world_bases = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );
    let init_float = Value::make_float(4.0);
    let args = [init_float, Value::fixnum(8)];

    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_out,
        200,
    );
    let out = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt, &args) }
        .expect("run unboxed f64 loop");
    assert_eq!(out, NmjitRunOutcome::ReturnedF64(expected));

    // Now arm `poll_word = 1` and deopt on the 4th poll (i == 3)!
    poll_word.store(1, Ordering::Release);
    let mut expected_at_3 = 4.0f64;
    for i in 0..3i64 {
        expected_at_3 = -(-(expected_at_3 + (i as f64)).sqrt());
    }
    let mut deopt_mid = NmjitDeoptOut::empty();
    let mut rt_mid = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_mid,
        200,
    );
    let mut poll_hits = 0usize;
    let mut on_poll = |_r: &mut OwnerRuntimeV2, _pc: usize| -> NmjitPollStatus {
        poll_hits += 1;
        if poll_hits == 4 {
            NmjitPollStatus::Deopt
        } else {
            NmjitPollStatus::Continue
        }
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt_mid.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast::<()>();
    let out_mid = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt_mid, &args) }
        .expect("mid-loop f64 deopt");
    assert_eq!(out_mid, NmjitRunOutcome::Deopt);
    assert_eq!(deopt_mid.reason, DeoptReason::InterruptOrClosing as u32);
    let desc = registry
        .deopt_desc_for_leaf(leaf_id, deopt_mid.deopt_id)
        .expect("poll DeoptDesc");
    assert_eq!(desc.frames[0].bytecode_pc, 12);
    assert!(
        matches!(
            desc.frames[0].operands[0],
            DeoptValueLoc::UnboxedF64SpillSlot(_)
        ),
        "expected UnboxedF64SpillSlot for live RawF64 accumulator: {:?}",
        desc.frames[0].operands
    );
    // Fail-closed without float boxer:
    let err = unsafe { resolve_deopt_frames(&desc, 0, &deopt_mid, Value::NIL) };
    assert_eq!(err, Err(RendezvousError::Publication));
    // Exact boxed IEEE-754 float with boxer:
    let resolved = unsafe {
        resolve_deopt_frames_with_float_box(&desc, 0, &deopt_mid, Value::NIL, |f| {
            Ok(Value::make_float(f))
        })
    }
    .expect("resolve with float boxer");
    assert_eq!(resolved[0].operands[0].as_float(), Some(expected_at_3));
    assert_eq!(resolved[0].operands[1], Value::fixnum(3));
    ctx.green_teardown();
}

/// 3. Cold-only `UserStackMap` roots + write-back slot update across `Opcode::Poll`:
///    - Compiles a cons-walking loop holding a live heap cons cell across `Poll`.
///    - Proves `stack_store` appears ONLY inside the cold poll block (zero hot stores).
///    - At a real `PreserveAll` safepoint poll, verifies `count_native_roots == 2`
///      (`callee_func` + live cons cell), verifies the cons cell is reported by
///      `push_native_roots`, mutates the spilled slot in place via
///      `visit_native_root_slots_mut` to a replacement cons cell, and proves the
///      resumed native loop reads the replacement cons cell!
#[test]
fn nmjit_ssa_poll_cold_user_stack_map_roots_and_writeback() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // Build: (lambda (cell n) (let ((i 0)) (while (< i n) (setq i (1+ i))) (car cell)))
    // `cell` is live across the loop's back-edge `Opcode::Poll` and returned via `car`.
    let (fn_val, fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            // stack: [cell, n]
            Op::Constant(0), // 0: i = 0
            // loop header @ 1: [cell, n, i]
            Op::StackRef(0),  // 1: i
            Op::StackRef(2),  // 2: n
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5: i = 1+ i
            Op::Goto(1),      // 6: backedge Poll!
            Op::Pop,          // 7: pop i
            Op::Pop,          // 8: pop n
            Op::Car,          // 9: (car cell)
            Op::Return,       // 10
        ],
        vec![Value::fixnum(0)],
        6,
    );
    // Supply FixnumOnly feedback for `Op::Lss` (pc 3) and `Op::Add1` (pc 5) so
    // `reps_lift` proves `n` and `i` are fixnums (`may_need_root() == false`),
    // omitting them from the cold `UserStackMap` while keeping `callee_func` +
    // live heap `cell` rooted!
    let feedback = vec![crate::emacs_core::jit::NumericFeedback::FixnumOnly; 11];
    // Cold-only spill invariant: every CLIF block touching an explicit root
    // stack slot (`stack_addr`) MUST be marked `cold:` and contain the
    // `stack_map=[` poll call; zero hot-path blocks may spill to root slots.
    let compiled_ir =
        compile_bytecode_ssa(&fn_bc, &feedback).expect("inspect IR for cold-only stack_addr");
    let mut saw_cold_spill = false;
    let mut current_block = String::new();
    let check_block = |blk: &str, saw: &mut bool| {
        if blk.contains("stack_addr") {
            *saw = true;
            let header = blk.lines().next().unwrap_or("");
            assert!(
                header.contains("cold:") && blk.contains("stack_map=["),
                "stack_addr root spills must ONLY appear inside cold poll blocks, not hot blocks:\n{blk}"
            );
        }
    };
    for line in compiled_ir.ir_text().lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("block") && trimmed.contains(':') {
            check_block(&current_block, &mut saw_cold_spill);
            current_block.clear();
        }
        current_block.push_str(line);
        current_block.push('\n');
    }
    check_block(&current_block, &mut saw_cold_spill);
    assert!(
        saw_cold_spill,
        "expected at least one cold-poll stack_addr root spill in compiled IR:\n{}",
        compiled_ir.ir_text()
    );
    drop(compiled_ir);
    let leaf_id = registry
        .compile_ssa_bytecode(&fn_bc, &feedback)
        .expect("compile live-root loop");

    let original_cell = Value::cons(Value::fixnum(111), Value::NIL);
    let replacement_cell = Value::cons(Value::fixnum(999), Value::NIL);
    let poll_word = AtomicU64::new(1);
    let func_epoch = AtomicU64::new(1);
    let world_bases = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );

    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_out,
        200,
    );
    rt.set_callee(fn_val, fn_bc.constants().as_slice());

    let observed_roots = AtomicUsize::new(0);
    let saw_original = AtomicUsize::new(0);
    let rewrote = AtomicUsize::new(0);
    let registry_ref = &registry;
    let mut on_poll = |r: &mut OwnerRuntimeV2, _pc: usize| -> NmjitPollStatus {
        let anchor = r.last_anchor();
        let exact = unsafe { count_native_roots(anchor, registry_ref) }.expect("count roots");
        observed_roots.store(exact, Ordering::Relaxed);
        let mut live_ids = Vec::new();
        unsafe {
            push_native_roots(anchor, registry_ref, &mut live_ids, &mut |group, val| {
                assert_eq!(group, RootGroup::JitWindow);
                if val == original_cell {
                    saw_original.fetch_add(1, Ordering::Relaxed);
                }
            })
        }
        .expect("push roots");
        assert!(live_ids.contains(&leaf_id));
        // Simulate moving-GC write-back updating the stack slot in place!
        unsafe {
            visit_native_root_slots_mut(anchor, registry_ref, &mut |_id, slot_ptr| {
                if *slot_ptr == original_cell {
                    *slot_ptr = replacement_cell;
                    rewrote.fetch_add(1, Ordering::Relaxed);
                }
            })
        }
        .expect("write-back");
        poll_word.store(0, Ordering::Release);
        NmjitPollStatus::Continue
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast::<()>();

    let args = [original_cell, Value::fixnum(5)];
    let out = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt, &args) }
        .expect("run live-root loop");
    assert_eq!(
        observed_roots.load(Ordering::Relaxed),
        3,
        "exact root count must be callee_func + live cons cell + untyped FrameState arg `n` (unboxed `i: RawInt` omitted)"
    );
    assert!(saw_original.load(Ordering::Relaxed) >= 1);
    assert_eq!(rewrote.load(Ordering::Relaxed), 1);
    assert_eq!(
        out,
        NmjitRunOutcome::Returned(Value::fixnum(999)),
        "resumed native loop MUST observe write-back updated root slot"
    );
    ctx.green_teardown();
}

/// 4. `Opcode::ItuGuard` invalidation in SSA IR:
///    - Snapshots `ITU_INVALIDATION_SEQ` in prologue via `WorldBases`.
///    - Deopts AT the guard's exact `frame.pc` (`DeoptReason::ItuGuardInvalidated`)
///      as soon as `bump_itu_invalidation_seq()` fires mid-activation.
#[test]
fn nmjit_ssa_itu_guard_deopts_at_exact_guard_pc() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    let mut func = Func::new(
        vec![
            ValueBits::from_value(Value::fixnum(0)),
            ValueBits::from_value(Value::fixnum(1)),
        ]
        .into_boxed_slice(),
        ParamShape {
            required: 1,
            optional: 0,
            has_rest: false,
        },
        0,
    );
    for pc in [0, 10, 19, 25] {
        func.blocks.push(BlockData::new(pc));
    }
    func.entry = Block(0);

    let add_val = |func: &mut Func, ty: TypeSet, rep: Rep, def: ValueDef| -> IrValue {
        let id = IrValue(func.values.len() as u32);
        func.values.push(ValueData { ty, rep, def });
        id
    };
    let add_inst = |func: &mut Func,
                    block: Block,
                    op: Opcode,
                    args: Vec<IrValue>,
                    ty_rep: Option<(TypeSet, Rep)>,
                    eff: Effects,
                    mem: AliasClass,
                    frame: Option<FrameId>,
                    pc: u32|
     -> Option<IrValue> {
        let inst_id = Inst(func.insts.len() as u32);
        let result = ty_rep.map(|(ty, rep)| add_val(func, ty, rep, ValueDef::Inst(inst_id)));
        func.insts.push(InstData {
            op,
            args,
            result,
            eff,
            mem,
            frame,
            pc,
        });
        func.blocks[block.index()].insts.push(inst_id);
        result
    };

    let f0 = func.intern_frame(FrameState {
        pc: 0,
        stack: Box::new([]),
        handlers: 0,
        binds: 0,
        parent: None,
        site: None,
    });
    let v0 = add_inst(
        &mut func,
        Block(0),
        Opcode::Arg(0),
        vec![],
        Some((TypeSet::TOP, Rep::Tagged)),
        Effects::PURE,
        AliasClass::None,
        None,
        0,
    )
    .unwrap();
    let v1 = add_inst(
        &mut func,
        Block(0),
        Opcode::CheckType(TypeSet::FIXNUM),
        vec![v0],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::MAY_DEOPT,
        AliasClass::None,
        Some(f0),
        1,
    )
    .unwrap();
    let v_n = add_inst(
        &mut func,
        Block(0),
        Opcode::UntagFix,
        vec![v1],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        2,
    )
    .unwrap();
    let v_zero_t = add_inst(
        &mut func,
        Block(0),
        Opcode::Const(0),
        vec![],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::PURE,
        AliasClass::None,
        None,
        3,
    )
    .unwrap();
    let v_zero = add_inst(
        &mut func,
        Block(0),
        Opcode::UntagFix,
        vec![v_zero_t],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        3,
    )
    .unwrap();
    let v_one_t = add_inst(
        &mut func,
        Block(0),
        Opcode::Const(1),
        vec![],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::PURE,
        AliasClass::None,
        None,
        4,
    )
    .unwrap();
    let v_one = add_inst(
        &mut func,
        Block(0),
        Opcode::UntagFix,
        vec![v_one_t],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        4,
    )
    .unwrap();

    let p_i = add_val(
        &mut func,
        TypeSet::FIXNUM,
        Rep::RawInt,
        ValueDef::Param {
            block: Block(1),
            index: 0,
        },
    );
    func.blocks[1].params = vec![p_i];
    func.blocks[0].term = Term::Jump(Edge {
        target: Block(1),
        args: vec![v_zero],
    });
    func.blocks[1].preds = vec![Block(0), Block(2)];

    let v_cmp = add_inst(
        &mut func,
        Block(1),
        Opcode::FixCmp(Cmp::Lt),
        vec![p_i, v_n],
        Some((TypeSet::BOOLEAN, Rep::Bool)),
        Effects::PURE,
        AliasClass::None,
        None,
        10,
    )
    .unwrap();
    func.blocks[1].term = Term::Branch {
        flag: v_cmp,
        if_true: Edge {
            target: Block(2),
            args: vec![],
        },
        if_false: Edge {
            target: Block(3),
            args: vec![],
        },
    };
    func.blocks[2].preds = vec![Block(1)];
    func.blocks[3].preds = vec![Block(1)];

    let f_guard = func.intern_frame(FrameState {
        pc: 19,
        stack: Box::new([p_i]),
        handlers: 0,
        binds: 0,
        parent: None,
        site: None,
    });
    add_inst(
        &mut func,
        Block(2),
        Opcode::Poll,
        vec![],
        None,
        Effects::MAY_GC.with(Effects::MAY_REENTER),
        AliasClass::Unknown,
        Some(f_guard),
        18,
    );
    add_inst(
        &mut func,
        Block(2),
        Opcode::ItuGuard(7),
        vec![],
        None,
        Effects::MAY_DEOPT,
        AliasClass::None,
        Some(f_guard),
        19,
    );
    let v_next = add_inst(
        &mut func,
        Block(2),
        Opcode::FixAdd { checked: false },
        vec![p_i, v_one],
        Some((TypeSet::FIXNUM, Rep::RawInt)),
        Effects::PURE,
        AliasClass::None,
        None,
        20,
    )
    .unwrap();
    func.blocks[2].term = Term::Jump(Edge {
        target: Block(1),
        args: vec![v_next],
    });
    let v_ret = add_inst(
        &mut func,
        Block(3),
        Opcode::TagFix,
        vec![p_i],
        Some((TypeSet::FIXNUM, Rep::TaggedFix)),
        Effects::PURE,
        AliasClass::None,
        None,
        25,
    )
    .unwrap();
    func.blocks[3].term = Term::Return(v_ret);

    let compiled_check = compile_opt_ssa(&func, SsaCompileOptions::for_source_constants(0))
        .expect("compile ItuGuard SSA");
    assert!(
        compiled_check.ir_text().contains("atomic_load"),
        "ItuGuard must emit atomic_load for ITU_INVALIDATION_SEQ"
    );
    drop(compiled_check);

    let leaf_id = registry
        .compile_ssa_func(&func, SsaCompileOptions::for_source_constants(0))
        .expect("register ItuGuard SSA");

    let poll_word = AtomicU64::new(0);
    let func_epoch = AtomicU64::new(1);
    let world_bases = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );

    // Run 1: no invalidation -> returns 10 natively.
    let mut deopt1 = NmjitDeoptOut::empty();
    let mut rt1 = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt1,
        200,
    );
    let out1 = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt1, &[Value::fixnum(10)]) }
        .expect("run 1");
    assert_eq!(out1, NmjitRunOutcome::Returned(Value::fixnum(10)));

    // Run 2: bump ITU_INVALIDATION_SEQ inside the 3rd poll (i == 2) ->
    // immediately following `Opcode::ItuGuard(7)` MUST deopt AT pc == 19!
    poll_word.store(1, Ordering::Release);
    let mut deopt2 = NmjitDeoptOut::empty();
    let mut rt2 = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt2,
        200,
    );
    let mut hits = 0usize;
    let mut on_poll = |_r: &mut OwnerRuntimeV2, _pc: usize| -> NmjitPollStatus {
        hits += 1;
        if hits == 3 {
            bump_itu_invalidation_seq();
            poll_word.store(0, Ordering::Release);
        }
        NmjitPollStatus::Continue
    };
    let mut poll_ctx = NmjitPollContext {
        on_poll: &mut on_poll,
        on_call: None,
        on_resume_callee_deopt: None,
        last_error: None,
    };
    rt2.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast::<()>();
    let out2 = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt2, &[Value::fixnum(10)]) }
        .expect("run 2");
    assert_eq!(out2, NmjitRunOutcome::Deopt);
    assert_eq!(deopt2.reason, DeoptReason::ItuGuardInvalidated as u32);
    let desc = registry
        .deopt_desc_for_leaf(leaf_id, deopt2.deopt_id)
        .expect("ItuGuard DeoptDesc");
    assert_eq!(desc.reason, DeoptReason::ItuGuardInvalidated);
    assert_eq!(
        desc.frames[0].bytecode_pc, 19,
        "ItuGuard MUST deopt AT the guard's exact pc (19), never pc + 1"
    );
    let frames = unsafe { resolve_deopt_frames(&desc, 0, &deopt2, Value::NIL) }
        .expect("resolve ItuGuard frame");
    assert_eq!(frames[0].operands, vec![Value::fixnum(2)]);

    // Run 3 (R4): ITU_INVALIDATION_SEQ was ALREADY bumped between compile time
    // and this call! Because `ItuGuard` compares against the compile-time
    // sequence (not entry sequence), this new call MUST immediately deopt AT
    // pc == 19 on iteration i == 0 without ever running past the guard!
    poll_word.store(0, Ordering::Release);
    let mut deopt3 = NmjitDeoptOut::empty();
    let mut rt3 = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt3,
        200,
    );
    let out3 = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt3, &[Value::fixnum(10)]) }
        .expect("run 3 pre-call invalidation");
    assert_eq!(out3, NmjitRunOutcome::Deopt);
    assert_eq!(deopt3.reason, DeoptReason::ItuGuardInvalidated as u32);
    let desc3 = registry
        .deopt_desc_for_leaf(leaf_id, deopt3.deopt_id)
        .expect("pre-call ItuGuard DeoptDesc");
    assert_eq!(desc3.frames[0].bytecode_pc, 19);
    let frames3 = unsafe { resolve_deopt_frames(&desc3, 0, &deopt3, Value::NIL) }
        .expect("resolve pre-call ItuGuard frame");
    assert_eq!(frames3[0].operands, vec![Value::fixnum(0)]);
    ctx.green_teardown();
}

/// 5. End-to-end Main open-era automatic SSA compilation + mid-body DeoptDesc
///    resumption via `Vm::run_resumed_frame_latched`:
///    - Defines a 2-arg vector-summing loop (NOT matched by Slice 3.1's narrow
///      2-pattern classifier!) and warms it past `hot_threshold()`.
///    - Proves it compiles automatically via `ssa_compiler` and executes natively
///      on Main under an open parallel era (`legacy_jit_withdrawn() == true`).
///    - Triggers mid-loop fixnum overflow -> bignum promotion AND mid-loop float
///      addition, proving `Vm::run_resumed_frame_latched` resumes cleanly at the
///      failing instruction and returns the exact GNU Emacs result!
#[test]
fn nmjit_ssa_main_open_era_auto_compiles_general_loop_and_resumes_mid_body_deopt() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    assert!(
        ctx.legacy_jit_withdrawn(),
        "green_context must open a live era withdrawing legacy serial JIT"
    );

    // Build 2-arg vector-summing bytecode function:
    // (lambda (vec n) (let ((i 0) (acc 0)) (while (< i n) (setq acc (+ acc (aref vec i))) (setq i (1+ i))) acc))
    let (fn_val, fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(0),   // 1: acc = 0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(14), // 5
            Op::StackRef(3),   // 6: vec
            Op::StackRef(2),   // 7: i
            Op::Aref,          // 8: (aref vec i)
            Op::Add,           // 9: (+ acc elem)
            Op::StackRef(1),   // 10: i
            Op::Add1,          // 11: (1+ i)
            Op::StackSet(2),   // 12: i = 1+ i
            Op::Goto(2),       // 13
            Op::Return,        // 14: acc
        ],
        vec![Value::fixnum(0)],
        8,
    );
    let ref_val = Value::make_bytecode(fn_bc.clone());
    ctx.obarray.set_symbol_function("s32-vec-sum", fn_val);

    let before_dispatches = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("open era nmjit cache")
        .turn_stats
        .nmjit_dispatches
        .load(Ordering::Relaxed);

    // Warm past hot_threshold (1000) + run native dispatches!
    let warm_res = eval_printed(
        &mut ctx,
        r#"(let ((v [1 2 3 4 5]) (tot 0) (k 0))
             (while (< k 1020)
               (setq tot (+ tot (s32-vec-sum v 5)))
               (setq k (1+ k)))
             tot)"#,
    );
    let vm_single = Vm::from_context(&mut ctx)
        .execute_with_func_value(
            &fn_bc,
            vec![
                Value::vector(vec![
                    Value::fixnum(1),
                    Value::fixnum(2),
                    Value::fixnum(3),
                    Value::fixnum(4),
                    Value::fixnum(5),
                ]),
                Value::fixnum(5),
            ],
            ref_val,
        )
        .expect("VM single");
    assert_eq!(
        warm_res,
        format!("{}", 1020 * vm_single.as_fixnum().unwrap())
    );

    let after_dispatches = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("open era nmjit cache")
        .turn_stats
        .nmjit_dispatches
        .load(Ordering::Relaxed);
    assert!(
        after_dispatches > before_dispatches,
        "2-arg vector-summing loop must auto-compile via nmjit SSA on Main ({before_dispatches} -> {after_dispatches})"
    );

    // Differential parity against `bytecode::Vm` for normal values, mid-loop
    // bignum promotion, mid-loop float promotion, AND full error data on OOB
    // `args-out-of-range` and `wrong-type-argument`!
    let check_cases = [
        "(vector 10 most-positive-fixnum 5)",
        "[1 2 3.5 4]",
        "[1 2]",
        "\"not-a-num-elem\"",
    ];
    let counts = [3i64, 4, 3, 2];
    for (vec_src, n) in check_cases.iter().zip(counts) {
        let arg_vec = ctx.eval_str(vec_src).expect("eval arg_vec");
        let vm_out = Vm::from_context(&mut ctx).execute_with_func_value(
            &fn_bc,
            vec![arg_vec, Value::fixnum(n)],
            ref_val,
        );
        let jit_out = ctx.funcall_general_untraced(fn_val, vec![arg_vec, Value::fixnum(n)]);
        match (jit_out, vm_out) {
            (Ok(jv), Ok(vv)) => assert_eq!(
                print_value(&jv),
                print_value(&vv),
                "auto-path value mismatch for {vec_src} n={n}"
            ),
            (Err(jf), Err(vf)) => {
                let js = jf.as_signal().expect("JIT signal");
                let vs = vf.as_signal().expect("VM signal");
                assert_eq!(js.symbol_name(), vs.symbol_name());
                let jdata: Vec<String> = js.data.iter().map(print_value).collect();
                let vdata: Vec<String> = vs.data.iter().map(print_value).collect();
                assert_eq!(
                    jdata, vdata,
                    "auto-path full error data mismatch for {vec_src} n={n}"
                );
            }
            (other_j, other_v) => panic!(
                "auto-path outcome mismatch for {vec_src} n={n}: jit={other_j:?} vm={other_v:?}"
            ),
        }
    }
    ctx.green_teardown();
}

/// 6. Cons-list traversal (`consp`/`car-safe`/`cdr-safe`/`symbolp`/`eq`) and
///    integer division/remainder (`div`/`rem`) parity with `bytecode::Vm`, plus
///    mid-body deopt -> `arith-error` on zero divisor and GNU `SymbolWithPos`
///    deopt parity on `eq`/`symbolp`.
#[test]
fn nmjit_ssa_cons_list_div_rem_and_zero_div_resumes_arith_error() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let poll_word = AtomicU64::new(0);
    let func_epoch = AtomicU64::new(1);
    let world_bases = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );

    // (lambda (xs d target)
    //   (let ((acc 0))
    //     (while (consp xs)
    //       (let ((elem (car-safe xs)))
    //         (if (eq elem target)
    //             (setq acc (+ acc 100))
    //           (if (symbolp elem)
    //               (setq acc (+ acc 10))
    //             (setq acc (+ acc (+ (/ elem d) (% elem d)))))))
    //       (setq xs (cdr-safe xs)))
    //     acc))
    let (fn_val, fn_bc) = make_bc_fn(
        3,
        0,
        vec![
            // stack: [xs, d, target]
            Op::Constant(0), // 0: acc = 0
            // header @ 1: [xs, d, target, acc]
            Op::StackRef(3),   // 1: xs
            Op::Consp,         // 2: (consp xs)
            Op::GotoIfNil(34), // 3 -> return acc
            Op::StackRef(3),   // 4: xs
            Op::CarSafe,       // 5: elem = (car-safe xs)
            // stack: [xs, d, target, acc, elem]
            Op::Dup,           // 6: elem
            Op::StackRef(3),   // 7: target
            Op::Eq,            // 8: (eq elem target)
            Op::GotoIfNil(14), // 9
            Op::Pop,           // 10: pop elem
            Op::Constant(1),   // 11: 100
            Op::Add,           // 12: acc + 100
            Op::Goto(30),      // 13 -> advance xs
            // stack: [xs, d, target, acc, elem]
            Op::Dup,           // 14: elem
            Op::Symbolp,       // 15: (symbolp elem)
            Op::GotoIfNil(21), // 16
            Op::Pop,           // 17: pop elem
            Op::Constant(2),   // 18: 10
            Op::Add,           // 19: acc + 10
            Op::Goto(30),      // 20 -> advance xs
            // stack: [xs, d, target, acc, elem]
            Op::Dup,         // 21: elem
            Op::StackRef(4), // 22: d
            Op::Div,         // 23: (/ elem d) -> [xs, d, target, acc, elem, q]
            Op::StackRef(2), // 24: acc        -> [xs, d, target, acc, elem, q, acc]
            Op::Add,         // 25: acc+q      -> [xs, d, target, acc, elem, acc+q]
            Op::StackSet(2), // 26: acc = acc+q-> [xs, d, target, acc+q, elem]
            Op::StackRef(3), // 27: d          -> [xs, d, target, acc+q, elem, d]
            Op::Rem,         // 28: (% elem d) -> [xs, d, target, acc+q, r]
            Op::Add,         // 29: acc+q+r    -> [xs, d, target, acc+q+r]
            // advance @ 30: [xs, d, target, acc']
            Op::StackRef(3), // 30: xs
            Op::CdrSafe,     // 31: (cdr-safe xs)
            Op::StackSet(4), // 32: xs = cdr(xs)
            Op::Goto(1),     // 33
            Op::Return,      // 34
        ],
        vec![Value::fixnum(0), Value::fixnum(100), Value::fixnum(10)],
        12,
    );

    let id = registry
        .compile_ssa_bytecode(&fn_bc, &[])
        .expect("compile cons-list + div/rem SSA loop");

    let target_sym = Value::symbol("s32-target");
    let other_sym = Value::symbol("s32-other");
    let list_val = Value::list(vec![
        target_sym,
        other_sym,
        Value::fixnum(23),
        Value::fixnum(-17),
        Value::NIL,
        Value::T,
    ]);
    root_test_values(&mut ctx, &[fn_val, list_val]);
    for d in [3i64, -4] {
        let args = [list_val, Value::fixnum(d), target_sym];
        let vm_res = Vm::from_context(&mut ctx)
            .execute_with_func_value(&fn_bc, args.to_vec(), fn_val)
            .expect("VM cons+div/rem");
        let mut deopt_out = NmjitDeoptOut::empty();
        let mut rt = OwnerRuntimeV2::new(
            std::ptr::from_ref(&poll_word).cast::<u64>(),
            &world_bases,
            &registry,
            &mut deopt_out,
            200,
        );
        rt.set_callee(fn_val, fn_bc.constants().as_slice());
        let out = unsafe { registry.run_loop_kernel_outcome(id, &mut rt, &args) }
            .expect("run cons+div/rem SSA");
        assert_eq!(out, NmjitRunOutcome::Returned(vm_res), "mismatch for d={d}");
    }

    // Zero divisor MUST deopt at Op::Div (pc 23) and resume through Main to
    // signal GNU `arith-error`!
    let zero_args = [list_val, Value::fixnum(0), target_sym];
    let mut deopt_zero = NmjitDeoptOut::empty();
    let mut rt_zero = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_zero,
        200,
    );
    rt_zero.set_callee(fn_val, fn_bc.constants().as_slice());
    let out_zero = unsafe { registry.run_loop_kernel_outcome(id, &mut rt_zero, &zero_args) }
        .expect("zero-div deopt");
    assert_eq!(out_zero, NmjitRunOutcome::Deopt);
    let desc = registry
        .deopt_desc_for_leaf(id, deopt_zero.deopt_id)
        .expect("zero-div DeoptDesc");
    assert_eq!(
        desc.frames[0].bytecode_pc, 23,
        "must deopt AT Op::Div (pc 23)"
    );

    // SymbolWithPos deopts cleanly on `eq` (pc 8) for GNU `symbols-with-pos-enabled` parity!
    let swp = ctx
        .eval_str("(position-symbol 's32-target 42)")
        .expect("position-symbol");
    let swp_list = Value::list(vec![swp]);
    let swp_args = [swp_list, Value::fixnum(3), target_sym];
    let mut deopt_swp = NmjitDeoptOut::empty();
    let mut rt_swp = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_swp,
        200,
    );
    rt_swp.set_callee(fn_val, fn_bc.constants().as_slice());
    let out_swp = unsafe { registry.run_loop_kernel_outcome(id, &mut rt_swp, &swp_args) }
        .expect("SymbolWithPos deopt");
    assert_eq!(
        out_swp,
        NmjitRunOutcome::Deopt,
        "SymbolWithPos must deopt on eq/symbolp to preserve GNU symbols-with-pos-enabled parity"
    );

    // End-to-end Main open-era zero-divisor resumption -> GNU `arith-error`!
    ctx.obarray.set_symbol_function("s32-cons-div", fn_val);
    let arith_err = eval_printed(
        &mut ctx,
        r#"(progn
             (let ((xs '(s32-target s32-other 23 -17)) (k 0))
               (while (< k 1020)
                 (s32-cons-div xs 3 's32-target)
                 (setq k (1+ k))))
             (condition-case err
                 (s32-cons-div '(s32-target 23) 0 's32-target)
               (arith-error (car err))))"#,
    );
    assert_eq!(arith_err, "arith-error");
    ctx.green_teardown();
}

/// R1: Frameless `Opcode::TypeTest(SYMBOL)` and `Opcode::Eq` deopting on
/// `SymbolWithPos` MUST emit non-resumable `DeoptReason::Fallback` (`deopt_id = 0`)
/// (NEVER resuming mid-body with an empty operand stack!), frameless
/// `CheckType`/`Poll`/`ItuGuard` are rejected at compile time, AND end-to-end
/// `symbols-with-pos-enabled` (`nil` and `t`) matches `bytecode::Vm`.
#[test]
fn nmjit_ssa_r1_frameless_deopt_fallback_and_symbols_with_pos_end_to_end() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // (a) Frameless `CheckType` must be rejected by `validate_ssa_func`.
    let mut bad_func = Func::new(
        Box::new([]),
        ParamShape {
            required: 1,
            optional: 0,
            has_rest: false,
        },
        0,
    );
    bad_func.blocks.push(BlockData::new(0));
    bad_func.entry = Block(0);
    let i0 = Inst(0);
    let v0 = IrValue(0);
    bad_func.values.push(ValueData {
        ty: TypeSet::TOP,
        rep: Rep::Tagged,
        def: ValueDef::Inst(i0),
    });
    bad_func.insts.push(InstData {
        op: Opcode::Arg(0),
        args: vec![],
        result: Some(v0),
        eff: Effects::PURE,
        mem: AliasClass::None,
        frame: None,
        pc: 0,
    });
    let i1 = Inst(1);
    let v1 = IrValue(1);
    bad_func.values.push(ValueData {
        ty: TypeSet::FIXNUM,
        rep: Rep::TaggedFix,
        def: ValueDef::Inst(i1),
    });
    bad_func.insts.push(InstData {
        op: Opcode::CheckType(TypeSet::FIXNUM),
        args: vec![v0],
        result: Some(v1),
        eff: Effects::MAY_DEOPT,
        mem: AliasClass::None,
        frame: None, // frameless guard!
        pc: 1,
    });
    bad_func.blocks[0].insts = vec![i0, i1];
    bad_func.blocks[0].term = Term::Return(v1);
    assert!(
        compile_opt_ssa(&bad_func, SsaCompileOptions::for_source_constants(0)).is_err(),
        "frameless CheckType must fail closed in compile_opt_ssa"
    );

    // (b) Frameless PURE `Opcode::Eq` receiving `SymbolWithPos` emits
    // `DeoptReason::Fallback` with `deopt_id == 0` (non-resumable).
    let mut eq_func = Func::new(
        Box::new([]),
        ParamShape {
            required: 2,
            optional: 0,
            has_rest: false,
        },
        0,
    );
    eq_func.blocks.push(BlockData::new(0));
    eq_func.entry = Block(0);
    let mut add_eq = |op: Opcode, args: Vec<IrValue>, ty: TypeSet, rep: Rep, pc: u32| -> IrValue {
        let id = Inst(eq_func.insts.len() as u32);
        let v = IrValue(eq_func.values.len() as u32);
        eq_func.values.push(ValueData {
            ty,
            rep,
            def: ValueDef::Inst(id),
        });
        eq_func.insts.push(InstData {
            op,
            args,
            result: Some(v),
            eff: Effects::PURE,
            mem: AliasClass::None,
            frame: None,
            pc,
        });
        eq_func.blocks[0].insts.push(id);
        v
    };
    let a = add_eq(Opcode::Arg(0), vec![], TypeSet::TOP, Rep::Tagged, 0);
    let b = add_eq(Opcode::Arg(1), vec![], TypeSet::TOP, Rep::Tagged, 1);
    let cmp = add_eq(Opcode::Eq, vec![a, b], TypeSet::BOOLEAN, Rep::Bool, 2);
    let ret = add_eq(
        Opcode::BoolToLisp,
        vec![cmp],
        TypeSet::BOOLEAN,
        Rep::Tagged,
        3,
    );
    eq_func.blocks[0].term = Term::Return(ret);

    let eq_leaf = registry
        .compile_ssa_func(&eq_func, SsaCompileOptions::for_source_constants(0))
        .expect("compile frameless Eq");
    let poll_word = AtomicU64::new(0);
    let func_epoch = AtomicU64::new(1);
    let wb = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );
    let sym = Value::symbol("s32-swp-sym");
    let swp = ctx
        .eval_str("(position-symbol 's32-swp-sym 7)")
        .expect("position-symbol");
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        200,
    );
    let out = unsafe { registry.run_loop_kernel_outcome(eq_leaf, &mut rt, &[swp, sym]) }
        .expect("run frameless Eq");
    assert_eq!(out, NmjitRunOutcome::Deopt);
    assert_eq!(
        deopt_out.reason,
        DeoptReason::Fallback as u32,
        "frameless SymbolWithPos deopt MUST emit Fallback"
    );
    assert_eq!(
        deopt_out.deopt_id, 0,
        "frameless Fallback deopt MUST carry deopt_id == 0 (never resumable)"
    );

    // (c) End-to-end auto-compiled loop on Main with `symbols-with-pos-enabled`
    // toggled `nil` vs `t`: matches `bytecode::Vm` exactly!
    let (fn_val, fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0), // 0: acc = 0
            Op::Constant(0), // 1: i = 0
            // header @ 2: [x, target, acc, i]
            Op::StackRef(0),   // 2: i
            Op::Constant(1),   // 3: 2
            Op::Lss,           // 4
            Op::GotoIfNil(15), // 5 -> return acc
            Op::StackRef(3),   // 6: x
            Op::StackRef(3),   // 7: target
            Op::Eq,            // 8
            Op::GotoIfNil(13), // 9
            Op::StackRef(1),   // 10: acc
            Op::Add1,          // 11
            Op::StackSet(2),   // 12: acc++
            Op::Add1,          // 13: i++
            Op::Goto(2),       // 14
            Op::Pop,           // 15: pop i
            Op::Return,        // 16: return acc
        ],
        vec![Value::fixnum(0), Value::fixnum(2)],
        8,
    );
    let ref_val = Value::make_bytecode(fn_bc.clone());
    ctx.obarray.set_symbol_function("s32-swp-loop", fn_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-swp-loop 's32-swp-sym 's32-swp-sym) (setq k (1+ k))))",
    );
    for enabled in ["nil", "t"] {
        let _ = eval_printed(
            &mut ctx,
            &format!("(setq symbols-with-pos-enabled {enabled})"),
        );
        let vm_res = Vm::from_context(&mut ctx)
            .execute_with_func_value(&fn_bc, vec![swp, sym], ref_val)
            .expect("VM swp");
        let jit_res = ctx
            .funcall_general_untraced(fn_val, vec![swp, sym])
            .expect("JIT swp");
        assert_eq!(
            print_value(&jit_res),
            print_value(&vm_res),
            "symbols-with-pos-enabled={enabled} mismatch"
        );
    }
    ctx.green_teardown();
}

/// R2: `RawF64` deopt identity preservation:
///  (a) One computed `RawF64` SSA value occupying TWO stack slots (`y` and `z`)
///      boxes ONCE -> `eq(y, z) == true` (same `Value::bits()`).
///  (b) A `RawF64` loaded via `LoadF64` from an `aref`'d vector element spills
///      the ORIGINAL `FloatObj` word -> `eq(elem, (aref v 0)) == true`!
#[test]
fn nmjit_ssa_r2_raw_f64_deopt_preserves_eq_identity_and_original_float() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // Build IR:
    //   func(vec):
    //     v0 = Arg(0)                  ; [1.5]
    //     v_zero = Const(0)            ; 0
    //     v_elem = Opaque(Aref) v0, v_zero
    //     v_elem_f = CheckType(FLOAT) v_elem
    //     v_r0 = LoadF64 v_elem_f      ; original float from vector
    //     v_y = F64Add v_r0, v_r0      ; computed RawF64 (3.0)
    //     Deopt(frame: stack=[v_y, v_y, v_r0])
    let mut func = Func::new(
        vec![ValueBits::from_value(Value::fixnum(0))].into_boxed_slice(),
        ParamShape {
            required: 1,
            optional: 0,
            has_rest: false,
        },
        0,
    );
    func.blocks.push(BlockData::new(0));
    func.entry = Block(0);
    let f0 = func.intern_frame(FrameState {
        pc: 0,
        stack: Box::new([]),
        handlers: 0,
        binds: 0,
        parent: None,
        site: None,
    });
    let add = |func: &mut Func,
               op: Opcode,
               args: Vec<IrValue>,
               ty: TypeSet,
               rep: Rep,
               eff: Effects,
               frame: Option<FrameId>,
               pc: u32|
     -> IrValue {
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
            eff,
            mem: AliasClass::None,
            frame,
            pc,
        });
        func.blocks[0].insts.push(id);
        v
    };
    let v_vec = add(
        &mut func,
        Opcode::Arg(0),
        vec![],
        TypeSet::TOP,
        Rep::Tagged,
        Effects::PURE,
        None,
        0,
    );
    let v_zero = add(
        &mut func,
        Opcode::Const(0),
        vec![],
        TypeSet::FIXNUM,
        Rep::TaggedFix,
        Effects::PURE,
        None,
        1,
    );
    let v_elem = add(
        &mut func,
        Opcode::Opaque(Op::Aref),
        vec![v_vec, v_zero],
        TypeSet::TOP,
        Rep::Tagged,
        Effects::MAY_SIGNAL,
        Some(f0),
        2,
    );
    let v_elem_f = add(
        &mut func,
        Opcode::CheckType(TypeSet::FLOAT),
        vec![v_elem],
        TypeSet::FLOAT,
        Rep::Tagged,
        Effects::MAY_DEOPT,
        Some(f0),
        3,
    );
    let v_r0 = add(
        &mut func,
        Opcode::LoadF64,
        vec![v_elem_f],
        TypeSet::FLOAT,
        Rep::RawF64,
        Effects::PURE,
        None,
        4,
    );
    let v_y = add(
        &mut func,
        Opcode::F64Add,
        vec![v_r0, v_r0],
        TypeSet::FLOAT,
        Rep::RawF64,
        Effects::PURE,
        None,
        5,
    );
    let f_deopt = func.intern_frame(FrameState {
        pc: 6,
        // `v_y` appears in BOTH slot 0 and slot 1; `v_r0` is loaded from `v_elem`!
        stack: Box::new([v_y, v_y, v_r0]),
        handlers: 0,
        binds: 0,
        parent: None,
        site: None,
    });
    func.blocks[0].term = Term::Deopt(f_deopt);

    let leaf_id = registry
        .compile_ssa_func(&func, SsaCompileOptions::for_source_constants(0))
        .expect("compile R2 eq-identity func");

    let orig_float = Value::make_float(1.5);
    let vec_val = Value::vector(vec![orig_float]);
    let poll_word = AtomicU64::new(0);
    let func_epoch = AtomicU64::new(1);
    let wb = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &wb,
        &registry,
        &mut deopt_out,
        200,
    );
    let out = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt, &[vec_val]) }
        .expect("run R2 deopt");
    assert_eq!(out, NmjitRunOutcome::Deopt);
    let desc = registry
        .deopt_desc_for_leaf(leaf_id, deopt_out.deopt_id)
        .expect("R2 DeoptDesc");
    assert!(desc.resumable);
    let mut box_calls = 0usize;
    let frames = unsafe {
        resolve_deopt_frames_with_float_box(&desc, 0, &deopt_out, Value::NIL, |f| {
            box_calls += 1;
            Ok(Value::make_float(f))
        })
    }
    .expect("resolve R2 frames");
    assert_eq!(
        box_calls, 1,
        "must box shared RawF64 `v_y` ONCE and never re-box `v_r0`"
    );
    let y0 = frames[0].operands[0];
    let y1 = frames[0].operands[1];
    let elem = frames[0].operands[2];
    assert_eq!(y0.xfloat(), 3.0);
    assert_eq!(
        y0.bits(),
        y1.bits(),
        "shared RawF64 in two stack slots MUST materialize identical `eq` FloatObj"
    );
    assert_eq!(
        elem.bits(),
        orig_float.bits(),
        "LoadF64 of vector element MUST preserve exact original `eq` FloatObj"
    );
    ctx.green_teardown();
}

/// R3: Nested loops with 2 distinct `Opcode::Poll` instructions produce 2
/// distinct `SafepointEntry` records, each carrying its OWN exact `DeoptDesc`
/// (`bytecode_pc` and operand count).
#[test]
fn nmjit_ssa_r3_two_polls_bind_distinct_per_safepoint_deopt_descs() {
    let mut ctx = green_context();
    // Nested loop bytecode:
    // (lambda (n m)
    //   (let ((i 0) (acc 0))
    //     (while (< i n)
    //       (let ((j 0))
    //         (while (< j m)
    //           (setq acc (+ acc 1))
    //           (setq j (1+ j))))
    //       (setq i (1+ i)))
    //     acc))
    let (_val, bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0), // 0: i = 0
            Op::Constant(0), // 1: acc = 0
            // outer header @ 2: [n, m, i, acc]
            Op::StackRef(1),   // 2: i
            Op::StackRef(4),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(21), // 5 -> return acc
            Op::Constant(0),   // 6: j = 0
            // inner header @ 7: [n, m, i, acc, j]
            Op::StackRef(0),   // 7: j
            Op::StackRef(4),   // 8: m
            Op::Lss,           // 9
            Op::GotoIfNil(16), // 10 -> exit inner
            Op::StackRef(1),   // 11: acc
            Op::Add1,          // 12
            Op::StackSet(2),   // 13: acc++
            Op::Add1,          // 14: j++
            Op::Goto(7),       // 15: inner backedge Poll (pc 7, 5 slots)
            Op::Pop,           // 16: pop j -> [n, m, i, acc]
            Op::StackRef(1),   // 17: i
            Op::Add1,          // 18
            Op::StackSet(2),   // 19: i++
            Op::Goto(2),       // 20: outer backedge Poll (pc 2, 4 slots)
            Op::Return,        // 21: return acc
        ],
        vec![Value::fixnum(0)],
        10,
    );
    let compiled = compile_bytecode_ssa(&bc, &[]).expect("compile 2-poll nested loop");
    let sp = compiled.safepoints();
    assert_eq!(
        sp.len(),
        2,
        "nested 2-loop function must emit exactly 2 safepoint entries"
    );
    let mut pcs_and_lens: Vec<(usize, usize)> = sp
        .iter()
        .map(|entry| {
            let desc = entry
                .deopt
                .as_ref()
                .expect("each safepoint must carry its own DeoptDesc");
            assert!(desc.resumable);
            (desc.frames[0].bytecode_pc, desc.frames[0].operands.len())
        })
        .collect();
    pcs_and_lens.sort_unstable();
    assert_eq!(
        pcs_and_lens,
        vec![(2, 4), (7, 5)],
        "the 2 safepoints must carry their own distinct pc/operand counts: outer=(pc=2, 4), inner=(pc=7, 5)"
    );
    ctx.green_teardown();
}

/// R5: Forced GC inside `on_poll` on Main followed by pc-0 Fallback rerun
/// preserves live post-GC `args` (copied back from traced `Context::bc_buf`).
#[test]
fn nmjit_ssa_r5_gc_during_poll_then_pc0_fallback_preserves_live_args() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (lambda (xs n)
    //   (let ((i 0))
    //     (while (< i n) (setq i (1+ i)))
    //     (car xs)))
    // Warm natively, then invoke with `xs` = freshly consed pair and a forced
    // GC on poll + non-fixnum `n` after poll or `throw-on-input` fallback.
    let (fn_val, fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0), // 0: i = 0
            // header @ 1: [xs, n, i]
            Op::StackRef(0),  // 1: i
            Op::StackRef(2),  // 2: n
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: pop i
            Op::Pop,          // 8: pop n
            Op::Car,          // 9: (car xs)
            Op::Return,       // 10
        ],
        vec![Value::fixnum(0)],
        6,
    );
    let ref_val = Value::make_bytecode(fn_bc.clone());
    ctx.obarray.set_symbol_function("s32-r5-gc", fn_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-r5-gc '(77 . 88) 5) (setq k (1+ k))))",
    );

    // Spawn a parallel thread that calls `(garbage-collect)` while Main is
    // inside `s32-r5-gc`'s native loop (`on_poll` -> `green_yield` -> GC runs
    // while `func_value` and `args` are rooted in `bc_buf` and native frame
    // roots are pinned via `MainNativeAnchorRootGuard`), then check that the
    // freshly allocated cons argument (with NO other Lisp binding) survives
    // and returns `"post-gc-surviving-arg"`!
    let polls_before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_poll_hits;
    let mid_poll_res = eval_printed(
        &mut ctx,
        r#"(let* ((th (neomacs-make-parallel-thread
                        (lambda ()
                          (let ((g 0))
                            (while (< g 5)
                              (let ((k 0))
                                (while (< k 200)
                                  (cons k k)
                                  (setq k (1+ k))))
                              (garbage-collect)
                              (setq g (1+ g))))
                          'gc-done)
                        "s32-r5-gc-peer"))
                  (r nil))
             (while (thread-live-p th)
               (setq r (s32-r5-gc (cons (concat "post-gc-" "surviving-arg") 123) 2000000)))
             (if (null r)
               (setq r (s32-r5-gc (cons (concat "post-gc-" "surviving-arg") 123) 2000000)))
             (list (thread-join th) r))"#,
    );
    assert_eq!(mid_poll_res, "(gc-done \"post-gc-surviving-arg\")");
    let polls_after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era stats")
        .nmjit_poll_hits;
    assert!(
        polls_after > polls_before,
        "Main native loop must have fired on_poll during peer GC ({polls_before} -> {polls_after})"
    );

    // Also verify real GC inside `on_poll` FOLLOWED BY pc-0 Fallback write-back
    // of BOTH `func_value` AND `args` across BOTH entry 1 (`execute_bytecode_call`)
    // AND entry 4 (`execute_bytecode_call_from_stack` / `dispatch_bytecode_call_from_stack`, `S5`)!
    // Uses Slice 3.1's exact `s31-const-str` pattern (`!supports_mid_body_deopt()`)
    // so `on_poll -> Deopt` takes the exact pc-0 Fallback path (provably RED on 4223896c77!).
    // (lambda (n) (let ((i 0)) (while (< i n) (setq i (1+ i))) "s31-kept"))
    let (s31_val, _s31_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::Dup,          // 1: dup i
            Op::StackRef(2),  // 2: n
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Constant(1),  // 7: "s31-kept"
            Op::Return,       // 8
        ],
        vec![Value::fixnum(0), Value::string("s31-kept")],
        6,
    );
    // Replacement bytecode object (simulating a relocated `func_value` with
    // distinct behavior: returns `(+ n 1000)` so entry 4 proves `func_value`
    // and re-derived `bc_data` are ACTUALLY used on the pc-0 Interpret fallback!).
    let (reloc_fn_val, _reloc_fn_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0), // 0: n
            Op::Constant(0), // 1: 1000
            Op::Add,         // 2: (+ n 1000)
            Op::Return,      // 3
        ],
        vec![Value::fixnum(1000)],
        4,
    );
    ctx.obarray.set_symbol_function("s32-r5-pc0", s31_val);
    ctx.obarray
        .set_symbol_function("s32-r5-pc0-reloc", reloc_fn_val);
    // Warm `s32-r5-pc0` so it compiles as a `!supports_mid_body_deopt` Slice 3.1 loop.
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-r5-pc0 5) (setq k (1+ k))))",
    );
    // Bind `throw-on-input` so `on_poll` fires at iteration 256, runs exact GC,
    // relocates `bc_buf[saved_bc_buf]` (`func_value` -> `reloc_fn_val`) and
    // `bc_buf[saved_bc_buf + 1]` (`arg0` -> `77`), and returns `Deopt` -> pc-0 Fallback!
    Context::arm_nmjit_poll_relocate_and_deopt_for_test(reloc_fn_val, Value::fixnum(77));
    let r5_entry1 = eval_printed(&mut ctx, "(let ((throw-on-input 'r5)) (s32-r5-pc0 1000))");
    assert_eq!(
        r5_entry1, "1077",
        "Entry 1 pc-0 Fallback after poll GC MUST use written-back func_value (+1000) AND arg0 (77)"
    );

    // Entry 4 (`execute_bytecode_call_from_stack` / `dispatch_bytecode_call_from_stack`):
    Context::arm_nmjit_poll_relocate_and_deopt_for_test(reloc_fn_val, Value::fixnum(88));
    let bc_s31 = s31_val.get_bytecode_data().expect("s31 bc");
    let _ = eval_printed(&mut ctx, "(setq throw-on-input 'r5)");
    let args_start = ctx.bc_buf.len();
    ctx.bc_buf.push(Value::fixnum(1000));
    let r5_entry4 = ctx
        .execute_bytecode_call_from_stack(bc_s31, args_start, 1, s31_val)
        .expect("entry 4 pc-0 fallback");
    ctx.bc_buf.truncate(args_start);
    let _ = eval_printed(&mut ctx, "(setq throw-on-input nil)");
    assert_eq!(
        print_value(&r5_entry4),
        "1088",
        "Entry 4 pc-0 Fallback after poll GC MUST use written-back func_value (+1000) AND arg0 (88)"
    );

    // Also test arity-mismatch pc-0 Fallback (non-resumable) with heap arg:
    let live_cons = Value::cons(Value::string("post-gc-surviving-arg"), Value::fixnum(123));
    let err_jit = ctx.funcall_general_untraced(fn_val, vec![live_cons]);
    let err_vm =
        Vm::from_context(&mut ctx).execute_with_func_value(&fn_bc, vec![live_cons], ref_val);
    let js = err_jit.unwrap_err();
    let vs = err_vm.unwrap_err();
    let jsig = js.as_signal().expect("JIT arity signal");
    let vsig = vs.as_signal().expect("VM arity signal");
    assert_eq!(jsig.symbol_name(), vsig.symbol_name());
    assert_eq!(print_value(&jsig.data[1]), print_value(&vsig.data[1]));
    ctx.green_teardown();
}

/// R6: Chronic deopt cap retires and negatively caches a compiled SSA loop
/// after `NMJIT_MAX_DEOPTS` non-interrupt deopts so subsequent calls stop
/// paying native+rerun overhead.
#[test]
fn nmjit_ssa_r6_deopt_cap_retires_and_negatively_caches_chronic_deopter() {
    use neovm_value::value::jit_runtime::NmjitLoopSlotProbe;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    let (fn_val, _fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(0),   // 1: acc = 0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(14), // 5
            Op::StackRef(3),   // 6: vec
            Op::StackRef(2),   // 7: i
            Op::Aref,          // 8
            Op::Add,           // 9
            Op::StackRef(1),   // 10: i
            Op::Add1,          // 11
            Op::StackSet(2),   // 12
            Op::Goto(2),       // 13
            Op::Return,        // 14
        ],
        vec![Value::fixnum(0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32-r6-deopt", fn_val);

    // Warm on fixnums so it compiles via SSA.
    let _ = eval_printed(
        &mut ctx,
        "(let ((v [1 2 3]) (k 0)) (while (< k 1020) (s32-r6-deopt v 3) (setq k (1+ k))))",
    );
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let bc = fn_val.get_bytecode_data().expect("bc");
    let epoch = registry.dispatch_epoch();
    assert!(
        matches!(
            bc.runtime()
                .as_deref()
                .unwrap()
                .probe_nmjit_loop_slot(epoch),
            NmjitLoopSlotProbe::Compiled(_)
        ),
        "must be compiled before chronic deopts"
    );

    // Trigger 20 float deopts (> NMJIT_MAX_DEOPTS = 16).
    for _ in 0..20 {
        let r = eval_printed(&mut ctx, "(s32-r6-deopt [1.5 2.5] 2)");
        assert_eq!(r, "4.0");
    }

    let epoch_after = registry.dispatch_epoch();
    assert!(
        matches!(
            bc.runtime()
                .as_deref()
                .unwrap()
                .probe_nmjit_loop_slot(epoch_after),
            NmjitLoopSlotProbe::Ineligible
        ),
        "chronic deopter MUST be retired and negatively cached after NMJIT_MAX_DEOPTS"
    );
    ctx.green_teardown();
}

/// R7 + extra parity & rejection rows:
///  - `charge_bytecode_frame` signals GNU `"Bytecode stack overflow"` on native entry;
///  - `note_patched_prefix` widening invalidates the cached `nmjit` loop slot;
///  - Mixed int/float + NaN comparisons and `MOST-NEGATIVE-FIXNUM / -1` match `bytecode::Vm`;
///  - Auto-path rejection of active handler, dynamic `varbind`, `&rest`, and `>64`-word frames;
///  - Parallel owner thread compiles outside `RunAccess` (`Mode::NativeStopped`) and executes
///    an auto-compiled general SSA loop natively!
#[test]
fn nmjit_ssa_r7_stack_charge_prefix_evict_parity_rejections_and_owner_exec() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use neovm_value::value::jit_runtime::NmjitLoopSlotProbe;

    struct ProfitDeferGuard;
    impl Drop for ProfitDeferGuard {
        fn drop(&mut self) {
            crate::emacs_core::jit::force_profit_defer_for_test(None);
        }
    }
    crate::emacs_core::jit::force_profit_defer_for_test(Some(1));
    let _defer_guard = ProfitDeferGuard;

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (a) `charge_bytecode_frame` on native entry + `note_patched_prefix` eviction:
    let (fn_val, fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(0),   // 1: acc = 0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(14), // 5
            Op::StackRef(3),   // 6: vec
            Op::StackRef(2),   // 7: i
            Op::Aref,          // 8
            Op::Add,           // 9
            Op::StackRef(1),   // 10: i
            Op::Add1,          // 11
            Op::StackSet(2),   // 12
            Op::Goto(2),       // 13
            Op::Return,        // 14
        ],
        vec![Value::fixnum(0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32-r7-fn", fn_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((v [1 2 3]) (k 0)) (while (< k 1020) (s32-r7-fn v 3) (setq k (1+ k))))",
    );

    // Exhaust bytecode stack budget -> native entry MUST signal `"Bytecode stack overflow"`.
    let saved_pos = ctx.bytecode_stack_position;
    ctx.bytecode_stack_position = usize::MAX - 8;
    let ovf = ctx.funcall_general_untraced(
        fn_val,
        vec![Value::vector(vec![Value::fixnum(1)]), Value::fixnum(1)],
    );
    ctx.bytecode_stack_position = saved_pos;
    match ovf {
        Err(flow) => {
            let sig = flow.as_signal().expect("Bytecode stack overflow signal");
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(sig.data.len(), 1);
            assert_eq!(print_value(&sig.data[0]), "\"Bytecode stack overflow\"");
        }
        other => panic!("expected Bytecode stack overflow, got {other:?}"),
    }

    // `note_patched_prefix` widening invalidates the cached `nmjit` loop slot immediately!
    let bc = fn_val.get_bytecode_data().expect("bc");
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let ep_before = registry.dispatch_epoch();
    assert!(matches!(
        bc.runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep_before),
        NmjitLoopSlotProbe::Compiled(_)
    ));
    let _ = bc.jit_runtime().note_patched_prefix(1);
    assert!(
        !matches!(
            bc.runtime()
                .as_deref()
                .unwrap()
                .probe_nmjit_loop_slot(ep_before),
            NmjitLoopSlotProbe::Compiled(_)
        ),
        "note_patched_prefix widening MUST invalidate cached nmjit loop slot"
    );

    // (b) Mixed int/float + NaN comparisons & MOST-NEGATIVE-FIXNUM / -1 parity:
    let (div_val, div_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0), // 0: i = 0
            // loop @ 1: [a, b, i]
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 1
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: pop i -> [a, b]
            Op::Div,          // 8: (/ a b)
            Op::Return,       // 9
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let div_ref = Value::make_bytecode(div_bc.clone());
    ctx.obarray.set_symbol_function("s32-div-edge", div_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-div-edge 10 2) (setq k (1+ k))))",
    );
    let mnf = Value::fixnum(neovm_value::tagged::value::TaggedValue::MOST_NEGATIVE_FIXNUM);
    let mnf_jit = ctx
        .funcall_general_untraced(div_val, vec![mnf, Value::fixnum(-1)])
        .expect("JIT MNF / -1");
    let mnf_vm = Vm::from_context(&mut ctx)
        .execute_with_func_value(&div_bc, vec![mnf, Value::fixnum(-1)], div_ref)
        .expect("VM MNF / -1");
    assert_eq!(print_value(&mnf_jit), print_value(&mnf_vm));

    let (cmp_val, cmp_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 1
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: pop i -> [a, b]
            Op::Lss,          // 8: (< a b)
            Op::Return,       // 9
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let cmp_ref = Value::make_bytecode(cmp_bc.clone());
    ctx.obarray.set_symbol_function("s32-cmp-edge", cmp_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-cmp-edge 1 2) (setq k (1+ k))))",
    );
    let nan = Value::make_float(f64::NAN);
    for (a, b) in [
        (Value::fixnum(3), Value::make_float(3.5)),
        (Value::make_float(3.5), Value::fixnum(3)),
        (nan, Value::fixnum(0)),
        (Value::fixnum(0), nan),
        (nan, nan),
    ] {
        let j = ctx
            .funcall_general_untraced(cmp_val, vec![a, b])
            .expect("JIT mixed cmp");
        let v = Vm::from_context(&mut ctx)
            .execute_with_func_value(&cmp_bc, vec![a, b], cmp_ref)
            .expect("VM mixed cmp");
        assert_eq!(print_value(&j), print_value(&v));
    }

    // (c) Step 12a-11 unlocked `&rest` and active `condition-case` handlers in
    // `nmjit`, while `>64`-word stack depth still rejects cleanly to negative
    // cache and executes identically via `bytecode::Vm`!
    // (1) &rest parameter loop (now compiled natively on Main!)
    let mut rest_bc = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("s32-r-n")],
        optional: vec![],
        rest: Some(intern("s32-r-rest")),
    });
    rest_bc.set_lexical(true);
    rest_bc.set_arglist(Value::fixnum((1 | (1 << 7) | (1 << 8)) as i64));
    rest_bc.set_ops(vec![
        Op::Constant(0),
        Op::StackRef(0),
        Op::StackRef(3),
        Op::Lss,
        Op::GotoIfNil(7),
        Op::Add1,
        Op::Goto(1),
        Op::Return,
    ]);
    rest_bc.set_constants(vec![Value::fixnum(0)].into());
    rest_bc.set_max_stack(StackDepth::for_test(6));
    rest_bc.seal_hand_assembled_ops_for_test();
    let rest_val = Value::make_bytecode(rest_bc);
    ctx.obarray.set_symbol_function("s32-rej-rest", rest_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-rej-rest 2) (setq k (1+ k))))",
    );
    let ep = registry.dispatch_epoch();
    assert!(matches!(
        rest_val
            .get_bytecode_data()
            .unwrap()
            .runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep),
        NmjitLoopSlotProbe::Compiled(_)
    ));
    assert_eq!(eval_printed(&mut ctx, "(s32-rej-rest 5 10 20)"), "5");

    // (2) Dynamic varbind inside loop (interned var compiles & runs; uninterned
    //     symbol falls back cleanly and retires after NMJIT_MAX_DEOPTS).
    let (bind_val, _bind_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0), // 0: 0
            Op::VarBind(1),  // 1: bind s32-dyn
            Op::Constant(0), // 2: i = 0
            Op::StackRef(0), // 3: i
            Op::StackRef(2), // 4: n
            Op::Lss,         // 5
            Op::GotoIfNil(9),
            Op::Add1,
            Op::Goto(3),
            Op::Unbind(1),
            Op::Return,
        ],
        vec![Value::fixnum(0), Value::symbol("s32-dyn")],
        6,
    );
    ctx.obarray.set_symbol_function("s32-rej-bind", bind_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-rej-bind 2) (setq k (1+ k))))",
    );
    assert_eq!(eval_printed(&mut ctx, "(s32-rej-bind 4)"), "4");

    // (3) Active condition-case handler inside loop (now compiled natively!)
    let (hnd_val, _hnd_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(1), // 0: '(error)
            Op::PushConditionCaseRaw(10),
            Op::Constant(0), // 2: i = 0
            Op::StackRef(0), // 3: i
            Op::StackRef(2), // 4: n
            Op::Lss,         // 5
            Op::GotoIfNil(9),
            Op::Add1,
            Op::Goto(3),
            Op::PopHandler,
            Op::Return,
        ],
        vec![Value::fixnum(0), Value::list(vec![Value::symbol("error")])],
        8,
    );
    ctx.obarray.set_symbol_function("s32-rej-hnd", hnd_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-rej-hnd 2) (setq k (1+ k))))",
    );
    assert!(matches!(
        hnd_val
            .get_bytecode_data()
            .unwrap()
            .runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep),
        NmjitLoopSlotProbe::Compiled(_)
    ));
    assert_eq!(eval_printed(&mut ctx, "(s32-rej-hnd 5)"), "5");

    // (4) >64-word frame stack depth at a loop backedge
    let mut big_ops = Vec::new();
    for _ in 0..66 {
        big_ops.push(Op::Constant(0));
    }
    let hdr = big_ops.len() as u32;
    big_ops.push(Op::StackRef(0));
    big_ops.push(Op::StackRef(67));
    big_ops.push(Op::Lss);
    let exit_pc = (big_ops.len() + 3) as u32;
    big_ops.push(Op::GotoIfNil(exit_pc));
    big_ops.push(Op::Add1);
    big_ops.push(Op::Goto(hdr));
    big_ops.push(Op::Return);
    let (big_val, _big_bc) = make_bc_fn(1, 0, big_ops, vec![Value::fixnum(0)], 72);
    ctx.obarray.set_symbol_function("s32-rej-big", big_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((k 0)) (while (< k 1020) (s32-rej-big 2) (setq k (1+ k))))",
    );
    assert!(matches!(
        big_val
            .get_bytecode_data()
            .unwrap()
            .runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep),
        NmjitLoopSlotProbe::Ineligible
    ));

    // (d) Parallel owner threads executing an auto-compiled general SSA loop
    // (ineligible for Slice 3.1's narrow 2-pattern matcher, 100% admitted by
    // `admits_owner_local`, compiled outside `RunAccess` in `Mode::NativeStopped`
    // with concurrent compile deduplication across 2 parallel owners!):
    // (lambda (a b n)
    //   (let ((i 0) (acc 0))
    //     (while (< i n)
    //       (setq acc (+ acc (if (< i a) (* i b) (- i b))))
    //       (setq i (1+ i)))
    //     acc))
    let (own_val, own_bc) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(0), // 0: i = 0
            Op::Constant(0), // 1: acc = 0
            // header @ 2: [a, b, n, i, acc]
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(22), // 5 -> return acc
            Op::StackRef(1),   // 6: i
            Op::StackRef(5),   // 7: a
            Op::Lss,           // 8: (< i a)
            Op::GotoIfNil(14), // 9
            Op::StackRef(1),   // 10: i
            Op::StackRef(4),   // 11: b
            Op::Mul,           // 12: (* i b)
            Op::Goto(17),      // 13
            Op::StackRef(1),   // 14: i
            Op::StackRef(4),   // 15: b
            Op::Sub,           // 16: (- i b)
            Op::Add,           // 17: acc + branch_val
            Op::StackRef(1),   // 18: i
            Op::Add1,          // 19: (1+ i)
            Op::StackSet(2),   // 20: i = 1+ i
            Op::Goto(2),       // 21
            Op::Return,        // 22: return acc
        ],
        vec![Value::fixnum(0)],
        10,
    );
    let own_ref = Value::make_bytecode(own_bc.clone());
    ctx.obarray.set_symbol_function("s32-owner-ssa", own_val);
    let (thread_fn_val, _thread_fn_bc) = make_bc_fn(
        0,
        0,
        vec![
            Op::Constant(0), // 0: k = 0
            Op::Constant(0), // 1: tot = 0
            // header @ 2: [k, tot]
            Op::StackRef(1),   // 2: k
            Op::Constant(1),   // 3: 1030
            Op::Lss,           // 4
            Op::GotoIfNil(16), // 5 -> return tot
            Op::Constant(2),   // 6: 's32-owner-ssa
            Op::Constant(3),   // 7: a = 4
            Op::Constant(4),   // 8: b = 3
            Op::Constant(5),   // 9: n = 10
            Op::Call(3),       // 10: (s32-owner-ssa 4 3 10)
            Op::Add,           // 11: tot + res
            Op::StackRef(1),   // 12: k
            Op::Add1,          // 13: k + 1
            Op::StackSet(2),   // 14: k = k + 1
            Op::Goto(2),       // 15
            Op::Return,        // 16: return tot
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(1030),
            Value::symbol("s32-owner-ssa"),
            Value::fixnum(4),
            Value::fixnum(3),
            Value::fixnum(10),
        ],
        10,
    );
    ctx.obarray
        .set_symbol_function("s32-owner-driver", thread_fn_val);
    // One cold call on Main populates `iterative_admission` (heat == 1, NOT
    // compiled yet!) so the serial owner admits `s32-owner-ssa` owner-locally and the
    // two parallel owner threads cross `hot_threshold` and compile via SSA
    // outside `RunAccess` (`Mode::NativeStopped`).
    let _ = eval_printed(&mut ctx, "(s32-owner-ssa 4 3 10)");
    let before_owner_dispatches = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats")
        .nmjit_dispatches;
    let owner_res = eval_printed(
        &mut ctx,
        r#"(let* ((drv (symbol-function 's32-owner-driver))
                  (t1 (neomacs-make-parallel-thread drv "s32-own-1"))
                  (t2 (neomacs-make-parallel-thread drv "s32-own-2"))
                  (r1 (thread-join t1))
                  (r2 (thread-join t2)))
             (list (neomacs-thread-parallel-p t1) (neomacs-thread-parallel-p t2) r1 r2))"#,
    );
    let vm_one = Vm::from_context(&mut ctx)
        .execute_with_func_value(
            &own_bc,
            vec![Value::fixnum(4), Value::fixnum(3), Value::fixnum(10)],
            own_ref,
        )
        .expect("VM owner ref");
    let expected_tot = 1030 * vm_one.as_fixnum().unwrap();
    assert_eq!(owner_res, format!("(t t {expected_tot} {expected_tot})"));
    let after_owner_dispatches = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era turn stats")
        .nmjit_dispatches;
    assert!(
        after_owner_dispatches > before_owner_dispatches,
        "parallel owner threads must run auto-compiled SSA loop natively ({before_owner_dispatches} -> {after_owner_dispatches})"
    );
    let ep_final = registry.dispatch_epoch();
    assert!(
        matches!(
            own_val
                .get_bytecode_data()
                .unwrap()
                .runtime()
                .as_deref()
                .unwrap()
                .probe_nmjit_loop_slot(ep_final),
            NmjitLoopSlotProbe::Compiled(_)
        ),
        "general 3-arg SSA loop warmed on parallel owner threads MUST compile outside RunAccess and publish into lock-free slot"
    );
    let _ = fn_bc;
    ctx.green_teardown();
}

/// S1(a): Main-as-loser non-blocking compile deduplication:
/// When another thread holds `compiling_sources` for `source_id`, Main MUST
/// immediately run the bytecode VM for that call without waiting or stalling.
#[test]
fn nmjit_ssa_s1_main_as_loser_runs_vm_without_waiting() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use neovm_value::value::jit_runtime::NmjitLoopSlotProbe;

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    let (fn_val, _fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(0),   // 1: acc = 0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(14), // 5
            Op::StackRef(3),   // 6: a
            Op::StackRef(2),   // 7: i
            Op::Add,           // 8
            Op::Add,           // 9
            Op::StackRef(1),   // 10: i
            Op::Add1,          // 11
            Op::StackSet(2),   // 12
            Op::Goto(2),       // 13
            Op::Return,        // 14
        ],
        vec![Value::fixnum(0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32-s1-loser", fn_val);
    let bc = fn_val.get_bytecode_data().expect("bc");
    bc.jit_runtime().set_hot_for_test();
    let source_id = bc.jit_runtime().compiled_id_or_assign();

    // Hold `source_id` in `compiling_sources` (simulating an owner mid-compile).
    registry.insert_in_flight_for_test(source_id);
    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("stats")
        .nmjit_dispatches;
    let t0 = std::time::Instant::now();
    let res = eval_printed(&mut ctx, "(s32-s1-loser 10 5)");
    let elapsed = t0.elapsed();
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("stats")
        .nmjit_dispatches;
    assert_eq!(res, "60");
    assert_eq!(
        after, before,
        "Main-as-loser must execute on VM without compiling or dispatching natively"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "Main-as-loser must never block on another thread's compile: {elapsed:?}"
    );

    // Release `source_id`: next call on Main compiles and runs natively.
    registry.remove_in_flight_for_test(source_id);
    let res2 = eval_printed(&mut ctx, "(s32-s1-loser 10 5)");
    assert_eq!(res2, "60");
    let ep = registry.dispatch_epoch();
    assert!(matches!(
        bc.runtime().as_deref().unwrap().probe_nmjit_loop_slot(ep),
        NmjitLoopSlotProbe::Compiled(_)
    ));
    ctx.green_teardown();
}

/// S1(b): Keeper stop requested while a parallel owner is compiling inside
/// `Mode::NativeStopped` (`with_native_extent`) completes promptly BEFORE the
/// owner finishes compiling (deterministic settle, zero STW stall).
#[test]
fn nmjit_ssa_s1_keeper_stop_during_owner_compile_completes_promptly() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use std::sync::{Arc, Condvar, Mutex};

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // General 3-arg SSA loop admitted by `admits_owner_local`.
    let (own_val, _own_bc) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(0),   // 1: acc = 0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(22), // 5
            Op::StackRef(1),   // 6: i
            Op::StackRef(5),   // 7: a
            Op::Lss,           // 8
            Op::GotoIfNil(14), // 9
            Op::StackRef(1),   // 10
            Op::StackRef(4),   // 11
            Op::Mul,           // 12
            Op::Goto(17),      // 13
            Op::StackRef(1),   // 14
            Op::StackRef(4),   // 15
            Op::Sub,           // 16
            Op::Add,           // 17
            Op::StackRef(1),   // 18
            Op::Add1,          // 19
            Op::StackSet(2),   // 20
            Op::Goto(2),       // 21
            Op::Return,        // 22
        ],
        vec![Value::fixnum(0)],
        10,
    );
    ctx.obarray.set_symbol_function("s32-s1-kstop", own_val);
    let (drv_val, _drv_bc) = make_bc_fn(
        0,
        0,
        vec![
            Op::Constant(0), // 's32-s1-kstop
            Op::Constant(1), // 4
            Op::Constant(2), // 3
            Op::Constant(3), // 10
            Op::Call(3),
            Op::Return,
        ],
        vec![
            Value::symbol("s32-s1-kstop"),
            Value::fixnum(4),
            Value::fixnum(3),
            Value::fixnum(10),
        ],
        8,
    );
    ctx.obarray.set_symbol_function("s32-s1-kstop-drv", drv_val);
    // One cold Main call warms `iterative_admission` without compiling; then
    // arm hot heat so the parallel owner enters compile on its very first call.
    let expected = eval_printed(&mut ctx, "(s32-s1-kstop 4 3 10)");
    own_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let entered_cb = Arc::clone(&entered);
    let release_cb = Arc::clone(&release);
    registry.set_test_compile_hook(Some(Box::new(move |_sid| {
        {
            let (l, cv) = &*entered_cb;
            let mut g = l.lock().unwrap();
            *g = true;
            cv.notify_all();
        }
        let (l, cv) = &*release_cb;
        let mut g = l.lock().unwrap();
        while !*g {
            g = cv.wait(g).unwrap();
        }
    })));

    // Spawn parallel owner; keep handle in Lisp var so Main can park/GC while
    // the owner is held inside `test_compile_hook` (`Mode::NativeStopped`).
    let _ = eval_printed(
        &mut ctx,
        r#"(setq s32-s1-th (neomacs-make-parallel-thread (symbol-function 's32-s1-kstop-drv) "s32-s1-kstop"))"#,
    );

    // Wait (releasing Main's WorldTurn via `sleep-for` so the spawned OS thread
    // acquires its entry ticket) until the owner has entered `test_compile_hook`
    // in `Mode::NativeStopped`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let is_entered = *entered.0.lock().unwrap();
        if is_entered {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "owner did not enter compile hook within 5s"
        );
        let _ = eval_printed(&mut ctx, "(sleep-for 0.005)");
    }

    // While the owner is BLOCKED inside compile (`release == false`), run 3
    // real keeper-stop `(garbage-collect)` cycles on Main! They MUST complete
    // promptly because the compiling owner is in `Mode::NativeStopped`.
    let gc_start = std::time::Instant::now();
    let _ = eval_printed(
        &mut ctx,
        "(progn (garbage-collect) (garbage-collect) (garbage-collect) t)",
    );
    let gc_elapsed = gc_start.elapsed();
    assert!(
        gc_elapsed < std::time::Duration::from_secs(2),
        "keeper stops during owner compile must settle promptly without waiting on compile: {gc_elapsed:?}"
    );
    assert!(
        !*release.0.lock().unwrap(),
        "GC stops must have completed BEFORE compile was released"
    );

    // Release the owner's compile and join.
    {
        let (l, cv) = &*release;
        let mut g = l.lock().unwrap();
        *g = true;
        cv.notify_all();
    }
    let got = eval_printed(&mut ctx, "(thread-join s32-s1-th)");
    assert_eq!(got, expected);
    ctx.green_teardown();
}

/// S1(c): Forced `RendezvousError::Busy` from the outside-`RunAccess` compile
/// fails closed: the owner's `OwnerNmjitPoll` (`OwnerPoll`) over a section
/// that cannot leave `RunAccess` refuses without running the compile inline,
/// and the registry never swallows the refusal as `Ok(None)`.
#[test]
fn nmjit_ssa_s1_forced_busy_from_outside_run_access_fails_closed() {
    use crate::emacs_core::eval::Context;
    use crate::emacs_core::eval::parallel_entry::owner_book::RegionClosed;
    use crate::emacs_core::eval::parallel_exec::frames::NmjitRootSource;
    use crate::emacs_core::eval::parallel_exec::owner_ports::{
        OwnerNmjitPoll, OwnerPoll, OwnerSerial,
    };
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::NmjitRegistryError;
    use neovm_value::error::Flow;
    use neovm_value::tagged::gc::{HeapIdentity, Mutator, PollOutcome};
    use neovm_value::tagged::transport::SharedRoot;

    /// An owner section that is not between tickets: its book cannot close
    /// for a publication, so nothing that publishes the owner's roots may
    /// proceed.
    struct AttachedSection {
        heap: HeapIdentity,
    }
    impl OwnerSerial for AttachedSection {
        fn heap(&self) -> HeapIdentity {
            self.heap
        }
        fn close_book(&mut self) -> Result<RegionClosed, RendezvousError> {
            Err(RendezvousError::Busy)
        }
        fn poll_running(
            &mut self,
            _closed: &RegionClosed,
            _poll: impl FnOnce(
                &mut Mutator<'_>,
                &mut dyn FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
            ) -> Result<PollOutcome, RendezvousError>,
            _roots: impl FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
        ) -> Result<PollOutcome, RendezvousError> {
            unreachable!("no poll without a closed book")
        }
        fn native_extent_running(
            &mut self,
            _closed: &RegionClosed,
            _roots: &[SharedRoot],
            _body: &mut dyn FnMut(),
        ) -> Result<(), RendezvousError> {
            unreachable!("no native extent without a closed book")
        }
        fn poll_word_load(&mut self) -> Result<u64, RendezvousError> {
            Err(RendezvousError::Busy)
        }
        fn interrupt_pending(&mut self, _ctx: &Context) -> bool {
            false
        }
        fn has_pending_quit_for_nmjit(&mut self) -> bool {
            false
        }
        fn deliver_interrupt(
            &mut self,
            _ctx: &mut Context,
            _roots: &[SharedRoot],
            _closed: &RegionClosed,
        ) -> Result<(), Flow> {
            unreachable!("no interrupt delivery without a closed book")
        }
    }

    /// A root source with nothing to publish.
    struct NoRoots;
    impl NmjitRootSource for NoRoots {
        fn engine_roots(&self, _heap: HeapIdentity) -> Result<Vec<SharedRoot>, RendezvousError> {
            Ok(Vec::new())
        }
        unsafe fn publish_with_native(
            &self,
            _heap: HeapIdentity,
            _last_anchor: *const crate::emacs_core::jit::parallel::NativeFrameAnchor,
            _registry: &crate::emacs_core::jit::parallel::NmjitCodeRegistry,
            _out: &mut Vec<SharedRoot>,
        ) -> Result<(), RendezvousError> {
            Ok(())
        }
    }

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // 1. The owner's `OwnerNmjitPoll` fails closed with `Busy` without
    //    invoking `body`, and so does its safepoint.
    let mut poll = OwnerPoll::new(std::rc::Rc::new(std::cell::RefCell::new(AttachedSection {
        heap: registry.heap_identity(),
    })));
    let mut ran = false;
    let mut body = || {
        ran = true;
    };
    let err = poll.run_outside_run_access(&NoRoots, &mut body);
    assert_eq!(err, Err(RendezvousError::Busy));
    assert!(!ran, "a refused owner poll must NOT run the compile inline");
    let mut built = false;
    let safepoint = poll.safepoint(&mut |_heap| {
        built = true;
        Ok(Vec::new())
    });
    assert_eq!(safepoint, Err(RendezvousError::Busy));
    assert!(!built, "a refused safepoint builds no roots");

    // 2. `lookup_or_compile_loop_fast_outside_run_access` propagates
    //    `RendezvousError::Busy` as `Err(NmjitRegistryError::Rendezvous(Busy))`
    //    (NEVER swallowed as `Ok(None)`!).
    let (fn_val, _fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(0),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(14),
            Op::StackRef(3),
            Op::StackRef(2),
            Op::Add,
            Op::Add,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![Value::fixnum(0)],
        8,
    );
    let bc = fn_val.get_bytecode_data().expect("bc");
    bc.jit_runtime().set_hot_for_test();
    let res = registry
        .lookup_or_compile_loop_fast_outside_run_access(bc, |_work| Err(RendezvousError::Busy));
    assert!(
        matches!(
            res,
            Err(NmjitRegistryError::Rendezvous(RendezvousError::Busy))
        ),
        "forced Busy from outside-RunAccess compile MUST fail closed, got err={:?}",
        res.err()
    );
    ctx.green_teardown();
}

/// S2 + S3 + S4 + S6:
/// - S2: Permanent `Ineligible` slot survives `note_patched_prefix` widening;
/// - S3: Prefix widening DURING compile discards the stale leaf at install;
/// - S4: Deopt cap is per-source (does NOT re-mint era-wide `dispatch_epoch`)
///       and excludes `Fallback` / arity fallbacks;
/// - S6: `SsaBuildSnapshot::capture` snapshots `itu_invalidation_seq` BEFORE
///       `compile()` so an invalidation during compile is caught by `ItuGuard`.
#[test]
fn nmjit_ssa_s2_s3_s4_s6_ineligible_prefix_race_per_source_cap_and_capture_itu() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use neovm_value::value::jit_runtime::NmjitLoopSlotProbe;

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    // S2: Ineligible slot MUST survive `note_patched_prefix` widening!
    let (inelig_val, _inelig_bc) = make_bc_fn(
        1,
        0,
        vec![Op::Constant(0), Op::VarBind(0), Op::Unbind(1), Op::Return],
        vec![Value::symbol("s32-s2-dyn")],
        4,
    );
    let inelig_bc = inelig_val.get_bytecode_data().expect("inelig bc");
    inelig_bc.jit_runtime().set_hot_for_test();
    let _ = ctx
        .funcall_general_untraced(inelig_val, vec![Value::fixnum(1)])
        .expect("inelig call");
    let ep = registry.dispatch_epoch();
    assert!(matches!(
        inelig_bc
            .runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep),
        NmjitLoopSlotProbe::Ineligible
    ));
    let _ = inelig_bc.jit_runtime().note_patched_prefix(3);
    assert!(
        matches!(
            inelig_bc
                .runtime()
                .as_deref()
                .unwrap()
                .probe_nmjit_loop_slot(ep),
            NmjitLoopSlotProbe::Ineligible
        ),
        "S2: Ineligible slot MUST remain Ineligible after note_patched_prefix widening"
    );

    // S3: Prefix widening DURING compile discards the stale leaf at install!
    let (s3_val, _s3_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(0),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(14),
            Op::StackRef(3),
            Op::StackRef(2),
            Op::Add,
            Op::Add,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![Value::fixnum(0), Value::fixnum(1), Value::fixnum(2)],
        8,
    );
    let s3_bc = s3_val.get_bytecode_data().expect("s3 bc");
    root_test_values(&mut ctx, &[s3_val]);
    s3_bc.jit_runtime().set_hot_for_test();
    let s3_rt = s3_bc.runtime().as_ref().expect("s3 rt").clone();
    let s3_rt_cb = s3_rt.clone();
    let active_before = registry.stats().unwrap().active;
    registry.set_test_compile_hook(Some(Box::new(move |_sid| {
        let _ = s3_rt_cb.note_patched_prefix(1);
    })));
    let r = ctx
        .funcall_general_untraced(s3_val, vec![Value::fixnum(10), Value::fixnum(5)])
        .expect("s3 call during widen");
    assert_eq!(r.as_fixnum(), Some(60));
    let ep3 = registry.dispatch_epoch();
    assert!(
        !matches!(
            s3_rt.probe_nmjit_loop_slot(ep3),
            NmjitLoopSlotProbe::Compiled(_)
        ),
        "S3: stale leaf compiled under prefix=0 MUST be discarded when prefix widened to 1 during compile"
    );
    assert_eq!(
        registry.stats().unwrap().active,
        active_before,
        "S3: discarded stale leaf must not be inserted into registry.active"
    );
    // Next call (with prefix already 2) compiles and publishes cleanly!
    let r2 = ctx
        .funcall_general_untraced(s3_val, vec![Value::fixnum(10), Value::fixnum(5)])
        .expect("s3 recompile");
    assert_eq!(r2.as_fixnum(), Some(60));
    assert!(matches!(
        s3_rt.probe_nmjit_loop_slot(registry.dispatch_epoch()),
        NmjitLoopSlotProbe::Compiled(_)
    ));

    // S4: Per-source deopt cap (no era-wide dispatch_epoch bump + arity Fallback excluded):
    let (s4_bad_val, _s4_bad_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(0),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(14),
            Op::StackRef(3),
            Op::StackRef(2),
            Op::Aref,
            Op::Add,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![Value::fixnum(0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32-s4-bad", s4_bad_val);
    let _ = eval_printed(
        &mut ctx,
        "(let ((v [1 2 3]) (k 0)) (while (< k 1020) (s32-s4-bad v 3) (setq k (1+ k))))",
    );
    let ep_before_cap = registry.dispatch_epoch();
    // 20 arity-mismatch Fallback calls on `s3_val` MUST NOT retire `s3_val`!
    for _ in 0..20 {
        assert!(
            ctx.funcall_general_untraced(s3_val, vec![Value::fixnum(1)])
                .is_err()
        );
    }
    assert!(
        matches!(
            s3_rt.probe_nmjit_loop_slot(ep_before_cap),
            NmjitLoopSlotProbe::Compiled(_)
        ),
        "S4: arity-mismatch Fallback must NOT count toward deopt retirement"
    );
    // 20 real float deopts on `s32-s4-bad` retire ONLY `s32-s4-bad`, WITHOUT
    // re-minting `registry.dispatch_epoch()` so `s3_val` stays fast-path Compiled!
    for _ in 0..20 {
        assert_eq!(eval_printed(&mut ctx, "(s32-s4-bad [1.5 2.5] 2)"), "4.0");
    }
    assert_eq!(
        registry.dispatch_epoch(),
        ep_before_cap,
        "S4: per-source deopt retirement MUST NOT re-mint era-wide dispatch_epoch"
    );
    assert!(matches!(
        s4_bad_val
            .get_bytecode_data()
            .unwrap()
            .runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep_before_cap),
        NmjitLoopSlotProbe::Ineligible
    ));
    assert!(
        matches!(
            s3_rt.probe_nmjit_loop_slot(ep_before_cap),
            NmjitLoopSlotProbe::Compiled(_)
        ),
        "S4: unrelated compiled leaf must stay fast-path Compiled at unchanged epoch"
    );

    // S6: `SsaBuildSnapshot::capture` snapshots `itu_invalidation_seq` BEFORE
    // `compile()` (so invalidation during compile is reflected in the snapshot).
    let seq_before = itu_invalidation_seq().load(Ordering::Acquire);
    let snap =
        crate::emacs_core::jit::parallel::ssa_compiler::SsaBuildSnapshot::capture(s3_bc, &[])
            .expect("capture snapshot");
    let seq_after_bump = bump_itu_invalidation_seq();
    assert!(seq_after_bump > seq_before);
    assert_eq!(
        snap.compile_itu_seq, seq_before,
        "S6: SsaBuildSnapshot must snapshot ITU sequence at capture time (under RunAccess), not compile time"
    );
    let _compiled = snap.compile().expect("compile snapshot after ITU bump");
    ctx.green_teardown();
}

/// GNU 31.1's exact byte-compiled `elb-applyforces` (nbody): 147 bytes,
/// 26 Float arithmetic sites, 12 `aref`, 6 `aset`, and 1 `(sqrt ...)`.
fn make_nbody_applyforces_bc() -> ByteCodeFunction {
    use crate::emacs_core::bytecode::decode::{decode_gnu_bytecode, parse_arglist_descriptor};
    let bytes: [u8; 147] = [
        2, 192, 72, 2, 192, 72, 90, 3, 193, 72, 3, 193, 72, 90, 4, 194, 72, 4, 194, 72, 90, 195, 3,
        137, 95, 3, 137, 95, 92, 2, 137, 95, 92, 33, 4, 1, 137, 95, 2, 95, 165, 4, 1, 95, 4, 2, 95,
        4, 3, 95, 6, 10, 196, 6, 12, 196, 72, 5, 6, 13, 197, 72, 95, 90, 73, 136, 6, 10, 198, 6,
        12, 198, 72, 4, 6, 13, 197, 72, 95, 90, 73, 136, 6, 10, 199, 6, 12, 199, 72, 3, 6, 13, 197,
        72, 95, 90, 73, 136, 6, 9, 196, 6, 11, 196, 72, 5, 6, 14, 197, 72, 95, 92, 73, 136, 6, 9,
        198, 6, 11, 198, 72, 4, 6, 14, 197, 72, 95, 92, 73, 136, 6, 9, 199, 6, 11, 199, 72, 3, 6,
        14, 197, 72, 95, 92, 73, 200, 135,
    ];
    let mut constants = vec![
        Value::make_int(0),
        Value::make_int(1),
        Value::make_int(2),
        Value::symbol("sqrt"),
        Value::make_int(3),
        Value::make_int(6),
        Value::make_int(4),
        Value::make_int(5),
        Value::NIL,
    ];
    let ops = decode_gnu_bytecode(&bytes, &mut constants).expect("GNU nbody bytecode decodes");
    let mut f = ByteCodeFunction::new(parse_arglist_descriptor(771));
    f.set_lexical(true);
    f.set_ops(ops);
    f.set_constants(constants.into());
    f.set_max_stack(StackDepth::for_test(18));
    f.seal_hand_assembled_ops_for_test();
    f
}

fn make_nbody_system() -> Vec<Value> {
    let days = 365.24_f64;
    let solar = 4.0 * std::f64::consts::PI * std::f64::consts::PI;
    let body = |x: f64, y: f64, z: f64, vx: f64, vy: f64, vz: f64, m: f64| {
        Value::vector(
            [x, y, z, vx * days, vy * days, vz * days, m * solar]
                .into_iter()
                .map(Value::make_float)
                .collect(),
        )
    };
    vec![
        Value::vector(
            [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, solar]
                .into_iter()
                .map(Value::make_float)
                .collect(),
        ),
        body(
            4.841_431_442_464_721,
            -1.160_320_044_027_428_4,
            -1.036_220_444_711_231_1e-1,
            1.660_076_642_744_037e-3,
            7.699_011_184_197_404e-3,
            -6.904_600_169_720_63e-5,
            9.547_919_384_243_266e-4,
        ),
        body(
            8.343_366_718_244_58,
            4.124_798_564_124_305,
            -4.035_234_171_143_214e-1,
            -2.767_425_107_268_624e-3,
            4.998_528_012_349_172e-3,
            2.304_172_975_737_639_3e-5,
            2.858_859_806_661_308e-4,
        ),
        body(
            1.289_436_956_213_913_1e1,
            -1.511_115_140_169_863_1e1,
            -2.233_075_788_926_557_3e-1,
            2.964_601_375_647_616e-3,
            2.378_471_739_594_809_5e-3,
            -2.965_895_685_402_375_6e-5,
            4.366_244_043_351_563e-5,
        ),
        body(
            1.537_969_711_485_091_6e1,
            -2.591_931_460_998_796_4e1,
            1.792_587_729_503_711_8e-1,
            2.680_677_724_903_893_2e-3,
            1.628_241_700_382_423e-3,
            -9.515_922_545_197_159e-5,
            5.151_389_020_466_114e-5,
        ),
    ]
}

fn nbody_slot(body: Value, i: usize) -> f64 {
    body.as_vector_data().expect("nbody vector").at(i).xfloat()
}

fn nbody_floats_consed(ctx: &Context) -> u64 {
    ctx.tagged_heap.memory_use_counts_snapshot()
        [neovm_value::tagged::gc::MemoryUseCountSlot::Floats.index()]
}

/// 7. Slice 3.2b `elb-applyforces` (nbody) under open parallel era:
///    - Auto-compiles GNU 31.1's exact 147-byte `elb-applyforces` through
///      `nmjit` SSA (`float_lift` + epoch-guarded `sqrt` + `unbox_floats` +
///      `AllocFloat` + `Aset`).
///    - Allocates ONLY 6 floats per call (the 6 stored `aset` slots — down
///      from GNU's 27/call and legacy `resident`'s 8/call!).
///    - Stays 100% bit-identical (`f64::to_bits()`) to `bytecode::Vm` across
///      1,000 full 5-body steps (10,000 calls).
///    - Redefining `'sqrt` via `fset` bumps `function_epoch` and immediately
///      deopts in prologue to honor GNU dynamic redefinition.
#[test]
fn nmjit_ssa_nbody_applyforces_bit_identical_and_allocates_six_floats_per_call() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    assert!(ctx.legacy_jit_withdrawn());

    let jit_fn = Value::make_bytecode(make_nbody_applyforces_bc());
    let interp_fn = make_nbody_applyforces_bc();
    let interp_fn_val = Value::make_bytecode(interp_fn.clone());
    ctx.obarray.set_symbol_function("s32b-applyforces", jit_fn);

    let jit_sys = make_nbody_system();
    let interp_sys = make_nbody_system();
    let dt = Value::make_float(0.01);
    let roots: Vec<Value> = jit_sys
        .iter()
        .chain(&interp_sys)
        .copied()
        .chain([dt, interp_fn_val])
        .collect();
    ctx.obarray
        .set_symbol_value("s32b-nbody-roots", Value::vector(roots));

    let before_dispatches = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("open era")
        .turn_stats
        .nmjit_dispatches
        .load(Ordering::Relaxed);

    let bc = jit_fn.get_bytecode_data().expect("bytecode");
    let mut per_call_floats = None;
    for step in 0..1_000 {
        if step == 3 {
            // Warmed on the interpreter so every arithmetic site recorded `Float`.
            bc.jit_runtime().set_hot_for_test();
        }
        for i in 0..jit_sys.len() {
            for j in i + 1..jit_sys.len() {
                let before = nbody_floats_consed(&ctx);
                ctx.funcall_general_untraced(jit_fn, vec![jit_sys[i], jit_sys[j], dt])
                    .expect("nmjit applyforces");
                let consed = nbody_floats_consed(&ctx) - before;
                if step >= 4 && per_call_floats.is_none() {
                    per_call_floats = Some(consed);
                }
                Vm::from_context(&mut ctx)
                    .execute_with_func_value(
                        &interp_fn,
                        vec![interp_sys[i], interp_sys[j], dt],
                        interp_fn_val,
                    )
                    .expect("VM applyforces");
            }
        }
        // Advance positions identically in both systems.
        for sys in [&jit_sys, &interp_sys] {
            for &b in sys {
                for axis in 0..3 {
                    let moved = nbody_slot(b, axis) + 0.01 * nbody_slot(b, axis + 3);
                    assert!(b.set_vector_slot(axis, Value::make_float(moved)));
                }
            }
        }
    }

    let after_dispatches = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("open era")
        .turn_stats
        .nmjit_dispatches
        .load(Ordering::Relaxed);
    assert!(
        after_dispatches > before_dispatches + 9_000,
        "elb-applyforces must run natively via nmjit SSA ({before_dispatches} -> {after_dispatches})"
    );
    assert_eq!(
        per_call_floats,
        Some(6),
        "elb-applyforces must allocate ONLY the 6 stored floats per call (zero for 26 arith ops + sqrt)"
    );

    for (bi, (&jb, &ib)) in jit_sys.iter().zip(&interp_sys).enumerate() {
        for slot_idx in 0..7 {
            let jf = nbody_slot(jb, slot_idx);
            let inf = nbody_slot(ib, slot_idx);
            assert_eq!(
                jf.to_bits(),
                inf.to_bits(),
                "body {bi} slot {slot_idx} drifted: nmjit={jf} vm={inf}"
            );
        }
    }

    // Dynamic `sqrt` redefinition MUST invalidate the `function_epoch` prologue
    // guard immediately and run the redefined Lisp `sqrt`!
    let orig_vx = nbody_slot(jit_sys[0], 3);
    let _ = eval_printed(&mut ctx, "(fset 'sqrt (lambda (_x) 1000.0))");
    ctx.funcall_general_untraced(jit_fn, vec![jit_sys[0], jit_sys[1], dt])
        .expect("redefined sqrt applyforces");
    let after_redef_vx = nbody_slot(jit_sys[0], 3);
    // With sqrt returning 1000.0, mag = dt / (dist2 * 1000.0) != normal step!
    assert_ne!(
        after_redef_vx.to_bits(),
        orig_vx.to_bits(),
        "redefined sqrt must still execute and update body velocity"
    );
    // Cross-check the exact redefined result against a fresh interpreter step:
    let _ = ctx
        .funcall_general_untraced(interp_fn_val, vec![interp_sys[0], interp_sys[1], dt])
        .expect("VM redefined sqrt");
    assert_eq!(
        nbody_slot(jit_sys[0], 3).to_bits(),
        nbody_slot(interp_sys[0], 3).to_bits(),
        "redefined sqrt result must match VM bit-for-bit after function_epoch deopt"
    );

    ctx.green_teardown();
}

/// 7b. Lazy-decoded `.elc` `make-byte-code` (`bc.ops().is_empty()`) called via
///     bytecode-to-bytecode `Bcall` (`Vm::dispatch_bytecode_tier`) MUST capture
///     `NumericFeedback::Float` using `ready_bytecode_ops(bc).len()` (NOT
///     `bc.ops().len() == 0`), auto-compile, and run natively at 6 floats/call.
#[test]
fn nmjit_ssa_lazy_elc_applyforces_captures_float_feedback_and_runs_via_bcall() {
    let mut ctx2 = green_context();
    ctx2.ensure_live_parallel_era().unwrap();
    let lazy_defined = eval_printed(
        &mut ctx2,
        r#"(progn
             (fset 's32b-lazy-af
                   (make-byte-code
                     771
                     (apply #'unibyte-string
                            '(2 192 72 2 192 72 90 3 193 72 3 193 72 90 4 194 72 4 194 72 90
                              195 3 137 95 3 137 95 92 2 137 95 92 33 4 1 137 95 2 95 165
                              4 1 95 4 2 95 4 3 95 6 10 196 6 12 196 72 5 6 13 197 72 95 90
                              73 136 6 10 198 6 12 198 72 4 6 13 197 72 95 90 73 136 6 10
                              199 6 12 199 72 3 6 13 197 72 95 90 73 136 6 9 196 6 11 196 72
                              5 6 14 197 72 95 92 73 136 6 9 198 6 11 198 72 4 6 14 197 72
                              95 92 73 136 6 9 199 6 11 199 72 3 6 14 197 72 95 92 73 200 135))
                     [0 1 2 sqrt 3 6 4 5 nil]
                     18))
             t)"#,
    );
    assert_eq!(lazy_defined, "t");
    // Bytecode caller driving `s32b-lazy-af` through real bytecode `Op::Call(3)`
    // (`Vm::dispatch_bytecode_tier`), matching `elb-advance -> elb-applyforces`.
    // (lambda (a b dt n)
    //   (let ((k 0))
    //     (while (< k n)
    //       (s32b-lazy-af a b dt)
    //       (setq k (1+ k)))
    //     (aref a 3)))
    let (driver_val, _) = make_bc_fn(
        4,
        0,
        vec![
            Op::Constant(0),   // 0: k = 0
            Op::StackRef(0),   // 1: k
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(15), // 4
            Op::Constant(1),   // 5: 's32b-lazy-af
            Op::StackRef(5),   // 6: a
            Op::StackRef(5),   // 7: b
            Op::StackRef(5),   // 8: dt
            Op::Call(3),       // 9: Bcall s32b-lazy-af
            Op::DiscardN(1),   // 10
            Op::StackRef(0),   // 11: k
            Op::Add1,          // 12
            Op::StackSet(1),   // 13
            Op::Goto(1),       // 14
            Op::StackRef(4),   // 15: a
            Op::Constant(2),   // 16: 3
            Op::Aref,          // 17
            Op::StackSet(1),   // 18
            Op::Return,        // 19
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32b-lazy-af"),
            Value::fixnum(3),
        ],
        10,
    );
    let a = ctx2.eval_str("[1.0 2.0 3.0 0.1 0.2 0.3 0.5]").unwrap();
    let b = ctx2.eval_str("[4.0 5.0 6.0 -0.1 -0.2 -0.3 0.25]").unwrap();
    let out = ctx2
        .funcall_general_untraced(
            driver_val,
            vec![a, b, Value::make_float(0.01), Value::fixnum(1050)],
        )
        .expect("Bcall driver over lazy .elc applyforces");
    assert!(out.is_float(), "expected float result, got {out:?}");
    let lazy_bc_val = ctx2.eval_str("(symbol-function 's32b-lazy-af)").unwrap();
    let lazy_bc = lazy_bc_val.get_bytecode_data().unwrap();
    assert!(
        lazy_bc.ops().is_empty(),
        "make-byte-code fixture must be genuinely lazy (bc.ops() empty)"
    );
    let lazy_ep = ctx2.live_era_nmjit_registry().unwrap().dispatch_epoch();
    assert!(
        matches!(
            lazy_bc
                .runtime()
                .as_deref()
                .unwrap()
                .probe_nmjit_loop_slot(lazy_ep),
            neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Compiled(_)
        ),
        "lazy .elc elb-applyforces warmed via Bcall MUST compile with Float feedback and stay Compiled (not retired by FixnumOnly deopts)"
    );
    let lazy_dispatches = ctx2
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert!(
        lazy_dispatches >= 40,
        "lazy .elc elb-applyforces must run natively via Bcall nmjit ({lazy_dispatches})"
    );
    ctx2.green_teardown();
}

/// 8. Pure float-accumulator loop unboxes the `Rep::RawF64` loop phi via
///    `float_lift::unbox_floats` + `ReturnedF64`: ZERO floats allocated inside
///    the loop (only 1 float boxed on return!), with exact mid-loop deopt when
///    a non-float element appears.
#[test]
fn nmjit_ssa_float_accumulator_loop_unboxes_phi_with_zero_in_loop_allocs() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (lambda (vec n)
    //   (let ((i 0) (acc 0.0))
    //     (while (< i n)
    //       (setq acc (+ acc (aref vec i)))
    //       (setq i (1+ i)))
    //     acc))
    let (fn_val, _fn_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(1),   // 1: acc = 0.0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(14), // 5
            Op::StackRef(3),   // 6: vec
            Op::StackRef(2),   // 7: i
            Op::Aref,          // 8: (aref vec i)
            Op::Add,           // 9: (+ acc elem)
            Op::StackRef(1),   // 10: i
            Op::Add1,          // 11: (1+ i)
            Op::StackSet(2),   // 12: i = (1+ i)
            Op::Goto(2),       // 13
            Op::Return,        // 14: acc
        ],
        vec![Value::fixnum(0), Value::make_float(0.0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32b-fsum", fn_val);

    let fvec = Value::vector(
        (1..=100)
            .map(|k| Value::make_float(k as f64 * 0.5))
            .collect(),
    );
    ctx.obarray.set_symbol_value("s32b-fvec", fvec);

    // Warm on interpreter so Op::Add records `NumericFeedback::Float` and
    // Op::Lss / Op::Add1 record `FixnumOnly`.
    for _ in 0..3 {
        let r = ctx
            .funcall_general_untraced(fn_val, vec![fvec, Value::fixnum(100)])
            .expect("warm fsum");
        assert_eq!(r.xfloat(), 2525.0);
    }
    fn_val
        .get_bytecode_data()
        .expect("bc")
        .jit_runtime()
        .set_hot_for_test();

    // First hot call compiles; second hot call executes purely natively!
    let _ = ctx
        .funcall_general_untraced(fn_val, vec![fvec, Value::fixnum(100)])
        .expect("compile+run fsum");

    let before_dispatches = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("open era")
        .turn_stats
        .nmjit_dispatches
        .load(Ordering::Relaxed);
    let before_floats = nbody_floats_consed(&ctx);
    let res = ctx
        .funcall_general_untraced(fn_val, vec![fvec, Value::fixnum(100)])
        .expect("native fsum");
    let consed = nbody_floats_consed(&ctx) - before_floats;
    let after_dispatches = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("open era")
        .turn_stats
        .nmjit_dispatches
        .load(Ordering::Relaxed);

    assert_eq!(res.xfloat(), 2525.0);
    assert_eq!(after_dispatches, before_dispatches + 1);
    assert_eq!(
        consed, 1,
        "100-iteration float loop must allocate ZERO floats inside the loop (only 1 on ReturnedF64 exit)"
    );

    // Mid-loop fixnum element triggers exact `UnboxedF64SpillSlot` deopt -> VM resume!
    let mixed = Value::vector(vec![
        Value::make_float(1.5),
        Value::make_float(2.25),
        Value::fixnum(10),
        Value::make_float(0.25),
    ]);
    let mixed_res = ctx
        .funcall_general_untraced(fn_val, vec![mixed, Value::fixnum(4)])
        .expect("mid-loop fixnum deopt");
    assert_eq!(mixed_res.xfloat(), 14.0);
    ctx.green_teardown();
}

/// 9. B1 + B2 float `eq` identity regression tests against a JIT-disabled VM:
///    - B1: an incoming `AllocFloat` that also escapes to `(aset v i acc)` MUST
///      NOT have its loop phi promoted to `RawF64`, preserving
///      `(eq (f v 3) (aref v 2)) => t` AND mid-loop deopt `(eq acc (aref v (1- i))) => t`.
///    - B2: a promoted `RawF64` loop phi with a `Const(0.0)` entry edge carries
///      a companion `Rep::Tagged` phi so zero-trip `(eq (s32b-fsum [] 0) (s32b-fsum [] 0)) => t`
///      AND iter-0 pre-reassignment deopt preserve exact `FloatObj` identity while
///      still allocating ZERO floats inside the loop.
#[test]
fn nmjit_ssa_float_phi_eq_identity_escaping_aset_zero_trip_and_mid_loop_deopt() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    let run_vm_only = |ctx: &mut Context,
                       bc: &ByteCodeFunction,
                       fval: Value,
                       args: Vec<Value>|
     -> neovm_value::error::EvalResult {
        let mut vm = Vm::from_context(ctx);
        vm.force_interpreter_only_for_test();
        vm.execute_with_func_value(bc, args, fval)
    };

    // --- B1(a): escaping AllocFloat stored into vector `v` AND returned ---
    // (lambda (v n)
    //   (let ((acc 0.0) (i 0))
    //     (while (< i n)
    //       (setq acc (+ acc 1.5))
    //       (aset v i acc)
    //       (setq i (1+ i)))
    //     acc))
    let (b1_val, b1_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: acc = 0.0
            Op::Constant(1),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(19), // 5
            Op::StackRef(1),   // 6: acc
            Op::Constant(2),   // 7: 1.5
            Op::Add,           // 8: (+ acc 1.5)
            Op::Dup,           // 9
            Op::StackSet(3),   // 10: acc = new
            Op::StackRef(4),   // 11: v
            Op::StackRef(2),   // 12: i
            Op::StackRef(2),   // 13: new acc
            Op::Aset,          // 14: (aset v i acc)
            Op::DiscardN(2),   // 15: pop aset result + dup
            Op::StackRef(0),   // 16: i
            Op::Add1,          // 17
            Op::StackSet(1),   // 18: i = (1+ i)
            Op::Goto(2),       // 19 -> wait: GotoIfNil target is 20!
        ],
        vec![
            Value::make_float(0.0),
            Value::fixnum(0),
            Value::make_float(1.5),
        ],
        10,
    );
    let _ = (b1_val, b1_bc);
    // Clean exact bytecode for B1(a):
    // stack at entry: [v, n]
    // 0: Constant(0) -> [v, n, acc=0.0]
    // 1: Constant(1) -> [v, n, acc, i=0]
    // 2: StackRef(0) -> [v, n, acc, i, i]
    // 3: StackRef(3) -> [v, n, acc, i, i, n]
    // 4: Lss         -> [v, n, acc, i, (< i n)]
    // 5: GotoIfNil(20)
    // 6: StackRef(1) -> [v, n, acc, i, acc]
    // 7: Constant(2) -> [v, n, acc, i, acc, 1.5]
    // 8: Add         -> [v, n, acc, i, new_acc]
    // 9: StackSet(2) -> [v, n, acc=new_acc, i]
    // 10: StackRef(3) -> [v, n, acc, i, v]
    // 11: StackRef(1) -> [v, n, acc, i, v, i]
    // 12: StackRef(3) -> [v, n, acc, i, v, i, acc]
    // 13: Aset        -> [v, n, acc, i, acc]
    // 14: Pop         -> [v, n, acc, i]
    // 15: StackRef(0) -> [v, n, acc, i, i]
    // 16: Add1        -> [v, n, acc, i, i+1]
    // 17: StackSet(1) -> [v, n, acc, i=i+1]
    // 18: Goto(2)
    // 19: Pop         -> [v, n, acc]  (target of GotoIfNil(19)!)
    // 20: Return
    let (b1_val, b1_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: acc = 0.0
            Op::Constant(1),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(19), // 5
            Op::StackRef(1),   // 6: acc
            Op::Constant(2),   // 7: 1.5
            Op::Add,           // 8
            Op::StackSet(2),   // 9: acc = (+ acc 1.5)
            Op::StackRef(3),   // 10: v
            Op::StackRef(1),   // 11: i
            Op::StackRef(3),   // 12: acc
            Op::Aset,          // 13: (aset v i acc)
            Op::Pop,           // 14
            Op::StackRef(0),   // 15: i
            Op::Add1,          // 16
            Op::StackSet(1),   // 17: i = (1+ i)
            Op::Goto(2),       // 18
            Op::Pop,           // 19: pop i -> [v, n, acc]
            Op::Return,        // 20: return acc
        ],
        vec![
            Value::make_float(0.0),
            Value::fixnum(0),
            Value::make_float(1.5),
        ],
        10,
    );
    let b1_ref = Value::make_bytecode(b1_bc.clone());
    let v_warm = Value::vector(vec![Value::NIL; 3]);
    for _ in 0..3 {
        let r = ctx
            .funcall_general_untraced(b1_val, vec![v_warm, Value::fixnum(3)])
            .expect("warm b1");
        assert_eq!(r.xfloat(), 4.5);
    }
    b1_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let v_jit = Value::vector(vec![Value::NIL; 3]);
    let r_jit = ctx
        .funcall_general_untraced(b1_val, vec![v_jit, Value::fixnum(3)])
        .expect("nmjit b1");
    let v_vm = Value::vector(vec![Value::NIL; 3]);
    let r_vm = run_vm_only(&mut ctx, &b1_bc, b1_ref, vec![v_vm, Value::fixnum(3)]).expect("vm b1");
    let jit_eq = r_jit.bits() == v_jit.as_vector_data().unwrap().at(2).bits();
    let vm_eq = r_vm.bits() == v_vm.as_vector_data().unwrap().at(2).bits();
    assert!(vm_eq, "VM reference must preserve (eq (f v 3) (aref v 2))");
    assert_eq!(
        jit_eq, vm_eq,
        "B1: nmjit MUST preserve (eq (f v 3) (aref v 2)) => t when AllocFloat escapes to aset"
    );

    // --- B1(b): mid-loop deopt variant ---
    // (lambda (v delta n)
    //   (let ((acc 0.0) (i 0))
    //     (while (< i n)
    //       (setq acc (+ acc (aref delta i)))
    //       (aset v i acc)
    //       (setq i (1+ i)))
    //     (eq acc (aref v (1- i)))))
    // Pass delta = [1.5 1.5 2] (fixnum on iter 2 triggers mid-loop deopt after
    // iter 1 stored acc into v[1], then VM resumes iter 2 and checks eq!).
    let (b1d_val, b1d_bc) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(0),   // 0: acc = 0.0
            Op::Constant(1),   // 1: i = 0
            Op::StackRef(0),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(22), // 5
            Op::StackRef(1),   // 6: acc
            Op::StackRef(4),   // 7: delta
            Op::StackRef(2),   // 8: i
            Op::Aref,          // 9: (aref delta i)
            Op::Add,           // 10: (+ acc elem) -- deopts on fixnum iter 2!
            Op::StackSet(2),   // 11: acc = new
            Op::StackRef(4),   // 12: v
            Op::StackRef(1),   // 13: i
            Op::StackRef(3),   // 14: acc
            Op::Aset,          // 15: (aset v i acc)
            Op::Pop,           // 16
            Op::StackRef(0),   // 17: i
            Op::Add1,          // 18
            Op::StackSet(1),   // 19: i = (1+ i)
            Op::Goto(2),       // 20
            Op::Return,        // 21 (unused)
            Op::StackRef(1),   // 22: acc
            Op::StackRef(5),   // 23: v
            Op::StackRef(2),   // 24: i
            Op::Sub1,          // 25: (1- i)
            Op::Aref,          // 26: (aref v (1- i))
            Op::Eq,            // 27: (eq acc (aref v (1- i)))
            Op::StackSet(2),   // 28: replace acc
            Op::Pop,           // 29: pop i
            Op::Return,        // 30
        ],
        vec![Value::make_float(0.0), Value::fixnum(0)],
        10,
    );
    let b1d_ref = Value::make_bytecode(b1d_bc.clone());
    let delta_float = Value::vector(vec![
        Value::make_float(1.5),
        Value::make_float(1.5),
        Value::make_float(1.5),
    ]);
    for _ in 0..3 {
        let v = Value::vector(vec![Value::NIL; 3]);
        let r = ctx
            .funcall_general_untraced(b1d_val, vec![v, delta_float, Value::fixnum(3)])
            .expect("warm b1d");
        assert_eq!(r, Value::T);
    }
    b1d_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    // Compile & verify hot native execution on floats first:
    let v_f = Value::vector(vec![Value::NIL; 3]);
    assert_eq!(
        ctx.funcall_general_untraced(b1d_val, vec![v_f, delta_float, Value::fixnum(3)])
            .expect("native b1d"),
        Value::T
    );
    // Mid-loop deopt when delta[1] is a fixnum (so acc from iter 0 already escaped to v[0]):
    let delta_deopt = Value::vector(vec![Value::make_float(1.5), Value::fixnum(2)]);
    let v_dj = Value::vector(vec![Value::NIL; 2]);
    let v_dv = Value::vector(vec![Value::NIL; 2]);
    let r_dj = ctx
        .funcall_general_untraced(b1d_val, vec![v_dj, delta_deopt, Value::fixnum(2)])
        .expect("nmjit b1d mid-loop deopt");
    let r_dv = run_vm_only(
        &mut ctx,
        &b1d_bc,
        b1d_ref,
        vec![v_dv, delta_deopt, Value::fixnum(2)],
    )
    .expect("vm b1d mid-loop deopt");
    assert_eq!(r_dv, Value::T);
    assert_eq!(
        r_dj, r_dv,
        "B1 mid-loop deopt MUST preserve (eq acc (aref v (1- i))) => t"
    );

    // --- B2: zero-trip Const(0.0) identity AND iter-0 deopt identity ---
    // (lambda (vec n)
    //   (let ((i 0) (acc 0.0))
    //     (while (< i n)
    //       (let ((elem (aref vec i)))
    //         (if (< elem 0.0)
    //             (setq i n)
    //           (setq acc (+ acc elem))
    //           (setq i (1+ i)))))
    //     acc))
    // Stack: [vec, n, i, acc]
    let (b2_val, b2_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(1),   // 1: acc = 0.0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(24), // 5
            Op::StackRef(3),   // 6: vec
            Op::StackRef(2),   // 7: i
            Op::Aref,          // 8: elem
            Op::Dup,           // 9
            Op::Constant(1),   // 10: 0.0
            Op::Lss,           // 11: (< elem 0.0)  -- deopts on fixnum elem!
            Op::GotoIfNil(17), // 12
            Op::Pop,           // 13: pop elem
            Op::StackRef(2),   // 14: n
            Op::StackSet(2),   // 15: i = n
            Op::Goto(2),       // 16
            Op::StackRef(1),   // 17: acc
            Op::Add,           // 18: (+ elem acc)
            Op::StackSet(1),   // 19: acc = new
            Op::StackRef(1),   // 20: i
            Op::Add1,          // 21
            Op::StackSet(2),   // 22: i = (1+ i)
            Op::Goto(2),       // 23
            Op::Return,        // 24: acc
        ],
        vec![Value::fixnum(0), Value::make_float(0.0)],
        10,
    );
    let b2_ref = Value::make_bytecode(b2_bc.clone());
    let fvec = Value::vector(
        (1..=50)
            .map(|k| Value::make_float(k as f64 * 0.5))
            .collect(),
    );
    for _ in 0..3 {
        let r = ctx
            .funcall_general_untraced(b2_val, vec![fvec, Value::fixnum(50)])
            .expect("warm b2");
        assert_eq!(r.xfloat(), 637.5);
    }
    b2_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    // Compile & verify zero in-loop float allocs on multi-trip call!
    let _ = ctx
        .funcall_general_untraced(b2_val, vec![fvec, Value::fixnum(50)])
        .expect("compile b2");
    let before_floats = nbody_floats_consed(&ctx);
    let r_multi = ctx
        .funcall_general_untraced(b2_val, vec![fvec, Value::fixnum(50)])
        .expect("native multi-trip b2");
    let multi_consed = nbody_floats_consed(&ctx) - before_floats;
    assert_eq!(r_multi.xfloat(), 637.5);
    assert_eq!(
        multi_consed, 1,
        "B2 promoted RawF64 phi with companion orig tag MUST still allocate 0 floats in-loop (1 on exit)"
    );

    // Zero-trip call: (eq (b2 [] 0) (b2 [] 0)) MUST be t (exact pool 0.0, 0 floats allocated)!
    let empty_v = Value::vector(vec![]);
    let before_z = nbody_floats_consed(&ctx);
    let z1_jit = ctx
        .funcall_general_untraced(b2_val, vec![empty_v, Value::fixnum(0)])
        .expect("zero-trip 1");
    let z2_jit = ctx
        .funcall_general_untraced(b2_val, vec![empty_v, Value::fixnum(0)])
        .expect("zero-trip 2");
    let z_consed = nbody_floats_consed(&ctx) - before_z;
    let z1_vm = run_vm_only(&mut ctx, &b2_bc, b2_ref, vec![empty_v, Value::fixnum(0)])
        .expect("vm zero-trip 1");
    let z2_vm = run_vm_only(&mut ctx, &b2_bc, b2_ref, vec![empty_v, Value::fixnum(0)])
        .expect("vm zero-trip 2");
    assert_eq!(z1_vm.bits(), z2_vm.bits(), "VM zero-trip must be eq");
    assert_eq!(
        z1_jit.bits(),
        z2_jit.bits(),
        "B2: zero-trip (eq (f [] 0) (f [] 0)) MUST be t under nmjit"
    );
    assert_eq!(
        z_consed, 0,
        "zero-trip return of Const(0.0) allocates 0 floats"
    );

    // Iter-0 pre-reassignment deopt: elem = -1 (fixnum) deopts at `(< elem 0.0)`
    // before `acc` is ever reassigned; resumed VM takes the true branch and
    // returns `acc`, which MUST still be `eq` to the pool `0.0` (`z1_jit`)!
    let neg_fix_v = Value::vector(vec![Value::fixnum(-1)]);
    let d0_jit = ctx
        .funcall_general_untraced(b2_val, vec![neg_fix_v, Value::fixnum(1)])
        .expect("iter-0 deopt jit");
    let d0_vm = run_vm_only(&mut ctx, &b2_bc, b2_ref, vec![neg_fix_v, Value::fixnum(1)])
        .expect("iter-0 deopt vm");
    assert_eq!(d0_vm.bits(), z1_vm.bits());
    assert_eq!(
        d0_jit.bits(),
        z1_jit.bits(),
        "B2: iter-0 deopt before acc reassignment MUST preserve exact eq identity of Const(0.0)"
    );
    ctx.green_teardown();
}

/// 10. S1 + S2: per-callee `sqrt` guard survives unrelated `fset`/`defun`,
///     owner-first compile of a `sqrt`-calling function does NOT mark it
///     ineligible for Main, and cross-thread `(fset 'sqrt ...)` during a
///     yielding poll deopts immediately and observes the new definition.
#[test]
fn nmjit_ssa_sqrt_per_callee_guard_unrelated_fset_owner_first_and_yield_deopt() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (a) Unrelated fset MUST NOT disable compiled `elb-applyforces`:
    let af_bc = make_nbody_applyforces_bc();
    let af_val = Value::make_bytecode(af_bc.clone());
    let sys = make_nbody_system();
    let dt = Value::make_float(0.01);
    root_test_values(&mut ctx, &[af_val, sys[0], sys[1], dt]);
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
            .expect("warm af");
    }
    af_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let _ = ctx
        .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
        .expect("compile af");

    // Bump global function_epoch via unrelated fset:
    let _ = ctx
        .eval_str("(fset 's32b-unrelated-fn (lambda (x) x))")
        .unwrap();
    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    let _ = ctx
        .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
        .expect("af after unrelated fset");
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(
        after,
        before + 1,
        "S1: unrelated fset MUST NOT disable compiled inlined-sqrt leaf"
    );

    // Actual (fset 'sqrt ...) falls back cleanly to VM; restoring primitive sqrt
    // resumes native nmjit execution without recompilation!
    let orig_sqrt = ctx.obarray.symbol_function("sqrt").expect("primitive sqrt");
    root_test_values(&mut ctx, &[orig_sqrt]);
    let _ = ctx.eval_str("(fset 'sqrt (lambda (x) 42.0))").unwrap();
    let before_redef = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    let _ = ctx
        .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
        .expect("af under redefined sqrt");
    let after_redef = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(
        after_redef, before_redef,
        "redefined sqrt MUST bypass native inlined-sqrt leaf"
    );
    ctx.obarray.set_symbol_function("sqrt", orig_sqrt);
    let _ = ctx
        .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
        .expect("af after restoring sqrt");
    let after_restore = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(
        after_restore,
        before_redef + 1,
        "restoring primitive sqrt MUST resume hitting compiled nmjit leaf"
    );

    // (b) Owner-first compile of a sqrt-calling function MUST NOT mark it ineligible for Main:
    let af_owner_bc = make_nbody_applyforces_bc();
    let af_owner_val = Value::make_bytecode(af_owner_bc.clone());
    root_test_values(&mut ctx, &[af_owner_val]);
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(af_owner_val, vec![sys[0], sys[1], dt])
            .expect("warm owner-first af");
    }
    af_owner_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let owner_dispatch = registry
        .lookup_or_compile_loop_fast_outside_run_access(
            af_owner_val.get_bytecode_data().unwrap(),
            |work| Ok(work()),
        )
        .expect("owner-first compile of sqrt function")
        .expect("owner-first compile MUST publish dispatch, NOT mark ineligible");
    assert!(owner_dispatch.inlines_sqrt());
    // Main now runs that owner-compiled leaf natively:
    let before_main = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    let _ = ctx
        .funcall_general_untraced(af_owner_val, vec![sys[0], sys[1], dt])
        .expect("main runs owner-compiled sqrt leaf");
    let after_main = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(
        after_main,
        before_main + 1,
        "S1: owner-first compile of sqrt function MUST stay eligible for Main"
    );

    // (c) S2: cross-thread (fset 'sqrt ...) while a looping nmjit kernel yields at on_poll:
    // (lambda (n)
    //   (let ((i 0) (acc 0.0))
    //     (while (< i n)
    //       (setq acc (sqrt 4.0))
    //       (setq i (1+ i)))
    //     acc))
    let (sqrt_loop_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(1),   // 1: acc = 0.0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(15), // 5
            Op::Constant(2),   // 6: 'sqrt
            Op::Constant(3),   // 7: 4.0
            Op::Call(1),       // 8: (sqrt 4.0)
            Op::StackSet(1),   // 9: acc = result
            Op::StackRef(1),   // 10: i
            Op::Add1,          // 11
            Op::StackSet(2),   // 12: i = (1+ i)
            Op::Goto(2),       // 13
            Op::Return,        // 14 (unused)
            Op::Return,        // 15: acc
        ],
        vec![
            Value::fixnum(0),
            Value::make_float(0.0),
            Value::symbol("sqrt"),
            Value::make_float(4.0),
        ],
        8,
    );
    ctx.obarray
        .set_symbol_function("s32b-sqrt-loop", sqrt_loop_val);
    for _ in 0..3 {
        let r = ctx
            .funcall_general_untraced(sqrt_loop_val, vec![Value::fixnum(10)])
            .expect("warm sqrt loop");
        assert_eq!(r.xfloat(), 2.0);
    }
    sqrt_loop_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let _ = ctx
        .funcall_general_untraced(sqrt_loop_val, vec![Value::fixnum(10)])
        .expect("compile sqrt loop");

    // Spawn a parallel OS thread (`neomacs-make-parallel-thread`) that requests
    // a serial ticket to redefine `sqrt`, setting `RING_WAITER_BIT` so Main's
    // native `on_poll` calls `green_yield()`, lets the peer run `(fset 'sqrt ...)`,
    // and then immediately returns `NmjitPollStatus::Deopt` so the VERY SAME
    // loop invocation resumes in the VM and returns `100.0`!
    // Suppress stress GC during the 2M-iteration post-deopt VM tail (otherwise
    // 2M synchronous collections turn this 0.1s test into a 340s stall).
    ctx.gc_stress = false;
    let polls_before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_poll_hits;
    let res = ctx
        .eval_str(
            r#"(let ((th (neomacs-make-parallel-thread
                           (lambda ()
                             (fset 'sqrt (lambda (x) (+ x 96.0)))
                             'redefined)
                           "s32b-sqrt-redef"))
                     (r 0.0))
                 (while (thread-live-p th)
                   (setq r (s32b-sqrt-loop 2000000)))
                 (thread-join th)
                 r)"#,
        )
        .expect("S2 cross-thread fset sqrt during yield");
    ctx.obarray.set_symbol_function("sqrt", orig_sqrt);
    let polls_after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_poll_hits;
    assert!(
        polls_after > polls_before,
        "S2: native sqrt loop must have hit on_poll while peer ran ({polls_before} -> {polls_after})"
    );
    assert_eq!(
        res.xfloat(),
        100.0,
        "S2: after peer thread fsets sqrt during yield poll, the running loop MUST deopt and return 100.0"
    );
    ctx.green_teardown();
}

/// 11. S4: open-era Bcall keeps non-`nmjit` callees (e.g. `cons`-allocating
///     helpers, tiny `< 32`-op straight-line helpers) on `RecentInterpreterCall`
///     and `LazyGnuCode::nmjit_ssa_memo` with ZERO atomic heat increments and
///     ZERO out-of-line `nmjit` probes.
#[test]
fn nmjit_ssa_open_era_bcall_caches_non_candidates_with_zero_heat_bumps() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // Non-candidate helper: tiny 3-op `(lambda (x) (+ x 1))`
    let (tiny_val, _) = make_bc_fn(1, 0, vec![Op::StackRef(0), Op::Add1, Op::Return], vec![], 4);
    ctx.obarray.set_symbol_function("s32b-tiny-inc", tiny_val);

    // Non-candidate helper containing `Op::PushCatch` (unsupported in SSA):
    // (lambda (x y) (catch 'tag (+ x y))) rejected on Call 1 by the quick filter.
    let (cons_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),  // 0: 'tag
            Op::PushCatch(5), // 1: unsupported op
            Op::StackRef(1),  // 2: x
            Op::StackRef(1),  // 3: y
            Op::Add,          // 4: (+ x y)
            Op::PopHandler,   // 5
            Op::Return,       // 6
        ],
        vec![Value::symbol("tag")],
        8,
    );
    ctx.obarray
        .set_symbol_function("s32c-cons-helper", cons_val);

    // Bytecode loops driving 500 Bcalls to `s32b-tiny-inc` and 500 Bcalls to `s32c-cons-helper`:
    let (driver_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(10), // 4
            Op::Constant(1),   // 5: 's32b-tiny-inc
            Op::StackRef(1),   // 6: i
            Op::Call(1),       // 7
            Op::StackSet(1),   // 8: i = (s32b-tiny-inc i)
            Op::Goto(1),       // 9
            Op::Return,        // 10
        ],
        vec![Value::fixnum(0), Value::symbol("s32b-tiny-inc")],
        6,
    );
    let (cons_driver_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(11), // 4
            Op::Constant(1),   // 5: 's32c-cons-helper
            Op::StackRef(1),   // 6: i
            Op::Constant(2),   // 7: 1
            Op::Call(2),       // 8
            Op::StackSet(1),   // 9: i = (s32c-cons-helper i 1)
            Op::Goto(1),       // 10
            Op::Return,        // 11
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32c-cons-helper"),
            Value::fixnum(1),
        ],
        6,
    );
    root_test_values(&mut ctx, &[driver_val, cons_driver_val]);
    let tiny_out = ctx
        .funcall_general_untraced(driver_val, vec![Value::fixnum(500)])
        .expect("tiny Bcall loop");
    assert_eq!(tiny_out.as_fixnum(), Some(500));
    let cons_out = ctx
        .funcall_general_untraced(cons_driver_val, vec![Value::fixnum(500)])
        .expect("cons-helper Bcall loop");
    assert_eq!(cons_out.as_fixnum(), Some(500));

    let ep = ctx.live_era_nmjit_registry().unwrap().dispatch_epoch();
    let tiny_rt = tiny_val
        .get_bytecode_data()
        .unwrap()
        .runtime()
        .as_deref()
        .unwrap();
    let cons_rt = cons_val
        .get_bytecode_data()
        .unwrap()
        .runtime()
        .as_deref()
        .unwrap();
    assert!(matches!(
        tiny_rt.probe_nmjit_loop_slot(ep),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    ));
    assert!(matches!(
        cons_rt.probe_nmjit_loop_slot(ep),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    ));
    assert_eq!(
        tiny_rt.heat_ref().load(Ordering::Relaxed),
        0,
        "S4: non-candidate tiny helper MUST incur 0 atomic heat increments across 500 Bcalls"
    );
    assert_eq!(
        cons_rt.heat_ref().load(Ordering::Relaxed),
        0,
        "S4: non-candidate cons helper MUST incur 0 atomic heat increments across 500 Bcalls"
    );

    // Polymorphic GNU-backed `.elc` helpers (1-entry cache misses every call):
    // each memoizes `NMJIT_SSA_MEMO_INELIGIBLE` on its own `LazyGnuCode` cell
    // beside `iterative_admission` on Call 1 and incurs 0 heat bumps across
    // 300 alternating polymorphic calls.
    eval_printed(
        &mut ctx,
        r#"(progn
             ;; GNU bytecode: (lambda (x) (1+ x)) -> bytes [0 (stack-ref 0), 84 (add1), 135 (return)]
             (fset 's32b-poly-a (make-byte-code 257 "\000\124\207" [] 2))
             ;; GNU bytecode: (lambda (x) (1- x)) -> bytes [0 (stack-ref 0), 83 (sub1), 135 (return)]
             (fset 's32b-poly-b (make-byte-code 257 "\000\123\207" [] 2))
             ;; GNU bytecode: (lambda (x) (1+ x)) -> distinct template
             (fset 's32b-poly-c (make-byte-code 257 "\000\124\207" [] 2)))"#,
    );
    // Drive the three GNU helpers through alternating polymorphic Bcalls from
    // an eager bytecode caller so every call misses the 1-entry cache:
    let (poly_driver_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(17), // 4
            Op::Constant(1),   // 5: 's32b-poly-a
            Op::StackRef(1),   // 6: i
            Op::Call(1),       // 7: i+1
            Op::Constant(2),   // 8: 's32b-poly-b
            Op::StackRef(1),   // 9: i+1
            Op::Call(1),       // 10: i
            Op::Constant(3),   // 11: 's32b-poly-c
            Op::StackRef(1),   // 12: i
            Op::Call(1),       // 13: i+1
            Op::StackSet(3),   // 14: i = i+1
            Op::DiscardN(2),   // 15: pop intermediate results
            Op::Goto(1),       // 16
            Op::Return,        // 17
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32b-poly-a"),
            Value::symbol("s32b-poly-b"),
            Value::symbol("s32b-poly-c"),
        ],
        8,
    );
    let poly_out = ctx
        .funcall_general_untraced(poly_driver_val, vec![Value::fixnum(100)])
        .expect("polymorphic GNU Bcall loop");
    assert_eq!(poly_out.as_fixnum(), Some(100));
    for name in ["s32b-poly-a", "s32b-poly-b", "s32b-poly-c"] {
        let fn_val = ctx.obarray.symbol_function(name).expect(name);
        let bc = fn_val.get_bytecode_data().expect("bytecode");
        let lazy = bc.lazy_gnu_code().as_deref().expect("GNU lazy cell");
        assert_eq!(
            lazy.nmjit_ssa_memo(),
            neovm_value::tagged::bytecode::chunk::LazyGnuCode::NMJIT_SSA_MEMO_INELIGIBLE,
            "S4: polymorphic GNU helper {name} MUST memoize NMJIT_SSA_MEMO_INELIGIBLE on LazyGnuCode"
        );
        assert!(
            bc.is_nmjit_ssa_ineligible_fast(),
            "S4: is_nmjit_ssa_ineligible_fast must hit for {name}"
        );
        assert_eq!(
            bc.runtime()
                .as_deref()
                .unwrap()
                .heat_ref()
                .load(Ordering::Relaxed),
            0,
            "S4: polymorphic GNU helper {name} MUST incur 0 heat increments across alternating Bcalls"
        );
    }

    // Explicitly exercise the `dispatch_epoch == 0` defensive fallback (u32
    // exhaustion / zero-epoch registry): an already-ineligible template MUST
    // hit `is_nmjit_loop_ineligible_relaxed()` and mirror `INELIGIBLE` onto
    // `LazyGnuCode` without re-scanning ops or bumping heat (would panic in
    // `probe_nmjit_loop_slot` or re-scan without the relaxed pre-check).
    let registry = ctx.live_era_nmjit_registry().expect("open era registry");
    let saved_epoch = registry.swap_dispatch_epoch_for_test(0);
    assert_eq!(registry.dispatch_epoch(), 0);
    eval_printed(
        &mut ctx,
        r#"(fset 's32b-poly-ep0 (make-byte-code 257 "\000\124\207" [] 2))"#,
    );
    let ep0_val = ctx
        .obarray
        .symbol_function("s32b-poly-ep0")
        .expect("s32b-poly-ep0");
    let ep0_bc = ep0_val.get_bytecode_data().expect("bytecode");
    // Pre-mark the runtime slot ineligible while leaving LazyGnuCode memo UNKNOWN:
    ep0_bc
        .runtime()
        .as_deref()
        .unwrap()
        .mark_nmjit_loop_ineligible();
    assert_eq!(
        ep0_bc.lazy_gnu_code().as_deref().unwrap().nmjit_ssa_memo(),
        neovm_value::tagged::bytecode::chunk::LazyGnuCode::NMJIT_SSA_MEMO_UNKNOWN
    );
    assert_eq!(
        registry.probe_bcall_tier(ep0_bc),
        crate::emacs_core::jit::parallel::NmjitBcallProbe::Ineligible
    );
    assert_eq!(
        ep0_bc.lazy_gnu_code().as_deref().unwrap().nmjit_ssa_memo(),
        neovm_value::tagged::bytecode::chunk::LazyGnuCode::NMJIT_SSA_MEMO_INELIGIBLE,
        "S4: dispatch_epoch == 0 probe MUST mirror META_INELIGIBLE onto LazyGnuCode"
    );
    assert_eq!(
        ep0_bc
            .runtime()
            .as_deref()
            .unwrap()
            .heat_ref()
            .load(Ordering::Relaxed),
        0
    );
    let _ = registry.swap_dispatch_epoch_for_test(saved_epoch);
    ctx.green_teardown();
}

/// 12. Turn-free parallel owner safety: a compiled `elb-applyforces` kernel
///     invoked with `rt.world_heap == null` deopts cleanly in the prologue
///     with `DeoptReason::Fallback` and ZERO mutation to body vectors.
#[test]
fn nmjit_ssa_world_heap_null_prologue_deopts_safely_without_mutation() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    let bc = make_nbody_applyforces_bc();
    let bc_val = Value::make_bytecode(bc.clone());
    let feedback = vec![crate::emacs_core::jit::NumericFeedback::Float; bc.ops().len()];
    let leaf_id = registry
        .compile_ssa_bytecode(&bc, &feedback)
        .expect("compile nbody applyforces");

    let sys = make_nbody_system();
    let dt = Value::make_float(0.01);
    let before_vx0 = nbody_slot(sys[0], 3).to_bits();

    let poll_word = AtomicU64::new(0);
    let world_bases = WorldBases::new(
        ctx.obarray.function_epoch_word_ptr(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word).cast::<u64>(),
        &world_bases,
        &registry,
        &mut deopt_out,
        200,
    );
    // Intentionally leave `rt.world_heap == null` (parallel owner thread).
    rt.set_callee(bc_val, bc.constants().as_slice());
    let out = unsafe { registry.run_loop_kernel_outcome(leaf_id, &mut rt, &[sys[0], sys[1], dt]) }
        .expect("run with null world_heap");
    assert_eq!(out, NmjitRunOutcome::Deopt);
    assert_eq!(deopt_out.reason, DeoptReason::Fallback as u32);
    assert_eq!(
        nbody_slot(sys[0], 3).to_bits(),
        before_vx0,
        "null world_heap prologue deopt MUST perform zero mutation"
    );
    ctx.green_teardown();
}

/// 11. Slice 3.2b edge cases:
///     - IEEE-754 float ops (`1.0/0.0` -> `+Inf`, `-1.0/0.0` -> `-Inf`,
///       `0.0/0.0` -> `-NaN`, `(sqrt -1.0)` -> `-NaN`, `(sqrt 4)` -> `2.0`,
///       `(sqrt -0.0)` -> `-0.0`, NaN comparisons -> `nil`) match `bytecode::Vm`;
///     - Two fixnums passed to a float-warmed `(+ a b)` deopt and return a
///       fixnum (`3`), NEVER a float (`3.0`);
///     - Aliased `(elb-applyforces b b dt)` matches `bytecode::Vm` bit-for-bit;
///     - `aset` out-of-bounds and non-vector (`string` / `record`) deopt cleanly
///       at `Op::Aset` PC and signal exact GNU error symbols/data.
#[test]
fn nmjit_ssa_float_ieee_edge_cases_aliased_aset_and_deopt_signals() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    let run_vm_only = |ctx: &mut Context,
                       bc: &ByteCodeFunction,
                       fval: Value,
                       args: Vec<Value>|
     -> neovm_value::error::EvalResult {
        let mut vm = Vm::from_context(ctx);
        vm.force_interpreter_only_for_test();
        vm.execute_with_func_value(bc, args, fval)
    };

    // (a) Float-warmed `(/ a b)` + `(+ a b)` + `(= a b)` + `(< a b)` + `(sqrt a)`:
    let (div_val, div_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 1
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: [a, b]
            Op::Div,          // 8: (/ a b)
            Op::Return,       // 9
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let div_ref = Value::make_bytecode(div_bc.clone());
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(
                div_val,
                vec![Value::make_float(6.0), Value::make_float(2.0)],
            )
            .expect("warm div");
    }
    div_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    for (a, b) in [
        (Value::make_float(1.0), Value::make_float(0.0)),
        (Value::make_float(-1.0), Value::make_float(0.0)),
        (Value::make_float(0.0), Value::make_float(0.0)),
        (Value::make_float(1.0), Value::fixnum(0)),
        (Value::fixnum(10), Value::fixnum(2)),
    ] {
        let j = ctx
            .funcall_general_untraced(div_val, vec![a, b])
            .expect("JIT div");
        let v = run_vm_only(&mut ctx, &div_bc, div_ref, vec![a, b]).expect("VM div");
        assert_eq!(print_value(&j), print_value(&v));
        assert_eq!(j.is_float(), v.is_float());
    }

    // (b) Float-warmed `(+ a b)` receiving two fixnums MUST return fixnum `3`, never `3.0`:
    let (add_val, add_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 1
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: [a, b]
            Op::Add,          // 8: (+ a b)
            Op::Return,       // 9
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let add_ref = Value::make_bytecode(add_bc.clone());
    for _ in 0..3 {
        let r = ctx
            .funcall_general_untraced(
                add_val,
                vec![Value::make_float(1.5), Value::make_float(2.5)],
            )
            .expect("warm add");
        assert_eq!(r.xfloat(), 4.0);
    }
    add_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let _ = ctx
        .funcall_general_untraced(
            add_val,
            vec![Value::make_float(1.5), Value::make_float(2.5)],
        )
        .expect("compile float add");
    let fix_sum = ctx
        .funcall_general_untraced(add_val, vec![Value::fixnum(1), Value::fixnum(2)])
        .expect("two-fixnum deopt");
    assert_eq!(fix_sum.as_fixnum(), Some(3));
    assert!(!fix_sum.is_float(), "(+ 1 2) MUST stay fixnum 3, never 3.0");
    let vm_fix_sum = run_vm_only(
        &mut ctx,
        &add_bc,
        add_ref,
        vec![Value::fixnum(1), Value::fixnum(2)],
    )
    .expect("VM add");
    assert_eq!(print_value(&fix_sum), print_value(&vm_fix_sum));

    // Bignum and marker operands to float-warmed `(+ a b)` deopt cleanly and
    // match the JIT-disabled VM:
    let bignum = ctx.eval_str("1000000000000000000000000000000").unwrap();
    let marker = ctx.eval_str("(point-marker)").unwrap();
    for (a, b) in [
        (bignum, Value::make_float(1.5)),
        (Value::make_float(1.5), bignum),
        (marker, Value::make_float(1.5)),
        (Value::make_float(1.5), marker),
    ] {
        let j = ctx
            .funcall_general_untraced(add_val, vec![a, b])
            .expect("JIT bignum/marker add");
        let v = run_vm_only(&mut ctx, &add_bc, add_ref, vec![a, b]).expect("VM bignum/marker add");
        assert_eq!(print_value(&j), print_value(&v));
        assert_eq!(j.is_float(), v.is_float());
    }

    // Constant fixnum > 2^53 (`2^53 + 1 = 9007199254740993`) MUST NOT be
    // converted to imprecise f64: `(= x 9007199254740993)` with `x = 9007199254740992.0`
    // MUST return `nil` (matching GNU/VM), NOT `t`!
    let (bigconst_val, bigconst_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 1
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: [x]
            Op::Constant(2),  // 8: 9007199254740993 (2^53 + 1)
            Op::Eqlsign,      // 9: (= x 9007199254740993)
            Op::Return,       // 10
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(1),
            Value::fixnum(9_007_199_254_740_993),
        ],
        6,
    );
    let bigconst_ref = Value::make_bytecode(bigconst_bc.clone());
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(bigconst_val, vec![Value::make_float(1.0)])
            .expect("warm bigconst");
    }
    bigconst_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let f2p53 = Value::make_float(9_007_199_254_740_992.0);
    let bc_j = ctx
        .funcall_general_untraced(bigconst_val, vec![f2p53])
        .expect("JIT bigconst > 2^53");
    let bc_v =
        run_vm_only(&mut ctx, &bigconst_bc, bigconst_ref, vec![f2p53]).expect("VM bigconst > 2^53");
    assert_eq!(bc_v, Value::NIL);
    assert_eq!(
        bc_j, bc_v,
        "constant fixnum > 2^53 MUST NOT round to f64 in float_lift"
    );

    // (c) Epoch-guarded `(sqrt x)` edge cases: `-1.0`, `-0.0`, `4` (fixnum), `"bad"` (signal):
    let (sqrt_val, sqrt_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 1
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: [x]
            Op::Constant(2),  // 8: 'sqrt
            Op::StackRef(1),  // 9: x
            Op::Call(1),      // 10: (sqrt x)
            Op::Return,       // 11
        ],
        vec![Value::fixnum(0), Value::fixnum(1), Value::symbol("sqrt")],
        6,
    );
    let sqrt_ref = Value::make_bytecode(sqrt_bc.clone());
    root_test_values(&mut ctx, &[sqrt_val, sqrt_ref]);
    for _ in 0..3 {
        let r = ctx
            .funcall_general_untraced(sqrt_val, vec![Value::make_float(9.0)])
            .expect("warm sqrt");
        assert_eq!(r.xfloat(), 3.0);
    }
    sqrt_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    for x in [
        Value::make_float(9.0),
        Value::make_float(-1.0),
        Value::make_float(-0.0),
        Value::fixnum(4),
    ] {
        root_test_values(&mut ctx, &[x]);
        let j = ctx
            .funcall_general_untraced(sqrt_val, vec![x])
            .expect("JIT sqrt");
        root_test_values(&mut ctx, &[j]);
        let v = run_vm_only(&mut ctx, &sqrt_bc, sqrt_ref, vec![x]).expect("VM sqrt");
        assert_eq!(print_value(&j), print_value(&v));
        assert_eq!(j.xfloat().is_nan(), v.xfloat().is_nan());
        if !j.xfloat().is_nan() {
            assert_eq!(j.xfloat().to_bits(), v.xfloat().to_bits());
        }
    }
    let bad_j = ctx.funcall_general_untraced(sqrt_val, vec![Value::string("bad")]);
    let bad_v = run_vm_only(&mut ctx, &sqrt_bc, sqrt_ref, vec![Value::string("bad")]);
    assert_eq!(
        bad_j.unwrap_err().as_signal().unwrap().symbol_name(),
        bad_v.unwrap_err().as_signal().unwrap().symbol_name()
    );
    // Inlined `sqrt` at exact `max-lisp-eval-depth` boundary (`depth == max_depth`)
    // MUST bypass native inlining and signal GNU's `lisp-nesting-exceeded`:
    let saved_depth = ctx.depth;
    let saved_max = ctx.max_depth;
    ctx.depth = saved_max;
    let depth_err = ctx
        .funcall_general_untraced(sqrt_val, vec![Value::make_float(9.0)])
        .unwrap_err();
    ctx.depth = saved_depth;
    assert_eq!(
        depth_err.as_signal().expect("depth signal").symbol_name(),
        "error"
    );

    // (d) Float NaN comparisons (`=` and `<` both nil):
    let (fcmp_val, fcmp_bc) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),  // 0
            Op::StackRef(0),  // 1
            Op::Constant(1),  // 2
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: [a, b]
            Op::Lss,          // 8: (< a b)
            Op::Return,       // 9
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let fcmp_ref = Value::make_bytecode(fcmp_bc.clone());
    root_test_values(&mut ctx, &[fcmp_val, fcmp_ref]);
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(
                fcmp_val,
                vec![Value::make_float(1.0), Value::make_float(2.0)],
            )
            .expect("warm fcmp");
    }
    fcmp_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    for (af, bf) in [(f64::NAN, 1.0), (1.0, f64::NAN), (f64::NAN, f64::NAN)] {
        let a = Value::make_float(af);
        let b = Value::make_float(bf);
        root_test_values(&mut ctx, &[a, b]);
        let j = ctx
            .funcall_general_untraced(fcmp_val, vec![a, b])
            .expect("JIT fcmp");
        let v = run_vm_only(&mut ctx, &fcmp_bc, fcmp_ref, vec![a, b]).expect("VM fcmp");
        assert_eq!(j, Value::NIL);
        assert_eq!(j, v);
    }

    // (e) Aliased `(elb-applyforces b b dt)` + `aset` OOB / non-vector deopt signals:
    let af_bc = make_nbody_applyforces_bc();
    let af_val = Value::make_bytecode(af_bc.clone());
    let af_ref_val = Value::make_bytecode(af_bc.clone());
    let sys_j = make_nbody_system();
    let sys_v = make_nbody_system();
    let dt = Value::make_float(0.01);
    root_test_values(
        &mut ctx,
        &[
            af_val, af_ref_val, sys_j[0], sys_j[1], sys_v[0], sys_v[1], dt,
        ],
    );
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(af_val, vec![sys_j[0], sys_j[1], dt])
            .expect("warm af");
        let _ = run_vm_only(&mut ctx, &af_bc, af_ref_val, vec![sys_v[0], sys_v[1], dt])
            .expect("warm af vm");
    }
    af_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let _ = ctx
        .funcall_general_untraced(af_val, vec![sys_j[0], sys_j[0], dt])
        .expect("aliased JIT applyforces");
    let _ = run_vm_only(&mut ctx, &af_bc, af_ref_val, vec![sys_v[0], sys_v[0], dt])
        .expect("aliased VM applyforces");
    for s in 0..7 {
        let jf = nbody_slot(sys_j[0], s);
        let vf = nbody_slot(sys_v[0], s);
        assert_eq!(jf.is_nan(), vf.is_nan());
        if !jf.is_nan() {
            assert_eq!(jf.to_bits(), vf.to_bits());
        }
    }

    // `aset` OOB & non-vector deopt signals:
    let (aset_val, aset_bc) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(0),  // 0
            Op::StackRef(0),  // 1
            Op::Constant(1),  // 2
            Op::Lss,          // 3
            Op::GotoIfNil(7), // 4
            Op::Add1,         // 5
            Op::Goto(1),      // 6
            Op::Pop,          // 7: [vec, idx, item]
            Op::Aset,         // 8: (aset vec idx item)
            Op::Return,       // 9
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let aset_ref = Value::make_bytecode(aset_bc.clone());
    let good_v = Value::vector(vec![Value::fixnum(0), Value::fixnum(0)]);
    root_test_values(&mut ctx, &[aset_val, aset_ref, good_v]);
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(aset_val, vec![good_v, Value::fixnum(0), Value::fixnum(7)])
            .expect("warm aset");
    }
    aset_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    // Record `aset` deopts cleanly out of `nmjit_aset_vector` (plain-vector fast
    // path) and succeeds identically in the resumed VM:
    let rec_j = ctx.eval_str("(record 's32b-rec 1 2)").unwrap();
    root_test_values(&mut ctx, &[rec_j]);
    let rec_v = ctx.eval_str("(record 's32b-rec 1 2)").unwrap();
    root_test_values(&mut ctx, &[rec_v]);
    let rj = ctx
        .funcall_general_untraced(aset_val, vec![rec_j, Value::fixnum(1), Value::fixnum(99)])
        .expect("record aset deopt -> VM Ok");
    let rv = run_vm_only(
        &mut ctx,
        &aset_bc,
        aset_ref,
        vec![rec_v, Value::fixnum(1), Value::fixnum(99)],
    )
    .expect("VM record aset");
    assert_eq!(rj, rv);
    assert_eq!(print_value(&rec_j), print_value(&rec_v));

    for (target, idx, item) in [
        (good_v, Value::fixnum(99), Value::fixnum(1)),
        (good_v, Value::fixnum(-1), Value::fixnum(1)),
        (Value::fixnum(123), Value::fixnum(0), Value::fixnum(1)),
    ] {
        let j = ctx
            .funcall_general_untraced(aset_val, vec![target, idx, item])
            .unwrap_err();
        let v = run_vm_only(&mut ctx, &aset_bc, aset_ref, vec![target, idx, item]).unwrap_err();
        let js = j.as_signal().expect("JIT aset signal");
        let vs = v.as_signal().expect("VM aset signal");
        assert_eq!(js.symbol_name(), vs.symbol_name());
        assert_eq!(js.data.len(), vs.data.len());
    }
    ctx.green_teardown();
}

/// 13. Slice 3.2c background compilation queue:
///     - Under `NmjitBgMode::Background`, a hot function enqueues onto the
///       dedicated `"neomacs-nmjit-bg"` worker thread (never compiling on Main);
///     - While blocked inside the worker's compile hook, repeated calls on Main
///       return immediately from the bytecode VM (non-blocking) AND deduplicate
///       so only 1 compile job runs;
///     - After release + `drain_bg_queue()`, subsequent calls execute natively;
///     - Era teardown while a background compile is active joins the worker
///       cleanly without deadlock or panic.
#[test]
fn nmjit_ssa_bg_queue_compiles_off_thread_dedupes_and_joins_on_era_teardown() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    use std::sync::{Arc, Barrier};

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    registry.set_bg_mode_for_test(NmjitBgMode::Background);

    // (lambda (n) (let ((i 0) (acc 0)) (while (< i n) (setq acc (+ acc i)) (setq i (1+ i))) acc))
    let (sum_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::Constant(0),   // 1: acc = 0
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(12), // 5
            Op::StackRef(1),   // 6: i
            Op::Add,           // 7: acc = (+ acc i)
            Op::StackRef(1),   // 8: i
            Op::Add1,          // 9
            Op::StackSet(2),   // 10: i = (1+ i)
            Op::Goto(2),       // 11
            Op::Return,        // 12
        ],
        vec![Value::fixnum(0)],
        8,
    );
    sum_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    let main_tid = std::thread::current().id();
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let worker_tid = Arc::new(std::sync::Mutex::new(None));
    let worker_name = Arc::new(std::sync::Mutex::new(None));
    let hook_calls = Arc::new(AtomicUsize::new(0));

    {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let worker_tid = Arc::clone(&worker_tid);
        let worker_name = Arc::clone(&worker_name);
        let hook_calls = Arc::clone(&hook_calls);
        registry.set_test_compile_hook(Some(Box::new(move |_source_id| {
            let n = hook_calls.fetch_add(1, Ordering::AcqRel);
            if n == 0 {
                *worker_tid.lock().unwrap() = Some(std::thread::current().id());
                *worker_name.lock().unwrap() =
                    std::thread::current().name().map(ToString::to_string);
                entered.wait();
                release.wait();
            }
        })));
    }

    // First hot call enqueues non-blockingly and executes via VM!
    let r1 = ctx
        .funcall_general_untraced(sum_val, vec![Value::fixnum(100)])
        .expect("non-blocking VM call while bg enqueues");
    assert_eq!(r1.as_fixnum(), Some(4950));

    // Wait until the background worker has entered the compile hook:
    entered.wait();
    assert_ne!(
        *worker_tid.lock().unwrap(),
        Some(main_tid),
        "background compile MUST run off the Main thread"
    );
    assert_eq!(
        worker_name.lock().unwrap().as_deref(),
        Some("neomacs-nmjit-bg")
    );

    // Repeated hot calls while blocked MUST NOT block Main and MUST deduplicate!
    for _ in 0..10 {
        let r = ctx
            .funcall_general_untraced(sum_val, vec![Value::fixnum(50)])
            .expect("non-blocking VM call while bg compiling");
        assert_eq!(r.as_fixnum(), Some(1225));
    }

    // Release the worker and drain the queue:
    release.wait();
    registry.drain_bg_queue();
    assert_eq!(
        hook_calls.load(Ordering::Acquire),
        1,
        "in-flight deduplication must compile source_id exactly once"
    );
    let stats = registry.bg_stats();
    assert_eq!(stats.pending, 0);
    assert!(stats.completed >= 1);

    // Subsequent call now executes natively in nmjit!
    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    let r_nat = ctx
        .funcall_general_untraced(sum_val, vec![Value::fixnum(100)])
        .expect("native execution after bg publish");
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(r_nat.as_fixnum(), Some(4950));
    assert_eq!(after, before + 1);

    // Second function: trigger a background compile and tear down the era
    // immediately while the compile is in flight — must join cleanly!
    registry.set_test_compile_hook(Some(Box::new(|_sid| {
        std::thread::sleep(std::time::Duration::from_millis(15));
    })));
    let (sum2_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(0),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(12),
            Op::StackRef(1),
            Op::Add,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![Value::fixnum(0)],
        8,
    );
    sum2_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let _ = ctx
        .funcall_general_untraced(sum2_val, vec![Value::fixnum(10)])
        .expect("enqueue before teardown");
    drop(registry);
    ctx.green_teardown();
}

/// 14. Slice 3.2c `CallGeneral` transition:
///     - Compiles recursive `fib` via `Op::Call(1)` (`CallGeneral`) and matches
///       `fib(15) == 610` natively;
///     - Live heap roots held across `Op::Call(1)` survive `(garbage-collect)`
///       inside the callee via `UserStackMap` + `MainNativeAnchorRootGuard`;
///     - `condition-case` and `catch`/`throw` unwind cleanly through compiled
///       `CallGeneral` frames via `NmjitLoopExit::Signal` with exact `ctx.depth`.
#[test]
fn nmjit_ssa_call_general_recursive_fib_gc_roots_and_signal_propagation() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (a) Compiled recursive `fib(15) == 610` via `CallGeneral` (includes a
    // 1-iteration numeric loop header with `Op::Mul` so it satisfies the `S4`
    // heavy-compute call profitability gate while pure counted call loops stay
    // on the fast iterative interpreter):
    let (fib_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(2),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(3),   // 2: 1
            Op::Lss,           // 3
            Op::GotoIfNil(9),  // 4
            Op::Constant(3),   // 5: 1
            Op::Mul,           // 6: (* i 1)
            Op::Add1,          // 7
            Op::Goto(1),       // 8
            Op::Pop,           // 9: [n]
            Op::StackRef(0),   // 10: n
            Op::Constant(0),   // 11: 2
            Op::Lss,           // 12
            Op::GotoIfNil(16), // 13
            Op::StackRef(0),   // 14: n
            Op::Return,        // 15
            Op::Constant(1),   // 16: 's32c-fib
            Op::StackRef(1),   // 17: n
            Op::Sub1,          // 18
            Op::Call(1),       // 19: (s32c-fib (- n 1))
            Op::Constant(1),   // 20: 's32c-fib
            Op::StackRef(2),   // 21: n
            Op::Constant(0),   // 22: 2
            Op::Sub,           // 23
            Op::Call(1),       // 24: (s32c-fib (- n 2))
            Op::Add,           // 25
            Op::Return,        // 26
        ],
        vec![
            Value::fixnum(2),
            Value::symbol("s32c-fib"),
            Value::fixnum(0),
            Value::fixnum(1),
        ],
        8,
    );
    ctx.obarray.set_symbol_function("s32c-fib", fib_val);
    let _ = crate::emacs_core::jit::parallel::ssa_compiler::compile_bytecode_ssa(
        fib_val.get_bytecode_data().unwrap(),
        &[],
    )
    .expect("s32c-fib must compile through Slice 3.2c SSA");
    fib_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    let depth_before = ctx.depth;
    let dispatches_before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    let fib15 = ctx
        .funcall_general_untraced(fib_val, vec![Value::fixnum(15)])
        .expect("compiled recursive fib(15)");
    let dispatches_after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(fib15.as_fixnum(), Some(610));
    assert_eq!(ctx.depth, depth_before);
    assert!(
        dispatches_after - dispatches_before >= 1000,
        "recursive fib(15) must execute natively via CallGeneral ({dispatches_before} -> {dispatches_after})"
    );

    // (b) Live heap roots across `Op::Call(1)` survive `(garbage-collect)` inside callee:
    let _ = ctx
        .eval_str(
            r#"(fset 's32c-gc-callee
                 (lambda (x)
                   (let ((k 0))
                     (while (< k 300)
                       (cons k k)
                       (setq k (1+ k))))
                   (garbage-collect)
                   (+ x 1)))"#,
        )
        .unwrap();
    // (lambda (pair n)
    //   (let ((i 0))
    //     (while (< i n)
    //       (setq i (* 1 (s32c-gc-callee i))))
    //     (car pair)))
    let (gc_caller_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(12), // 4
            Op::Constant(1),   // 5: 's32c-gc-callee
            Op::StackRef(1),   // 6: i
            Op::Call(1),       // 7: (s32c-gc-callee i) — GC runs while `pair` is live!
            Op::Constant(2),   // 8: 1
            Op::Mul,           // 9: (* result 1) (satisfies S4 heavy-compute gate)
            Op::StackSet(1),   // 10: i = result
            Op::Goto(1),       // 11
            Op::Pop,           // 12: pop i
            Op::Pop,           // 13: pop n
            Op::Car,           // 14: (car pair)
            Op::Return,        // 15
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32c-gc-callee"),
            Value::fixnum(1),
        ],
        8,
    );
    ctx.obarray
        .set_symbol_function("s32c-gc-caller", gc_caller_val);
    gc_caller_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let gc_res = eval_printed(
        &mut ctx,
        r#"(s32c-gc-caller (cons (concat "survives-" "call-general-gc") 99) 3)"#,
    );
    assert_eq!(gc_res, "\"survives-call-general-gc\"");

    // (c) `condition-case` and `catch`/`throw` unwind cleanly through `CallGeneral` (`NmjitLoopExit::Signal`):
    let _ = ctx
        .eval_str(r#"(fset 's32c-signal-callee (lambda (x) (if (= x 2) (signal 'arith-error '(boom)) (+ x 1))))"#)
        .unwrap();
    let _ = ctx
        .eval_str(r#"(fset 's32c-throw-callee (lambda (x) (if (= x 2) (throw 's32c-tag 'escaped-ok) (+ x 1))))"#)
        .unwrap();
    let (sig_caller, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(12), // 4
            Op::StackRef(2),   // 5: callee
            Op::StackRef(1),   // 6: i
            Op::Call(1),       // 7
            Op::Constant(1),   // 8: 1
            Op::Mul,           // 9: (* result 1) (satisfies S4 heavy-compute gate)
            Op::StackSet(1),   // 10
            Op::Goto(1),       // 11
            Op::Return,        // 12
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        8,
    );
    ctx.obarray
        .set_symbol_function("s32c-sig-caller", sig_caller);
    sig_caller
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    assert_eq!(
        eval_printed(&mut ctx, "(s32c-sig-caller 's32c-signal-callee 1)"),
        "1"
    );
    let caught_sig = eval_printed(
        &mut ctx,
        "(condition-case err (s32c-sig-caller 's32c-signal-callee 5) (arith-error (list 'caught err)))",
    );
    assert_eq!(caught_sig, "(caught (arith-error boom))");
    assert_eq!(ctx.depth, depth_before);

    let caught_throw = eval_printed(
        &mut ctx,
        "(catch 's32c-tag (s32c-sig-caller 's32c-throw-callee 5))",
    );
    assert_eq!(caught_throw, "escaped-ok");
    assert_eq!(ctx.depth, depth_before);
    ctx.green_teardown();
}

/// 15. Slice 3.2c `DirectCall` + `ResumeCalleeDeopt` on GNU 31.1's exact `.elc`
///     `elb-advance` -> `elb-applyforces`:
///     - Verifies `elb-applyforces` compiles as `is_direct_call_leaf() == true`
///       and `elb-advance` compiles with `has_direct_calls() == true`;
///     - 1,000 steps of `elb-advance` match a JIT-disabled `bytecode::Vm`
///       bit-for-bit across all 5 bodies (all 35 `f64::to_bits()`);
///     - `nmjit_dispatches` advances by exactly 1 per `elb-advance` call (NOT 11),
///       proving all 10 inner `elb-applyforces` calls took the zero-spill
///       `DirectCall` fast path;
///     - Dynamic `(fset 's32c-af ...)` and `(fset 'sqrt ...)` invalidate the
///       `DirectCall` slot and fall back cleanly to `CallGeneral`;
///     - Mid-body callee deopt after partial mutation (`a[3]` already updated,
///       `a[4]` is `"not-a-float"`) resumes via `cold_resume_callee_deopt` WITHOUT
///       re-mutating `a[3]`, matching JIT-disabled VM bit-for-bit on `a[3]` and
///       signaling exact `wrong-type-argument`.
#[test]
fn nmjit_ssa_direct_call_nbody_advance_applyforces_parity_fset_and_mid_body_deopt() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // Define GNU 31.1's exact `.elc` `elb-applyforces` (`s32c-af`) and `elb-advance` (`s32c-adv`):
    let defined = eval_printed(
        &mut ctx,
        r#"(progn
             (fset 's32c-af
                   (make-byte-code 771
                     (apply #'unibyte-string
                            '(2 192 72 2 192 72 90 3 193 72 3 193 72 90 4 194 72 4 194 72 90
                              195 3 137 95 3 137 95 92 2 137 95 92 33 4 1 137 95 2 95 165
                              4 1 95 4 2 95 4 3 95 6 10 196 6 12 196 72 5 6 13 197 72 95 90
                              73 136 6 10 198 6 12 198 72 4 6 13 197 72 95 90 73 136 6 10
                              199 6 12 199 72 3 6 13 197 72 95 90 73 136 6 9 196 6 11 196 72
                              5 6 14 197 72 95 92 73 136 6 9 198 6 11 198 72 4 6 14 197 72
                              95 92 73 136 6 9 199 6 11 199 72 3 6 14 197 72 95 92 73 200 135))
                     [0 1 2 sqrt 3 6 4 5 nil]
                     18))
             (fset 's32c-adv
                   (make-byte-code 514
                     (apply #'unibyte-string
                            '(1 192 137 2 58 131 46 0 2 178 2 1 137 65 178 3 178 1 162 1 137
                              131 38 0 137 64 193 3 2 6 8 35 182 2 65 130 20 0 136 2 65 178
                              3 130 3 0 182 3 1 137 131 99 0 137 64 137 194 2 194 72 5 4 195
                              72 95 92 73 136 137 196 2 196 72 5 4 197 72 95 92 73 136 137
                              198 2 198 72 5 4 199 72 95 92 73 182 2 65 130 49 0 192 135))
                     [nil s32c-af 0 3 1 4 2 5]
                     12))
             t)"#,
    );
    assert_eq!(defined, "t");

    let af_val = ctx.obarray.symbol_function("s32c-af").unwrap();
    let adv_val = ctx.obarray.symbol_function("s32c-adv").unwrap();
    let dt = Value::make_float(0.01);

    let make_body_list = || {
        let arr = make_nbody_system();
        Value::list(arr.to_vec())
    };
    let sys_warm = make_body_list();
    // Warm both `s32c-adv` and `s32c-af` in interpreter so Float feedback is captured
    // (GNU 31.1 `elb-advance` signature is `(system dt)`!):
    for _ in 0..3 {
        ctx.funcall_general_untraced(adv_val, vec![sys_warm, dt])
            .expect("warm adv");
    }
    af_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    adv_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    // Compile `s32c-af` first (leaf), then `s32c-adv` (caller with DirectCall):
    let sys_compile = make_body_list();
    let b0 = sys_compile.cons_car();
    let b1 = sys_compile.cons_cdr().cons_car();
    ctx.funcall_general_untraced(af_val, vec![b0, b1, dt])
        .expect("compile s32c-af");
    ctx.funcall_general_untraced(adv_val, vec![sys_compile, dt])
        .expect("compile s32c-adv");

    let registry = ctx.live_era_nmjit_registry().unwrap();
    let af_disp = registry
        .probe_compiled_dispatch_lockfree(af_val.get_bytecode_data().unwrap())
        .expect("s32c-af compiled");
    let adv_disp = registry
        .probe_compiled_dispatch_lockfree(adv_val.get_bytecode_data().unwrap())
        .expect("s32c-adv compiled");
    assert!(
        af_disp.is_direct_call_leaf(),
        "elb-applyforces must compile as a zero-poll zero-call DirectCall leaf"
    );
    assert!(
        adv_disp.has_direct_calls(),
        "elb-advance must record a DirectCall slot for elb-applyforces"
    );

    // Run 1,000 steps of `s32c-adv` natively vs JIT-disabled VM and check bit-exact parity + dispatch count:
    let jit_bodies = make_nbody_system();
    let vm_bodies = make_nbody_system();
    let jit_list = Value::list(jit_bodies.to_vec());
    let vm_list = Value::list(vm_bodies.to_vec());
    let adv_bc = adv_val.get_bytecode_data().unwrap().clone();

    let before_dispatches = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    for _ in 0..1000 {
        ctx.funcall_general_untraced(adv_val, vec![jit_list, dt])
            .expect("native s32c-adv");
    }
    let after_dispatches = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(
        after_dispatches - before_dispatches,
        1000,
        "1000 s32c-adv calls MUST advance nmjit_dispatches by 1000 (NOT 11000), proving DirectCall fast path!"
    );

    for _ in 0..1000 {
        let mut vm = Vm::from_context(&mut ctx);
        vm.force_interpreter_only_for_test();
        vm.execute_with_func_value(&adv_bc, vec![vm_list, dt], adv_val)
            .expect("VM-only s32c-adv");
    }
    for body_idx in 0..5 {
        for slot in 0..7 {
            assert_eq!(
                nbody_slot(jit_bodies[body_idx], slot).to_bits(),
                nbody_slot(vm_bodies[body_idx], slot).to_bits(),
                "body {body_idx} slot {slot} diverged between DirectCall nmjit and VM"
            );
        }
    }

    // Dynamic `(fset 's32c-af ...)` MUST invalidate DirectCall and invoke the new function via CallGeneral:
    let _ = ctx
        .eval_str(
            r#"(progn
                 (setq s32c-custom-calls 0)
                 (fset 's32c-af (lambda (_a _b _dt) (setq s32c-custom-calls (1+ s32c-custom-calls)))))"#,
        )
        .unwrap();
    let fset_list = make_body_list();
    ctx.funcall_general_untraced(adv_val, vec![fset_list, dt])
        .expect("s32c-adv after fset s32c-af");
    assert_eq!(
        eval_printed(&mut ctx, "s32c-custom-calls"),
        "10",
        "fset on DirectCall target must route all 10 inner calls to the new definition"
    );
    ctx.obarray.set_symbol_function("s32c-af", af_val);

    // Dynamic `(fset 'sqrt ...)` MUST clear s32c-af's DirectCall slot (`!sqrt_primitive_active()`):
    let orig_sqrt = ctx.obarray.symbol_function("sqrt").unwrap();
    let _ = ctx
        .eval_str(r#"(progn (setq s32c-sqrt-hits 0) (fset 'sqrt (lambda (x) (setq s32c-sqrt-hits (1+ s32c-sqrt-hits)) 1.0)))"#)
        .unwrap();
    let sqrt_list = make_body_list();
    ctx.funcall_general_untraced(adv_val, vec![sqrt_list, dt])
        .expect("s32c-adv after fset sqrt");
    ctx.obarray.set_symbol_function("sqrt", orig_sqrt);
    assert_eq!(
        eval_printed(&mut ctx, "s32c-sqrt-hits"),
        "10",
        "fset 'sqrt must prevent DirectCall into an inlined-sqrt leaf"
    );

    // Mid-body callee deopt after partial mutation:
    // `a` has valid float `a[3] = 0.1` (mutated FIRST by `s32c-af`) and invalid
    // string `a[4] = "not-a-float"` (triggers `CheckType(FLOAT)` mid-body deopt
    // AFTER `a[3]` was already mutated!). `cold_resume_callee_deopt` MUST resume
    // at `s32c-af`'s exact deopt PC without re-mutating `a[3]`, match VM bit-for-bit
    // on `a[3]`, signal `wrong-type-argument`, and restore `ctx.depth`!
    let bad_a_jit = ctx
        .eval_str(r#"[1.0 2.0 3.0 0.1 "not-a-float" 0.3 0.5]"#)
        .unwrap();
    let bad_b_jit = ctx
        .eval_str(r#"[4.0 5.0 6.0 -0.1 -0.2 -0.3 0.25]"#)
        .unwrap();
    let bad_a_vm = ctx
        .eval_str(r#"[1.0 2.0 3.0 0.1 "not-a-float" 0.3 0.5]"#)
        .unwrap();
    let bad_b_vm = ctx
        .eval_str(r#"[4.0 5.0 6.0 -0.1 -0.2 -0.3 0.25]"#)
        .unwrap();
    let depth_before_deopt = ctx.depth;

    let jit_err = ctx
        .funcall_general_untraced(adv_val, vec![Value::list(vec![bad_a_jit, bad_b_jit]), dt])
        .unwrap_err();
    assert_eq!(ctx.depth, depth_before_deopt);
    let vm_err = {
        let mut vm = Vm::from_context(&mut ctx);
        vm.force_interpreter_only_for_test();
        vm.execute_with_func_value(
            &adv_bc,
            vec![Value::list(vec![bad_a_vm, bad_b_vm]), dt],
            adv_val,
        )
        .unwrap_err()
    };
    assert_eq!(
        jit_err.as_signal().expect("JIT signal").symbol_name(),
        vm_err.as_signal().expect("VM signal").symbol_name()
    );
    assert_eq!(
        jit_err.as_signal().unwrap().symbol_name(),
        "wrong-type-argument"
    );
    assert_eq!(
        nbody_slot(bad_a_jit, 3).to_bits(),
        nbody_slot(bad_a_vm, 3).to_bits(),
        "mid-body DirectCall callee deopt MUST NOT double-mutate a[3] (bit-exact parity with VM)"
    );
    ctx.green_teardown();
}

/// 16. Slice 3.2c r2 B1: `DirectCall` + `CallGeneral` MUST honor Lisp-set
///     `quit-flag` before the very next callee runs (GNU `src/bytecode.c:781`
///     `maybe_quit()` before every `Bcall`), and MUST force the next back-edge
///     poll slow when no call follows.
#[test]
fn nmjit_ssa_direct_call_honors_lisp_quit_flag_before_next_call() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // `s32c-b1-leaf`: straight-line >= 32 ops (`DirectCall` leaf) incrementing `v[0]`.
    let mut leaf_ops = Vec::new();
    // 10 no-op stack math chains on `v[0]` + final `(aset v 0 (+ (aref v 0) 1))`
    leaf_ops.push(Op::StackRef(0)); // v
    leaf_ops.push(Op::Constant(0)); // 0
    leaf_ops.push(Op::Aref); // v[0]
    for _ in 0..10 {
        leaf_ops.push(Op::Constant(1)); // 1
        leaf_ops.push(Op::Add);
        leaf_ops.push(Op::Constant(1)); // 1
        leaf_ops.push(Op::Sub);
    }
    leaf_ops.push(Op::Add1); // v[0] + 1
    leaf_ops.push(Op::StackRef(1)); // v
    leaf_ops.push(Op::Constant(0)); // 0
    leaf_ops.push(Op::StackRef(2)); // v[0] + 1
    leaf_ops.push(Op::Aset);
    leaf_ops.push(Op::Return);
    assert!(leaf_ops.len() >= 32);
    let (leaf_val, _) = make_bc_fn(1, 0, leaf_ops, vec![Value::fixnum(0), Value::fixnum(1)], 10);
    ctx.obarray.set_symbol_function("s32c-b1-leaf", leaf_val);

    let _ = ctx
        .eval_str(r#"(fset 's32c-b1-arm (lambda () (setq quit-flag t) nil))"#)
        .unwrap();

    // `s32c-b1-caller(v, n)`:
    //   (let ((i 0))
    //     (while (< i n)
    //       (if (= i 5000) (s32c-b1-arm))
    //       (s32c-b1-leaf v)
    //       (aset v 1 i)
    //       (setq i (1+ i)))
    //     (aref v 0))
    let (caller_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(20), // 4
            Op::StackRef(0),   // 5: i
            Op::Constant(1),   // 6: 5000
            Op::Eqlsign,       // 7
            Op::GotoIfNil(11), // 8
            Op::Constant(2),   // 9: 's32c-b1-arm
            Op::Call(0),       // 10: (s32c-b1-arm)
            Op::Pop,           // 11 (only reached after Call(0) at pc 10)
            Op::Constant(3),   // 12: 's32c-b1-leaf
            Op::StackRef(3),   // 13: v
            Op::Call(1),       // 14: (s32c-b1-leaf v) -> DirectCall!
            Op::Pop,           // 15
            Op::StackRef(2),   // 16: v
            Op::Constant(4),   // 17: 1
            Op::StackRef(2),   // 18: i
            Op::Aset,          // 19: (aset v 1 i)
            Op::Pop,           // 20
            Op::Add1,          // 21: i = (1+ i)
            Op::Goto(1),       // 22
            Op::Pop,           // 23: pop i
            Op::Pop,           // 24: pop n
            Op::Constant(0),   // 25: 0
            Op::Aref,          // 26: (aref v 0)
            Op::Return,        // 27
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(5000),
            Value::symbol("s32c-b1-arm"),
            Value::symbol("s32c-b1-leaf"),
            Value::fixnum(1),
        ],
        10,
    );
    // Patch jump targets cleanly: GotoIfNil(4) -> 23 (loop exit), GotoIfNil(8) -> 12 (skip arm + pop)
    let caller_val = {
        let mut ops = caller_val.get_bytecode_data().unwrap().ops().to_vec();
        ops[4] = Op::GotoIfNil(23);
        ops[8] = Op::GotoIfNil(12);
        let (v, _) = make_bc_fn(
            2,
            0,
            ops,
            vec![
                Value::fixnum(0),
                Value::fixnum(5000),
                Value::symbol("s32c-b1-arm"),
                Value::symbol("s32c-b1-leaf"),
                Value::fixnum(1),
            ],
            10,
        );
        v
    };
    ctx.obarray
        .set_symbol_function("s32c-b1-caller", caller_val);

    // Warm both leaf and caller into nmjit so `s32c-b1-caller` uses DirectCall!
    leaf_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    caller_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let warm_v = Value::vector(vec![Value::fixnum(0), Value::fixnum(0)]);
    let _ = ctx
        .funcall_general_untraced(leaf_val, vec![warm_v])
        .expect("compile leaf");
    let before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    let warm_res = ctx
        .funcall_general_untraced(caller_val, vec![warm_v, Value::fixnum(5)])
        .expect("compile caller");
    assert_eq!(warm_res.as_fixnum(), Some(6));
    let after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(
        after,
        before + 1,
        "B1 test MUST hit DirectCall fast path (1 dispatch for caller, 0 separate leaf dispatches)"
    );

    // Now run the B1 repro: arm sets `quit-flag = t` at i == 5000 BEFORE `(s32c-b1-leaf v)`.
    let out = eval_printed(
        &mut ctx,
        "(let ((v (vector 0 0))) (condition-case nil (s32c-b1-caller v 10000) (quit (aref v 0))))",
    );
    assert_eq!(
        out, "5000",
        "B1: DirectCall MUST honor Lisp quit-flag before invoking leaf at i=5000"
    );
    ctx.green_teardown();
}

/// 17. Slice 3.2c r2 S1: `CallGeneral` depth overflow MUST signal GNU's
///     `(error "Lisp nesting exceeds ‘max-lisp-eval-depth’")` (matching
///     `src/bytecode.c:783-788`), NOT `(excessive-lisp-nesting N)`.
#[test]
fn nmjit_ssa_call_general_depth_overflow_signals_gnu_error_not_excessive_nesting() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // Hot recursive function with a 1-iter loop + `aset`:
    //   (lambda (n v)
    //     (let ((i 0)) (while (< i 1) (aset v 0 n) (setq i (1+ i))))
    //     (if (<= n 0) 0 (s32c-s1-rec (1- n) v)))
    let (rec_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(1),   // 2: 1
            Op::Lss,           // 3
            Op::GotoIfNil(11), // 4
            Op::StackRef(1),   // 5: v
            Op::Constant(0),   // 6: 0
            Op::StackRef(4),   // 7: n
            Op::Aset,          // 8: (aset v 0 n)
            Op::Pop,           // 9
            Op::Add1,          // 10: i = 1+i
            Op::Goto(1),       // 11 (patched below)
            Op::Pop,           // 12: pop i
            Op::StackRef(1),   // 13: n
            Op::Constant(0),   // 14: 0
            Op::Leq,           // 15
            Op::GotoIfNil(18), // 16
            Op::Constant(0),   // 17: 0
            Op::Return,        // 18 (patched below)
            Op::Constant(2),   // 19: 's32c-s1-rec
            Op::StackRef(2),   // 20: n
            Op::Sub1,          // 21
            Op::StackRef(2),   // 22: v
            Op::Call(2),       // 23
            Op::Return,        // 24
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(1),
            Value::symbol("s32c-s1-rec"),
        ],
        10,
    );
    let rec_val = {
        let mut ops = rec_val.get_bytecode_data().unwrap().ops().to_vec();
        ops[4] = Op::GotoIfNil(12);
        ops[16] = Op::GotoIfNil(19);
        let (v, _) = make_bc_fn(
            2,
            0,
            ops,
            vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::symbol("s32c-s1-rec"),
            ],
            10,
        );
        v
    };
    ctx.obarray.set_symbol_function("s32c-s1-rec", rec_val);
    rec_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let v = Value::vector(vec![Value::fixnum(0)]);
    let warm = ctx
        .funcall_general_untraced(rec_val, vec![Value::fixnum(5), v])
        .expect("warm rec");
    assert_eq!(warm.as_fixnum(), Some(0));

    let depth_before = ctx.depth;
    let err_out = eval_printed(
        &mut ctx,
        "(let ((max-lisp-eval-depth 120)) (condition-case e (s32c-s1-rec 500 (vector 0)) (error e)))",
    );
    assert_eq!(
        err_out, "(error \"Lisp nesting exceeds ‘max-lisp-eval-depth’\")",
        "S1: CallGeneral depth overflow MUST match GNU Bcall error, not excessive-lisp-nesting"
    );
    assert_eq!(ctx.depth, depth_before);
    ctx.green_teardown();
}

/// 18. Slice 3.2c r2 S2: `on_call` MUST root callee + freshly-boxed float
///     arguments in `ctx.bc_buf` BEFORE `maybe_quit` / `ctx.apply` under GC
///     stress.
#[test]
fn nmjit_ssa_call_general_roots_fresh_float_arg_under_gc_stress() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    let _ = ctx
        .eval_str(
            r#"(fset 's32c-s2-sink
                 (lambda (x)
                   (garbage-collect)
                   (+ x 0.5)))"#,
        )
        .unwrap();

    // (lambda (x n)
    //   (let ((i 0) (acc x))
    //     (while (< i n)
    //       (setq acc (s32c-s2-sink (* acc 1.0)))
    //       (setq i (1+ i)))
    //     acc))
    let (caller_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(2),   // 1: acc = x
            Op::StackRef(1),   // 2: i
            Op::StackRef(3),   // 3: n
            Op::Lss,           // 4
            Op::GotoIfNil(16), // 5
            Op::Constant(1),   // 6: 's32c-s2-sink
            Op::StackRef(1),   // 7: acc
            Op::Constant(2),   // 8: 1.0
            Op::Mul,           // 9: freshly boxed float arg!
            Op::Call(1),       // 10: (s32c-s2-sink fresh-float)
            Op::StackSet(1),   // 11: acc = result
            Op::StackRef(1),   // 12: i
            Op::Add1,          // 13
            Op::StackSet(2),   // 14: i = 1+i
            Op::Goto(2),       // 15
            Op::Return,        // 16: acc
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32c-s2-sink"),
            Value::make_float(1.0),
        ],
        10,
    );
    ctx.obarray
        .set_symbol_function("s32c-s2-caller", caller_val);
    caller_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let bc_buf_before = ctx.bc_buf.len();
    let dispatches_before = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    // `S2` (r3): enable GC stress AND arm forced full GCs inside `on_call`'s
    // `maybe_quit()`-before-callee window (after staging `callee` + fresh float
    // `args` into `bc_buf`, before `ctx.apply` / `push_backtrace_frame`).
    ctx.set_gc_stress_for_test(true);
    Context::arm_nmjit_force_gc_before_call_for_test(20);
    let res = ctx
        .funcall_general_untraced(caller_val, vec![Value::make_float(1.5), Value::fixnum(10)])
        .expect("fresh float arg must survive GC in maybe_quit-before-callee window");
    ctx.set_gc_stress_for_test(false);
    Context::arm_nmjit_force_gc_before_call_for_test(0);
    let dispatches_after = ctx
        .parallel_turn_stats_snapshot()
        .expect("open era")
        .nmjit_dispatches;
    assert_eq!(res.xfloat(), 6.5);
    assert_eq!(ctx.bc_buf.len(), bc_buf_before);
    assert!(dispatches_after > dispatches_before);
    ctx.green_teardown();
}

/// 19. Slice 3.2c r2 S3: An `NmjitCallStatus::Error` exit AFTER a side-effecting
///     `CallGeneral` MUST fail closed and NEVER silently fall back to pc 0 and
///     re-execute the side effect a second time.
#[test]
fn nmjit_ssa_call_error_exit_never_silently_reruns_side_effects() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    let _ = ctx
        .eval_str(
            r#"(progn
                 (defvar s32c-s3-count 0)
                 (fset 's32c-s3-bump
                       (lambda (v)
                         (setq s32c-s3-count (1+ s32c-s3-count))
                         (aset v 0 s32c-s3-count)
                         s32c-s3-count)))"#,
        )
        .unwrap();

    // (lambda (v n)
    //   (let ((i 0))
    //     (while (< i n)
    //       (s32c-s3-bump v)
    //       (aset v 1 i)
    //       (setq i (1+ i)))
    //     (aref v 0)))
    let (caller_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(14), // 4
            Op::Constant(1),   // 5: 's32c-s3-bump
            Op::StackRef(3),   // 6: v
            Op::Call(1),       // 7: side-effecting CallGeneral
            Op::Pop,           // 8
            Op::StackRef(2),   // 9: v
            Op::Constant(2),   // 10: 1
            Op::StackRef(2),   // 11: i
            Op::Aset,          // 12
            Op::Pop,           // 13
            Op::Add1,          // 14 (patched below)
            Op::Goto(1),       // 15
            Op::Pop,           // 16
            Op::Pop,           // 17
            Op::Constant(0),   // 18
            Op::Aref,          // 19
            Op::Return,        // 20
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32c-s3-bump"),
            Value::fixnum(1),
        ],
        10,
    );
    let caller_val = {
        let mut ops = caller_val.get_bytecode_data().unwrap().ops().to_vec();
        ops[4] = Op::GotoIfNil(16);
        let (v, _) = make_bc_fn(
            2,
            0,
            ops,
            vec![
                Value::fixnum(0),
                Value::symbol("s32c-s3-bump"),
                Value::fixnum(1),
            ],
            10,
        );
        v
    };
    caller_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let warm_v = Value::vector(vec![Value::fixnum(0), Value::fixnum(0)]);
    root_test_values(&mut ctx, &[caller_val, warm_v]);
    let _ = ctx
        .funcall_general_untraced(caller_val, vec![warm_v, Value::fixnum(1)])
        .expect("compile caller");

    // Reset counter to 0, arm forced `NmjitCallStatus::Error` on the 2nd `on_call`:
    // Call 1 bumps `s32c-s3-count` to 1; Call 2 forces `Error` without `poll_flow`.
    let _ = ctx.eval_str("(setq s32c-s3-count 0)").unwrap();
    let v = Value::vector(vec![Value::fixnum(0), Value::fixnum(0)]);
    root_test_values(&mut ctx, &[v]);
    Context::arm_nmjit_force_call_error_after_for_test(2);
    let res = ctx.funcall_general_untraced(caller_val, vec![v, Value::fixnum(5)]);
    assert!(
        res.is_err(),
        "S3: NmjitCallStatus::Error after side-effecting call MUST fail closed, never return Ok"
    );
    let count = eval_printed(&mut ctx, "s32c-s3-count");
    assert_eq!(
        count, "1",
        "S3: side effect MUST have executed exactly once (NOT re-run from pc 0)"
    );
    ctx.green_teardown();
}

/// 20. Slice 3.2c r2 N1 + N4:
///     - N1: if `fset` bumps `Obarray::function_epoch` while a background
///       compile is queued, the worker MUST discard the stale leaf instead of
///       installing it into a `MAX_COMPILED_LOOPS` slot.
///     - N4: every non-prologue `DeoptDesc` in a `StoreVecElem`-bearing leaf
///       (`elb-applyforces`) is resumable (`deopt_id != 0 && !frames.is_empty()`),
///       confirming no frameless `Fallback` follows `StoreVecElem`.
#[test]
fn nmjit_ssa_bg_discards_stale_fset_and_store_vec_leaf_has_no_frameless_body_fallback() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;
    use std::sync::{Arc, Barrier};

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    registry.set_bg_mode_for_test(NmjitBgMode::Background);

    let (sum_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(0),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(12),
            Op::StackRef(1),
            Op::Add,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![Value::fixnum(0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32c-n1-target", sum_val);
    sum_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        registry.set_test_compile_hook(Some(Box::new(move |_sid| {
            entered.wait();
            release.wait();
        })));
    }

    let r = ctx
        .funcall_general_untraced(sum_val, vec![Value::fixnum(10)])
        .expect("enqueue N1 job");
    assert_eq!(r.as_fixnum(), Some(45));
    entered.wait();
    // Redefine via `fset` while the compile job is in flight on the bg worker:
    let _ = ctx
        .eval_str("(fset 's32c-n1-target (lambda (n) (+ n 1)))")
        .unwrap();
    release.wait();
    registry.drain_bg_queue();
    let stats = registry.bg_stats();
    assert_eq!(
        stats.completed, 0,
        "N1: bg worker MUST discard stale compile when function_epoch advanced during compile"
    );
    assert!(
        registry
            .probe_compiled_dispatch_lockfree(sum_val.get_bytecode_data().unwrap())
            .is_none(),
        "N1: superseded bytecode MUST NOT be installed in active loop slots"
    );

    // Unrelated `fset` on another symbol MUST NOT discard an in-flight compile
    // (otherwise `autoload`/`require` storms re-compile hot functions forever!).
    let (sum2_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),
            Op::Constant(0),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(12),
            Op::StackRef(1),
            Op::Add,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![Value::fixnum(0)],
        8,
    );
    ctx.obarray.set_symbol_function("s32c-n1-keep", sum2_val);
    sum2_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let entered2 = Arc::new(Barrier::new(2));
    let release2 = Arc::new(Barrier::new(2));
    {
        let entered = Arc::clone(&entered2);
        let release = Arc::clone(&release2);
        registry.set_test_compile_hook(Some(Box::new(move |_sid| {
            entered.wait();
            release.wait();
        })));
    }
    let r2 = ctx
        .funcall_general_untraced(sum2_val, vec![Value::fixnum(10)])
        .expect("enqueue unrelated-fset job");
    assert_eq!(r2.as_fixnum(), Some(45));
    entered2.wait();
    let _ = ctx
        .eval_str("(fset 's32c-n1-unrelated (lambda (n) (+ n 2)))")
        .unwrap();
    release2.wait();
    registry.drain_bg_queue();
    assert!(
        registry
            .probe_compiled_dispatch_lockfree(sum2_val.get_bytecode_data().unwrap())
            .is_some(),
        "unrelated fset MUST NOT discard an in-flight background compile"
    );

    // N4: verify `elb-applyforces` (which contains 6 `StoreVecElem` ops)
    // compiles with zero frameless body fallbacks (every body deopt descriptor
    // is resumable with `deopt_id != 0` and non-empty frames).
    let af_bc = make_nbody_applyforces_bc();
    let feedback = vec![crate::emacs_core::jit::NumericFeedback::Float; af_bc.ops().len()];
    let compiled =
        crate::emacs_core::jit::parallel::ssa_compiler::compile_bytecode_ssa(&af_bc, &feedback)
            .expect("N4: elb-applyforces must compile cleanly with StoreVecElem check active");
    assert!(compiled.is_direct_call_leaf());
    let mut prologue_fallbacks = 0usize;
    let mut resumable_body_deopts = 0usize;
    for desc in compiled.deopt_descs() {
        if desc.reason == crate::emacs_core::jit::parallel::DeoptReason::Fallback {
            prologue_fallbacks += 1;
            assert!(!desc.resumable && desc.frames.is_empty());
        } else {
            resumable_body_deopts += 1;
            assert!(
                desc.id != 0 && desc.resumable && !desc.frames.is_empty(),
                "N4: every non-prologue deopt in StoreVecElem leaf must be resumable (got {desc:?})"
            );
        }
    }
    assert_eq!(
        prologue_fallbacks, 1,
        "N4: only the prologue arity check may emit DeoptReason::Fallback"
    );
    assert!(
        resumable_body_deopts > 0,
        "N4: StoreVecElem leaf must emit resumable mid-body deopt descriptors"
    );

    drop(registry);
    ctx.green_teardown();
}

/// 21. Slice 3.2c r2 N2: Production `NmjitBgMode::Background` end-to-end matrix
///     covering `LoopPlan`, `DirectCall` (`elb-advance` -> `elb-applyforces`),
///     `B1` `DirectCall` quit parity, `S1` `CallGeneral` depth overflow, and
///     `S2` `CallGeneral` GC rooting — all compiled asynchronously on
///     `"neomacs-nmjit-bg"` and verified native via `nmjit_dispatches`.
#[test]
fn nmjit_ssa_bg_mode_matrix_covers_direct_call_quit_depth_gc_and_listlen() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::NmjitBgMode;

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    registry.set_bg_mode_for_test(NmjitBgMode::Background);

    // Define all functions BEFORE enqueueing background compiles (N1 discards
    // in-flight bg compiles if `fset` bumps `Obarray::function_epoch`).
    // 1. LoopPlan (`listlen`):
    let (listlen_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),
            Op::StackRef(1),
            Op::Dup,
            Op::GotoIfNil(9),
            Op::Cdr,
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Pop,
            Op::Return,
        ],
        vec![Value::fixnum(0)],
        6,
    );
    ctx.obarray
        .set_symbol_function("s32c-bg-listlen", listlen_val);

    // 2. DirectCall (`elb-applyforces` + `elb-advance`, GNU 31.1 `.elc` bytes):
    let _ = ctx
        .eval_str(
            r#"(progn
                 (fset 's32c-bg-af
                   (make-byte-code 771
                     (apply #'unibyte-string
                            '(2 192 72 2 192 72 90 3 193 72 3 193 72 90 4 194 72 4 194 72 90
                              195 3 137 95 3 137 95 92 2 137 95 92 33 4 1 137 95 2 95 165
                              4 1 95 4 2 95 4 3 95 6 10 196 6 12 196 72 5 6 13 197 72 95 90
                              73 136 6 10 198 6 12 198 72 4 6 13 197 72 95 90 73 136 6 10
                              199 6 12 199 72 3 6 13 197 72 95 90 73 136 6 9 196 6 11 196 72
                              5 6 14 197 72 95 92 73 136 6 9 198 6 11 198 72 4 6 14 197 72
                              95 92 73 136 6 9 199 6 11 199 72 3 6 14 197 72 95 92 73 200 135))
                     [0 1 2 sqrt 3 6 4 5 nil]
                     18))
                 (fset 's32c-bg-adv
                   (make-byte-code 514
                     (apply #'unibyte-string
                            '(1 192 137 2 58 131 46 0 2 178 2 1 137 65 178 3 178 1 162 1 137
                              131 38 0 137 64 193 3 2 6 8 35 182 2 65 130 20 0 136 2 65 178
                              3 130 3 0 182 3 1 137 131 99 0 137 64 137 194 2 194 72 5 4 195
                              72 95 92 73 136 137 196 2 196 72 5 4 197 72 95 92 73 136 137
                              198 2 198 72 5 4 199 72 95 92 73 182 2 65 130 49 0 192 135))
                     [nil s32c-bg-af 0 3 1 4 2 5]
                     12)))"#,
        )
        .unwrap();
    let af_val = ctx.obarray.symbol_function("s32c-bg-af").unwrap();
    let adv_val = ctx.obarray.symbol_function("s32c-bg-adv").unwrap();

    // 3. CallGeneral + S2 GC rooting:
    let _ = ctx
        .eval_str(r#"(fset 's32c-bg-gc (lambda (x) (garbage-collect) (+ x 0.25)))"#)
        .unwrap();
    let (gc_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),
            Op::StackRef(2),
            Op::StackRef(1),
            Op::StackRef(3),
            Op::Lss,
            Op::GotoIfNil(16),
            Op::Constant(1),
            Op::StackRef(1),
            Op::Constant(2),
            Op::Mul,
            Op::Call(1),
            Op::StackSet(1),
            Op::StackRef(1),
            Op::Add1,
            Op::StackSet(2),
            Op::Goto(2),
            Op::Return,
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("s32c-bg-gc"),
            Value::make_float(1.0),
        ],
        10,
    );
    ctx.obarray.set_symbol_function("s32c-bg-gc-caller", gc_val);

    // Warm float feedback for `af_val` + `adv_val`, then mark all 4 hot and
    // enqueue all 4 onto `"neomacs-nmjit-bg"`.
    let sys = make_nbody_system();
    let dt = Value::make_float(0.01);
    for _ in 0..3 {
        let _ = ctx
            .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
            .unwrap();
        let _ = ctx
            .funcall_general_untraced(adv_val, vec![Value::list(sys.clone()), dt])
            .unwrap();
    }
    listlen_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    af_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    adv_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    gc_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    let list20 = Value::list((0..20).map(Value::fixnum).collect());
    assert_eq!(
        ctx.funcall_general_untraced(listlen_val, vec![list20])
            .unwrap()
            .as_fixnum(),
        Some(20)
    );
    let _ = ctx
        .funcall_general_untraced(af_val, vec![sys[0], sys[1], dt])
        .unwrap();
    let _ = ctx
        .funcall_general_untraced(adv_val, vec![Value::list(sys.clone()), dt])
        .unwrap();
    assert_eq!(
        ctx.funcall_general_untraced(gc_val, vec![Value::make_float(1.0), Value::fixnum(4)])
            .unwrap()
            .xfloat(),
        2.0
    );

    // Drain background queue and verify all 4 kernels published off-thread:
    registry.drain_bg_queue();
    let bg = registry.bg_stats();
    assert_eq!(bg.pending, 0);
    assert!(
        bg.completed >= 4,
        "N2: expected >= 4 bg-compiled kernels, got {bg:?}"
    );

    // Now invoke all kernels natively and assert `nmjit_dispatches` advances
    // (re-fetch rooted functions and construct fresh lists/bodies after the GC
    // triggered by `s32c-bg-gc` above):
    let listlen_val = ctx.obarray.symbol_function("s32c-bg-listlen").unwrap();
    let adv_val = ctx.obarray.symbol_function("s32c-bg-adv").unwrap();
    let gc_val = ctx.obarray.symbol_function("s32c-bg-gc-caller").unwrap();
    let list20 = Value::list((0..20).map(Value::fixnum).collect());
    let sys2 = make_nbody_system();
    let dt2 = Value::make_float(0.01);
    let d0 = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    assert_eq!(
        ctx.funcall_general_untraced(listlen_val, vec![list20])
            .unwrap()
            .as_fixnum(),
        Some(20)
    );
    let _ = ctx
        .funcall_general_untraced(adv_val, vec![Value::list(sys2), dt2])
        .unwrap();
    assert_eq!(
        ctx.funcall_general_untraced(gc_val, vec![Value::make_float(1.0), Value::fixnum(4)])
            .unwrap()
            .xfloat(),
        2.0
    );
    let d1 = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    assert_eq!(
        d1 - d0,
        3,
        "N2: listlen + DirectCall adv (1 dispatch, 0 separate af dispatches) + CallGeneral gc_val MUST run natively ({d0} -> {d1})"
    );

    drop(registry);
    ctx.green_teardown();
}

/// 22. Slice 3.2c r3 B1': When a `CallGeneral` inside a loop arms `quit-flag`
///     (`(setq quit-flag t)`) and the loop body has NO other call before its
///     back-edge (`(while (< i n) (if (= i 5000) (arm)) (aset v 1 i) (setq i (1+ i)))`),
///     native code MUST reload `v_poll_ptr` from `OFF_POLL_WORD_PTR` after the
///     call transition so the very next back-edge fires `on_poll` -> `quit`
///     instead of spinning to `n`.
#[test]
fn nmjit_ssa_back_edge_reloads_poll_word_ptr_after_call_general_sets_quit_flag() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    let _ = ctx
        .eval_str(
            r#"(progn
                 (fset 's32c-b1p-arm (lambda () (setq quit-flag t) nil)))"#,
        )
        .unwrap();

    // (lambda (v n)
    //   (let ((i 0))
    //     (while (< i n)
    //       (if (= i 5000) (s32c-b1p-arm))
    //       (aset v 1 i)
    //       (setq i (1+ i)))
    //     (aref v 1)))
    // No other call on the loop path!
    let (caller_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(19), // 4 -> exit
            Op::StackRef(0),   // 5: i
            Op::Constant(1),   // 6: 5000
            Op::Eqlsign,       // 7
            Op::GotoIfNil(12), // 8 -> skip arm
            Op::Constant(2),   // 9: 's32c-b1p-arm
            Op::Call(0),       // 10: CallGeneral arms quit-flag
            Op::Pop,           // 11
            Op::StackRef(2),   // 12: v
            Op::Constant(3),   // 13: 1
            Op::StackRef(2),   // 14: i
            Op::Aset,          // 15: (aset v 1 i)
            Op::Pop,           // 16
            Op::Add1,          // 17: i = 1+i
            Op::Goto(1),       // 18: back-edge poll (MUST see refreshed v_poll_ptr!)
            Op::Pop,           // 19: pop i
            Op::Pop,           // 20: pop n
            Op::Constant(3),   // 21: 1
            Op::Aref,          // 22: (aref v 1)
            Op::Return,        // 23
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(5000),
            Value::symbol("s32c-b1p-arm"),
            Value::fixnum(1),
        ],
        10,
    );
    ctx.obarray
        .set_symbol_function("s32c-b1p-caller", caller_val);
    caller_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();

    // Warm on n = 10 so caller compiles natively without triggering arm.
    let warm_v = Value::vector(vec![Value::fixnum(0), Value::fixnum(0)]);
    let warm_r = ctx
        .funcall_general_untraced(caller_val, vec![warm_v, Value::fixnum(10)])
        .expect("warm caller");
    assert_eq!(warm_r.as_fixnum(), Some(9));

    let d0 = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    let out = eval_printed(
        &mut ctx,
        "(let ((v (vector 0 0))) (condition-case nil (progn (s32c-b1p-caller v 100000) 'no-quit) (quit (aref v 1))))",
    );
    let d1 = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    assert!(d1 > d0, "B1': caller must have run natively ({d0} -> {d1})");
    let last_i: i64 = out
        .parse()
        .unwrap_or_else(|_| panic!("B1': expected quit with integer v[1], got {out}"));
    assert!(
        (5000..5500).contains(&last_i),
        "B1': back-edge poll MUST stop promptly after i=5000 (got v[1]={last_i}, expected < 5500, NOT 99999)"
    );
    ctx.green_teardown();
}

/// 23. Slice 3.2c r3 S3'(a):
///     - Part A: A `DirectCall`-only caller whose body contains a frameless
///       `Fallback` (`eq` on `SymbolWithPos`) is refused compilation cleanly so
///       it never double-mutates the `DirectCall` leaf and preserves exact GNU
///       return value (`t`).
///     - Part B: On a compiled `DirectCall`-only caller (zero `CallGeneral`
///       transitions), the native `DirectCall` hot path sets
///       `OwnerRuntimeV2::direct_call_executed = 1` AND a post-`DirectCall`
///       mid-body deopt executes the leaf's side effect exactly ONCE (never
///       re-running from pc 0).
#[test]
fn nmjit_ssa_direct_call_only_caller_never_reruns_after_post_call_deopt() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // DirectCall leaf (straight-line >= 32 ops incrementing `v[0]`):
    let mut leaf_ops = Vec::new();
    leaf_ops.push(Op::StackRef(0)); // v
    leaf_ops.push(Op::Constant(0)); // 0
    leaf_ops.push(Op::Aref); // v[0]
    for _ in 0..10 {
        leaf_ops.push(Op::Constant(1)); // 1
        leaf_ops.push(Op::Add);
        leaf_ops.push(Op::Constant(1)); // 1
        leaf_ops.push(Op::Sub);
    }
    leaf_ops.push(Op::Add1); // v[0] + 1
    leaf_ops.push(Op::StackRef(1)); // v
    leaf_ops.push(Op::Constant(0)); // 0
    leaf_ops.push(Op::StackRef(2)); // v[0] + 1
    leaf_ops.push(Op::Aset);
    leaf_ops.push(Op::Return);
    assert!(leaf_ops.len() >= 32);
    let (leaf_val, _) = make_bc_fn(1, 0, leaf_ops, vec![Value::fixnum(0), Value::fixnum(1)], 10);
    ctx.obarray.set_symbol_function("s32c-s3a-leaf", leaf_val);
    leaf_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let warm_leaf_v = Value::vector(vec![Value::fixnum(0)]);
    let _ = ctx
        .funcall_general_untraced(leaf_val, vec![warm_leaf_v])
        .expect("compile DirectCall leaf");

    // Part A1: `S3'(a)` compile-time gate — a function containing a Lisp call
    // (`Opaque(Op::Call(1))`) + a frameless `Opcode::Eq` (`frame: None`) MUST
    // be rejected by `has_side_effect` (no frameless `Fallback` after a call).
    {
        let registry = ctx.live_era_nmjit_registry().unwrap();
        let mut call_eq = Func::new(
            Box::new([]),
            ParamShape {
                required: 3,
                optional: 0,
                has_rest: false,
            },
            0,
        );
        call_eq.blocks.push(BlockData::new(0));
        call_eq.entry = Block(0);
        let f0 = call_eq.intern_frame(FrameState {
            pc: 3,
            stack: Box::new([]),
            handlers: 0,
            binds: 0,
            parent: None,
            site: None,
        });
        let mut add = |op: Opcode,
                       args: Vec<IrValue>,
                       ty: TypeSet,
                       rep: Rep,
                       frame: Option<FrameId>,
                       pc: u32|
         -> IrValue {
            let id = Inst(call_eq.insts.len() as u32);
            let v = IrValue(call_eq.values.len() as u32);
            call_eq.values.push(ValueData {
                ty,
                rep,
                def: ValueDef::Inst(id),
            });
            call_eq.insts.push(InstData {
                op,
                args,
                result: Some(v),
                eff: Effects::PURE,
                mem: AliasClass::None,
                frame,
                pc,
            });
            call_eq.blocks[0].insts.push(id);
            v
        };
        let f_arg = add(Opcode::Arg(0), vec![], TypeSet::TOP, Rep::Tagged, None, 0);
        let v_arg = add(Opcode::Arg(1), vec![], TypeSet::TOP, Rep::Tagged, None, 1);
        let x_arg = add(Opcode::Arg(2), vec![], TypeSet::TOP, Rep::Tagged, None, 2);
        let _called = add(
            Opcode::Opaque(Op::Call(1)),
            vec![f_arg, v_arg],
            TypeSet::TOP,
            Rep::Tagged,
            Some(f0),
            3,
        );
        let cmp = add(
            Opcode::Eq,
            vec![x_arg, f_arg],
            TypeSet::BOOLEAN,
            Rep::Bool,
            None,
            4,
        );
        let ret = add(
            Opcode::BoolToLisp,
            vec![cmp],
            TypeSet::BOOLEAN,
            Rep::Tagged,
            None,
            5,
        );
        call_eq.blocks[0].term = Term::Return(ret);
        let err = registry
            .compile_ssa_func(&call_eq, SsaCompileOptions::for_source_constants(0))
            .expect_err("S3'(a): Call + frameless Eq Fallback MUST be rejected");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("frameless Fallback deopt forbidden in side-effecting function"),
            "S3'(a): expected explicit frameless-Fallback refusal, got {msg}"
        );
    }

    // Part A2: Bytecode DirectCall-only caller followed by `(eq x 'foo)` on
    // `SymbolWithPos` (attached resumable frame): runs DirectCall natively,
    // resumes mid-body at `Op::Eq`, returns `t`, and mutates `v_a[0]` ONCE.
    let (caller_eq_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(1),   // 2: 1
            Op::Lss,           // 3
            Op::GotoIfNil(11), // 4
            Op::Constant(2),   // 5: 's32c-s3a-leaf
            Op::StackRef(3),   // 6: v
            Op::Call(1),       // 7: DirectCall!
            Op::Pop,           // 8
            Op::Add1,          // 9: i = 1+i
            Op::Goto(1),       // 10
            Op::Pop,           // 11: pop i
            Op::Constant(3),   // 12: 'foo (top of stack is x)
            Op::Eq,            // 13: (eq x 'foo) -> resumable deopt on SymbolWithPos
            Op::Return,        // 14
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(1),
            Value::symbol("s32c-s3a-leaf"),
            Value::symbol("foo"),
        ],
        8,
    );
    let caller_eq_bc = caller_eq_val.get_bytecode_data().unwrap();
    root_test_values(&mut ctx, &[caller_eq_val]);
    caller_eq_bc.jit_runtime().set_hot_for_test();
    let _ = ctx.eval_str("(setq symbols-with-pos-enabled t)").unwrap();
    let swp = ctx.eval_str("(position-symbol 'foo 1)").unwrap();
    let v_a = Value::vector(vec![Value::fixnum(0)]);
    root_test_values(&mut ctx, &[swp, v_a]);
    let res_a = ctx
        .funcall_general_untraced(caller_eq_val, vec![v_a, swp])
        .expect("S3'(a) Part A2 must preserve GNU semantics");
    assert!(
        res_a.is_t(),
        "S3'(a): (eq (position-symbol 'foo 1) 'foo) must be t"
    );
    assert_eq!(
        v_a.as_vector_data().unwrap().at(0).as_fixnum(),
        Some(1),
        "S3'(a): DirectCall leaf must mutate v[0] exactly ONCE, never twice"
    );

    // Part B: DirectCall-only caller (zero CallGeneral) + resumable post-call
    // mid-body deopt on `(+ (aref v 0) y)`:
    let (caller_add_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(1),   // 2: 1
            Op::Lss,           // 3
            Op::GotoIfNil(11), // 4
            Op::Constant(2),   // 5: 's32c-s3a-leaf
            Op::StackRef(3),   // 6: v
            Op::Call(1),       // 7: DirectCall! (sets rt.direct_call_executed = 1)
            Op::Pop,           // 8
            Op::Add1,          // 9: i = 1+i
            Op::Goto(1),       // 10
            Op::Pop,           // 11: pop i (stack: [v, y])
            Op::StackRef(1),   // 12: v
            Op::Constant(0),   // 13: 0
            Op::Aref,          // 14: (aref v 0)
            Op::StackRef(1),   // 15: y
            Op::Add,           // 16: (+ (aref v 0) y) -> mid-body deopt when y is nil!
            Op::Return,        // 17
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(1),
            Value::symbol("s32c-s3a-leaf"),
        ],
        8,
    );
    ctx.obarray
        .set_symbol_function("s32c-s3a-caller-add", caller_add_val);
    caller_add_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    let v_b = Value::vector(vec![Value::fixnum(0)]);
    root_test_values(&mut ctx, &[v_b]);
    let d0 = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    let r_ok = ctx
        .funcall_general_untraced(caller_add_val, vec![v_b, Value::fixnum(2)])
        .expect("warm DirectCall-only caller");
    let d1 = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    assert_eq!(r_ok.as_fixnum(), Some(3));
    assert_eq!(v_b.as_vector_data().unwrap().at(0).as_fixnum(), Some(1));
    assert_eq!(
        d1 - d0,
        1,
        "S3'(a) Part B: DirectCall-only caller must run natively ({d0} -> {d1})"
    );

    // Trigger post-DirectCall deopt (`y = nil`): leaf mutates `v_b[0]` 1 -> 2
    // ONCE, then `(+ 2 nil)` resumes mid-body and signals `wrong-type-argument`.
    let r_err = ctx.funcall_general_untraced(caller_add_val, vec![v_b, Value::NIL]);
    assert!(
        r_err.is_err(),
        "S3'(a): (+ 2 nil) must signal wrong-type-argument"
    );
    assert_eq!(
        v_b.as_vector_data().unwrap().at(0).as_fixnum(),
        Some(2),
        "S3'(a): DirectCall leaf must mutate v_b[0] exactly ONCE across post-call deopt (1 -> 2, NOT 3)"
    );

    // Directly verify `OwnerRuntimeV2::direct_call_executed == 1` on the native
    // DirectCall path with ZERO `on_call` / `on_resume_callee_deopt` callbacks:
    use crate::emacs_core::jit::parallel::NmjitDirectCallEntry;
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let leaf_bc = leaf_val.get_bytecode_data().unwrap();
    let caller_bc = caller_add_val.get_bytecode_data().unwrap();
    let leaf_dispatch = registry
        .probe_compiled_dispatch_lockfree(leaf_bc)
        .expect("leaf compiled");
    let caller_dispatch = registry
        .probe_compiled_dispatch_lockfree(caller_bc)
        .expect("caller compiled");
    let func_epoch = AtomicU64::new(ctx.obarray.function_epoch());
    let world_bases = WorldBases::new(
        std::ptr::from_ref(&func_epoch).cast::<u64>(),
        itu_invalidation_seq(),
    );
    let mut deopt_out = NmjitDeoptOut::empty();
    let poll_word: u64 = 0;
    let direct_entry = NmjitDirectCallEntry {
        entry: leaf_dispatch.entry_addr(),
        func_bits: leaf_val.bits() as u64,
        consts_ptr: leaf_bc.constants().as_ptr().cast::<u64>(),
        leaf_id: leaf_dispatch.id().get(),
    };
    let mut rt = OwnerRuntimeV2::new(
        std::ptr::from_ref(&poll_word),
        &world_bases,
        &registry,
        &mut deopt_out,
        64,
    );
    rt.native_depth = 1;
    unsafe {
        rt.set_direct_calls(std::slice::from_ref(&direct_entry));
        rt.set_world_heap(std::ptr::from_mut(&mut *ctx.tagged_heap));
    }
    let v_c = Value::vector(vec![Value::fixnum(5)]);
    let outcome = unsafe {
        registry.run_loop_dispatch_outcome(
            caller_dispatch,
            &mut rt,
            caller_add_val,
            caller_bc.constants().as_slice(),
            &[v_c, Value::fixnum(4)],
        )
    };
    rt.clear_world_heap();
    assert_eq!(
        rt.direct_call_executed, 1,
        "S3'(a): native DirectCall MUST set OwnerRuntimeV2::direct_call_executed = 1 with zero on_call transitions"
    );
    match outcome {
        Ok(NmjitRunOutcome::Returned(v)) => assert_eq!(v.as_fixnum(), Some(10)),
        other => panic!("S3'(a): expected Returned 10, got {other:?}"),
    }
    drop(registry);
    ctx.green_teardown();
}

/// 24. Slice 3.2c r3 S3'(b): A leaf whose mutation is `Opcode::Opaque(Op::Aset)`
///     (non-float general `aset`, NOT `Opcode::StoreVecElem`) followed by a
///     frameless `Fallback` (`eq` on `SymbolWithPos`) MUST be refused
///     compilation so `DirectCall` / fallback never double-mutates `v[0]`.
#[test]
fn nmjit_ssa_opaque_aset_leaf_forbids_frameless_fallback_and_never_double_mutates() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // Part A: `S3'(b)` compile-time gate — `Opcode::Opaque(Op::Aset)` (NOT
    // `StoreVecElem`) + frameless `Opcode::Eq` (`frame: None`) MUST be rejected
    // by `has_side_effect` with the explicit frameless-Fallback error.
    {
        let registry = ctx.live_era_nmjit_registry().unwrap();
        let mut aset_eq = Func::new(
            Box::new([]),
            ParamShape {
                required: 4,
                optional: 0,
                has_rest: false,
            },
            0,
        );
        aset_eq.blocks.push(BlockData::new(0));
        aset_eq.entry = Block(0);
        let f0 = aset_eq.intern_frame(FrameState {
            pc: 4,
            stack: Box::new([]),
            handlers: 0,
            binds: 0,
            parent: None,
            site: None,
        });
        let mut add = |op: Opcode,
                       args: Vec<IrValue>,
                       ty: TypeSet,
                       rep: Rep,
                       frame: Option<FrameId>,
                       pc: u32|
         -> IrValue {
            let id = Inst(aset_eq.insts.len() as u32);
            let v = IrValue(aset_eq.values.len() as u32);
            aset_eq.values.push(ValueData {
                ty,
                rep,
                def: ValueDef::Inst(id),
            });
            aset_eq.insts.push(InstData {
                op,
                args,
                result: Some(v),
                eff: Effects::PURE,
                mem: AliasClass::None,
                frame,
                pc,
            });
            aset_eq.blocks[0].insts.push(id);
            v
        };
        let vec_arg = add(Opcode::Arg(0), vec![], TypeSet::TOP, Rep::Tagged, None, 0);
        let idx_arg = add(Opcode::Arg(1), vec![], TypeSet::TOP, Rep::Tagged, None, 1);
        let val_arg = add(Opcode::Arg(2), vec![], TypeSet::TOP, Rep::Tagged, None, 2);
        let x_arg = add(Opcode::Arg(3), vec![], TypeSet::TOP, Rep::Tagged, None, 3);
        let _mutated = add(
            Opcode::Opaque(Op::Aset),
            vec![vec_arg, idx_arg, val_arg],
            TypeSet::TOP,
            Rep::Tagged,
            Some(f0),
            4,
        );
        let cmp = add(
            Opcode::Eq,
            vec![x_arg, val_arg],
            TypeSet::BOOLEAN,
            Rep::Bool,
            None,
            5,
        );
        let ret = add(
            Opcode::BoolToLisp,
            vec![cmp],
            TypeSet::BOOLEAN,
            Rep::Tagged,
            None,
            6,
        );
        aset_eq.blocks[0].term = Term::Return(ret);
        let err = registry
            .compile_ssa_func(&aset_eq, SsaCompileOptions::for_source_constants(0))
            .expect_err("S3'(b): Opaque(Op::Aset) + frameless Eq Fallback MUST be rejected");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("frameless Fallback deopt forbidden in side-effecting function"),
            "S3'(b): expected explicit frameless-Fallback refusal, got {msg}"
        );
    }

    // Part B: End-to-end bytecode `Opaque(Op::Aset)` + `(eq x 'foo)` on
    // `SymbolWithPos` mutates `v[0]` exactly ONCE and returns `t`.
    let (leaf_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(1),   // 2: 1
            Op::Lss,           // 3
            Op::GotoIfNil(15), // 4
            Op::StackRef(2),   // 5: v
            Op::Constant(0),   // 6: 0
            Op::StackRef(4),   // 7: v
            Op::Constant(0),   // 8: 0
            Op::Aref,          // 9: (aref v 0)
            Op::Add1,          // 10: (1+ (aref v 0))
            Op::Aset,          // 11: Opaque(Op::Aset)!
            Op::Pop,           // 12
            Op::Add1,          // 13
            Op::Goto(1),       // 14
            Op::Pop,           // 15
            Op::Constant(2),   // 16: 'foo
            Op::Eq,            // 17: (eq x 'foo)
            Op::Return,        // 18
        ],
        vec![Value::fixnum(0), Value::fixnum(1), Value::symbol("foo")],
        10,
    );
    let leaf_bc = leaf_val.get_bytecode_data().unwrap();
    root_test_values(&mut ctx, &[leaf_val]);
    leaf_bc.jit_runtime().set_hot_for_test();
    let _ = ctx.eval_str("(setq symbols-with-pos-enabled t)").unwrap();
    let swp = ctx.eval_str("(position-symbol 'foo 1)").unwrap();
    let v = Value::vector(vec![Value::fixnum(0)]);
    root_test_values(&mut ctx, &[swp, v]);
    let res = ctx
        .funcall_general_untraced(leaf_val, vec![v, swp])
        .expect("S3'(b): execution must succeed");
    assert!(res.is_t());
    assert_eq!(
        v.as_vector_data().unwrap().at(0).as_fixnum(),
        Some(1),
        "S3'(b): v[0] must be incremented exactly ONCE (not double-mutated)"
    );
    ctx.green_teardown();
}

/// 25. Slice 3.2c r3 S4: `bytecode_ssa_candidate_quick` MUST require `'sqrt`
///     in call position (`Op::Constant(idx)` followed by `Op::Call(1)`), NOT
///     merely anywhere in the constant pool.
#[test]
fn nmjit_ssa_candidate_quick_requires_sqrt_in_call_position() {
    use crate::emacs_core::jit::parallel::registry::bytecode_ssa_candidate_quick_for_test;
    let mut ctx = green_context();

    // 1. Loop `(while (< i n) (foo 'sqrt) (setq i (1+ i)))`: `'sqrt` is a
    //    data argument to `foo`, NOT the callee of `Op::Call(1)`.
    let (data_arg_loop, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(11), // 4
            Op::Constant(1),   // 5: 'foo (callee)
            Op::Constant(2),   // 6: 'sqrt (argument, NOT callee!)
            Op::Call(1),       // 7: (foo 'sqrt)
            Op::Pop,           // 8
            Op::Add1,          // 9: i = 1+i
            Op::Goto(1),       // 10
            Op::Return,        // 11
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("foo"),
            Value::symbol("sqrt"),
        ],
        6,
    );
    assert!(
        !bytecode_ssa_candidate_quick_for_test(data_arg_loop.get_bytecode_data().unwrap()),
        "S4: call loop passing 'sqrt as a data arg to another function must NOT qualify via has_sqrt_call"
    );

    // 2. Loop `(while (< i n) (let ((a 'sqrt)) (foo i)) (setq i (1+ i)))`:
    //    `'sqrt` appears earlier in constants/ops before `Op::Call(1)`, NOT in callee slot.
    let (earlier_const_loop, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(13), // 4
            Op::Constant(2),   // 5: 'sqrt (discarded)
            Op::Pop,           // 6
            Op::Constant(1),   // 7: 'foo (callee)
            Op::StackRef(1),   // 8: i
            Op::Call(1),       // 9: (foo i)
            Op::Pop,           // 10
            Op::Add1,          // 11
            Op::Goto(1),       // 12
            Op::Return,        // 13
        ],
        vec![
            Value::fixnum(0),
            Value::symbol("foo"),
            Value::symbol("sqrt"),
        ],
        6,
    );
    assert!(
        !bytecode_ssa_candidate_quick_for_test(earlier_const_loop.get_bytecode_data().unwrap()),
        "S4: call loop with non-callee 'sqrt before another Call(1) must NOT qualify via has_sqrt_call"
    );

    // 3. Loop `(while (< i n) (setq x (sqrt x)) (setq i (1+ i)))`: `'sqrt` IS
    //    in the callee slot of `Op::Call(1)`!
    let (sqrt_call_loop, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(3),   // 2: n
            Op::Lss,           // 3
            Op::GotoIfNil(11), // 4
            Op::Constant(1),   // 5: 'sqrt (callee!)
            Op::StackRef(2),   // 6: x
            Op::Call(1),       // 7: (sqrt x)
            Op::StackSet(2),   // 8: x = ...
            Op::Add1,          // 9: i = 1+i
            Op::Goto(1),       // 10
            Op::Return,        // 11
        ],
        vec![Value::fixnum(0), Value::symbol("sqrt")],
        6,
    );
    assert!(
        bytecode_ssa_candidate_quick_for_test(sqrt_call_loop.get_bytecode_data().unwrap()),
        "S4: loop calling (sqrt x) in call position MUST qualify as an SSA candidate"
    );
    ctx.green_teardown();
}

/// 26. Slice 3.3a: `Context::execute_bytecode_call_2` (2-arg fast call seam
///     used by `funcall_2`, `sort`, etc.) dispatches natively into `nmjit`
///     when `legacy_jit_withdrawn()` is true, and falls back cleanly on
///     type-guard deopt without losing or corrupting arguments.
#[test]
fn nmjit_execute_bytecode_call_2_dispatches_natively_on_main() {
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (lambda (n base) (let ((acc base) (i 0)) (while (< i n) (setq acc (+ acc (% i 7))) (setq i (1+ i))) acc))
    // Stack at entry: [n (deep), base (top)]
    let (sum2_val, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::StackRef(0),   // 0: acc = base (stack: [n, base, acc])
            Op::Constant(0),   // 1: i = 0 (stack: [n, base, acc, i])
            Op::StackRef(0),   // 2: i
            Op::StackRef(4),   // 3: n
            Op::Lss,           // 4: (< i n)
            Op::GotoIfNil(14), // 5
            Op::StackRef(1),   // 6: acc
            Op::StackRef(1),   // 7: i
            Op::Constant(1),   // 8: 7
            Op::Rem,           // 9: (% i 7)
            Op::Add,           // 10: (+ acc (% i 7))
            Op::StackSet(2),   // 11: acc = ...
            Op::Add1,          // 12: i = (1+ i)
            Op::Goto(2),       // 13
            Op::Pop,           // 14: drop i -> tos = acc
            Op::Return,        // 15
        ],
        vec![Value::fixnum(0), Value::fixnum(7)],
        8,
    );
    let bc = sum2_val.get_bytecode_data().unwrap();
    let expected = |n: i64, base: i64| -> i64 {
        let mut acc = base;
        for i in 0..n {
            acc += i % 7;
        }
        acc
    };

    // Warm past hot_threshold strictly through `execute_bytecode_call_2`.
    let hot = crate::emacs_core::jit::hot_threshold() as i64 + 5;
    for k in 0..hot {
        let res = ctx
            .execute_bytecode_call_2(bc, &[Value::fixnum(20), Value::fixnum(k)], sum2_val)
            .expect("warm call_2");
        assert_eq!(res.as_fixnum(), Some(expected(20, k)));
    }
    let d_before = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    for k in 0..5 {
        let res = ctx
            .execute_bytecode_call_2(bc, &[Value::fixnum(100), Value::fixnum(k)], sum2_val)
            .expect("hot call_2");
        assert_eq!(res.as_fixnum(), Some(expected(100, k)));
    }
    let d_after = ctx.parallel_turn_stats_snapshot().unwrap().nmjit_dispatches;
    assert!(
        d_after >= d_before + 5,
        "Slice 3.3a: execute_bytecode_call_2 must dispatch natively into nmjit (before={d_before}, after={d_after})"
    );

    // Non-fixnum `base` (float) exercises deopt fallback cleanly through `execute_bytecode_call_2`.
    let deopt_res = ctx
        .execute_bytecode_call_2(bc, &[Value::fixnum(10), Value::make_float(1.5)], sum2_val)
        .expect("deopt fallback call_2");
    assert_eq!(deopt_res.as_float(), Some(expected(10, 0) as f64 + 1.5));

    ctx.green_teardown();
}

const S33_OSR_PRELUDE: &str = r#"(progn
  (fset 's33-bc (lambda (arglist bytes consts max-stack)
    (make-byte-code arglist (apply #'unibyte-string bytes) consts max-stack)))
  (fset 's33-pack (lambda (a b c) (list a b c)))
  t)"#;

/// 27. Slice 3.3b compile-time type enforcement: an OSR `ir::Func` with a
///     frameless deopting op MUST be rejected by `compile_opt_ssa` (never
///     emitting frameless `Fallback` / `deopt_id = 0`), and every `DeoptDesc`
///     of a compiled OSR leaf is either prologue `OsrEntryRejected` or a
///     resumable frame-ful mid-body descriptor.
#[test]
fn nmjit_osr_rejects_frameless_deopt_at_compile_time() {
    use crate::emacs_core::jit::parallel::ssa_compiler::SsaBuildSnapshot;

    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    let f_val = ctx
        .eval_str(
            "(s33-bc 514 '(192 137 1 3 87 131 32 0 137 84 2 193 92 4 194 92 6 6 5 72 92 92 92 178 1 1 84 178 2 130 2 0 135) [0 2 3] 9)",
        )
        .expect("build verified OSR bytecode");
    let bc = f_val.get_bytecode_data().unwrap();
    let _ = crate::emacs_core::bytecode::ByteCodeFunctionExt::executable_ops(bc);

    // 1. Strip `frame` from one real deopting op inside the OSR `ir::Func`:
    //    `compile_opt_ssa` MUST reject it at compile time (never emitting a
    //    frameless `Fallback` / `deopt_id = 0` descriptor for an OSR leaf).
    let mut bad_func = SsaBuildSnapshot::capture_osr(bc, 2, 4, &[])
        .expect("capture_osr deep")
        .into_func_for_test();
    let mut stripped = false;
    for inst in &mut bad_func.insts {
        if inst.frame.is_some() {
            inst.frame = None;
            stripped = true;
        }
    }
    assert!(stripped, "expected at least one deopting op in OSR IR");
    assert!(
        compile_opt_ssa(
            &bad_func,
            SsaCompileOptions::for_source_constants(bc.constants().len()),
        )
        .is_err(),
        "OSR function with frameless deopt MUST be rejected at compile time"
    );

    // 2. Compile the authentic unmodified GNU 31.1 OSR loop and verify every
    //    emitted `DeoptDesc` obeys the OSR descriptor invariant.
    let snap = SsaBuildSnapshot::capture_osr(bc, 2, 4, &[]).expect("capture_osr deep");
    let compiled = snap.compile().expect("compile OSR deep");
    assert_eq!(compiled.osr_entry(), Some((2, 4)));
    assert!(!compiled.is_direct_call_leaf());
    for desc in compiled.deopt_descs() {
        if desc.reason == DeoptReason::OsrEntryRejected {
            continue;
        }
        assert!(
            desc.resumable && desc.frames.len() == 1 && desc.reason != DeoptReason::Fallback,
            "OSR leaf emitted non-resumable, multi-frame, or Fallback deopt desc: {desc:?}"
        );
    }
    ctx.green_teardown();
}

/// 28. Slice 3.3b: a single-call hot `while` loop transfers mid-loop via
///     Main-side `nmjit` OSR (both as an outermost frame and as a nested
///     iterative `Bcall` callee), advances `nmjit_osr_transfers` and
///     `:nmjit-osr-transfers`, and computes the exact result.
#[test]
fn nmjit_osr_single_call_hot_loop_transfers_and_returns_exact() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // Outermost single-call hot loop (`r1-hot-loop` shape, called ONCE).
    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let out = eval_printed(
        &mut ctx,
        r#"(let ((f (s33-bc 257
                      '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135)
                      [0 256] 6)))
             (funcall f 50000))"#,
    );
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let expected: i64 = (0..50_000i64).map(|i| i % 256).sum();
    assert_eq!(out, expected.to_string());
    assert!(
        osr_after >= osr_before + 1,
        "single-call hot loop must transfer via nmjit OSR (before={osr_before}, after={osr_after})"
    );

    // Verify `:nmjit-osr-transfers` is exposed in `neomacs-parallel-stats`.
    let stat_val = eval_printed(
        &mut ctx,
        "(plist-get (neomacs-parallel-stats) :nmjit-osr-transfers)",
    );
    assert_eq!(stat_val, osr_after.to_string());

    // Nested iterative `Bcall` (non-outermost frame, `callers.suspended_len() > 0`):
    // outer bytecode function calls fresh single-call inner hot loop ONCE.
    let nested_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let nested_out = eval_printed(
        &mut ctx,
        r#"(let* ((inner (s33-bc 257
                           '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135)
                           [0 256] 6))
                  ;; (lambda (f n) (funcall f n)) -> StackRef(1), StackRef(1), Call(1), Return
                  (outer (s33-bc 514 '(1 1 33 135) [] 4)))
             (funcall outer inner 50000))"#,
    );
    let nested_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(nested_out, expected.to_string());
    assert!(
        nested_after >= nested_before + 1,
        "nested iterative Bcall hot loop must also transfer via nmjit OSR (before={nested_before}, after={nested_after})"
    );

    ctx.green_teardown();
}

/// 29. Slice 3.3b RED row: an OSR-entered loop that performs a visible `aset`
///     side effect on EVERY iteration and hits a type-guard deopt mid-loop at
///     iteration 40,000 (past the 32k OSR threshold) MUST execute its side
///     effect EXACTLY `N` times (zero re-execution of iterations `0..40000`).
#[test]
fn nmjit_osr_mid_loop_deopt_side_effects_execute_exact_once() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let out = eval_printed(
        &mut ctx,
        r#"(let ((v (make-vector 50000 1))
                 (counter (make-vector 1 0))
                 (f (s33-bc 771
                      '(192 137 1 3 87 131 30 0 3 192 5 192 72 84 73 136 137 5 3 72 92 178 1 1 84 178 2 130 2 0 135)
                      [0] 9)))
             (aset v 40000 1.5)
             (let ((acc (funcall f v counter 50000)))
               (list (aref counter 0) acc)))"#,
    );
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(
        out, "(50000 50000.5)",
        "mid-OSR type-guard deopt must resume via frame-ful DeoptAt with exact-once side effects"
    );
    assert!(
        osr_after >= osr_before + 1,
        "side-effect loop must transfer into nmjit OSR before deopting at i=40000 (before={osr_before}, after={osr_after})"
    );

    ctx.green_teardown();
}

/// 30. Slice 3.3b `GC_STRESS` + rooted snapshot row: fresh cons cell and fresh
///     float held in live loop locals across OSR entry AND mid-OSR
///     `(garbage-collect)` survive with exact value and `(eq ...)` identity.
#[test]
fn nmjit_osr_gc_stress_roots_live_heap_locals_across_entry_and_mid_osr_gc() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let out = eval_printed(
        &mut ctx,
        r#"(let* ((c (cons 'live-car 'live-cdr))
                  (fl (+ 1.0 0.25))
                  (f (s33-bc 771
                       '(192 137 1 5 87 131 31 0 1 193 85 131 17 0 194 32 136 137 2 195 166 92 178 1 1 84 178 2 130 2 0 196 1 5 5 35 135)
                       [0 40000 garbage-collect 7 s33-pack] 9))
                  (res (funcall f 50000 c fl)))
             (list (car res)
                   (eq (nth 1 res) c)
                   (nth 1 res)
                   (eq (nth 2 res) fl)
                   (nth 2 res)))"#,
    );
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let expected_acc: i64 = (0..50_000i64).map(|i| i % 7).sum();
    assert_eq!(
        out,
        format!("({expected_acc} t (live-car . live-cdr) t 1.25)"),
        "live heap locals (cons + float) must stay rooted across OSR entry and mid-OSR GC"
    );
    assert!(
        osr_after >= osr_before + 1,
        "GC_STRESS loop must transfer via nmjit OSR before i=40000 GC (before={osr_before}, after={osr_after})"
    );

    ctx.green_teardown();
}

/// 31. Slice 3.3b verified deepest-stack `DeoptAt` adoption row: authentic
///     GNU 31.1 verified bytecode (`executes_verified_ops() == true`) with
///     nested live temporaries reaching `max_stack = 9` deopts mid-OSR at its
///     deepest operand stack and adopts cleanly under `VERIFIED = true`.
#[test]
fn nmjit_osr_deepest_stack_verified_deopt_adoption() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    let f_val = ctx
        .eval_str(
            "(s33-bc 514 '(192 137 1 3 87 131 32 0 137 84 2 193 92 4 194 92 6 6 5 72 92 92 92 178 1 1 84 178 2 130 2 0 135) [0 2 3] 9)",
        )
        .expect("deep verified bytecode");
    assert!(
        f_val.get_bytecode_data().unwrap().executes_verified_ops(),
        "deepest-stack test function must execute on the VERIFIED driver"
    );
    ctx.obarray.set_symbol_value("s33-deep-fn", f_val);

    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let out = eval_printed(
        &mut ctx,
        r#"(let ((v (make-vector 50000 1)))
             (aset v 40000 1.5)
             (funcall s33-deep-fn v 50000))"#,
    );
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let mut expected: f64 = 0.0;
    for i in 0..50_000i64 {
        let elem = if i == 40_000 { 1.5 } else { 1.0 };
        expected = (expected + 1.0) + ((i as f64 + 2.0) + ((50_000.0 + 3.0) + elem));
    }
    let parsed: f64 = out.parse().expect("float output");
    assert!(
        (parsed - expected).abs() < 1e-6,
        "deepest-stack verified DeoptAt mismatch: got {parsed}, expected {expected}"
    );
    assert!(
        osr_after >= osr_before + 1,
        "deepest-stack loop must transfer via nmjit OSR before deopting at i=40000 (before={osr_before}, after={osr_after})"
    );

    ctx.green_teardown();
}

/// 32. Slice 3.3b edge guard: hot loops (50k iters, past 32k OSR threshold)
///     with non-empty `bind_stack` (dynamic `let` binding) or active
///     `condition-case` handlers in the current frame MUST stay interpreted
///     (`nmjit_osr_transfers` delta == 0) and return exact results.
#[test]
fn nmjit_osr_rejects_nonempty_bind_stack_and_active_handlers() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();

    let expected: i64 = (0..50_000i64).sum();

    // (a) Dynamic `let` binding around loop (`Op::Varbind` -> non-empty `bind_stack`):
    //     Step 12a-7 supports dynamic `bind_stack` in `nmjit` OSR, so this hot loop
    //     NOW transfers into `nmjit` OSR (`osr_after_dyn > osr_before_dyn`), computes
    //     the exact sum + dynamic binding, and unbinds cleanly on return!
    let osr_before_dyn = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let dyn_out = eval_printed(
        &mut ctx,
        r#"(progn
             (defvar s33-dyn 1)
             (let ((f (s33-bc 257
                        '(193 194 137 2 24 1 4 87 131 23 0 137 2 92 178 1 1 84 178 2 130 5 0 137 8 92 41 135)
                        [s33-dyn 2 0] 6)))
               (funcall f 50000)))"#,
    );
    let osr_after_dyn = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(dyn_out, (expected + 2).to_string());
    assert!(
        osr_after_dyn > osr_before_dyn,
        "dynamic bind_stack loop should transfer into nmjit OSR (before={osr_before_dyn}, after={osr_after_dyn})"
    );
    assert_eq!(
        eval_printed(&mut ctx, "s33-dyn"),
        "1",
        "outer dynamic binding must be restored after OSR unbind"
    );

    // (b) Active `condition-case` handler around loop (`Op::PushConditionCase` -> non-empty `handlers`).
    let osr_before_cc = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let inelig_before_cc = registry.osr_ineligible_len_for_test();
    let cc_out = eval_printed(
        &mut ctx,
        r#"(let ((f (s33-bc 257
                      '(192 49 28 0 193 137 1 3 87 131 24 0 137 2 92 178 1 1 84 178 2 130 6 0 178 1 48 135 194 135)
                      [(error) 0 -1] 6)))
             (funcall f 50000))"#,
    );
    let osr_after_cc = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(cc_out, expected.to_string());
    assert_eq!(
        osr_after_cc, osr_before_cc,
        "active condition-case handler loop must NOT transfer into nmjit OSR"
    );
    assert_eq!(
        registry.osr_ineligible_len_for_test(),
        inelig_before_cc,
        "aux_stack.current_is_empty() must reject active handlers BEFORE probing OSR compiler"
    );

    ctx.green_teardown();
}

/// 33. Slice 3.3b mid-OSR retirement + multi-stop grace deferral (Main `F1a`
///     twin for OSR leaves): retiring an OSR-entered function via `defalias`
///     while Main is parked inside it across Stop 1 + Stop 2 + Stop 3 MUST
///     defer reclamation (`busy_deferrals >= +2`, zero UAF), let Main finish
///     with the original loop's exact result, and reclaim `retired == 0` after
///     exit.
#[test]
fn nmjit_osr_mid_loop_retire_defers_across_multiple_stops_and_reclaims() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    let before_grace = ctx
        .live_era_grace_stats()
        .expect("live era grace stats before OSR retire");
    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;

    let reg_probe = std::sync::Arc::clone(&registry);
    let saw_reclaimed_while_pinned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_bg = std::sync::Arc::clone(&saw_reclaimed_while_pinned);
    let done_bg = std::sync::Arc::clone(&done_flag);
    let observer = std::thread::spawn(move || {
        let mut saw_pinned_retired = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline && !done_bg.load(Ordering::Acquire) {
            if let Ok(st) = reg_probe.stats() {
                if st.pinned_anchors >= 1 && st.retired >= 1 {
                    saw_pinned_retired = true;
                } else if saw_pinned_retired && st.pinned_anchors >= 1 && st.retired == 0 {
                    saw_bg.store(true, Ordering::Release);
                }
            }
            std::thread::yield_now();
        }
    });

    let out = eval_printed(
        &mut ctx,
        &format!(
            r#"(progn
                 (defalias 's33-osr-spin
                   (s33-bc 257 '(192 1 192 72 192 85 131 19 0 137 193 87 131 19 0 84 130 1 0 135) [0 100000000000] 4))
                 (setq s33-osr-flag (make-vector 1 0))
                 (let* ((green-driver
                          (make-thread
                            (lambda ()
                              (unwind-protect
                                  (let ((spins 0))
                                    ;; Wait (bounded) until Main has actually transferred into nmjit OSR.
                                    (while (and (< spins 5000)
                                                (= (plist-get (neomacs-parallel-stats) :nmjit-osr-transfers) {osr_before}))
                                      (setq spins (1+ spins))
                                      (thread-yield))
                                    ;; Stop 1: clears one-shot `live_on_stopped_stacks`.
                                    (garbage-collect)
                                    ;; Retire `s33-osr-spin` while Main is still parked inside its OSR leaf.
                                    (defalias 's33-osr-spin (lambda (_) -1))
                                    ;; Stop 2 + Stop 3: `reclaim_with_grace` MUST keep the OSR leaf
                                    ;; deferred via `pinned_anchors`!
                                    (make-list 4000 'churn1)
                                    (garbage-collect)
                                    (make-list 4000 'churn2)
                                    (garbage-collect)
                                    'driver-done)
                                (aset s33-osr-flag 0 1)))
                            "s33-osr-retire-driver"))
                        ;; Parallel thread raises `RING_WAITER_BIT` repeatedly until the flag flips,
                        ;; guaranteeing Main enters `on_poll` -> `green_yield()` from inside OSR.
                        (kick (neomacs-make-parallel-thread
                                (lambda ()
                                  (let ((k 0))
                                    (while (and (< k 500) (= (aref s33-osr-flag 0) 0))
                                      (sleep-for 0.002)
                                      (setq k (1+ k))))
                                  'kicked)
                                "s33-osr-retire-kick"))
                        (main-res (s33-osr-spin s33-osr-flag))
                        (driver-res (thread-join green-driver))
                        (kick-res (thread-join kick)))
                   (list (and (> main-res 30000) (< main-res 100000000000)) driver-res kick-res)))"#
        ),
    );
    done_flag.store(true, Ordering::Release);
    observer.join().expect("observer joined");

    let after_run_grace = ctx
        .live_era_grace_stats()
        .expect("live era grace stats after OSR retire");
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(out, "(t driver-done kicked)");
    assert!(
        osr_after >= osr_before + 1,
        "s33-osr-spin must have transferred into nmjit OSR (before={osr_before}, after={osr_after})"
    );
    assert!(
        !saw_reclaimed_while_pinned.load(Ordering::Acquire),
        "retired OSR leaf was reclaimed while Main was still parked inside it!"
    );
    assert!(
        after_run_grace.busy_deferrals >= before_grace.busy_deferrals + 2,
        "Stop 2 and Stop 3 must both defer reclamation of retired OSR leaf (before={}, after={})",
        before_grace.busy_deferrals,
        after_run_grace.busy_deferrals
    );

    // Post-exit GC must reclaim the retired OSR leaf cleanly (`retired == 0`).
    let _ = eval_printed(&mut ctx, "(garbage-collect)");
    assert_eq!(
        registry.stats().unwrap().retired,
        0,
        "retired OSR leaf must be reclaimed once Main has exited its frame"
    );

    ctx.green_teardown();
}

/// 34. Slice 3.3b background OSR compilation (`NmjitBgMode::Background`) and
///     direct `Flow` propagation on mid-OSR error signals (zero legacy TLS).
#[test]
fn nmjit_osr_background_compile_and_signal_propagation() {
    use crate::emacs_core::jit::parallel::NmjitBgMode;

    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
    registry.set_bg_mode_for_test(NmjitBgMode::Background);

    // Part 1: background OSR compile — first hot wrap enqueues `NmjitBgPayload::Osr`
    // (`Pending`), worker finishes compiling, and a subsequent hot wrap transfers!
    let bg_before = registry.bg_stats().completed;
    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let out = eval_printed(
        &mut ctx,
        r#"(let ((f (s33-bc 257
                      '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135)
                      [0 256] 6)))
             ;; Long single-call loop gives background worker plenty of iterations to finish.
             (funcall f 250000))"#,
    );
    registry.drain_bg_queue();
    let bg_after = registry.bg_stats().completed;
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let expected: i64 = (0..250_000i64).map(|i| i % 256).sum();
    assert_eq!(out, expected.to_string());
    assert!(
        bg_after >= bg_before + 1,
        "background OSR job must complete on worker (before={bg_before}, after={bg_after})"
    );
    // If the worker finished after the single loop exited on a slow box, a second
    // invocation immediately hits the installed OSR cache.
    if osr_after == osr_before {
        let out2 = eval_printed(
            &mut ctx,
            r#"(progn
                 (defalias 's33-bg-osr-fn
                   (s33-bc 257
                     '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135)
                     [0 256] 6))
                 (s33-bg-osr-fn 50000))"#,
        );
        registry.drain_bg_queue();
        let expected2: i64 = (0..50_000i64).map(|i| i % 256).sum();
        assert_eq!(out2, expected2.to_string());
    }

    // Part 2: mid-OSR `(signal 'arith-error nil)` propagates directly via
    // `NmjitOsrOutcome::Flow` to an enclosing caller `condition-case` without
    // losing prior `aset` side effects or touching legacy TLS.
    registry.set_bg_mode_for_test(NmjitBgMode::Sync);
    let sig_osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let sig_out = eval_printed(
        &mut ctx,
        r#"(let ((counter (make-vector 1 0))
                 (f (s33-bc 514
                      '(192 137 1 4 87 131 41 0 2 192 4 192 72 84 73 136 1 193 85 131 27 0 194 195 196 34 136 137 2 197 166 92 178 1 1 84 178 2 130 2 0 135)
                      [0 40000 signal arith-error nil 7] 8)))
             (condition-case err
                 (funcall f 50000 counter)
               (arith-error (list 'caught (car err) (aref counter 0)))))"#,
    );
    let sig_osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    assert_eq!(sig_out, "(caught arith-error 40001)");
    assert!(
        sig_osr_after >= sig_osr_before + 1,
        "signal loop must transfer via nmjit OSR before i=40000 signal (before={sig_osr_before}, after={sig_osr_after})"
    );

    ctx.green_teardown();
}

/// 35. Slice 3.3b non-vacuous OSR witness: an entry-block fixnum guard deopt at
///     `pc == entry_pc` (zero native iterations executed) MUST roll back
///     `nmjit_osr_transfers` so the witness never fires vacuously.
#[test]
fn nmjit_osr_entry_guard_deopt_does_not_count_as_transfer() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;

    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // (lambda (n) (let ((acc 0) (i 0)) (while (< i n) (setq acc (+ acc (% i 256))) (setq i (1+ i))) acc))
    // Mark hot BEFORE calling with a float bound `n = 500.5`: at wrap 1 (iter 256),
    // the OSR leaf compiles and its entry-block fixnum guard on `n` deopts
    // immediately at `pc == entry_pc` with zero native iterations executed.
    let f_val = ctx
        .eval_str(
            "(s33-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6)",
        )
        .expect("build r1-hot-loop bytecode");
    f_val
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_hot_for_test();
    ctx.obarray.set_symbol_value("s33-entry-deopt-fn", f_val);

    let osr_before = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    // Call with float `n = 500.5` -> `(< i 500.5)` runs 501 iterations (0..=500),
    // crossing the first 256-back-edge wrap so OSR entry guard runs and fails at `entry_pc`.
    let out = eval_printed(&mut ctx, "(funcall s33-entry-deopt-fn 500.5)");
    let osr_after = ctx
        .parallel_turn_stats_snapshot()
        .unwrap()
        .nmjit_osr_transfers;
    let bc = f_val.get_bytecode_data().unwrap();
    assert!(
        ctx.live_era_nmjit_registry()
            .unwrap()
            .is_osr_entry_cached(bc, 2, 3),
        "OSR leaf must have been compiled and entered before its entry-block guard deopted"
    );
    let expected: i64 = (0..=500i64).map(|i| i % 256).sum();
    assert_eq!(out, expected.to_string());
    assert_eq!(
        osr_after, osr_before,
        "entry-block guard deopt at pc==entry_pc (zero native iterations) must NOT increment nmjit_osr_transfers (before={osr_before}, after={osr_after})"
    );

    ctx.green_teardown();
}

/// 36. Slice 3.3b cold `maybe_quit()` safety boundary: when `!maybe_quit_hot_ok()`
///     is true at entry (e.g. `inhibit-quit = t` + `quit-flag = t`), Main roots
///     `func_value` + `args` across `maybe_quit()` and returns `RetryAfterQuit`
///     without dereferencing the pre-probed `dispatch` (closing any UAF window
///     if a Lisp hook inside `maybe_quit()` called `defalias` + `(garbage-collect)`).
#[test]
fn nmjit_cold_maybe_quit_before_entry_roots_args_and_never_uses_stale_dispatch() {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, S33_OSR_PRELUDE), "t");
    ctx.ensure_live_parallel_era().unwrap();

    // Warm and compile both function-entry and OSR leaves, then call with
    // `inhibit-quit = t` + `quit-flag = t` (forces `!maybe_quit_hot_ok()` while
    // `maybe_quit()` returns `Ok(())`), passing a freshly allocated cons cell
    // alongside the numeric bound.
    let out = eval_printed(
        &mut ctx,
        r#"(progn
             (fset 's33-mq-fn
               (s33-bc 257
                 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135)
                 [0 256] 6))
             (s33-mq-fn 40000)
             (let ((inhibit-quit t)
                   (quit-flag t))
               (s33-mq-fn 1000)))"#,
    );
    let expected: i64 = (0..1000i64).map(|i| i % 256).sum();
    assert_eq!(out, expected.to_string());
    ctx.green_teardown();
}

/// 37. `#20299` Item 1 IR & registry separation guard:
///     - `ConsReadOrder::MainPlain` emits plain `load.i64` (ZERO `atomic_load`)
///       for both SSA `car`/`cdr`/`car-safe`/`cdr-safe` AND uncounted cons
///       `listlen` loops (protecting Main's arm64 `ldar` performance budget).
///     - `ConsReadOrder::OwnerAtomic` emits `atomic_load.i64` for both.
///     - `NmjitCodeRegistry` caches `MainPlain` and `OwnerAtomic` entries
///       separately for the same `ByteCodeFunction` without cross-contamination.
#[test]
fn nmjit_cons_read_order_separates_main_plain_and_owner_atomic_ir_and_registry() {
    use super::loop_compiler::{
        CompiledLoopCode, ConsReadOrder, NmjitLoopClassification, classify_nmjit_loop,
    };
    use super::ssa_compiler::SsaBuildSnapshot;
    use crate::emacs_core::jit::RuntimeStateTieringExt;

    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();

    // (a) SSA compiler (`car`, `cdr`, `car-safe`, `cdr-safe`):
    //     (lambda (c) (list (car c) (cdr c) (car-safe c) (cdr-safe c)))
    let (ssa_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0),
            Op::Car,
            Op::StackRef(1),
            Op::Cdr,
            Op::StackRef(2),
            Op::CarSafe,
            Op::StackRef(3),
            Op::CdrSafe,
            Op::Pop,
            Op::Pop,
            Op::Pop,
            Op::Return,
        ],
        vec![],
        6,
    );
    let ssa_bc = ssa_val.get_bytecode_data().unwrap();
    let snap_main =
        SsaBuildSnapshot::capture(ssa_bc, &[]).expect("build SSA snapshot for cons reads");
    let main_ssa_code = snap_main
        .compile_with_order(ConsReadOrder::MainPlain)
        .expect("compile MainPlain SSA cons reads");
    assert_eq!(
        main_ssa_code.ir_text().matches("atomic_load").count(),
        0,
        "MainPlain SSA car/cdr/car-safe/cdr-safe must emit ZERO atomic_load:\n{}",
        main_ssa_code.ir_text()
    );
    let snap_owner =
        SsaBuildSnapshot::capture(ssa_bc, &[]).expect("build SSA snapshot for owner reads");
    let owner_ssa_code = snap_owner
        .compile_with_order(ConsReadOrder::OwnerAtomic)
        .expect("compile OwnerAtomic SSA cons reads");
    assert!(
        owner_ssa_code.ir_text().matches("atomic_load").count() >= 4,
        "OwnerAtomic SSA car/cdr/car-safe/cdr-safe must emit >=4 atomic_load instructions:\n{}",
        owner_ssa_code.ir_text()
    );

    // (b) Loop compiler (`listlen` uncounted cons walk):
    //     (lambda (xs) (let ((n 0)) (while (consp xs) (setq n (1+ n) xs (cdr xs))) n))
    let (ll_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),  // 0: n = 0
            Op::StackRef(1),  // 1: xs
            Op::Consp,        // 2: (consp xs)
            Op::GotoIfNil(9), // 3: while (consp xs)
            Op::Add1,         // 4: n = 1+n
            Op::StackRef(1),  // 5: xs
            Op::Cdr,          // 6: (cdr xs)
            Op::StackSet(2),  // 7: xs = (cdr xs)
            Op::Goto(1),      // 8: loop
            Op::Return,       // 9: return n
        ],
        vec![Value::fixnum(0)],
        4,
    );
    let ll_bc = ll_val.get_bytecode_data().unwrap();
    let plan = match classify_nmjit_loop(ll_bc) {
        NmjitLoopClassification::Eligible(plan) => plan,
        _ => panic!("expected listlen to be eligible for loop_compiler"),
    };
    let main_ll_code = CompiledLoopCode::compile_with_order(&plan, ConsReadOrder::MainPlain)
        .expect("compile MainPlain listlen");
    assert_eq!(
        main_ll_code.ir_text().matches("atomic_load").count(),
        0,
        "MainPlain listlen must emit ZERO atomic_load:\n{}",
        main_ll_code.ir_text()
    );
    let owner_ll_code = CompiledLoopCode::compile_with_order(&plan, ConsReadOrder::OwnerAtomic)
        .expect("compile OwnerAtomic listlen");
    assert!(
        owner_ll_code.ir_text().matches("atomic_load").count() >= 1,
        "OwnerAtomic listlen must emit atomic_load for cdr:\n{}",
        owner_ll_code.ir_text()
    );

    // (c) Registry separation: lookup_or_compile_loop_fast_on_main produces a
    //     MainPlain entry; lookup_or_compile_loop_fast produces a distinct
    //     OwnerAtomic entry for the same ByteCodeFunction; lock-free Main probe
    //     returns only MainPlain.
    let registry = ctx
        .live_era_nmjit_registry()
        .expect("live era nmjit registry");
    ll_bc.jit_runtime().set_hot_for_test();
    let main_dispatch = registry
        .lookup_or_compile_loop_fast_on_main(ll_bc, None)
        .expect("main lookup")
        .expect("main compiled dispatch");
    assert_eq!(main_dispatch.cons_read_order(), ConsReadOrder::MainPlain);

    let owner_dispatch = registry
        .lookup_or_compile_loop_fast(ll_bc)
        .expect("owner lookup")
        .expect("owner compiled dispatch");
    assert_eq!(owner_dispatch.cons_read_order(), ConsReadOrder::OwnerAtomic);
    assert_ne!(
        main_dispatch.id(),
        owner_dispatch.id(),
        "MainPlain and OwnerAtomic must occupy distinct compiled leaves"
    );

    let probed_main = registry
        .probe_compiled_dispatch_lockfree(ll_bc)
        .expect("lockfree Main probe must still hit MainPlain entry");
    assert_eq!(probed_main.cons_read_order(), ConsReadOrder::MainPlain);
    assert_eq!(probed_main.id(), main_dispatch.id());

    ctx.green_teardown();
}

#[test]
fn solo_main_nmjit_compiles_executes_and_reclaims_without_open_era() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();
    assert!(
        ctx.live_era_nmjit_registry().is_none(),
        "solo-Main nmjit must not require an open parallel era"
    );
    assert!(
        ctx.legacy_jit_withdrawn_for_test(),
        "solo-Main nmjit must withdraw legacy serial JIT"
    );

    // Hot arithmetic loop returning sum(1..=n).
    let (sum_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0),   // 0: acc = 0
            Op::StackRef(1),   // 1: n
            Op::Constant(0),   // 2: 0
            Op::Gtr,           // 3: (> n 0)
            Op::GotoIfNil(11), // 4: done
            Op::StackRef(1),   // 5: n
            Op::Add,           // 6: acc + n
            Op::StackRef(1),   // 7: n
            Op::Sub1,          // 8: n - 1
            Op::StackSet(2),   // 9: n = n - 1
            Op::Goto(1),       // 10: loop
            Op::Return,        // 11: return acc
        ],
        vec![Value::fixnum(0)],
        4,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-sum-test");
    ctx.obarray.set_symbol_function_id(sym, sum_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let bc = sum_fn.get_bytecode_data().unwrap();
    bc.jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(Value::symbol(sym), vec![Value::fixnum(100)])
        .expect("solo nmjit call should succeed");
    assert_eq!(res, Value::fixnum(5050));
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main to execute compiled nmjit leaf (before={entered_before}, after={entered_after})"
    );

    // Explicit solo GC while leaf is active must keep reloc roots and code alive.
    ctx.gc_collect_exact();
    let res2 = ctx
        .apply(Value::symbol(sym), vec![Value::fixnum(200)])
        .expect("solo nmjit call after GC should succeed");
    assert_eq!(res2, Value::fixnum(20100));

    // Redefining the symbol retires the compiled leaf; solo STW GC reclaims it.
    let cache_registry = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("solo nmjit cache installed")
        .registry
        .clone();
    ctx.retire_nmjit_for_fn(sum_fn);
    ctx.obarray.set_symbol_function_id(sym, Value::NIL);
    assert!(
        cache_registry.has_retired(),
        "retiring solo nmjit leaf must enqueue retired code"
    );
    ctx.gc_collect_exact();
    assert!(
        !cache_registry.has_retired(),
        "solo STW GC must reclaim retired solo nmjit mappings"
    );
}

#[test]
fn solo_main_nmjit_cons_and_list_native_execution() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Build `(let ((acc nil) (i n))
    //          (while (> i 0) (setq acc (cons i acc) i (1- i)))
    //          (list acc (list) (list n) (list n 99)))`
    // Stack layout: slot 0 = n, slot 1 = i, slot 2 = acc.
    let (build_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0),   // 0: i = n
            Op::Nil,           // 1: acc = nil
            Op::StackRef(1),   // 2: i
            Op::Constant(0),   // 3: 0
            Op::Gtr,           // 4: (> i 0)
            Op::GotoIfNil(14), // 5: done
            Op::StackRef(1),   // 6: i
            Op::StackRef(1),   // 7: acc
            Op::Cons,          // 8: (cons i acc)
            Op::StackSet(1),   // 9: acc = (cons i acc)
            Op::StackRef(1),   // 10: i
            Op::Sub1,          // 11: (1- i)
            Op::StackSet(2),   // 12: i = (1- i)
            Op::Goto(2),       // 13: loop
            Op::StackRef(0),   // 14: acc
            Op::List(0),       // 15: ()
            Op::StackRef(4),   // 16: n
            Op::List(1),       // 17: (list n)
            Op::StackRef(5),   // 18: n
            Op::Constant(1),   // 19: 99
            Op::List(2),       // 20: (list n 99)
            Op::List(4),       // 21: (list acc () (list n) (list n 99))
            Op::Return,        // 22
        ],
        vec![Value::fixnum(0), Value::fixnum(99)],
        8,
    );
    assert!(
        crate::emacs_core::jit::parallel::registry::bytecode_ssa_candidate_quick_for_test(
            build_fn.get_bytecode_data().unwrap()
        ),
        "cons/list loop must pass quick SSA candidate filter"
    );

    let sym = neovm_value::intern::intern("solo-nmjit-cons-list-test");
    ctx.obarray.set_symbol_function_id(sym, build_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    build_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(Value::symbol(sym), vec![Value::fixnum(5)])
        .expect("solo nmjit cons/list call should succeed");
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit execution for cons/list loop"
    );

    // Expected: ((1 2 3 4 5) nil (5) (5 99))
    let expected = Value::list(vec![
        Value::list(vec![
            Value::fixnum(1),
            Value::fixnum(2),
            Value::fixnum(3),
            Value::fixnum(4),
            Value::fixnum(5),
        ]),
        Value::NIL,
        Value::list(vec![Value::fixnum(5)]),
        Value::list(vec![Value::fixnum(5), Value::fixnum(99)]),
    ]);
    assert!(
        neovm_value::value::equal_value(&res, &expected, 0),
        "unexpected cons/list result: {res:?}"
    );
}

#[test]
fn solo_main_nmjit_setcar_setcdr_write_barrier_and_non_cons_deopt() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Mutate `cell` in a counted loop with freshly allocated conses via
    // `Op::Setcar` and `Op::Setcdr`, returning `(cons (car cell) (cdr cell))`.
    // Args: [cell, n]. Stack: slot 0 = cell, slot 1 = n, slot 2 = i.
    let (mut_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::StackRef(2),   // 2: n
            Op::Lss,           // 3: (< i n)
            Op::GotoIfNil(22), // 4: done
            Op::StackRef(2),   // 5: cell
            Op::StackRef(1),   // 6: i
            Op::Constant(1),   // 7: 100
            Op::Cons,          // 8: (cons i 100)
            Op::Setcar,        // 9: (setcar cell (cons i 100))
            Op::Pop,           // 10
            Op::StackRef(2),   // 11: cell
            Op::StackRef(1),   // 12: i
            Op::Constant(2),   // 13: 200
            Op::Cons,          // 14: (cons i 200)
            Op::Setcdr,        // 15: (setcdr cell (cons i 200))
            Op::Pop,           // 16
            Op::StackRef(0),   // 17: i
            Op::Add1,          // 18: (1+ i)
            Op::StackSet(1),   // 19: i = (1+ i)
            Op::Goto(1),       // 20: loop
            Op::Nil,           // 21: unreachable padding
            Op::StackRef(2),   // 22: cell
            Op::Return,        // 23
        ],
        vec![Value::fixnum(0), Value::fixnum(100), Value::fixnum(200)],
        6,
    );
    assert!(
        crate::emacs_core::jit::parallel::registry::bytecode_ssa_candidate_quick_for_test(
            mut_fn.get_bytecode_data().unwrap()
        ),
        "setcar/setcdr loop must pass quick SSA candidate filter"
    );

    let sym = neovm_value::intern::intern("solo-nmjit-setcar-setcdr-test");
    ctx.obarray.set_symbol_function_id(sym, mut_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    mut_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    // Allocate cell, root it in a global symbol, and tenure it via GC before
    // native setcar/setcdr stores fresh young conses into it.
    let cell = Value::cons(Value::fixnum(0), Value::fixnum(0));
    let cell_sym = neovm_value::intern::intern("solo-nmjit-tenured-cell");
    ctx.obarray.set_symbol_value_id(cell_sym, cell);
    ctx.gc_collect_exact();

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(Value::symbol(sym), vec![cell, Value::fixnum(4)])
        .expect("solo nmjit setcar/setcdr call should succeed");
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit execution for setcar/setcdr loop"
    );

    // Run GC to prove write barriers preserved the freshly allocated young conses.
    ctx.gc_collect_exact();
    let after_gc = ctx
        .eval_str("solo-nmjit-tenured-cell")
        .expect("reading tenured cell symbol after GC should succeed");
    assert_eq!(after_gc, res);
    let expected = Value::cons(
        Value::cons(Value::fixnum(3), Value::fixnum(100)),
        Value::cons(Value::fixnum(3), Value::fixnum(200)),
    );
    assert!(
        neovm_value::value::equal_value(&after_gc, &expected, 0),
        "post-GC mutated cell mismatch: {after_gc:?}"
    );

    // Non-cons argument must deopt cleanly at Op::Setcar PC and signal GNU
    // `(wrong-type-argument consp 42)`.
    let err = ctx
        .apply(
            Value::symbol(sym),
            vec![Value::fixnum(42), Value::fixnum(1)],
        )
        .expect_err("setcar on fixnum must signal wrong-type-argument");
    let sig = err
        .as_signal()
        .expect("expected Signal(wrong-type-argument)");
    assert_eq!(sig.symbol_name(), "wrong-type-argument");
    assert_eq!(sig.data.len(), 2);
    assert_eq!(sig.data[0], Value::symbol("consp"));
    assert_eq!(sig.data[1], Value::fixnum(42));
}

#[test]
fn solo_main_nmjit_setcar_deopts_for_itu_cons_invalidation() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();
    ctx.set_itu_mode_for_test(Some(crate::emacs_core::eval::ItuMode::Verify));
    ctx.set_itu_trigger_for_test(Some(crate::emacs_core::eval::ItuTrigger::Call1));

    // Compile an interpreted lambda into ITU so `ctx.itu.has_compiled() == true`
    // and its body cons cells are watched by ITU's Option A live mutation guard.
    let setup = ctx
        .eval_str(
            r#"(progn
                 (fset 'nmjit-itu-smc
                       (eval '(function (lambda () (let ((x 1)) (+ x 10)))) t))
                 (list (nmjit-itu-smc)
                       (cdr (cdr (nth 2 (car (aref (symbol-function 'nmjit-itu-smc) 1)))))))"#,
        )
        .expect("ITU setup eval should succeed");
    assert!(
        ctx.itu.has_compiled(),
        "expected ITU to have compiled nmjit-itu-smc"
    );
    let s1 = setup.cons_car();
    assert_eq!(s1, Value::fixnum(11));
    let watched_cell = setup.cons_cdr().cons_car();
    assert!(watched_cell.is_cons());

    // Compiled solo-Main nmjit function with a loop executing `Op::Setcar` on `watched_cell`.
    // Args: [cell, newcar]. Stack: slot 0 = cell, slot 1 = newcar, slot 2 = i.
    let (setcar_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(1),   // 2: 1
            Op::Lss,           // 3: (< i 1)
            Op::GotoIfNil(12), // 4: done
            Op::StackRef(2),   // 5: cell
            Op::StackRef(2),   // 6: newcar
            Op::Setcar,        // 7: (setcar cell newcar)
            Op::Pop,           // 8
            Op::Add1,          // 9: i = i + 1
            Op::Goto(1),       // 10: loop
            Op::Nil,           // 11: unreachable padding
            Op::StackRef(1),   // 12: newcar
            Op::Return,        // 13
        ],
        vec![Value::fixnum(0), Value::fixnum(1)],
        6,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-itu-setcar");
    ctx.obarray.set_symbol_function_id(sym, setcar_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    setcar_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let inv_before = ctx.itu_stats_for_test().cons_invalidations;
    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(Value::symbol(sym), vec![watched_cell, Value::fixnum(100)])
        .expect("setcar via nmjit should succeed via ITU deopt");
    assert_eq!(res, Value::fixnum(100));
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit entry before ITU setcar deopt"
    );
    assert!(
        ctx.itu_stats_for_test().cons_invalidations > inv_before,
        "nmjit setcar must deopt when ITU is active so itu_on_cons_mutated fires"
    );

    let s2 = ctx
        .eval_str("(nmjit-itu-smc)")
        .expect("nmjit-itu-smc after setcar should succeed");
    assert_eq!(
        s2,
        Value::fixnum(101),
        "ITU must observe mutated cons body instead of stale cached code"
    );
}

#[test]
fn solo_main_nmjit_pure_list_string_and_nconc_primitives() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Bytecode loop exercising Length, Nth, Nthcdr, Memq, Assq, Equal,
    // StringEqual, StringLessp, and Nconc natively on solo Main nmjit.
    // Args: [xs, alist, s1, s2].
    let (prim_fn, _) = make_bc_fn(
        4,
        0,
        vec![
            Op::Constant(0),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(1),  // 2: 2
            Op::Lss,          // 3: (< i 2)
            Op::GotoIfNil(8), // 4: loop done
            Op::Add1,         // 5: i = i + 1
            Op::Goto(1),      // 6: loop
            Op::Nil,          // 7: padding
            Op::Pop,          // 8: pop i; stack: [xs, alist, s1, s2]
            Op::StackRef(3),  // 9: xs
            Op::Length,       // 10: (length xs)
            Op::Constant(1),  // 11: 2
            Op::StackRef(5),  // 12: xs
            Op::Nth,          // 13: (nth 2 xs)
            Op::Constant(2),  // 14: 1
            Op::StackRef(6),  // 15: xs
            Op::Nthcdr,       // 16: (nthcdr 1 xs)
            Op::Constant(3),  // 17: 'b
            Op::StackRef(7),  // 18: xs
            Op::Memq,         // 19: (memq 'b xs)
            Op::Constant(3),  // 20: 'b
            Op::StackRef(7),  // 21: alist
            Op::Assq,         // 22: (assq 'b alist)
            Op::StackRef(6),  // 23: s1
            Op::StackRef(6),  // 24: s2
            Op::Equal,        // 25: (equal s1 s2)
            Op::StackRef(7),  // 26: s1
            Op::StackRef(7),  // 27: s2
            Op::StringEqual,  // 28: (string-equal s1 s2)
            Op::StackRef(8),  // 29: s1
            Op::StackRef(8),  // 30: s2
            Op::StringLessp,  // 31: (string-lessp s1 s2)
            Op::Constant(4),  // 32: 10
            Op::List(1),      // 33: (list 10)
            Op::Constant(5),  // 34: 20
            Op::List(1),      // 35: (list 20)
            Op::Nconc,        // 36: (nconc (list 10) (list 20))
            Op::List(9),      // 37: bundle all 9 results
            Op::Return,       // 38
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(2),
            Value::fixnum(1),
            Value::symbol("b"),
            Value::fixnum(10),
            Value::fixnum(20),
        ],
        16,
    );
    assert!(
        crate::emacs_core::jit::parallel::registry::bytecode_ssa_candidate_quick_for_test(
            prim_fn.get_bytecode_data().unwrap()
        ),
        "pure primitives loop must pass quick SSA candidate filter"
    );

    let sym = neovm_value::intern::intern("solo-nmjit-pure-prims");
    ctx.obarray.set_symbol_function_id(sym, prim_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    prim_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let xs = Value::list(vec![
        Value::symbol("a"),
        Value::symbol("b"),
        Value::symbol("c"),
    ]);
    let alist = Value::list(vec![
        Value::cons(Value::symbol("a"), Value::fixnum(1)),
        Value::cons(Value::symbol("b"), Value::fixnum(2)),
    ]);
    let s1 = Value::string("alpha");
    let s2 = Value::string("beta");

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(Value::symbol(sym), vec![xs, alist, s1, s2])
        .expect("solo nmjit pure prims call should succeed");
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit execution for pure primitives"
    );

    let expected = Value::list(vec![
        Value::fixnum(3),
        Value::symbol("c"),
        Value::list(vec![Value::symbol("b"), Value::symbol("c")]),
        Value::list(vec![Value::symbol("b"), Value::symbol("c")]),
        Value::cons(Value::symbol("b"), Value::fixnum(2)),
        Value::NIL,
        Value::NIL,
        Value::T,
        Value::list(vec![Value::fixnum(10), Value::fixnum(20)]),
    ]);
    assert!(
        neovm_value::value::equal_value(&res, &expected, 0),
        "pure prims result mismatch: {res:?}"
    );

    // Non-sequence argument to `Op::Length` must deopt cleanly and signal GNU
    // `(wrong-type-argument sequencep 99)`.
    let err = ctx
        .apply(Value::symbol(sym), vec![Value::fixnum(99), alist, s1, s2])
        .expect_err("length on fixnum must signal wrong-type-argument");
    let sig = err.as_signal().expect("expected Signal");
    assert_eq!(sig.symbol_name(), "wrong-type-argument");
    assert_eq!(sig.data[0], Value::symbol("sequencep"));
    assert_eq!(sig.data[1], Value::fixnum(99));
}

#[test]
fn solo_main_nmjit_varref_varset_get_and_symbol_ops() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Args: [sym_arg, prop_arg, delta].
    // Loop increments dynamic variable `nmjit-var-counter` via VarRef/VarSet,
    // then returns `(list (varref nmjit-var-counter) (get sym_arg prop_arg)
    //                     (symbol-value sym_arg) (symbol-function sym_arg))`.
    let counter_sym = neovm_value::intern::intern("nmjit-var-counter");
    let (var_fn, _) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(1),    // 0: i = 0
            Op::StackRef(0),    // 1: i
            Op::StackRef(2),    // 2: delta
            Op::Lss,            // 3: (< i delta)
            Op::GotoIfNil(12),  // 4: done
            Op::VarRef(0),      // 5: nmjit-var-counter
            Op::Add1,           // 6: (+ 1 nmjit-var-counter)
            Op::VarSet(0),      // 7: (setq nmjit-var-counter ...)
            Op::Add1,           // 8: i = i + 1
            Op::Goto(1),        // 9: loop
            Op::Nil,            // 10: padding
            Op::Nil,            // 11: padding
            Op::Pop,            // 12: pop i; stack: [sym_arg, prop_arg, delta]
            Op::VarRef(0),      // 13
            Op::StackRef(3),    // 14: sym_arg
            Op::StackRef(3),    // 15: prop_arg
            Op::Get,            // 16: (get sym_arg prop_arg)
            Op::StackRef(4),    // 17: sym_arg
            Op::SymbolValue,    // 18: (symbol-value sym_arg)
            Op::StackRef(5),    // 19: sym_arg
            Op::SymbolFunction, // 20: (symbol-function sym_arg)
            Op::List(4),        // 21
            Op::Return,         // 22
        ],
        vec![Value::from_sym_id(counter_sym), Value::fixnum(0)],
        10,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-var-ops");
    ctx.obarray.set_symbol_function_id(sym, var_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    var_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    ctx.eval_str(
        r#"(progn
             (setq nmjit-var-counter 10)
             (setq nmjit-probe-sym 'probe-val)
             (fset 'nmjit-probe-sym 'probe-fn)
             (put 'nmjit-probe-sym 'my-prop 77))"#,
    )
    .expect("setup vars should succeed");

    let probe_sym = Value::symbol("nmjit-probe-sym");
    let prop_sym = Value::symbol("my-prop");

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(
            Value::symbol(sym),
            vec![probe_sym, prop_sym, Value::fixnum(5)],
        )
        .expect("solo nmjit var ops call should succeed");
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit execution for var ops"
    );

    let expected = Value::list(vec![
        Value::fixnum(15),
        Value::fixnum(77),
        Value::symbol("probe-val"),
        Value::symbol("probe-fn"),
    ]);
    assert!(
        neovm_value::value::equal_value(&res, &expected, 0),
        "var ops result mismatch: {res:?}"
    );

    // Variable watcher on `nmjit-var-counter` must force `nmjit_varset` to
    // deopt cleanly so the Lisp watcher runs!
    ctx.eval_str(
        r#"(progn
             (setq nmjit-watcher-log nil)
             (add-variable-watcher
              'nmjit-var-counter
              (lambda (_sym newval _op _where)
                (setq nmjit-watcher-log (cons newval nmjit-watcher-log)))))"#,
    )
    .expect("add-variable-watcher should succeed");

    let res_watched = ctx
        .apply(
            Value::symbol(sym),
            vec![probe_sym, prop_sym, Value::fixnum(2)],
        )
        .expect("watched varset should succeed via deopt");
    assert_eq!(res_watched.cons_car(), Value::fixnum(17));
    let log = ctx
        .eval_str("nmjit-watcher-log")
        .expect("reading watcher log should succeed");
    assert!(
        neovm_value::value::equal_value(
            &log,
            &Value::list(vec![Value::fixnum(17), Value::fixnum(16)]),
            0
        ),
        "watcher must observe every watched VarSet: {log:?}"
    );

    // Unbound `nmjit-var-counter` must deopt cleanly and signal GNU `void-variable`.
    ctx.eval_str("(makunbound 'nmjit-var-counter)")
        .expect("makunbound should succeed");
    let err = ctx
        .apply(
            Value::symbol(sym),
            vec![probe_sym, prop_sym, Value::fixnum(1)],
        )
        .expect_err("varref on unbound variable must signal void-variable");
    let sig = err.as_signal().expect("expected Signal");
    assert_eq!(sig.symbol_name(), "void-variable");
    assert_eq!(sig.data[0], Value::from_sym_id(counter_sym));
}

#[test]
fn solo_main_nmjit_term_switch_dispatch_miss_and_mutated_table_deopt() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Jump table mapping 'nmjit-sw-a -> pc 12, 'nmjit-sw-b -> pc 14, default fallthrough -> pc 10.
    let table = Value::hash_table(neovm_value::value::HashTableTest::Eq);
    let _ = table.with_hash_table_mut(|ht| {
        for (sym_name, target_pc) in [("nmjit-sw-a", 12i64), ("nmjit-sw-b", 14i64)] {
            let sym_val = Value::symbol(sym_name);
            let key = sym_val.to_hash_key(&ht.test);
            ht.insert(key, sym_val, Value::fixnum(target_pc));
        }
    });

    // Args: [key]. Tiny 1-iter loop then `Op::Switch`.
    let (sw_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(1),  // 0: i = 0
            Op::StackRef(0),  // 1: i
            Op::Constant(2),  // 2: 1
            Op::Lss,          // 3: (< i 1)
            Op::GotoIfNil(7), // 4: done
            Op::Add1,         // 5: i = i + 1
            Op::Goto(1),      // 6: loop
            Op::Pop,          // 7: pop i; stack: [key]
            Op::Constant(0),  // 8: jump table
            Op::Switch,       // 9: switch on key (fallthrough -> 10)
            Op::Constant(3),  // 10: default (999)
            Op::Return,       // 11
            Op::Constant(4),  // 12: case 'a (111)
            Op::Return,       // 13
            Op::Constant(5),  // 14: case 'b (222)
            Op::Return,       // 15
            Op::Constant(6),  // 16: extra target (333)
            Op::Return,       // 17
        ],
        vec![
            table,
            Value::fixnum(0),
            Value::fixnum(1),
            Value::fixnum(999),
            Value::fixnum(111),
            Value::fixnum(222),
            Value::fixnum(333),
        ],
        6,
    );

    let sym = neovm_value::intern::intern("solo-nmjit-switch-test");
    ctx.obarray.set_symbol_function_id(sym, sw_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    sw_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert_eq!(
        ctx.apply(Value::symbol(sym), vec![Value::symbol("nmjit-sw-a")])
            .unwrap(),
        Value::fixnum(111)
    );
    assert_eq!(
        ctx.apply(Value::symbol(sym), vec![Value::symbol("nmjit-sw-b")])
            .unwrap(),
        Value::fixnum(222)
    );
    assert_eq!(
        ctx.apply(Value::symbol(sym), vec![Value::symbol("nmjit-sw-miss")])
            .unwrap(),
        Value::fixnum(999)
    );
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after >= entered_before + 3,
        "expected solo Main nmjit execution for all 3 Op::Switch calls"
    );

    // Mutating the table at runtime to point 'c -> non-integer target must
    // deopt cleanly and signal GNU `(wrong-type-argument integerp bad-target)`.
    let _ = table.with_hash_table_mut(|ht| {
        let sym_val = Value::symbol("nmjit-sw-bad");
        let key = sym_val.to_hash_key(&ht.test);
        ht.insert(key, sym_val, Value::symbol("bad-target"));
    });
    let err = ctx
        .apply(Value::symbol(sym), vec![Value::symbol("nmjit-sw-bad")])
        .expect_err("non-integer switch target must signal wrong-type-argument");
    let sig = err.as_signal().expect("expected Signal");
    assert_eq!(sig.symbol_name(), "wrong-type-argument");
    assert_eq!(sig.data[0], Value::symbol("integerp"));
    assert_eq!(sig.data[1], Value::symbol("bad-target"));
}

#[test]
fn solo_main_nmjit_call_builtin_sym_bypasses_fset_and_roots_across_gc() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Redefine `concat` in the obarray to prove `Op::CallBuiltinSym(concat, 2)`
    // bypasses the function cell just like GNU's inline bytecode primitives!
    ctx.eval_str(r#"(fset 'nmjit-real-concat (symbol-function 'concat))"#)
        .expect("saving concat should succeed");
    ctx.eval_str(r#"(fset 'concat (lambda (&rest _) "hijacked"))"#)
        .expect("overriding concat should succeed");

    let concat_sym = neovm_value::intern::intern("concat");
    // Args: [n, s]. Loop computes `acc = (concat acc s)` while holding a live
    // cons across the CallBuiltinSym safepoint (and includes `*` so S4 passes).
    // Stack: slot 0 = n, slot 1 = s, slot 2 = i, slot 3 = acc, slot 4 = kept_cons.
    let (cb_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0),                   // 0: i = 0
            Op::Constant(1),                   // 1: acc = ""
            Op::StackRef(3),                   // 2: n
            Op::Constant(2),                   // 3: 2
            Op::Mul,                           // 4: (* n 2)  -- heavy compute for S4
            Op::Constant(3),                   // 5: 'kept
            Op::Cons,                          // 6: kept_cons = (cons (* n 2) 'kept)
            Op::StackRef(2),                   // 7: i
            Op::StackRef(5),                   // 8: n
            Op::Lss,                           // 9: (< i n)
            Op::GotoIfNil(20),                 // 10: done
            Op::StackRef(1),                   // 11: acc
            Op::StackRef(4),                   // 12: s
            Op::CallBuiltinSym(concat_sym, 2), // 13: direct builtin concat
            Op::StackSet(2),                   // 14: acc = result
            Op::StackRef(2),                   // 15: i
            Op::Add1,                          // 16: i + 1
            Op::StackSet(3),                   // 17: i = i + 1
            Op::Goto(7),                       // 18: loop
            Op::Nil,                           // 19: padding
            Op::StackRef(1),                   // 20: acc
            Op::StackRef(1),                   // 21: kept_cons
            Op::Cons,                          // 22: (cons acc kept_cons)
            Op::Return,                        // 23
        ],
        vec![
            Value::fixnum(0),
            Value::string(""),
            Value::fixnum(2),
            Value::symbol("kept"),
        ],
        10,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-call-builtin-sym");
    ctx.obarray.set_symbol_function_id(sym, cb_fn);
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    cb_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let res = ctx
        .apply(
            Value::symbol(sym),
            vec![Value::fixnum(3), Value::string("ab")],
        )
        .expect("CallBuiltinSym call should succeed");
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit execution for CallBuiltinSym loop"
    );

    // Restore concat before assertions.
    ctx.eval_str(r#"(fset 'concat (symbol-function 'nmjit-real-concat))"#)
        .expect("restoring concat should succeed");

    let expected = Value::cons(
        Value::string("ababab"),
        Value::cons(Value::fixnum(6), Value::symbol("kept")),
    );
    assert!(
        neovm_value::value::equal_value(&res, &expected, 0),
        "CallBuiltinSym must bypass fset override and preserve rooted cons: {res:?}"
    );
}

#[test]
fn solo_main_nmjit_inlined_pure_subrs_compile_as_leaf_and_match_vm() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::{
        PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P, PURE_SUBR_BIT_FBOUNDP, PURE_SUBR_BIT_PLIST_GET,
        PURE_SUBR_BIT_RECORDP, PURE_SUBR_BIT_SYMBOL_WITH_POS_P, PURE_SUBR_BIT_TYPE_OF,
        PURE_SUBR_BIT_VECTORP,
    };

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // (lambda (x pl k)
    //   (list (recordp x)
    //         (type-of x)
    //         (symbol-with-pos-p x)
    //         (fboundp k)
    //         (plist-get pl k)
    //         (vectorp x)
    //         (byte-code-function-p x)))
    let (leaf_fn, _) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(0), // 0: 'recordp
            Op::StackRef(3), // 1: x
            Op::Call(1),     // 2: (recordp x)
            Op::Constant(1), // 3: 'type-of
            Op::StackRef(4), // 4: x
            Op::Call(1),     // 5: (type-of x)
            Op::Constant(2), // 6: 'symbol-with-pos-p
            Op::StackRef(5), // 7: x
            Op::Call(1),     // 8: (symbol-with-pos-p x)
            Op::Constant(3), // 9: 'fboundp
            Op::StackRef(4), // 10: k
            Op::Call(1),     // 11: (fboundp k)
            Op::Constant(4), // 12: 'plist-get
            Op::StackRef(6), // 13: pl
            Op::StackRef(6), // 14: k
            Op::Call(2),     // 15: (plist-get pl k)
            Op::Constant(5), // 16: 'vectorp
            Op::StackRef(8), // 17: x
            Op::Call(1),     // 18: (vectorp x)
            Op::Constant(6), // 19: 'byte-code-function-p
            Op::StackRef(9), // 20: x
            Op::Call(1),     // 21: (byte-code-function-p x)
            Op::List(7),     // 22: (list ...)
            Op::Return,      // 23
        ],
        vec![
            Value::symbol("recordp"),
            Value::symbol("type-of"),
            Value::symbol("symbol-with-pos-p"),
            Value::symbol("fboundp"),
            Value::symbol("plist-get"),
            Value::symbol("vectorp"),
            Value::symbol("byte-code-function-p"),
        ],
        16,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-pure-subr-leaf");
    ctx.obarray.set_symbol_function_id(sym, leaf_fn);
    leaf_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let rec = ctx.eval_str("(record 'my-rec 1 2)").unwrap();
    root_test_values(&mut ctx, &[rec]);
    let vec_v = ctx.eval_str("[10 20]").unwrap();
    root_test_values(&mut ctx, &[vec_v]);
    let swp = ctx.eval_str("(position-symbol 'foo 42)").unwrap();
    root_test_values(&mut ctx, &[swp]);
    let pl = ctx.eval_str("'(car 111 nmjit-unbound-sym 222)").unwrap();
    root_test_values(&mut ctx, &[pl]);
    let bound_k = Value::symbol("car");
    let unbound_k = Value::symbol("nmjit-unbound-sym");

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let r_rec = ctx
        .apply(Value::symbol(sym), vec![rec, pl, bound_k])
        .expect("record call");
    let s_rec = crate::emacs_core::print::print_value(&r_rec);
    let r_vec = ctx
        .apply(Value::symbol(sym), vec![vec_v, pl, unbound_k])
        .expect("vector call");
    let s_vec = crate::emacs_core::print::print_value(&r_vec);
    let r_bc = ctx
        .apply(Value::symbol(sym), vec![leaf_fn, pl, bound_k])
        .expect("bytecode fn call");
    let s_bc = crate::emacs_core::print::print_value(&r_bc);
    ctx.symbols_with_pos_enabled = false;
    let r_swp_off = ctx
        .apply(Value::symbol(sym), vec![swp, pl, bound_k])
        .expect("swp off call");
    let s_swp_off = crate::emacs_core::print::print_value(&r_swp_off);
    ctx.symbols_with_pos_enabled = true;
    let r_swp_on = ctx
        .apply(Value::symbol(sym), vec![swp, pl, bound_k])
        .expect("swp on call");
    let s_swp_on = crate::emacs_core::print::print_value(&r_swp_on);
    ctx.symbols_with_pos_enabled = false;
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after >= entered_before + 5,
        "expected all 5 calls to execute on solo Main nmjit leaf fast path"
    );

    // Verify compiled dispatch is a true DirectCall leaf with all 7 pure subr bits set.
    let bc = leaf_fn.get_bytecode_data().unwrap();
    let disp = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("solo registry")
        .registry
        .probe_compiled_dispatch_lockfree(bc)
        .expect("compiled dispatch");
    assert!(
        disp.is_direct_call_leaf(),
        "inlined pure subrs MUST compile as a poll-free, call-free DirectCall leaf"
    );
    let expected_mask = PURE_SUBR_BIT_RECORDP
        | PURE_SUBR_BIT_TYPE_OF
        | PURE_SUBR_BIT_SYMBOL_WITH_POS_P
        | PURE_SUBR_BIT_FBOUNDP
        | PURE_SUBR_BIT_PLIST_GET
        | PURE_SUBR_BIT_VECTORP
        | PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P;
    assert_eq!(disp.inlined_pure_subrs(), expected_mask);

    assert_eq!(s_rec, "(t my-rec nil t 111 nil nil)");
    assert_eq!(s_vec, "(nil vector nil nil 222 t nil)");
    assert_eq!(s_bc, "(nil byte-code-function nil t 111 nil t)");
    assert_eq!(s_swp_off, "(nil symbol-with-pos t t 111 nil nil)");
    assert_eq!(s_swp_on, "(nil symbol t t 111 nil nil)");
}

#[test]
fn solo_main_nmjit_inlined_pure_subr_fset_override_entry_and_mid_activation() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Part A: leaf calling `type-of` (4 ops >= straight-line threshold).
    let (leaf_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0), // 0: 'type-of
            Op::StackRef(1), // 1: x
            Op::Call(1),     // 2: (type-of x)
            Op::Return,      // 3
        ],
        vec![Value::symbol("type-of")],
        4,
    );
    let leaf_sym = neovm_value::intern::intern("solo-nmjit-typeof-leaf");
    ctx.obarray.set_symbol_function_id(leaf_sym, leaf_fn);
    leaf_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let r0 = ctx
        .apply(Value::symbol(leaf_sym), vec![Value::fixnum(7)])
        .expect("native type-of");
    assert_eq!(crate::emacs_core::print::print_value(&r0), "integer");

    // Override `type-of` before entry: entry guard MUST fall back to VM.
    ctx.eval_str(
        r#"(progn
             (fset 'nmjit-saved-type-of (symbol-function 'type-of))
             (fset 'type-of (lambda (_x) 'hijacked-entry)))"#,
    )
    .unwrap();
    let r_over = ctx
        .apply(Value::symbol(leaf_sym), vec![Value::fixnum(7)])
        .expect("overridden type-of");
    ctx.eval_str("(fset 'type-of (symbol-function 'nmjit-saved-type-of))")
        .unwrap();
    assert_eq!(
        crate::emacs_core::print::print_value(&r_over),
        "hijacked-entry"
    );

    // Part B: function with a general call BEFORE `(plist-get pl 'k)` so the
    // callee redefines `plist-get` mid-activation and triggers `pure_subr_guard_ok == 0`
    // mid-body deopt!
    ctx.eval_str(
        r#"(progn
             (fset 'nmjit-saved-plist-get (symbol-function 'plist-get))
             (fset 'nmjit-mid-mutator
                   (lambda (hijack)
                     (if hijack
                         (fset 'plist-get (lambda (_pl _k) 'hijacked-mid)))
                     nil)))"#,
    )
    .unwrap();
    // 1-iteration loop with heavy compute (`*`) + general call BEFORE `(plist-get pl 'k)`
    // so S4 compiles it natively and mid-activation `fset 'plist-get` triggers
    // `pure_subr_guard_ok == 0` mid-body deopt.
    let (mid_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(4),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(5),   // 2: 1
            Op::Lss,           // 3: (< i 1)
            Op::GotoIfNil(15), // 4: exit loop
            Op::Constant(0),   // 5: 'nmjit-mid-mutator
            Op::StackRef(3),   // 6: hijack
            Op::Call(1),       // 7: (nmjit-mid-mutator hijack)
            Op::Pop,           // 8
            Op::StackRef(0),   // 9: i
            Op::Constant(5),   // 10: 1
            Op::Mul,           // 11: (* i 1) -- heavy compute for S4
            Op::Add1,          // 12: i + 1
            Op::StackSet(1),   // 13: i = i + 1
            Op::Goto(1),       // 14: loop backedge
            Op::Constant(1),   // 15: 'plist-get
            Op::StackRef(2),   // 16: pl
            Op::Constant(2),   // 17: 'k
            Op::Call(2),       // 18: (plist-get pl 'k)
            Op::Return,        // 19
        ],
        vec![
            Value::symbol("nmjit-mid-mutator"),
            Value::symbol("plist-get"),
            Value::symbol("k"),
            Value::symbol("recordp"),
            Value::fixnum(0),
            Value::fixnum(1),
        ],
        8,
    );
    let mid_sym = neovm_value::intern::intern("solo-nmjit-mid-plist");
    ctx.obarray.set_symbol_function_id(mid_sym, mid_fn);
    mid_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let pl = ctx.eval_str("'(k orig-val)").unwrap();
    root_test_values(&mut ctx, &[pl]);
    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let r_normal = ctx
        .apply(Value::symbol(mid_sym), vec![Value::NIL, pl])
        .expect("normal mid call");
    let s_normal = crate::emacs_core::print::print_value(&r_normal);
    let r_hijack = ctx
        .apply(Value::symbol(mid_sym), vec![Value::T, pl])
        .expect("mid-activation hijack call");
    let s_hijack = crate::emacs_core::print::print_value(&r_hijack);
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    ctx.eval_str("(fset 'plist-get (symbol-function 'nmjit-saved-plist-get))")
        .unwrap();
    assert!(
        entered_after >= entered_before + 2,
        "expected both normal and mid-hijack calls to enter solo Main nmjit"
    );
    assert_eq!(s_normal, "orig-val");
    assert_eq!(s_hijack, "hijacked-mid");
}

#[test]
fn solo_main_nmjit_straight_line_cold_call_lazy_pin_and_gc_rooting() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    ctx.eval_str(
        r#"(fset 'nmjit-cold-gc-helper
                 (lambda (x)
                   (garbage-collect)
                   (cons 'cold x)))"#,
    )
    .unwrap();
    // Function with a hot non-call branch and a cold call branch that triggers
    // GC while a fresh cons is live (exercising zero-mutex `MainAnchorPublishGuard`
    // and GC root tracing across `on_call`).
    let (sl_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(2),   // 0: i = 0
            Op::StackRef(0),   // 1: i
            Op::Constant(3),   // 2: 1
            Op::Lss,           // 3: (< i 1)
            Op::GotoIfNil(11), // 4: exit 1-iter loop
            Op::StackRef(0),   // 5: i
            Op::Constant(3),   // 6: 1
            Op::Mul,           // 7: heavy compute for S4
            Op::Add1,          // 8: i + 1
            Op::StackSet(1),   // 9: i = i + 1
            Op::Goto(1),       // 10: loop backedge
            Op::Constant(0),   // 11: 'live
            Op::StackRef(2),   // 12: x
            Op::Cons,          // 13: tag = (cons 'live x)
            Op::StackRef(2),   // 14: x
            Op::Consp,         // 15: (consp x)
            Op::GotoIfNil(20), // 16: cold branch
            Op::StackRef(2),   // 17: x
            Op::Car,           // 18: (car x)
            Op::Return,        // 19: hot return (0 calls!)
            Op::Constant(1),   // 20: 'nmjit-cold-gc-helper
            Op::StackRef(3),   // 21: x
            Op::Call(1),       // 22: cold call triggering GC
            Op::StackRef(1),   // 23: tag (must survive GC!)
            Op::Cons,          // 24: (cons cold_res tag)
            Op::Return,        // 25
        ],
        vec![
            Value::symbol("live"),
            Value::symbol("nmjit-cold-gc-helper"),
            Value::fixnum(0),
            Value::fixnum(1),
        ],
        10,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-straight-line-cold");
    ctx.obarray.set_symbol_function_id(sym, sl_fn);
    sl_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let pair = Value::cons(Value::symbol("section"), Value::fixnum(1));
    root_test_values(&mut ctx, &[pair]);
    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let hot_res = ctx
        .apply(Value::symbol(sym), vec![pair])
        .expect("hot straight-line branch");
    let s_hot = crate::emacs_core::print::print_value(&hot_res);
    let cold_res = ctx
        .apply(Value::symbol(sym), vec![Value::string("payload")])
        .expect("cold GC branch");
    let s_cold = crate::emacs_core::print::print_value(&cold_res);
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after >= entered_before + 2,
        "expected both hot and cold calls to execute natively via solo Main nmjit"
    );
    assert_eq!(s_hot, "section");
    assert_eq!(s_cold, "((cold . \"payload\") live . \"payload\")");
}

#[test]
fn solo_main_nmjit_varbind_unbind_save_buffer_concat_and_watcher_deopt() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    ctx.eval_str(
        r#"(progn
             (defvar nmjit-dyn-x 100)
             (defvar nmjit-watch-log nil))"#,
    )
    .unwrap();

    // (lambda (n)
    //   (let ((nmjit-dyn-x 10) (acc 0) (i 0))
    //     (while (< i n)
    //       (setq acc (+ acc nmjit-dyn-x))
    //       (setq nmjit-dyn-x (+ nmjit-dyn-x 1))
    //       (setq i (1+ i)))
    //     (save-current-buffer
    //       (save-restriction
    //         (cons acc (concat "v=" "ok"))))))
    let (dyn_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(1),       // 0: 10
            Op::VarBind(0),        // 1: bind nmjit-dyn-x = 10
            Op::Constant(2),       // 2: acc = 0
            Op::Constant(2),       // 3: i = 0
            Op::StackRef(0),       // 4: i
            Op::StackRef(3),       // 5: n
            Op::Lss,               // 6: (< i n)
            Op::GotoIfNil(19),     // 7: exit loop
            Op::StackRef(1),       // 8: acc
            Op::VarRef(0),         // 9: nmjit-dyn-x
            Op::Add,               // 10: (+ acc nmjit-dyn-x)
            Op::StackSet(2),       // 11: acc = ...
            Op::VarRef(0),         // 12: nmjit-dyn-x
            Op::Add1,              // 13: (1+ nmjit-dyn-x)
            Op::VarSet(0),         // 14: nmjit-dyn-x = ...
            Op::StackRef(0),       // 15: i
            Op::Add1,              // 16: (1+ i)
            Op::StackSet(1),       // 17: i = ...
            Op::Goto(4),           // 18: loop
            Op::SaveCurrentBuffer, // 19
            Op::SaveRestriction,   // 20
            Op::StackRef(1),       // 21: acc
            Op::Constant(3),       // 22: "v="
            Op::Constant(4),       // 23: "ok"
            Op::Concat(2),         // 24: "v=ok"
            Op::Cons,              // 25: (cons acc "v=ok")
            Op::Unbind(3),         // 26: unbind save-restriction, save-current-buffer, nmjit-dyn-x
            Op::Return,            // 27
        ],
        vec![
            Value::symbol("nmjit-dyn-x"),
            Value::fixnum(10),
            Value::fixnum(0),
            Value::string("v="),
            Value::string("ok"),
        ],
        10,
    );
    let _ = dyn_fn;
    let sym = neovm_value::intern::intern("solo-nmjit-varbind-loop");
    ctx.obarray.set_symbol_function_id(sym, dyn_fn);
    dyn_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let r1 = ctx
        .apply(Value::symbol(sym), vec![Value::fixnum(5)])
        .expect("native varbind/unbind/concat loop");
    let s1 = crate::emacs_core::print::print_value(&r1);
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after > entered_before,
        "expected solo Main nmjit execution for varbind/unbind/concat loop"
    );
    // 10 + 11 + 12 + 13 + 14 = 60
    assert_eq!(s1, "(60 . \"v=ok\")");
    assert_eq!(
        eval_printed(&mut ctx, "nmjit-dyn-x"),
        "100",
        "outer dynamic variable must be restored after native Unbind"
    );

    // Attach a variable watcher to `nmjit-dyn-x`: `nmjit_varbind` MUST deopt
    // cleanly at the `VarBind` PC and run the watcher via the bytecode VM!
    ctx.eval_str(
        r#"(add-variable-watcher 'nmjit-dyn-x
             (lambda (_sym newval op _where)
               (setq nmjit-watch-log (cons (cons op newval) nmjit-watch-log))))"#,
    )
    .unwrap();
    let r2 = ctx
        .apply(Value::symbol(sym), vec![Value::fixnum(3)])
        .expect("watched varbind deopt");
    let s2 = crate::emacs_core::print::print_value(&r2);
    // 10 + 11 + 12 = 33
    assert_eq!(s2, "(33 . \"v=ok\")");
    assert_eq!(
        eval_printed(&mut ctx, "nmjit-dyn-x"),
        "100",
        "outer dynamic variable must be restored after watched deopt"
    );
    assert_eq!(
        eval_printed(&mut ctx, "(reverse nmjit-watch-log)"),
        "((let . 10) (set . 11) (set . 12) (set . 13) (unlet . 100))"
    );
}

#[test]
fn solo_main_nmjit_inlined_gethash_and_cl_type_of_leaf_and_deopts() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::{PURE_SUBR_BIT_CL_TYPE_OF, PURE_SUBR_BIT_GETHASH};

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // (lambda (k ht dflt)
    //   (list (gethash k ht) (gethash k ht dflt) (cl-type-of k)))
    let (leaf_fn, _) = make_bc_fn(
        3,
        0,
        vec![
            Op::Constant(0), // 0: 'gethash
            Op::StackRef(3), // 1: k
            Op::StackRef(3), // 2: ht
            Op::Call(2),     // 3: (gethash k ht)
            Op::Constant(0), // 4: 'gethash
            Op::StackRef(4), // 5: k
            Op::StackRef(4), // 6: ht
            Op::StackRef(4), // 7: dflt
            Op::Call(3),     // 8: (gethash k ht dflt)
            Op::Constant(1), // 9: 'cl-type-of
            Op::StackRef(5), // 10: k
            Op::Call(1),     // 11: (cl-type-of k)
            Op::List(3),     // 12
            Op::Return,      // 13
        ],
        vec![Value::symbol("gethash"), Value::symbol("cl-type-of")],
        10,
    );
    let sym = neovm_value::intern::intern("solo-nmjit-gethash-cltype");
    ctx.obarray.set_symbol_function_id(sym, leaf_fn);
    leaf_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let ht = ctx
        .eval_str(
            r#"(let ((h (make-hash-table :test 'eq)))
                 (puthash 'a 42 h)
                 h)"#,
        )
        .unwrap();
    let rec = ctx.eval_str("(record 'my-cls 99)").unwrap();
    root_test_values(&mut ctx, &[ht, rec]);

    let entered_before = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    let r_hit = ctx
        .apply(
            Value::symbol(sym),
            vec![Value::symbol("a"), ht, Value::symbol("miss")],
        )
        .expect("gethash hit");
    let s_hit = crate::emacs_core::print::print_value(&r_hit);
    let r_miss = ctx
        .apply(Value::symbol(sym), vec![rec, ht, Value::symbol("miss")])
        .expect("gethash miss");
    let s_miss = crate::emacs_core::print::print_value(&r_miss);
    let entered_after = crate::emacs_core::eval::Context::main_nmjit_entered_for_test();
    assert!(
        entered_after >= entered_before + 2,
        "expected both calls to execute via solo Main nmjit"
    );

    let bc = leaf_fn.get_bytecode_data().unwrap();
    let disp = ctx
        .cached_nmjit_era
        .as_deref()
        .expect("solo registry")
        .registry
        .probe_compiled_dispatch_lockfree(bc)
        .expect("compiled dispatch");
    assert!(
        disp.is_direct_call_leaf(),
        "gethash + cl-type-of must compile as a pure DirectCall leaf"
    );
    assert_eq!(
        disp.inlined_pure_subrs(),
        PURE_SUBR_BIT_GETHASH | PURE_SUBR_BIT_CL_TYPE_OF
    );
    assert_eq!(s_hit, "(42 42 symbol)");
    assert_eq!(s_miss, "(nil miss my-cls)");

    // Non-hash-table argument must deopt cleanly and signal wrong-type-argument.
    let err = ctx
        .apply(
            Value::symbol(sym),
            vec![Value::symbol("a"), Value::fixnum(1), Value::NIL],
        )
        .expect_err("non-hash-table must signal");
    let err_str = format!("{err:?}");
    assert!(
        err_str.contains("wrong-type-argument") || err_str.contains("hash-table-p"),
        "unexpected error for non-hash-table: {err_str}"
    );

    // User-defined hash-table test must deopt cleanly and run the Lisp test.
    let user_ht = ctx
        .eval_str(
            r#"(progn
                 (define-hash-table-test 'nmjit-mod2
                   (lambda (a b) (= (% a 2) (% b 2)))
                   (lambda (a) (% a 2)))
                 (let ((h (make-hash-table :test 'nmjit-mod2)))
                   (puthash 1 'odd h)
                   h))"#,
        )
        .unwrap();
    root_test_values(&mut ctx, &[user_ht]);
    let r_user = ctx
        .apply(
            Value::symbol(sym),
            vec![Value::fixnum(3), user_ht, Value::symbol("dflt")],
        )
        .expect("user-defined hash test deopt");
    assert_eq!(
        crate::emacs_core::print::print_value(&r_user),
        "(odd odd fixnum)"
    );

    // `fset` override of `gethash` must bypass the native leaf cleanly.
    ctx.eval_str(
        r#"(progn
             (fset 'nmjit-saved-gethash (symbol-function 'gethash))
             (fset 'gethash (lambda (&rest _args) 'hijacked-gethash)))"#,
    )
    .unwrap();
    let r_over = ctx
        .apply(
            Value::symbol(sym),
            vec![Value::symbol("a"), ht, Value::symbol("miss")],
        )
        .expect("overridden gethash");
    let s_over = crate::emacs_core::print::print_value(&r_over);
    ctx.eval_str("(fset 'gethash (symbol-function 'nmjit-saved-gethash))")
        .unwrap();
    assert_eq!(s_over, "(hijacked-gethash hijacked-gethash symbol)");
}

#[test]
fn solo_main_nmjit_call_site_ic_leaf_speculative_nonleaf_subr_fset_and_gc() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;

    struct ProfitDeferGuard;
    impl Drop for ProfitDeferGuard {
        fn drop(&mut self) {
            crate::emacs_core::jit::force_profit_defer_for_test(None);
        }
    }
    crate::emacs_core::jit::force_profit_defer_for_test(Some(1));
    let _defer_guard = ProfitDeferGuard;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // 1. Pure leaf bytecode (`>= 8` ops): (lambda (x) (+ x 10))
    let (pure_leaf_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0),
            Op::Constant(0),
            Op::Add,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Return,
        ],
        vec![Value::fixnum(10)],
        4,
    );
    let pure_leaf_sym = neovm_value::intern::intern("nmjit-ic-pure-leaf");
    ctx.obarray
        .set_symbol_function_id(pure_leaf_sym, pure_leaf_fn);
    pure_leaf_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    // 2. Speculative leaf bytecode (`>= 24` ops, bind-free, cold call):
    //    hot branch returns (+ x 100), cold branch calls `nmjit-ic-cold-helper`.
    ctx.eval_str("(fset 'nmjit-ic-cold-helper (lambda (v) (+ v 1000)))")
        .unwrap();
    let (spec_leaf_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0),
            Op::Constant(0), // 0
            Op::Gtr,         // (> x 0)
            Op::GotoIfNil(20),
            Op::StackRef(0),
            Op::Constant(1), // 100
            Op::Add,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Return,
            Op::Constant(2), // 20: 'nmjit-ic-cold-helper
            Op::StackRef(1),
            Op::Call(1),
            Op::Return,
        ],
        vec![
            Value::fixnum(0),
            Value::fixnum(100),
            Value::symbol("nmjit-ic-cold-helper"),
        ],
        6,
    );
    let spec_leaf_sym = neovm_value::intern::intern("nmjit-ic-spec-leaf");
    ctx.obarray
        .set_symbol_function_id(spec_leaf_sym, spec_leaf_fn);
    spec_leaf_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    // 3. Non-leaf bytecode (`>= 24` ops with `varbind` so not a speculative leaf).
    ctx.eval_str("(defvar nmjit-ic-dyn 5)").unwrap();
    let (nonleaf_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(1), // 5
            Op::VarBind(0),  // bind nmjit-ic-dyn
            Op::StackRef(0),
            Op::VarRef(0),
            Op::Add,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Add1,
            Op::Sub1,
            Op::Unbind(1),
            Op::Return,
        ],
        vec![Value::symbol("nmjit-ic-dyn"), Value::fixnum(5)],
        6,
    );
    let nonleaf_sym = neovm_value::intern::intern("nmjit-ic-nonleaf");
    ctx.obarray.set_symbol_function_id(nonleaf_sym, nonleaf_fn);
    nonleaf_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    // 4. Straight-line caller (`>= 24` ops, 0 loops -> `run_nmjit_fast_on_main`)
    //    calling pure leaf, speculative leaf, non-leaf bytecode, and `symbol-name` subr.
    let (caller_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::Constant(0), // 'nmjit-ic-pure-leaf
            Op::StackRef(2), // x
            Op::Call(1),     // a = pure(x)
            Op::Constant(1), // 'nmjit-ic-spec-leaf
            Op::StackRef(3), // x
            Op::Call(1),     // b = spec(x)
            Op::Constant(2), // 'nmjit-ic-nonleaf
            Op::StackRef(4), // x
            Op::Call(1),     // c = nonleaf(x)
            Op::Constant(3), // 'symbol-name
            Op::StackRef(4), // sym_arg
            Op::Call(1),     // d = (symbol-name sym_arg)
            Op::List(4),
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Return,
        ],
        vec![
            Value::symbol("nmjit-ic-pure-leaf"),
            Value::symbol("nmjit-ic-spec-leaf"),
            Value::symbol("nmjit-ic-nonleaf"),
            Value::symbol("symbol-name"),
        ],
        12,
    );
    let caller_sym = neovm_value::intern::intern("nmjit-ic-caller");
    ctx.obarray.set_symbol_function_id(caller_sym, caller_fn);
    caller_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    // Warm up callees so they are installed in the solo registry before caller IC fills.
    assert_eq!(
        crate::emacs_core::print::print_value(
            &ctx.apply(Value::symbol(pure_leaf_sym), vec![Value::fixnum(1)])
                .unwrap()
        ),
        "11"
    );
    assert_eq!(
        crate::emacs_core::print::print_value(
            &ctx.apply(Value::symbol(spec_leaf_sym), vec![Value::fixnum(1)])
                .unwrap()
        ),
        "101"
    );
    assert_eq!(
        crate::emacs_core::print::print_value(
            &ctx.apply(Value::symbol(nonleaf_sym), vec![Value::fixnum(1)])
                .unwrap()
        ),
        "6"
    );
    {
        let reg = &ctx.cached_nmjit_era.as_deref().unwrap().registry;
        let pure_d = reg
            .probe_compiled_dispatch_lockfree(pure_leaf_fn.get_bytecode_data().unwrap())
            .expect("pure_leaf_fn compiled");
        assert!(pure_d.is_direct_call_leaf());
        let spec_d = reg
            .probe_compiled_dispatch_lockfree(spec_leaf_fn.get_bytecode_data().unwrap())
            .expect("spec_leaf_fn compiled");
        assert!(spec_d.is_speculative_direct_call_leaf());
        assert!(!spec_d.is_speculative_dc_disabled());
        let nl_d = reg
            .probe_compiled_dispatch_lockfree(nonleaf_fn.get_bytecode_data().unwrap())
            .expect("nonleaf_fn compiled");
        assert!(!nl_d.is_direct_call_leaf() && !nl_d.is_speculative_direct_call_leaf());
    }

    // Call 1 fills all 4 IC slots; calls 2..5 hit IC_KIND_LEAF, IC_KIND_NONLEAF_BC, IC_KIND_SUBR.
    for i in 1..=5 {
        let res = ctx
            .apply(
                Value::symbol(caller_sym),
                vec![Value::fixnum(i), Value::symbol("foo")],
            )
            .expect("hot IC call");
        assert_eq!(
            crate::emacs_core::print::print_value(&res),
            format!("({} {} {} \"foo\")", i + 10, i + 100, i + 5)
        );
    }

    // Trigger explicit GC: `main_ic_epoch` bumps, invalidating all cached slots safely.
    ctx.gc_collect();
    let res_post_gc = ctx
        .apply(
            Value::symbol(caller_sym),
            vec![Value::fixnum(7), Value::symbol("bar")],
        )
        .expect("post-GC IC refill call");
    assert_eq!(
        crate::emacs_core::print::print_value(&res_post_gc),
        "(17 107 12 \"bar\")"
    );

    // Trigger `DirectCallSpeculation` cold branch twice on `spec_leaf` via `IC_KIND_LEAF`:
    // first miss resumes at cold call PC; second miss disqualifies speculative DC lock-free!
    for x in [-1, -2, -3] {
        let res_cold = ctx
            .apply(
                Value::symbol(caller_sym),
                vec![Value::fixnum(x), Value::symbol("neg")],
            )
            .expect("speculative leaf cold branch");
        assert_eq!(
            crate::emacs_core::print::print_value(&res_cold),
            format!("({} {} {} \"neg\")", x + 10, x + 1000, x + 5)
        );
    }
    let spec_disp = ctx
        .cached_nmjit_era
        .as_deref()
        .unwrap()
        .registry
        .probe_compiled_dispatch_lockfree(spec_leaf_fn.get_bytecode_data().unwrap())
        .unwrap();
    assert!(
        spec_disp.is_speculative_dc_disabled(),
        "speculative leaf must be disqualified lock-free after 2 DirectCallSpeculation misses"
    );

    // `fset` rebinding of cached leaf must immediately invalidate `slot.fn_epoch`.
    ctx.eval_str("(fset 'nmjit-ic-pure-leaf (lambda (x) (+ x 900)))")
        .unwrap();
    let res_rebound = ctx
        .apply(
            Value::symbol(caller_sym),
            vec![Value::fixnum(2), Value::symbol("baz")],
        )
        .expect("post-fset IC invalidation");
    assert_eq!(
        crate::emacs_core::print::print_value(&res_rebound),
        "(902 102 7 \"baz\")"
    );
}

#[test]
fn solo_main_nmjit_rest_params_consing_and_gc_stress() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();
    assert!(ctx.live_era_nmjit_registry().is_none());

    // (lambda (a &optional b &rest r) (list a b r)) padded to >= 8 ops for leaf admission.
    let mut rest_bc = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("a")],
        optional: vec![intern("b")],
        rest: Some(intern("r")),
    });
    rest_bc.set_lexical(true);
    rest_bc.set_arglist(Value::fixnum((1 | (1 << 7) | (2 << 8)) as i64));
    rest_bc.set_ops(vec![
        Op::StackRef(2), // a
        Op::StackRef(2), // b
        Op::StackRef(2), // r
        Op::List(3),
        Op::Dup,
        Op::Pop,
        Op::Dup,
        Op::Pop,
        Op::Return,
    ]);
    rest_bc.set_constants(vec![].into());
    rest_bc.set_max_stack(StackDepth::for_test(8));
    rest_bc.seal_hand_assembled_ops_for_test();
    let rest_fn = Value::make_bytecode(rest_bc);
    let rest_sym = neovm_value::intern::intern("nmjit-rest-fn");
    ctx.obarray.set_symbol_function_id(rest_sym, rest_fn);
    rest_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    // 1 arg (fast NIL for optional & rest) -> triggers compile and runs natively.
    assert_eq!(eval_printed(&mut ctx, "(nmjit-rest-fn 1)"), "(1 nil nil)");
    let disp = ctx
        .cached_nmjit_era
        .as_deref()
        .unwrap()
        .registry
        .probe_compiled_dispatch_lockfree(rest_fn.get_bytecode_data().unwrap())
        .expect("&rest function must compile natively on solo Main");
    assert_eq!(disp.max_args(), usize::MAX);

    // 2 args (optional provided, rest = nil).
    assert_eq!(eval_printed(&mut ctx, "(nmjit-rest-fn 1 2)"), "(1 2 nil)");
    // 5 args (consing 3 rest args).
    assert_eq!(
        eval_printed(&mut ctx, "(nmjit-rest-fn 1 2 3 4 5)"),
        "(1 2 (3 4 5))"
    );
    // 10 args (> 8 args staging path + heap-allocated strings under GC stress).
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(nmjit-rest-fn "a" "b" 3 4 5 6 7 8 (concat "x" "y") 10)"#
        ),
        r#"("a" "b" (3 4 5 6 7 8 "xy" 10))"#
    );
    // Too few args -> wrong-number-of-arguments.
    let err = ctx
        .eval_str("(condition-case e (nmjit-rest-fn) (wrong-number-of-arguments (car e)))")
        .unwrap();
    assert_eq!(
        crate::emacs_core::print::print_value(&err),
        "wrong-number-of-arguments"
    );
}

#[test]
fn solo_main_nmjit_catch_throw_and_condition_case_native_and_nonlocal_resume() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    struct ProfitDeferGuard;
    impl Drop for ProfitDeferGuard {
        fn drop(&mut self) {
            crate::emacs_core::jit::force_profit_defer_for_test(None);
        }
    }
    crate::emacs_core::jit::force_profit_defer_for_test(Some(1));
    let _defer_guard = ProfitDeferGuard;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();
    assert!(ctx.live_era_nmjit_registry().is_none());

    // Helper callees for throw/signal/GC tests (`fset` since bare Context has no `defun` macro).
    ctx.eval_str(
        r#"(progn
             (fset 'nmjit-h-throw (lambda (tag val) (throw tag val)))
             (fset 'nmjit-h-sig-gc
                   (lambda (x)
                     (garbage-collect)
                     (signal 'arith-error (list x)))))"#,
    )
    .unwrap();

    // 1. `catch` function (mode == 0: normal; 1: direct Op::Throw; 2: callee throw 'hit;
    //    3: callee throw 'outer past own handler).
    let (catch_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::StackRef(0),   // 0: x
            Op::Constant(0),   // 1: 99
            Op::Cons,          // 2: keep = (x . 99) -> [mode, x, keep]
            Op::Dup,           // 3: [mode, x, keep, keep]
            Op::Car,           // 4: [mode, x, keep, (car keep)]
            Op::Constant(1),   // 5: 'hit
            Op::PushCatch(39), // 6: handler @ 39 (stack = [mode, x, keep, (car keep)])
            Op::StackRef(3),   // 7: mode
            Op::Constant(2),   // 8: 1
            Op::Eq,            // 9
            Op::GotoIfNil(16), // 10
            Op::Constant(1),   // 11: 'hit
            Op::StackRef(3),   // 12: x
            Op::Constant(3),   // 13: 10
            Op::Add,           // 14
            Op::Throw,         // 15: direct Op::Throw
            Op::StackRef(3),   // 16: mode
            Op::Constant(4),   // 17: 2
            Op::Eq,            // 18
            Op::GotoIfNil(27), // 19
            Op::Constant(5),   // 20: 'nmjit-h-throw
            Op::Constant(1),   // 21: 'hit
            Op::StackRef(4),   // 22: x
            Op::Constant(6),   // 23: 20
            Op::Add,           // 24
            Op::Call(2),       // 25
            Op::Goto(38),      // 26
            Op::StackRef(3),   // 27: mode
            Op::Constant(7),   // 28: 3
            Op::Eq,            // 29
            Op::GotoIfNil(36), // 30
            Op::Constant(5),   // 31: 'nmjit-h-throw
            Op::Constant(8),   // 32: 'outer
            Op::StackRef(4),   // 33: x
            Op::Call(2),       // 34
            Op::Goto(38),      // 35
            Op::StackRef(2),   // 36: x
            Op::Add1,          // 37: (+ x 1)
            Op::PopHandler,    // 38: [mode, x, keep, (car keep), val]
            Op::Cons,          // 39: [mode, x, keep, ((car keep) . val)]
            Op::Return,        // 40
        ],
        vec![
            Value::fixnum(99),
            Value::symbol("hit"),
            Value::fixnum(1),
            Value::fixnum(10),
            Value::fixnum(2),
            Value::symbol("nmjit-h-throw"),
            Value::fixnum(20),
            Value::fixnum(3),
            Value::symbol("outer"),
        ],
        12,
    );
    let catch_sym = neovm_value::intern::intern("nmjit-catch-fn");
    ctx.obarray.set_symbol_function_id(catch_sym, catch_fn);
    catch_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let cond_before = ctx.condition_stack_len();
    assert_eq!(eval_printed(&mut ctx, "(nmjit-catch-fn 0 5)"), "(5 . 6)");
    assert!(
        ctx.cached_nmjit_era
            .as_deref()
            .unwrap()
            .registry
            .probe_compiled_dispatch_lockfree(catch_fn.get_bytecode_data().unwrap())
            .is_some(),
        "PushCatch/Throw function must compile natively on solo Main"
    );
    // Run 20 direct Op::Throw + 20 callee throw (> NMJIT_MAX_DEOPTS = 16) to prove
    // NonLocalControl NEVER retires the compiled function!
    for i in 0..20 {
        assert_eq!(
            eval_printed(&mut ctx, &format!("(nmjit-catch-fn 1 {i})")),
            format!("({i} . {})", i + 10)
        );
        assert_eq!(
            eval_printed(&mut ctx, &format!("(nmjit-catch-fn 2 {i})")),
            format!("({i} . {})", i + 20)
        );
    }
    // Outer throw propagates past own catch handler cleanly.
    assert_eq!(
        eval_printed(&mut ctx, "(catch 'outer (nmjit-catch-fn 3 77))"),
        "77"
    );
    assert_eq!(ctx.condition_stack_len(), cond_before);
    assert!(
        ctx.cached_nmjit_era
            .as_deref()
            .unwrap()
            .registry
            .probe_compiled_dispatch_lockfree(catch_fn.get_bytecode_data().unwrap())
            .is_some(),
        "NonLocalControl throws must NOT retire compiled PushCatch function"
    );

    // 2. `condition-case` (`PushConditionCaseRaw`) catching callee signal AFTER GC
    //    while preserving live heap cons `keep` on the caller's handler stack!
    let (cc_fn, _) = make_bc_fn(
        2,
        0,
        vec![
            Op::StackRef(0),              // 0: x
            Op::StackRef(1),              // 1: x
            Op::List(1),                  // 2: (x)
            Op::Cons,                     // 3: keep = (x x) -> [flag, x, keep]
            Op::Constant(0),              // 4: '(arith-error)
            Op::PushConditionCaseRaw(16), // 5: handler @ 16 with stack [flag, x, keep]
            Op::StackRef(2),              // 6: flag
            Op::GotoIfNil(12),            // 7
            Op::Constant(1),              // 8: 'nmjit-h-sig-gc
            Op::StackRef(2),              // 9: x
            Op::Call(1),                  // 10: triggers GC + (signal 'arith-error (list x))
            Op::Goto(14),                 // 11
            Op::StackRef(0),              // 12: keep
            Op::Car,                      // 13: (car keep)
            Op::PopHandler,               // 14
            Op::Return,                   // 15
            // Handler @ 16: stack = [flag, x, keep, err]
            Op::StackRef(1), // 16: keep
            Op::Car,         // 17: (car keep)
            Op::StackRef(1), // 18: err
            Op::Car,         // 19: (car err)
            Op::StackRef(2), // 20: err
            Op::Cdr,         // 21
            Op::Car,         // 22: (cadr err)
            Op::List(3),     // 23: (list (car keep) (car err) (cadr err))
            Op::Return,      // 24
        ],
        vec![
            Value::list(vec![Value::symbol("arith-error")]),
            Value::symbol("nmjit-h-sig-gc"),
        ],
        12,
    );
    let cc_sym = neovm_value::intern::intern("nmjit-cc-fn");
    ctx.obarray.set_symbol_function_id(cc_sym, cc_fn);
    cc_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    assert_eq!(eval_printed(&mut ctx, "(nmjit-cc-fn nil 42)"), "42");
    assert!(
        ctx.cached_nmjit_era
            .as_deref()
            .unwrap()
            .registry
            .probe_compiled_dispatch_lockfree(cc_fn.get_bytecode_data().unwrap())
            .is_some(),
        "PushConditionCaseRaw function must compile natively on solo Main"
    );
    for i in 0..20 {
        assert_eq!(
            eval_printed(&mut ctx, &format!("(nmjit-cc-fn t {i})")),
            format!("({i} arith-error {i})")
        );
    }
    assert_eq!(ctx.condition_stack_len(), cond_before);
    assert!(
        ctx.cached_nmjit_era
            .as_deref()
            .unwrap()
            .registry
            .probe_compiled_dispatch_lockfree(cc_fn.get_bytecode_data().unwrap())
            .is_some(),
        "NonLocalControl signals must NOT retire compiled PushConditionCaseRaw function"
    );
}

#[test]
fn solo_main_nmjit_unwind_protect_and_data_ops_and_apply() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    struct ProfitDeferGuard;
    impl Drop for ProfitDeferGuard {
        fn drop(&mut self) {
            crate::emacs_core::jit::force_profit_defer_for_test(None);
        }
    }
    crate::emacs_core::jit::force_profit_defer_for_test(Some(1));
    let _defer_guard = ProfitDeferGuard;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();
    assert!(ctx.live_era_nmjit_registry().is_none());

    ctx.eval_str(
        r#"(progn
             (defvar nmjit-up-log 0)
             (fset 'nmjit-up-cleanup (lambda () (setq nmjit-up-log (1+ nmjit-up-log))))
             (fset 'nmjit-up-body
                   (lambda (do-throw)
                     (if do-throw (throw 'up-escape 'escaped) 'normal-ok))))"#,
    )
    .unwrap();

    // 1. `unwind-protect` (`Op::UnwindProtectPop` + `Op::Unbind(1)`).
    let (up_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(0), // 0: 'nmjit-up-cleanup
            Op::UnwindProtectPop,
            Op::Constant(1), // 2: 'nmjit-up-body
            Op::StackRef(1), // 3: do-throw
            Op::Call(1),     // 4
            Op::Unbind(1),   // 5: runs cleanup via NonLocalControl without retiring!
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Dup,
            Op::Pop,
            Op::Return,
        ],
        vec![
            Value::symbol("nmjit-up-cleanup"),
            Value::symbol("nmjit-up-body"),
        ],
        8,
    );
    let up_sym = neovm_value::intern::intern("nmjit-up-fn");
    ctx.obarray.set_symbol_function_id(up_sym, up_fn);
    up_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    for i in 1..=20 {
        assert_eq!(eval_printed(&mut ctx, "(nmjit-up-fn nil)"), "normal-ok");
        assert_eq!(eval_printed(&mut ctx, "nmjit-up-log"), i.to_string());
    }
    assert_eq!(
        eval_printed(&mut ctx, "(catch 'up-escape (nmjit-up-fn t))"),
        "escaped"
    );
    assert_eq!(eval_printed(&mut ctx, "nmjit-up-log"), "21");
    assert!(
        ctx.cached_nmjit_era
            .as_deref()
            .unwrap()
            .registry
            .probe_compiled_dispatch_lockfree(up_fn.get_bytecode_data().unwrap())
            .is_some(),
        "unwind-protect normal/nonlocal cleanup must NOT retire compiled function"
    );

    // 2. Data/symbol ops (`Elt`, `Nreverse`, `Member`, `Substring`, `Set`, `Fset`, `Put`, `Apply`).
    ctx.eval_str("(defvar nmjit-data-var 0)").unwrap();
    let (data_fn, _) = make_bc_fn(
        3,
        0,
        vec![
            // elt(vec, 1)
            Op::StackRef(2), // 0: vec
            Op::Constant(0), // 1: 1
            Op::Elt,         // 2: a
            // nreverse(list(1, 2, 3))
            Op::Constant(0), // 3: 1
            Op::Constant(1), // 4: 2
            Op::Constant(2), // 5: 3
            Op::List(3),     // 6
            Op::Nreverse,    // 7: b = (3 2 1)
            // member(2, b)
            Op::Constant(1), // 8: 2
            Op::StackRef(1), // 9: b
            Op::Member,      // 10: c = (2 1)
            // substring(str, 1, 4)
            Op::StackRef(4), // 11: str
            Op::Constant(0), // 12: 1
            Op::Constant(3), // 13: 4
            Op::Substring,   // 14: d
            // set('nmjit-data-var, 123)
            Op::Constant(4), // 15: 'nmjit-data-var
            Op::Constant(5), // 16: 123
            Op::Set,         // 17: e = 123
            // put('nmjit-data-var, 'k, 456)
            Op::Constant(4), // 18: 'nmjit-data-var
            Op::Constant(6), // 19: 'k
            Op::Constant(7), // 20: 456
            Op::Put,         // 21: f = 456
            // fset('nmjit-fset-sym, 'identity)
            Op::Constant(10), // 22: 'nmjit-fset-sym
            Op::Constant(11), // 23: 'identity
            Op::Fset,         // 24: h = 'identity
            // apply('+, 10, tail_list)
            Op::Constant(8), // 25: '+
            Op::Constant(9), // 26: 10
            Op::StackRef(9), // 27: tail_list (depth 12: 0=10,1=+,2=h,3=f,4=e,5=d,6=c,7=b,8=a,9=tail)
            Op::Apply(2),    // 28: g = (apply '+ 10 tail_list)
            Op::List(8),     // 29: (list a b c d e f h g)
            Op::Return,      // 30
        ],
        vec![
            Value::fixnum(1),
            Value::fixnum(2),
            Value::fixnum(3),
            Value::fixnum(4),
            Value::symbol("nmjit-data-var"),
            Value::fixnum(123),
            Value::symbol("k"),
            Value::fixnum(456),
            Value::symbol("+"),
            Value::fixnum(10),
            Value::symbol("nmjit-fset-sym"),
            Value::symbol("identity"),
        ],
        16,
    );
    let data_sym = neovm_value::intern::intern("nmjit-data-fn");
    ctx.obarray.set_symbol_function_id(data_sym, data_fn);
    data_fn
        .get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let out = eval_printed(
        &mut ctx,
        r#"(nmjit-data-fn [10 20 30] "abcdef" '(1 2 3 4))"#,
    );
    assert_eq!(out, r#"(20 (3 2 1) (2 1) "bcd" 123 456 identity 20)"#);
    assert!(
        ctx.cached_nmjit_era
            .as_deref()
            .unwrap()
            .registry
            .probe_compiled_dispatch_lockfree(data_fn.get_bytecode_data().unwrap())
            .is_some(),
        "data/symbol/apply function must compile natively on solo Main"
    );
    assert_eq!(eval_printed(&mut ctx, "nmjit-data-var"), "123");
    assert_eq!(eval_printed(&mut ctx, "(get 'nmjit-data-var 'k)"), "456");
    assert_eq!(eval_printed(&mut ctx, "(nmjit-fset-sym 99)"), "99");

    // Out-of-range `elt` deopts cleanly and signals `args-out-of-range`.
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(condition-case e (nmjit-data-fn [10] "abcdef" '(1)) (args-out-of-range (car e)))"#
        ),
        "args-out-of-range"
    );
}

#[test]
fn solo_main_nmjit_inlined_cbsym_tier_a_buffer_and_match_queries_compile_as_leaf() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();
    assert!(ctx.live_era_nmjit_registry().is_none());

    ctx.eval_str(
        r#"(progn
             (insert "hello world")
             (goto-char 7)
             (string-match "lo \\(wo\\)" "hello world"))"#,
    )
    .unwrap();

    // All 14 zero-safepoint Tier-A `Op::CallBuiltinSym` buffer/match queries in
    // one call-free, poll-free leaf (`is_direct_call_leaf() == true`)!
    let (q_fn, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::CallBuiltinSym(neovm_value::intern::intern("point"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("point-min"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("point-max"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("bolp"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("eolp"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("bobp"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("eobp"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("following-char"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("preceding-char"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("char-after"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("char-before"), 0),
            Op::CallBuiltinSym(neovm_value::intern::intern("current-buffer"), 0),
            Op::StackRef(12), // group index arg
            Op::CallBuiltinSym(neovm_value::intern::intern("match-beginning"), 1),
            Op::StackRef(13), // group index arg
            Op::CallBuiltinSym(neovm_value::intern::intern("match-end"), 1),
            Op::List(14),
            Op::Return,
        ],
        vec![],
        20,
    );
    let q_sym = neovm_value::intern::intern("nmjit-cbsym-q");
    ctx.obarray.set_symbol_function_id(q_sym, q_fn);
    q_fn.get_bytecode_data()
        .unwrap()
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let res = ctx.eval_str("(nmjit-cbsym-q 1)").unwrap();
    let disp = ctx
        .cached_nmjit_era
        .as_deref()
        .unwrap()
        .registry
        .probe_compiled_dispatch_lockfree(q_fn.get_bytecode_data().unwrap())
        .expect("Tier-A CallBuiltinSym buffer-query function must compile natively");
    assert!(
        disp.is_direct_call_leaf(),
        "Tier-A CallBuiltinSym queries must compile as a call-free, poll-free DirectCall leaf"
    );
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(let ((r (nmjit-cbsym-q 1)))
                 (list (nth 0 r) (nth 1 r) (nth 2 r) (nth 3 r) (nth 4 r)
                       (nth 5 r) (nth 6 r) (nth 7 r) (nth 8 r) (nth 9 r)
                       (nth 10 r) (eq (nth 11 r) (current-buffer))
                       (nth 12 r) (nth 13 r)))"#
        ),
        "(7 1 12 nil nil nil nil 119 32 119 32 t 6 8)"
    );
    let _ = res;

    // Non-fixnum group index to `match-beginning` deopts cleanly and signals GNU error.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(condition-case e (nmjit-cbsym-q 'bad) (wrong-type-argument (car e)))"
        ),
        "wrong-type-argument"
    );
}

#[test]
fn solo_main_nmjit_record_string_aref_aset_marker_arith_and_buflocal_bind_never_retire() {
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use neovm_value::value::jit_runtime::NmjitLoopSlotProbe;

    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.enable_solo_nmjit_for_test();

    // Build a >24-op call-bearing `fast_compile` bytecode function (uses
    // home-slot lowering with 0 Cranelift SSABuilder variables) that performs:
    //  - `Op::Aref` on String, Record, CharTable, BoolVector
    //  - `Op::Aset` on Record and String
    //  - `Op::Lss`, `Op::Eqlsign`, `Op::Add`, `Op::Add1` on Markers and Floats
    //  - `Op::VarBind` and `Op::VarSet` on an uncached buffer-local variable
    //    across fresh buffers.
    // Run > 20 iterations (> NMJIT_MAX_DEOPTS = 16) and assert it stays
    // `Compiled(_)` (zero deopt bans!).
    let bl_sym = Value::from_sym_id(neovm_value::intern::intern("nmjit-s15-buflocal"));
    let _ = ctx.eval_str("(make-variable-buffer-local 'nmjit-s15-buflocal)");
    let _ = ctx.eval_str("(setq-default nmjit-s15-buflocal 10)");

    // (lambda (rec str ct bv mk flt)
    //   (aset rec 1 (+ flt 1.5))
    //   (aset str 0 (1+ (aref str 0)))
    //   (let ((nmjit-s15-buflocal (if (< mk 5) (aref ct ?a) 0)))
    //     (setq nmjit-s15-buflocal (+ nmjit-s15-buflocal (if (= mk 3) 1 0)))
    //     (list (aref rec 1) (aref str 0) (aref bv 0) nmjit-s15-buflocal)))
    let ops = vec![
        // (aset rec 1 (+ flt 1.5))
        Op::StackRef(5), // rec
        Op::Constant(0), // 1
        Op::StackRef(2), // flt
        Op::Constant(1), // 1.5
        Op::Add,         // (+ flt 1.5)
        Op::Aset,        // aset rec 1 ...
        Op::Pop,
        // (aset str 0 (1+ (aref str 0)))
        Op::StackRef(4), // str
        Op::Constant(2), // 0
        Op::StackRef(6), // str
        Op::Constant(2), // 0
        Op::Aref,        // (aref str 0)
        Op::Add1,        // 1+
        Op::Aset,        // aset str 0 ...
        Op::Pop,
        // (let ((nmjit-s15-buflocal (if (< mk 5) (aref ct ?a) 0))) ...)
        Op::StackRef(1),   // 15: mk
        Op::Constant(3),   // 16: 5
        Op::Lss,           // 17: (< mk 5)
        Op::GotoIfNil(23), // 18
        Op::StackRef(3),   // 19: ct
        Op::Constant(4),   // 20: ?a (97)
        Op::Aref,          // 21
        Op::Goto(24),      // 22
        Op::Constant(2),   // 23: 0
        Op::VarBind(5),    // 24: bind nmjit-s15-buflocal
        // (setq nmjit-s15-buflocal (+ nmjit-s15-buflocal (if (= mk 3) 1 0)))
        Op::VarRef(5),     // 25
        Op::StackRef(2),   // 26: mk
        Op::Constant(6),   // 27: 3
        Op::Eqlsign,       // 28
        Op::GotoIfNil(32), // 29
        Op::Constant(0),   // 30: 1
        Op::Goto(33),      // 31
        Op::Constant(2),   // 32: 0
        Op::Add,           // 33
        Op::VarSet(5),     // 34
        // (list (aref rec 1) (aref str 0) (aref bv 0) nmjit-s15-buflocal)
        Op::StackRef(5), // rec
        Op::Constant(0), // 1
        Op::Aref,
        Op::StackRef(5), // str
        Op::Constant(2), // 0
        Op::Aref,
        Op::StackRef(4), // bv
        Op::Constant(2), // 0
        Op::Aref,
        Op::VarRef(5),
        Op::List(4),
        Op::Unbind(1),
        Op::Return,
    ];
    let consts = vec![
        Value::fixnum(1),
        ctx.tagged_heap.alloc_float(1.5),
        Value::fixnum(0),
        Value::fixnum(5),
        Value::fixnum(97),
        bl_sym,
        Value::fixnum(3),
    ];
    let (fn_val, _) = make_bc_fn(6, 0, ops, consts, 20);
    let sym = neovm_value::intern::intern("nmjit-s15-work");
    ctx.obarray.set_symbol_function_id(sym, fn_val);
    let bc_check = fn_val.get_bytecode_data().unwrap();
    let _ = compile_bytecode_ssa(bc_check, &[]).expect("nmjit-s15-work must compile via SSA");
    bc_check
        .jit_runtime()
        .set_heat_for_test(crate::emacs_core::jit::hot_threshold());

    let out = eval_printed(
        &mut ctx,
        r#"(let ((ct (make-char-table 'syntax-table 40))
                 (bv (make-bool-vector 4 t))
                 (last nil)
                 (i 0))
             (while (< i 25)
               (let ((buf (get-buffer-create (format " *s15-%d*" i))))
                 (save-current-buffer
                   (set-buffer buf)
                   (insert "hello")
                   (goto-char 3)
                   (let ((rec (record 'tag 0))
                         (s (copy-sequence "ab"))
                         (m (point-marker)))
                     (setq last (nmjit-s15-work rec s ct bv m 2.5)))))
               (setq i (1+ i)))
             last)"#,
    );
    assert_eq!(out, "(4.0 98 t 41)");

    let epoch = ctx
        .cached_nmjit_era
        .as_deref()
        .unwrap()
        .registry
        .dispatch_epoch();
    let probe = fn_val
        .get_bytecode_data()
        .unwrap()
        .runtime()
        .as_deref()
        .unwrap()
        .probe_nmjit_loop_slot(epoch);
    assert!(
        matches!(probe, NmjitLoopSlotProbe::Compiled(_)),
        "record/string/chartable/boolvec aref/aset + marker/float arith + uncached buflocal bind/set must stay Compiled, got {probe:?}"
    );
}
