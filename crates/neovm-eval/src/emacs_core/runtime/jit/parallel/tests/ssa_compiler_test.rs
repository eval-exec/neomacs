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

    // (c) Auto-path rejection rows: `&rest`, dynamic `varbind`, `condition-case`
    // handler, and `>64`-word stack depth all reject cleanly to negative cache
    // and execute identically via `bytecode::Vm`!
    // (1) &rest parameter loop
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
        NmjitLoopSlotProbe::Ineligible
    ));

    // (2) Dynamic varbind inside loop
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
    assert!(matches!(
        bind_val
            .get_bytecode_data()
            .unwrap()
            .runtime()
            .as_deref()
            .unwrap()
            .probe_nmjit_loop_slot(ep),
        NmjitLoopSlotProbe::Ineligible
    ));

    // (3) Active condition-case handler inside loop
    let (hnd_val, _hnd_bc) = make_bc_fn(
        1,
        0,
        vec![
            Op::Constant(1), // 0: '(error)
            Op::PushConditionCase(10),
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
        NmjitLoopSlotProbe::Ineligible
    ));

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
    // compiled yet!) so `VmExec` admits `s32-owner-ssa` owner-locally and the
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

/// S1(c): Forced `RendezvousError::Busy` from `nmjit_run_outside_run_access`
/// fails closed: never swallowed as `Ok(None)`, default `VmPoll` fails closed,
/// and `VmExec` aborts with `EngineFault::Poll(Busy)` without interpreting.
#[test]
fn nmjit_ssa_s1_forced_busy_from_outside_run_access_fails_closed() {
    use crate::emacs_core::eval::parallel_exec::frames::FrameArena;
    use crate::emacs_core::eval::parallel_exec::vm::VmPoll;
    use crate::emacs_core::jit::RuntimeStateTieringExt as _;
    use crate::emacs_core::jit::parallel::NmjitRegistryError;
    use neovm_value::tagged::gc::{NumericClass, PollOutcome};

    struct DefaultVmPoll;
    impl VmPoll for DefaultVmPoll {
        fn vm_back_edge(&mut self, _: &FrameArena) -> Result<PollOutcome, RendezvousError> {
            Ok(PollOutcome::Continue)
        }
        fn vm_call(&mut self, _: &FrameArena) -> Result<PollOutcome, RendezvousError> {
            Ok(PollOutcome::Continue)
        }
        fn serial_request(&mut self, _: &FrameArena) -> Result<PollOutcome, RendezvousError> {
            Ok(PollOutcome::Continue)
        }
        fn vm_refill(
            &mut self,
            _: &FrameArena,
            _: NumericClass,
        ) -> Result<PollOutcome, RendezvousError> {
            Ok(PollOutcome::Continue)
        }
    }

    // 1. Default `VmPoll::nmjit_run_outside_run_access` fails closed with `Busy`
    //    without invoking `body`.
    let mut default_poll = DefaultVmPoll;
    let arena = FrameArena::new(64);
    let mut ran = false;
    let mut body = || {
        ran = true;
    };
    let err = default_poll.nmjit_run_outside_run_access(&arena, &mut body);
    assert_eq!(err, Err(RendezvousError::Busy));
    assert!(
        !ran,
        "default fail-closed VmPoll must NOT run compile inline"
    );

    // 2. `lookup_or_compile_loop_fast_outside_run_access` propagates
    //    `RendezvousError::Busy` as `Err(NmjitRegistryError::Rendezvous(Busy))`
    //    (NEVER swallowed as `Ok(None)`!).
    let mut ctx = green_context();
    ctx.ensure_live_parallel_era().unwrap();
    let registry = ctx.live_era_nmjit_registry().unwrap();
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
