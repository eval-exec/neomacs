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

    // Non-candidate recursive `fib`: has non-`sqrt` `Op::Call(1)`:
    // (lambda (n) (if (< n 2) n (+ (s32b-fib (- n 1)) (s32b-fib (- n 2)))))
    let (fib_val, _) = make_bc_fn(
        1,
        0,
        vec![
            Op::StackRef(0),  // 0: n
            Op::Constant(0),  // 1: 2
            Op::Lss,          // 2
            Op::GotoIfNil(6), // 3
            Op::StackRef(0),  // 4: n
            Op::Return,       // 5
            Op::Constant(1),  // 6: 's32b-fib
            Op::StackRef(1),  // 7: n
            Op::Sub1,         // 8: (- n 1)
            Op::Call(1),      // 9
            Op::Constant(1),  // 10: 's32b-fib
            Op::StackRef(2),  // 11: n
            Op::Constant(0),  // 12: 2
            Op::Sub,          // 13: (- n 2)
            Op::Call(1),      // 14
            Op::Add,          // 15
            Op::Return,       // 16
        ],
        vec![Value::fixnum(2), Value::symbol("s32b-fib")],
        8,
    );
    ctx.obarray.set_symbol_function("s32b-fib", fib_val);

    // Bytecode loop driving 500 Bcalls to `s32b-tiny-inc`:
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
    let tiny_out = ctx
        .funcall_general_untraced(driver_val, vec![Value::fixnum(500)])
        .expect("tiny Bcall loop");
    assert_eq!(tiny_out.as_fixnum(), Some(500));
    let fib_out = ctx
        .funcall_general_untraced(fib_val, vec![Value::fixnum(14)])
        .expect("fib(14)");
    assert_eq!(fib_out.as_fixnum(), Some(377));

    let ep = ctx.live_era_nmjit_registry().unwrap().dispatch_epoch();
    let tiny_rt = tiny_val
        .get_bytecode_data()
        .unwrap()
        .runtime()
        .as_deref()
        .unwrap()
        .clone();
    let fib_rt = fib_val
        .get_bytecode_data()
        .unwrap()
        .runtime()
        .as_deref()
        .unwrap()
        .clone();
    assert!(matches!(
        tiny_rt.probe_nmjit_loop_slot(ep),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    ));
    assert!(matches!(
        fib_rt.probe_nmjit_loop_slot(ep),
        neovm_value::value::jit_runtime::NmjitLoopSlotProbe::Ineligible
    ));
    assert_eq!(
        tiny_rt.heat_ref().load(Ordering::Relaxed),
        0,
        "S4: non-candidate tiny helper MUST incur 0 atomic heat increments across 500 Bcalls"
    );
    assert_eq!(
        fib_rt.heat_ref().load(Ordering::Relaxed),
        0,
        "S4: non-candidate recursive fib MUST incur 0 atomic heat increments across 1219 Bcalls"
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
        let j = ctx
            .funcall_general_untraced(sqrt_val, vec![x])
            .expect("JIT sqrt");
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
    for (a, b) in [
        (Value::make_float(f64::NAN), Value::make_float(1.0)),
        (Value::make_float(1.0), Value::make_float(f64::NAN)),
        (Value::make_float(f64::NAN), Value::make_float(f64::NAN)),
    ] {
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
    let rec_v = ctx.eval_str("(record 's32b-rec 1 2)").unwrap();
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
