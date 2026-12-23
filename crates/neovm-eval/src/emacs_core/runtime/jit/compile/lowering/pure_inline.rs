//! Inline lowering of small, proven-pure lexical bytecode callees at
//! speculated `Op::Call(nargs)` sites (JIT-only, never AOT).
//!
//! When a speculated bytecode callee (including `&optional`-parameter helpers
//! such as `org-element-type` called with omitted optional arguments) is
//! proven observation-free along every path reachable for `nargs` — strictly
//! forward CFG, zero calls, zero allocations, zero dynamic bindings/handlers,
//! zero variable accesses, and immediate-only constants — we lower its
//! reachable basic blocks directly at the call site behind the same entry
//! guards as `neovm_jit_call_spec` (function epoch,
//! `BYTECODE_CONSTANTS_MUTATION_EPOCH`, attention, async attention,
//! `debug-on-next-call`, eval depth, bytecode stack budget, and
//! `symbols-with-pos-enabled` when `symbolp`/`eq` is reachable). Any guard
//! failure or non-cons `car`/`cdr` bounces directly to the site's unchanged
//! `neovm_jit_call_spec` fallback block.
//!
//! Threading: plans are immutable compile-local Rust data; the expected
//! bytecode object is rooted in the caller leaf's `reloc_data` so its address
//! can never suffer GC ABA reuse while the leaf lives.

use super::*;
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::opcode::Op;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::vm::{BC_STACK_POSITION_LIMIT, bytecode_frame_bytes};
use crate::emacs_core::jit::RuntimeStateTieringExt;
use crate::emacs_core::jit::compile::param_shape::JitParamShape;

/// Maximum bytecode op count eligible for inline pure-callee lowering.
const MAX_PURE_INLINE_OPS: usize = 48;

/// Maximum native parameter slots (required + optional) admitted.
const MAX_PURE_INLINE_ARITY: usize = 7;

/// Compile-time abstract value for omitted `&optional` constant-nil folding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbstractSlot {
    Unknown,
    KnownNil,
}

/// Folded branch outcome for conditional jumps on a `KnownNil` operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FoldedBranch {
    None,
    /// Unconditionally jump to `target` (popping operand if `pop` is true).
    AlwaysTarget {
        target: usize,
        pop: bool,
    },
    /// Unconditionally fall through to `pc + 1` (popping operand if `pop` is true).
    AlwaysFallthrough {
        pop: bool,
    },
}

/// Verified compile-local plan for inlining a warm, pure-for-`nargs` lexical
/// bytecode callee directly at a speculated `Op::Call(nargs)` site.
pub(in super::super) struct PureBytecodeInlinePlan<'a> {
    ops: &'a [Op],
    constants: &'a [Value],
    nonrest: usize,
    nargs: usize,
    frame_bytes: usize,
    reachable: Vec<bool>,
    is_leader: Vec<bool>,
    depths: Vec<usize>,
    folded: Vec<FoldedBranch>,
    needs_swp_guard: bool,
    max_depth: usize,
}

#[deny(clippy::wildcard_enum_match_arm)]
fn op_is_pure_inlineable(op: &Op) -> bool {
    match op {
        Op::Constant(_)
        | Op::Nil
        | Op::True
        | Op::Pop
        | Op::Dup
        | Op::StackRef(_)
        | Op::StackSet(_)
        | Op::DiscardN(_)
        | Op::Goto(_)
        | Op::GotoIfNil(_)
        | Op::GotoIfNotNil(_)
        | Op::GotoIfNilElsePop(_)
        | Op::GotoIfNotNilElsePop(_)
        | Op::Return
        | Op::Null
        | Op::Not
        | Op::Consp
        | Op::Listp
        | Op::Symbolp
        | Op::Stringp
        | Op::Integerp
        | Op::Numberp
        | Op::Eq
        | Op::Car
        | Op::Cdr
        | Op::CarSafe
        | Op::CdrSafe => true,
        Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Rem
        | Op::Add1
        | Op::Sub1
        | Op::Negate
        | Op::Eqlsign
        | Op::Lss
        | Op::Gtr
        | Op::Leq
        | Op::Geq
        | Op::Max
        | Op::Min
        | Op::VarRef(..)
        | Op::VarSet(..)
        | Op::VarBind(..)
        | Op::Unbind(..)
        | Op::Call(..)
        | Op::Apply(..)
        | Op::Switch
        | Op::Cons
        | Op::List(..)
        | Op::Length
        | Op::Nth
        | Op::Nthcdr
        | Op::Setcar
        | Op::Setcdr
        | Op::Elt
        | Op::Nconc
        | Op::Nreverse
        | Op::Member
        | Op::Memq
        | Op::Assq
        | Op::Equal
        | Op::Concat(..)
        | Op::Substring
        | Op::StringEqual
        | Op::StringLessp
        | Op::Aref
        | Op::Aset
        | Op::SymbolValue
        | Op::SymbolFunction
        | Op::Set
        | Op::Fset
        | Op::Get
        | Op::Put
        | Op::PushConditionCase(..)
        | Op::PushConditionCaseRaw(..)
        | Op::PushCatch(..)
        | Op::PopHandler
        | Op::UnwindProtectPop
        | Op::Throw
        | Op::SaveCurrentBuffer
        | Op::SaveExcursion
        | Op::SaveRestriction
        | Op::SaveWindowExcursion
        | Op::MakeClosure(..)
        | Op::CallBuiltin(..)
        | Op::CallBuiltinSym(..)
        | Op::TrapOutOfRangeConstant(..) => false,
    }
}

impl PureBytecodeInlinePlan<'static> {
    /// Attempt to build a pure inline plan for speculated callee `expected_bits`
    /// called with `nargs` arguments.
    ///
    /// # Safety
    /// `expected_bits` must be a valid tagged `Value` word from the caller's
    /// compile-time speculated bytecode binding.
    pub(in super::super) unsafe fn try_build(expected_bits: u64, nargs: usize) -> Option<Self> {
        if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() != 0 {
            return None;
        }
        // SAFETY: caller guarantees `expected_bits` is a valid tagged `Value`.
        let expected = unsafe { Value::from_bits(expected_bits as usize) };
        if expected.bytecode_constants_mutated() {
            return None;
        }
        let bc = expected.bytecode_data_if_materialized()?;
        // Only inline callees that have actually executed (matching `inline.rs`
        // and keeping cold synthetic test callees on `neovm_jit_call_spec`).
        if bc.jit_runtime().heat() == 0 {
            return None;
        }
        if !bc.lexical() || bc.env().is_some() || bc.jit_runtime().patched_prefix() != 0 {
            return None;
        }
        let params = JitParamShape::try_from(bc).ok()?;
        if matches!(
            params.rest(),
            crate::emacs_core::bytecode::RestSlot::Present
        ) || nargs < params.required()
            || nargs > params.nonrest()
            || params.nonrest() > MAX_PURE_INLINE_ARITY
        {
            return None;
        }
        let ops = bc.executable_ops();
        if ops.is_empty() || ops.len() > MAX_PURE_INLINE_OPS {
            return None;
        }
        let frame_bytes = bytecode_frame_bytes(bc.max_stack().get());
        if frame_bytes == 0 || frame_bytes > BC_STACK_POSITION_LIMIT {
            return None;
        }
        let constants = bc.constants();
        let nonrest = params.nonrest();

        let mut states: Vec<Option<Vec<AbstractSlot>>> = vec![None; ops.len()];
        let mut init = Vec::with_capacity(nonrest);
        init.resize(nargs, AbstractSlot::Unknown);
        init.resize(nonrest, AbstractSlot::KnownNil);
        states[0] = Some(init);
        let mut work = vec![0usize];
        let mut folded = vec![FoldedBranch::None; ops.len()];
        let mut needs_swp_guard = false;
        let mut max_depth = nonrest;

        let flow = |target: usize,
                    incoming: &[AbstractSlot],
                    states: &mut [Option<Vec<AbstractSlot>>],
                    work: &mut Vec<usize>|
         -> bool {
            if target >= states.len() {
                return false;
            }
            match &mut states[target] {
                None => {
                    states[target] = Some(incoming.to_vec());
                    work.push(target);
                    true
                }
                Some(existing) => {
                    if existing.len() != incoming.len() {
                        return false;
                    }
                    let mut changed = false;
                    for (e, &inc) in existing.iter_mut().zip(incoming.iter()) {
                        if *e == AbstractSlot::KnownNil && inc != AbstractSlot::KnownNil {
                            *e = AbstractSlot::Unknown;
                            changed = true;
                        }
                    }
                    if changed {
                        work.push(target);
                    }
                    true
                }
            }
        };

        while let Some(pc) = work.pop() {
            let op = &ops[pc];
            if !op_is_pure_inlineable(op) {
                return None;
            }
            let mut stack = states[pc].clone()?;
            max_depth = max_depth.max(stack.len());
            let check_forward = |t: u32| -> Option<usize> {
                let t = t as usize;
                (t > pc && t < ops.len()).then_some(t)
            };
            match *op {
                Op::Constant(idx) => {
                    let v = *constants.get(idx as usize)?;
                    if super::super::value_needs_jit_gc_root(v) {
                        return None;
                    }
                    let slot = if v.is_nil() {
                        AbstractSlot::KnownNil
                    } else {
                        AbstractSlot::Unknown
                    };
                    stack.push(slot);
                    max_depth = max_depth.max(stack.len());
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Nil => {
                    stack.push(AbstractSlot::KnownNil);
                    max_depth = max_depth.max(stack.len());
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::True => {
                    stack.push(AbstractSlot::Unknown);
                    max_depth = max_depth.max(stack.len());
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Pop => {
                    stack.pop()?;
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Dup => {
                    let &top = stack.last()?;
                    stack.push(top);
                    max_depth = max_depth.max(stack.len());
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::StackRef(n) => {
                    let idx = stack.len().checked_sub(n as usize + 1)?;
                    let val = stack[idx];
                    stack.push(val);
                    max_depth = max_depth.max(stack.len());
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::StackSet(n) => {
                    let top = stack.pop()?;
                    if n > 0 {
                        let idx = stack.len().checked_sub(n as usize)?;
                        stack[idx] = top;
                    }
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::DiscardN(raw) => {
                    let n = (raw & 0x7f) as usize;
                    let keep_top = (raw & 0x80) != 0;
                    if keep_top {
                        let top = stack.pop()?;
                        if stack.len() < n {
                            return None;
                        }
                        stack.truncate(stack.len() - n);
                        stack.push(top);
                    } else {
                        if stack.len() < n {
                            return None;
                        }
                        stack.truncate(stack.len() - n);
                    }
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Null
                | Op::Not
                | Op::Consp
                | Op::Listp
                | Op::Stringp
                | Op::Integerp
                | Op::Numberp
                | Op::Car
                | Op::Cdr
                | Op::CarSafe
                | Op::CdrSafe => {
                    stack.pop()?;
                    stack.push(AbstractSlot::Unknown);
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Symbolp => {
                    needs_swp_guard = true;
                    stack.pop()?;
                    stack.push(AbstractSlot::Unknown);
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Eq => {
                    needs_swp_guard = true;
                    if stack.len() < 2 {
                        return None;
                    }
                    stack.truncate(stack.len() - 2);
                    stack.push(AbstractSlot::Unknown);
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Goto(t) => {
                    let target = check_forward(t)?;
                    if !flow(target, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::GotoIfNil(t) => {
                    let target = check_forward(t)?;
                    let cond = stack.pop()?;
                    if !flow(target, &stack, &mut states, &mut work) {
                        return None;
                    }
                    if cond == AbstractSlot::KnownNil {
                        folded[pc] = FoldedBranch::AlwaysTarget { target, pop: true };
                    } else {
                        folded[pc] = FoldedBranch::None;
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            return None;
                        }
                    }
                }
                Op::GotoIfNotNil(t) => {
                    let target = check_forward(t)?;
                    let cond = stack.pop()?;
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                    if cond == AbstractSlot::KnownNil {
                        folded[pc] = FoldedBranch::AlwaysFallthrough { pop: true };
                    } else {
                        folded[pc] = FoldedBranch::None;
                        if !flow(target, &stack, &mut states, &mut work) {
                            return None;
                        }
                    }
                }
                Op::GotoIfNilElsePop(t) => {
                    let target = check_forward(t)?;
                    let &cond = stack.last()?;
                    if !flow(target, &stack, &mut states, &mut work) {
                        return None;
                    }
                    if cond == AbstractSlot::KnownNil {
                        folded[pc] = FoldedBranch::AlwaysTarget { target, pop: false };
                    } else {
                        folded[pc] = FoldedBranch::None;
                        stack.pop()?;
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            return None;
                        }
                    }
                }
                Op::GotoIfNotNilElsePop(t) => {
                    let target = check_forward(t)?;
                    let &cond = stack.last()?;
                    if cond == AbstractSlot::KnownNil {
                        folded[pc] = FoldedBranch::AlwaysFallthrough { pop: true };
                    } else {
                        folded[pc] = FoldedBranch::None;
                        if !flow(target, &stack, &mut states, &mut work) {
                            return None;
                        }
                    }
                    stack.pop()?;
                    if !flow(pc + 1, &stack, &mut states, &mut work) {
                        return None;
                    }
                }
                Op::Return => {
                    if stack.is_empty() {
                        return None;
                    }
                }
                _ => return None,
            }
        }

        let mut reachable = vec![false; ops.len()];
        let mut depths = vec![0usize; ops.len()];
        for (pc, st) in states.iter().enumerate() {
            if let Some(s) = st {
                reachable[pc] = true;
                depths[pc] = s.len();
            }
        }

        // Compute true basic-block leaders so straight-line sequences stay in
        // a single Cranelift block without redundant per-op jumps.
        let mut is_leader = vec![false; ops.len()];
        is_leader[0] = true;
        for (pc, op) in ops.iter().enumerate() {
            if !reachable[pc] {
                continue;
            }
            match *op {
                Op::Goto(t) => {
                    is_leader[t as usize] = true;
                    if pc + 1 < ops.len() && reachable[pc + 1] {
                        is_leader[pc + 1] = true;
                    }
                }
                Op::GotoIfNil(t)
                | Op::GotoIfNotNil(t)
                | Op::GotoIfNilElsePop(t)
                | Op::GotoIfNotNilElsePop(t) => match folded[pc] {
                    FoldedBranch::AlwaysTarget { target, .. } => {
                        is_leader[target] = true;
                        if pc + 1 < ops.len() && reachable[pc + 1] {
                            is_leader[pc + 1] = true;
                        }
                    }
                    FoldedBranch::AlwaysFallthrough { .. } => {}
                    FoldedBranch::None => {
                        is_leader[t as usize] = true;
                        if pc + 1 < ops.len() && reachable[pc + 1] {
                            is_leader[pc + 1] = true;
                        }
                    }
                },
                Op::Return => {
                    if pc + 1 < ops.len() && reachable[pc + 1] {
                        is_leader[pc + 1] = true;
                    }
                }
                _ => {}
            }
        }

        Some(Self {
            ops,
            constants,
            nonrest,
            nargs,
            frame_bytes,
            reachable,
            is_leader,
            depths,
            folded,
            needs_swp_guard,
            max_depth,
        })
    }
}

/// Emit the shared entry guards for an inline pure-bytecode site, branching to
/// the returned `miss` block on any failure. Leaves builder in the guarded
/// continuation block.
fn emit_pure_inline_guards(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    slot: ClifValue,
    frame_bytes: usize,
    needs_swp_guard: bool,
) -> Block {
    use super::super::jit_layout::{
        CONTEXT_ATTENTION_OFFSET, CONTEXT_BYTECODE_STACK_POSITION_OFFSET, CONTEXT_DEPTH_OFFSET,
        CONTEXT_MAX_DEPTH_OFFSET, DISPATCH_DEBUG_FWD_OFFSET, DISPATCH_FUNCTION_EPOCH_OFFSET,
    };
    use neovm_value::forward::LISP_BOOL_FWD_VALUE_OFFSET;

    let flags = MemFlagsData::trusted();
    let slot_epoch_off = super::super::spec_slot::SPEC_SLOT_EPOCH_OFFSET;
    let miss = fb.create_block();
    if super::super::jit_cold_exits_on() {
        fb.set_cold_block(miss);
    }
    let armed = fb.create_block();
    let vmctx = fb.use_var(rt.vmctx_var);
    let dispatch = super::super::jit_layout::emit_dispatch_cells_base(fb, vmctx);

    let epoch = fb.ins().load(
        types::I64,
        flags,
        dispatch,
        DISPATCH_FUNCTION_EPOCH_OFFSET as i32,
    );
    let armed_epoch = fb
        .ins()
        .load(types::I64, flags, slot, slot_epoch_off as i32);
    let epoch_ok = fb.ins().icmp(IntCC::Equal, epoch, armed_epoch);

    let const_epoch_addr = fb.ins().iconst(
        rt.ptr_ty,
        neovm_value::tagged::mutate::bytecode_constants_mutation_epoch_addr() as i64,
    );
    let const_epoch = fb.ins().load(types::I64, flags, const_epoch_addr, 0);

    let attention = fb
        .ins()
        .uload32(flags, vmctx, CONTEXT_ATTENTION_OFFSET as i32);
    let attention = band_imm_p(
        fb,
        attention,
        i64::from(crate::emacs_core::eval::AttentionMask::SPEC_SUBR.bits()),
    );
    let async_addr = fb.ins().iconst(
        rt.ptr_ty,
        crate::emacs_core::eval::ASYNC_ATTENTION.addr() as i64,
    );
    let async_word = fb.ins().uload32(flags, async_addr, 0);

    let cell = fb
        .ins()
        .load(rt.ptr_ty, flags, dispatch, DISPATCH_DEBUG_FWD_OFFSET as i32);
    let debug = super::super::atomic_forward::load_bool(fb, cell, LISP_BOOL_FWD_VALUE_OFFSET);

    let depth = fb
        .ins()
        .load(types::I64, flags, vmctx, CONTEXT_DEPTH_OFFSET as i32);
    let max_depth = fb
        .ins()
        .load(types::I64, flags, vmctx, CONTEXT_MAX_DEPTH_OFFSET as i32);
    let at_depth_limit = fb
        .ins()
        .icmp(IntCC::UnsignedGreaterThanOrEqual, depth, max_depth);
    let at_depth_limit = fb.ins().uextend(types::I64, at_depth_limit);

    let bc_pos = fb.ins().load(
        types::I64,
        flags,
        vmctx,
        CONTEXT_BYTECODE_STACK_POSITION_OFFSET as i32,
    );
    let max_pos = (BC_STACK_POSITION_LIMIT - frame_bytes) as i64;
    let over_bc_stack = icmp_imm_p(fb, IntCC::UnsignedGreaterThan, bc_pos, max_pos);
    let over_bc_stack = fb.ins().uextend(types::I64, over_bc_stack);

    let mut set = fb.ins().bor(const_epoch, attention);
    set = fb.ins().bor(set, async_word);
    set = fb.ins().bor(set, debug);
    set = fb.ins().bor(set, at_depth_limit);
    set = fb.ins().bor(set, over_bc_stack);

    if needs_swp_guard {
        let swp = fb.ins().uload8(
            types::I64,
            flags,
            vmctx,
            core::mem::offset_of!(crate::emacs_core::eval::Context, symbols_with_pos_enabled)
                as i32,
        );
        set = fb.ins().bor(set, swp);
    }

    let clear = icmp_imm_p(fb, IntCC::Equal, set, 0);
    let ok = fb.ins().band(epoch_ok, clear);
    fb.ins().brif(ok, armed, &[], miss, &[]);
    fb.switch_to_block(armed);
    fb.seal_block(armed);
    miss
}

/// Lower a speculated `Op::Call(nargs)` to an inline pure bytecode callee
/// diamond with `neovm_jit_call_spec` as its cold `miss` fallback.
#[allow(clippy::too_many_arguments)]
pub(super) fn lower_pure_bytecode_inline_site(
    fb: &mut FunctionBuilder,
    pc: usize,
    rt: &RtCtx,
    plan: &PureBytecodeInlinePlan<'_>,
    sym_v: ClifValue,
    expected: u64,
    slot_ptr: i64,
    stack: &mut Vec<ClifValue>,
    reps: &[SlotRep],
    signal_exit: &mut Option<Block>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    deopt_sites: &mut Vec<PendingDeopt>,
) -> Result<(), CompileError> {
    let nargs = plan.nargs;
    let args_at = stack.len() - nargs;
    let args: SmallVec<[ClifValue; 7]> = stack[args_at..].iter().copied().collect();
    stack.truncate(args_at - 1);

    let slot_v = fb.ins().iconst(types::I64, slot_ptr);
    let miss = emit_pure_inline_guards(fb, rt, slot_v, plan.frame_bytes, plan.needs_swp_guard);

    let merge = fb.create_block();
    let res_var = fb.declare_var(types::I64);
    let slot_vars: Vec<Variable> = (0..plan.max_depth)
        .map(|_| fb.declare_var(types::I64))
        .collect();

    let nil_val = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
    for (i, &arg) in args.iter().enumerate() {
        fb.def_var(slot_vars[i], arg);
    }
    for i in nargs..plan.nonrest {
        fb.def_var(slot_vars[i], nil_val);
    }

    // Only allocate Cranelift blocks for true reachable leaders (`pc > 0`);
    // leader `0` runs directly inside the guarded `armed` continuation block!
    let mut leader_blocks: Vec<Option<Block>> = vec![None; plan.ops.len()];
    for cpc in 1..plan.ops.len() {
        if plan.reachable[cpc] && plan.is_leader[cpc] {
            leader_blocks[cpc] = Some(fb.create_block());
        }
    }

    let sync_to_vars = |fb: &mut FunctionBuilder, cstack: &[ClifValue]| {
        for (i, &v) in cstack.iter().enumerate() {
            fb.def_var(slot_vars[i], v);
        }
    };

    let mut cstack: Vec<ClifValue> = Vec::with_capacity(plan.max_depth);
    let mut terminated = false;

    for (cpc, op) in plan.ops.iter().enumerate() {
        if !plan.reachable[cpc] {
            continue;
        }
        if cpc == 0 {
            cstack.clear();
            for i in 0..plan.nonrest {
                cstack.push(fb.use_var(slot_vars[i]));
            }
            terminated = false;
        } else if let Some(blk) = leader_blocks[cpc] {
            if !terminated {
                sync_to_vars(fb, &cstack);
                fb.ins().jump(blk, &[]);
            }
            fb.seal_block(blk);
            fb.switch_to_block(blk);
            cstack.clear();
            for i in 0..plan.depths[cpc] {
                cstack.push(fb.use_var(slot_vars[i]));
            }
            terminated = false;
        } else if terminated {
            continue;
        }

        match *op {
            Op::Constant(idx) => {
                let v = plan.constants[idx as usize];
                cstack.push(fb.ins().iconst(types::I64, v.bits() as i64));
            }
            Op::Nil => {
                cstack.push(fb.ins().iconst(types::I64, Value::NIL.bits() as i64));
            }
            Op::True => {
                cstack.push(fb.ins().iconst(types::I64, Value::T.bits() as i64));
            }
            Op::Pop => {
                cstack.pop();
            }
            Op::Dup => {
                let top = *cstack.last().expect("non-empty dup");
                cstack.push(top);
            }
            Op::StackRef(n) => {
                let idx = cstack.len() - 1 - n as usize;
                cstack.push(cstack[idx]);
            }
            Op::StackSet(n) => {
                let top = cstack.pop().expect("non-empty stack-set");
                if n > 0 {
                    let idx = cstack.len() - n as usize;
                    cstack[idx] = top;
                }
            }
            Op::DiscardN(raw) => {
                let n = (raw & 0x7f) as usize;
                let keep_top = (raw & 0x80) != 0;
                if keep_top {
                    let top = cstack.pop().expect("non-empty discardn");
                    cstack.truncate(cstack.len() - n);
                    cstack.push(top);
                } else {
                    cstack.truncate(cstack.len() - n);
                }
            }
            Op::Null | Op::Not | Op::Consp | Op::Stringp | Op::Listp => {
                let a = cstack.pop().expect("non-empty unary pred");
                let kind = match op {
                    Op::Null | Op::Not => PredKind::Null,
                    Op::Consp => PredKind::Consp,
                    Op::Stringp => PredKind::Stringp,
                    Op::Listp => PredKind::Listp,
                    _ => unreachable!(),
                };
                cstack.push(lower_predicate(fb, kind, a));
            }
            Op::Symbolp => {
                let a = cstack.pop().expect("non-empty symbolp");
                let tag = band_imm_p(fb, a, TAG_MASK as i64);
                let is_sym = icmp_imm_p(fb, IntCC::Equal, tag, TAG_SYMBOL as i64);
                let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                cstack.push(fb.ins().select(is_sym, t, nil));
            }
            Op::Integerp => {
                let a = cstack.pop().expect("non-empty integerp");
                let is_vl = has_veclike_tag(fb, a);
                let ok_blk = fb.create_block();
                fb.ins().brif(is_vl, miss, &[], ok_blk, &[]);
                fb.switch_to_block(ok_blk);
                fb.seal_block(ok_blk);
                let fix_bits = band_imm_p(fb, a, FIXNUM_CHECK_MASK as i64);
                let is_fix = icmp_imm_p(fb, IntCC::Equal, fix_bits, FIXNUM_CHECK_VALUE as i64);
                let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                cstack.push(fb.ins().select(is_fix, t, nil));
            }
            Op::Numberp => {
                let a = cstack.pop().expect("non-empty numberp");
                let is_vl = has_veclike_tag(fb, a);
                let ok_blk = fb.create_block();
                fb.ins().brif(is_vl, miss, &[], ok_blk, &[]);
                fb.switch_to_block(ok_blk);
                fb.seal_block(ok_blk);
                let fix_bits = band_imm_p(fb, a, FIXNUM_CHECK_MASK as i64);
                let is_fix = icmp_imm_p(fb, IntCC::Equal, fix_bits, FIXNUM_CHECK_VALUE as i64);
                let tag = band_imm_p(fb, a, TAG_MASK as i64);
                let is_flt = icmp_imm_p(
                    fb,
                    IntCC::Equal,
                    tag,
                    neovm_value::tagged::value::TAG_FLOAT as i64,
                );
                let is_num = fb.ins().bor(is_fix, is_flt);
                let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                cstack.push(fb.ins().select(is_num, t, nil));
            }
            Op::Eq => {
                let b = cstack.pop().expect("non-empty eq b");
                let a = cstack.pop().expect("non-empty eq a");
                let eq = fb.ins().icmp(IntCC::Equal, a, b);
                let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                cstack.push(fb.ins().select(eq, t, nil));
            }
            Op::Car | Op::Cdr => {
                let a = cstack.pop().expect("non-empty car/cdr");
                let is_cdr = matches!(op, Op::Cdr);
                cstack.push(lower_car_cdr(fb, Some(miss), is_cdr, false, a));
            }
            Op::CarSafe | Op::CdrSafe => {
                let a = cstack.pop().expect("non-empty car/cdr-safe");
                let is_cdr = matches!(op, Op::CdrSafe);
                cstack.push(lower_car_cdr(fb, None, is_cdr, true, a));
            }
            Op::Goto(t) => {
                sync_to_vars(fb, &cstack);
                fb.ins()
                    .jump(leader_blocks[t as usize].expect("goto target"), &[]);
                terminated = true;
            }
            Op::GotoIfNil(t) => match plan.folded[cpc] {
                FoldedBranch::AlwaysTarget { target, .. } => {
                    cstack.pop();
                    sync_to_vars(fb, &cstack);
                    fb.ins()
                        .jump(leader_blocks[target].expect("folded target"), &[]);
                    terminated = true;
                }
                FoldedBranch::AlwaysFallthrough { .. } => {
                    cstack.pop();
                }
                FoldedBranch::None => {
                    let cond = cstack.pop().expect("cond");
                    sync_to_vars(fb, &cstack);
                    let is_nil = icmp_imm_p(fb, IntCC::Equal, cond, Value::NIL.bits() as i64);
                    fb.ins().brif(
                        is_nil,
                        leader_blocks[t as usize].expect("branch target"),
                        &[],
                        leader_blocks[cpc + 1].expect("fallthrough leader"),
                        &[],
                    );
                    terminated = true;
                }
            },
            Op::GotoIfNotNil(t) => match plan.folded[cpc] {
                FoldedBranch::AlwaysTarget { target, .. } => {
                    cstack.pop();
                    sync_to_vars(fb, &cstack);
                    fb.ins()
                        .jump(leader_blocks[target].expect("folded target"), &[]);
                    terminated = true;
                }
                FoldedBranch::AlwaysFallthrough { .. } => {
                    cstack.pop();
                }
                FoldedBranch::None => {
                    let cond = cstack.pop().expect("cond");
                    sync_to_vars(fb, &cstack);
                    let is_not_nil =
                        icmp_imm_p(fb, IntCC::NotEqual, cond, Value::NIL.bits() as i64);
                    fb.ins().brif(
                        is_not_nil,
                        leader_blocks[t as usize].expect("branch target"),
                        &[],
                        leader_blocks[cpc + 1].expect("fallthrough leader"),
                        &[],
                    );
                    terminated = true;
                }
            },
            Op::GotoIfNilElsePop(t) => match plan.folded[cpc] {
                FoldedBranch::AlwaysTarget { target, .. } => {
                    sync_to_vars(fb, &cstack);
                    fb.ins()
                        .jump(leader_blocks[target].expect("folded target"), &[]);
                    terminated = true;
                }
                FoldedBranch::AlwaysFallthrough { .. } => {
                    cstack.pop();
                }
                FoldedBranch::None => {
                    let cond = *cstack.last().expect("cond");
                    sync_to_vars(fb, &cstack);
                    let is_nil = icmp_imm_p(fb, IntCC::Equal, cond, Value::NIL.bits() as i64);
                    fb.ins().brif(
                        is_nil,
                        leader_blocks[t as usize].expect("branch target"),
                        &[],
                        leader_blocks[cpc + 1].expect("fallthrough leader"),
                        &[],
                    );
                    terminated = true;
                }
            },
            Op::GotoIfNotNilElsePop(t) => match plan.folded[cpc] {
                FoldedBranch::AlwaysTarget { target, .. } => {
                    sync_to_vars(fb, &cstack);
                    fb.ins()
                        .jump(leader_blocks[target].expect("folded target"), &[]);
                    terminated = true;
                }
                FoldedBranch::AlwaysFallthrough { .. } => {
                    cstack.pop();
                }
                FoldedBranch::None => {
                    let cond = *cstack.last().expect("cond");
                    sync_to_vars(fb, &cstack);
                    let is_not_nil =
                        icmp_imm_p(fb, IntCC::NotEqual, cond, Value::NIL.bits() as i64);
                    fb.ins().brif(
                        is_not_nil,
                        leader_blocks[t as usize].expect("branch target"),
                        &[],
                        leader_blocks[cpc + 1].expect("fallthrough leader"),
                        &[],
                    );
                    terminated = true;
                }
            },
            Op::Return => {
                let top = *cstack.last().expect("return value");
                fb.def_var(res_var, top);
                fb.ins().jump(merge, &[]);
                terminated = true;
            }
            _ => unreachable!("plan verified every reachable op"),
        }
    }

    fb.seal_block(miss);
    fb.switch_to_block(miss);
    let miss_span = super::super::cold_exits::ColdSpan::begin(fb);

    for (i, &arg) in args.iter().enumerate() {
        fb.ins()
            .stack_store(rt.ptr_ty, arg, rt.call_args_slot, (i * 8) as i32);
    }
    let saved = if stack.is_empty() {
        CondRoots::NONE
    } else {
        emit_model_roots_pre(fb, rt, stack, reps)
    };
    let vmctx = fb.use_var(rt.vmctx_var);
    let args_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0);
    let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
    let n_val = fb.ins().iconst(types::I64, nargs as i64);
    let exp_v = fb.ins().iconst(types::I64, expected as i64);
    let call_spec = rt.refs.get(fb.func, Shim::CallSpec);
    let call = fb.ins().call(
        call_spec,
        &[vmctx, sym_v, exp_v, slot_v, args_addr, n_val, out_addr],
    );
    let status = fb.inst_results(call)[0];
    emit_cond_residual_roots_post(fb, rt, saved);
    let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
    let miss_ok = fb.create_block();
    let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
    fb.ins().brif(ok, miss_ok, &[], se, &[]);
    fb.switch_to_block(miss_ok);
    fb.seal_block(miss_ok);
    let miss_res = fb
        .ins()
        .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
    if let Some(epoch) = rt.release_epoch {
        stack.push(miss_res);
        let dsite = deopt_site(fb, pc + 1, handlers.len(), stack, reps, deopt_sites);
        emit_release_revalidation(fb, rt, epoch, dsite);
        stack.pop();
    }
    fb.def_var(res_var, miss_res);
    fb.ins().jump(merge, &[]);
    miss_span.end(fb, None);

    fb.switch_to_block(merge);
    fb.seal_block(merge);
    stack.push(fb.use_var(res_var));
    Ok(())
}

#[cfg(test)]
mod pure_inline_tests {
    use super::*;
    use crate::emacs_core::bytecode::ByteCodeFunction;
    use crate::emacs_core::eval::Context;
    use crate::emacs_core::jit::compile::compile_bytecode_function_with;
    use neovm_value::value::LambdaParams;

    #[test]
    fn pure_nargs_mask_tracks_omitted_optional_reachability() {
        let _ctx = Context::new(crate::test_utils::unit_runtime());
        // (lambda (x &optional flag) (if flag (symbol-value 'foo) (car-safe x)))
        // Pure for 1 arg (flag is KnownNil -> takes car-safe branch),
        // impure for 2 args (flag unknown -> SymbolValue reachable).
        let mut f = ByteCodeFunction::new(LambdaParams {
            required: vec![neovm_value::intern::intern("x")],
            optional: vec![neovm_value::intern::intern("flag")],
            rest: None,
        });
        f.set_lexical(true);
        f.set_constants(vec![Value::symbol("foo")].into());
        f.set_ops(vec![
            Op::StackRef(0),  // 0: flag
            Op::GotoIfNil(5), // 1: if nil -> 5
            Op::Constant(0),  // 2: 'foo
            Op::SymbolValue,  // 3: impure!
            Op::Return,       // 4
            Op::StackRef(1),  // 5: x
            Op::CarSafe,      // 6: pure
            Op::Return,       // 7
        ]);
        f.set_max_stack(
            crate::emacs_core::bytecode::function_slots::StackDepth::try_from(4usize).unwrap(),
        );
        f.seal_hand_assembled_ops_for_test();
        let leaf = compile_bytecode_function_with(&f, None).expect("compiles");
        assert!(
            leaf.pure_nargs_mask.contains(1),
            "omitted optional path is pure"
        );
        assert!(
            !leaf.pure_nargs_mask.contains(2),
            "present optional path reaches SymbolValue"
        );
        assert!(!leaf.pure_nargs_mask.contains(0));
    }

    #[test]
    fn pure_inline_respects_fset_and_car_error() {
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        let make_bc = |params: LambdaParams, constants: Vec<Value>, ops: Vec<Op>| -> Value {
            let mut f = ByteCodeFunction::new(params);
            f.set_lexical(true);
            f.set_constants(constants.into());
            f.set_ops(ops);
            f.set_max_stack(
                crate::emacs_core::bytecode::function_slots::StackDepth::try_from(8usize).unwrap(),
            );
            f.seal_hand_assembled_ops_for_test();
            Value::make_bytecode(f)
        };

        // pi-helper: (lambda (x &optional _opt) (if (consp x) (car x) (if (symbolp x) 'sym 'other)))
        let helper = make_bc(
            LambdaParams {
                required: vec![neovm_value::intern::intern("x")],
                optional: vec![neovm_value::intern::intern("_opt")],
                rest: None,
            },
            vec![Value::symbol("sym"), Value::symbol("other")],
            vec![
                Op::StackRef(1),   // 0: x
                Op::Consp,         // 1
                Op::GotoIfNil(6),  // 2
                Op::StackRef(1),   // 3: x
                Op::Car,           // 4
                Op::Return,        // 5
                Op::StackRef(1),   // 6: x
                Op::Symbolp,       // 7
                Op::GotoIfNil(11), // 8
                Op::Constant(0),   // 9: 'sym
                Op::Return,        // 10
                Op::Constant(1),   // 11: 'other
                Op::Return,        // 12
            ],
        );
        let helper_sym = Value::symbol("pi-unit-helper");
        ctx.obarray.set_symbol_function("pi-unit-helper", helper);

        // pi-caller: (lambda (x) (pi-unit-helper x))
        let caller = make_bc(
            LambdaParams::simple(vec![neovm_value::intern::intern("x")]),
            vec![helper_sym],
            vec![Op::Constant(0), Op::StackRef(1), Op::Call(1), Op::Return],
        );

        let pair = Value::cons(Value::symbol("a"), Value::fixnum(1));
        for _ in 0..1200 {
            let v = ctx.apply(caller, vec![pair]).expect("warm call");
            assert_eq!(v, Value::symbol("a"));
        }
        assert_eq!(
            ctx.apply(caller, vec![Value::symbol("b")]).expect("sym"),
            Value::symbol("sym")
        );
        assert_eq!(
            ctx.apply(caller, vec![Value::fixnum(3)]).expect("other"),
            Value::symbol("other")
        );

        // Redefine via fset: inlined guard must invalidate immediately.
        let redef = make_bc(
            LambdaParams {
                required: vec![neovm_value::intern::intern("x")],
                optional: vec![neovm_value::intern::intern("_opt")],
                rest: None,
            },
            vec![Value::symbol("redef")],
            vec![Op::Constant(0), Op::StackRef(2), Op::Cons, Op::Return],
        );
        ctx.obarray.set_symbol_function("pi-unit-helper", redef);
        let after = ctx
            .apply(caller, vec![Value::symbol("b")])
            .expect("redefined call");
        assert_eq!(
            crate::emacs_core::print::print_value_with_eval(&ctx, &after),
            "(redef . b)"
        );

        // Car on non-cons inside pure-inlined callee must still signal wrong-type-argument.
        let car_callee = make_bc(
            LambdaParams::simple(vec![neovm_value::intern::intern("x")]),
            vec![],
            vec![Op::StackRef(0), Op::Car, Op::Return],
        );
        let car_sym = Value::symbol("pi-unit-car");
        ctx.obarray.set_symbol_function("pi-unit-car", car_callee);
        let car_caller = make_bc(
            LambdaParams::simple(vec![neovm_value::intern::intern("x")]),
            vec![car_sym],
            vec![Op::Constant(0), Op::StackRef(1), Op::Call(1), Op::Return],
        );
        for _ in 0..1200 {
            let _ = ctx.apply(car_caller, vec![pair]).expect("warm car");
        }
        let err = ctx
            .apply(car_caller, vec![Value::fixnum(42)])
            .expect_err("car on fixnum must signal");
        assert!(format!("{err:?}").contains("wrong-type-argument"));
    }

    #[test]
    fn is_hot_for_ops_scales_with_size_unit() {
        let _ctx = Context::new(crate::test_utils::unit_runtime());
        let f = ByteCodeFunction::new(LambdaParams::simple(vec![]));
        let rt = f.jit_runtime();
        let base = crate::emacs_core::jit::hot_threshold();
        rt.set_heat_for_test(base);
        // Small body (<= SIZE_UNIT) is hot at `base`, while a 154-op body needs
        // `ceil(154 / SIZE_UNIT) * base` heat before FirstSight/entry tier-up.
        assert!(rt.is_hot_for_ops(16));
        assert!(!rt.is_hot_for_ops(154));
        rt.set_heat_for_test(base * 5);
        assert!(rt.is_hot_for_ops(154));
    }
}
