//! Slice 3.2a pointer-free `jit/opt/` SSA -> `nmjit` Cranelift `0.134.3` backend
//! (`JIT-MODERN-r0` §4 #8 / §8.2, `JIT-MODERN-r1` D1, D2, Q1, Q3, Q4).
//!
//! Compiles verified, pointer-free [`ir::Func`] graphs directly onto the
//! Slice 3.1 `nmjit` runtime spine (`OwnerRuntimeV2`, `UserStackMap`,
//! `DeoptDesc`, `CallConv::PreserveAll` poll trampoline, `WorldBases` clocks,
//! and stop-time stack-scan code liveness) with:
//! - **Zero TLS, zero `SCRATCH_GC_ROOTS`, zero `active_calls` RMW.**
//! - **Manual cold-only `UserStackMap` (`D1`)**: NEVER calls
//!   `cranelift-frontend::declare_value_needs_stack_map`. Spills live heap
//!   roots + `callee_func` ONLY inside cold `Opcode::Poll` blocks and reloads
//!   them on resume (write-back safe).
//! - **Exact mid-body `DeoptDesc` materialization**: every guard, `Opcode::Poll`,
//!   `Opcode::ItuGuard`, and `Term::Deopt` writes its full `FrameState` operand
//!   stack into `OwnerRuntimeV2::deopt_out` (with `DeoptValueLoc::UnboxedF64SpillSlot`
//!   for unboxed `Rep::RawF64` values, boxed safely back in Rust with zero native
//!   heap allocation).
//! - **Unboxed `Rep::RawInt`, `Rep::RawF64`, and `Rep::Bool` webs**: keeps
//!   fixnum and `f64` loop phis in machine GPR/XMM/FP registers; functions
//!   returning `Rep::RawF64` exit with [`NmjitLoopExit::ReturnedF64`] so boxing
//!   happens back in Rust without allocating in native code.
//! - **Template-shared live constants**: bytecode constant-pool slots
//!   (`< source_constants_len` or `EnvConst`) are loaded live from
//!   `rt.callee_constants_ptr`, never baking closure captures or heap pointers.

use std::collections::{HashMap, HashSet};
use std::mem::{ManuallyDrop, offset_of};

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block as ClifBlock, BlockArg, InstBuilder, MemFlagsData, Signature, SourceLoc,
    StackSlot, StackSlotData, StackSlotKind, TrapCode, UserStackMapEntry, Value as ClifValue,
    types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};

use super::ParallelCompileError;
use super::loop_compiler::{
    CompiledLoopCode, FinalizedLoopEntry, LoopExecutableMemory, emit_active_word,
    emit_deopt_return, emit_note_caller_return, emit_tag_fixnum,
};
use super::runtime_v2::{
    DeoptDesc, DeoptFrameDesc, DeoptFuncSource, DeoptReason, DeoptValueLoc, DirectCallSpec,
    MAX_DEOPT_SPILL_WORDS, MAX_DIRECT_CALL_SLOTS, MAX_NMJIT_CALL_ARGS, MainNonLeafDirectCallEntry,
    NativeCallFrame, NativeCallKind, NmjitCallStatus, NmjitDeoptOut, NmjitDirectCallEntry,
    NmjitLoopExit, OwnerRuntimeV2, SafepointEntry, WorldBases, itu_invalidation_seq,
    nmjit_alloc_float, nmjit_aset_vector,
};
use super::trampoline::{append_perf_map_entry, call_transition_trampolines, poll_trampoline};
use crate::emacs_core::bytecode::function_slots::FunctionParamsExt as _;
use crate::emacs_core::bytecode::{ByteCodeFunction, ByteCodeFunctionExt as _, FunctionParams, Op};
use crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops;
use crate::emacs_core::jit::RuntimeStateTieringExt as _;
use crate::emacs_core::jit::compile::{analyze_cfg, jit_layout};
use crate::emacs_core::jit::opt::{build, ir, passes, types as opt_types};
use neovm_value::tagged::header::{ConsCell, FLOAT_VALUE_OFFSET, VecLikeHeader, VecLikeType};
use neovm_value::tagged::value::{
    FIXNUM_CHECK_MASK, FIXNUM_CHECK_VALUE, FIXNUM_SHIFT, TAG_CONS, TAG_FLOAT, TAG_MASK, TAG_STRING,
    TAG_SYMBOL, TAG_VECLIKE, TaggedValue,
};
use neovm_value::value::Value;

const CONS_CAR_OFFSET: i32 = ConsCell::CAR_OFFSET as i32;
const CONS_CDR_OFFSET: i32 = ConsCell::CDR_OFFSET as i32;
const VECLIKE_TYPE_TAG_OFFSET: i32 = offset_of!(VecLikeHeader, type_tag) as i32;

/// Compilation options for [`compile_opt_ssa`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct SsaCompileOptions {
    /// Number of slots in the original bytecode function's `constants` vector.
    ///
    /// `Opcode::Const(idx)` with `idx < source_constants_len` (and every
    /// `Opcode::EnvConst(idx)`) loads from `rt.callee_constants_ptr[idx]` when
    /// not constant-folded by `opt` passes, so `make-closure` instances share
    /// one compiled template without baking closure pointers. Synthetic
    /// immediate literals appended by `opt/build.rs` or `reps_lift.rs`
    /// (`idx >= source_constants_len`) emit immediate `iconst` values without
    /// indexing past `callee_constants_ptr`.
    pub(crate) source_constants_len: usize,
    /// Whether `Opcode::Poll` emits the `PreserveAll` safepoint poll (`true` in
    /// production; `false` only for controlled poll-overhead benchmarks).
    pub(crate) emit_polls: bool,
    /// Compile-time `ITU_INVALIDATION_SEQ` snapshot compared against
    /// `*world_bases.itu_invalidation_seq_ptr` at every `Opcode::ItuGuard`.
    /// When `None`, `compile_opt_ssa` captures the current sequence at compile
    /// time so invalidations between compile and a later call are caught too.
    pub(crate) compile_itu_seq: Option<u64>,
    /// True when `float_lift` inlined one or more `'sqrt` calls into native
    /// `f64::sqrt` instructions. The runtime caller (`run_nmjit_dispatch_on_main`)
    /// verifies `sqrt` is still bound to the primitive subr (with no overrides,
    /// `debug-on-next-call`, or `max-lisp-eval-depth` overflow) before entry AND
    /// after every `on_poll` safepoint (catching cross-thread `fset 'sqrt` across
    /// `green_yield`). Also forces `needs_world_heap = true` so parallel owners
    /// (which cannot read `obarray` outside a ticket) deopt cleanly at pc=0.
    pub(crate) inlines_sqrt: bool,
    /// Memory ordering for cons `car`/`cdr` loads (`MainPlain` on Main,
    /// `OwnerAtomic` on parallel owners; `#20299` Item 1).
    pub(crate) cons_read_order: super::loop_compiler::ConsReadOrder,
}

impl SsaCompileOptions {
    pub(crate) const fn for_source_constants(source_constants_len: usize) -> Self {
        Self {
            source_constants_len,
            emit_polls: true,
            compile_itu_seq: None,
            inlines_sqrt: false,
            cons_read_order: super::loop_compiler::ConsReadOrder::MainPlain,
        }
    }

    pub(crate) const fn with_inlines_sqrt(mut self, inlines_sqrt: bool) -> Self {
        self.inlines_sqrt = inlines_sqrt;
        self
    }

    pub(crate) const fn with_cons_read_order(
        mut self,
        cons_read_order: super::loop_compiler::ConsReadOrder,
    ) -> Self {
        self.cons_read_order = cons_read_order;
        self
    }
}

/// Find every `Opcode::Opaque(Op::Call(1))` in `func` whose callee operand
/// resolves to a source constant equal to symbol `'sqrt`.
fn collect_sqrt_call_pcs(func: &ir::Func, constants: &[Value]) -> HashSet<u32> {
    let sqrt_sym = Value::symbol("sqrt");
    let mut pcs = HashSet::new();
    for inst in &func.insts {
        if matches!(inst.op, ir::Opcode::Opaque(Op::Call(1)))
            && inst.args.len() == 2
            && let Some(callee_val) = func.resolve(inst.args[0])
            && let ir::ValueDef::Inst(def_id) = func.values[callee_val.index()].def
            && let ir::Opcode::Const(cidx) = func.insts[def_id.index()].op
            && constants.get(cidx as usize).copied() == Some(sqrt_sym)
        {
            pcs.insert(inst.pc);
        }
    }
    pcs
}

/// Find every `Opcode::Opaque(Op::Call(n))` (`n <= 4`, not in `sqrt_sites`)
/// whose callee operand resolves to a constant bare symbol, assigning up to
/// [`MAX_DIRECT_CALL_SLOTS`] pointer-free [`DirectCallSpec`] slots (`Slice 3.2c`).
fn collect_direct_call_sites(
    func: &ir::Func,
    constants: &[Value],
    sqrt_sites: &HashSet<u32>,
) -> (Vec<DirectCallSpec>, HashMap<u32, usize>) {
    let mut specs: Vec<DirectCallSpec> = Vec::new();
    let mut pc_to_slot: HashMap<u32, usize> = HashMap::new();
    for inst in &func.insts {
        let nargs = match inst.op {
            ir::Opcode::Opaque(Op::Call(n)) | ir::Opcode::OpaqueBool(Op::Call(n)) => n,
            _ => continue,
        };
        if (nargs as usize) > 4
            || inst.args.len() != nargs as usize + 1
            || sqrt_sites.contains(&inst.pc)
        {
            continue;
        }
        let Some(callee_val) = func.resolve(inst.args[0]) else {
            continue;
        };
        let ir::ValueDef::Inst(def_id) = func.values[callee_val.index()].def else {
            continue;
        };
        let ir::Opcode::Const(cidx) = func.insts[def_id.index()].op else {
            continue;
        };
        let Some(const_val) = constants.get(cidx as usize).copied() else {
            continue;
        };
        let Some(sym_id) = const_val.as_bare_symbol_id() else {
            continue;
        };
        let spec = DirectCallSpec { sym_id, nargs };
        let slot_idx = if let Some(existing) = specs.iter().position(|&s| s == spec) {
            existing
        } else if specs.len() < MAX_DIRECT_CALL_SLOTS {
            let idx = specs.len();
            specs.push(spec);
            idx
        } else {
            continue;
        };
        pc_to_slot.insert(inst.pc, slot_idx);
    }
    (specs, pc_to_slot)
}

/// GC-independent SSA build snapshot captured from a [`ByteCodeFunction`]
/// under `RunAccess` / `BatonWorldTurn` so the `opt` pass pipeline and
/// Cranelift codegen can run completely outside `RunAccess` (e.g., inside
/// `Mutator::with_native_extent` in `Mode::NativeStopped`, never delaying STW).
///
/// Note on constants: `func.consts` stores raw `ValueBits` solely so the
/// validator/compiler can inspect immediate tag bits (`is_heap_object()`)
/// without ever dereferencing a Lisp heap pointer. All heap-object constants
/// are loaded live from `rt.callee_constants_ptr[idx]` at runtime, and
/// `Opcode::CheckEq` rejects any heap-object constant so compiled code never
/// bakes a GC heap address.
pub(crate) struct SsaBuildSnapshot {
    func: ir::Func,
    feedback: Vec<crate::emacs_core::jit::NumericFeedback>,
    sqrt_sites: HashSet<u32>,
    direct_call_specs: Vec<DirectCallSpec>,
    direct_call_by_pc: HashMap<u32, usize>,
    source_constants_len: usize,
    pub(crate) compile_itu_seq: u64,
    pub(crate) dynamic_prefix: usize,
}

impl SsaBuildSnapshot {
    pub(crate) fn capture(
        bc: &ByteCodeFunction,
        feedback: &[crate::emacs_core::jit::NumericFeedback],
    ) -> Result<Self, ParallelCompileError> {
        Self::capture_inner(bc, None, feedback)
    }

    /// Capture a GC-independent OSR SSA build snapshot for loop header
    /// `(target_pc, stack_depth)` (`Slice 3.3b`). Fails closed if `target_pc`
    /// is not a valid CFG header with exact entry depth `stack_depth`.
    pub(crate) fn capture_osr(
        bc: &ByteCodeFunction,
        target_pc: usize,
        stack_depth: usize,
        feedback: &[crate::emacs_core::jit::NumericFeedback],
    ) -> Result<Self, ParallelCompileError> {
        Self::capture_inner(bc, Some((target_pc, stack_depth)), feedback)
    }

    fn capture_inner(
        bc: &ByteCodeFunction,
        osr_target: Option<(usize, usize)>,
        feedback: &[crate::emacs_core::jit::NumericFeedback],
    ) -> Result<Self, ParallelCompileError> {
        // Snapshot the ITU invalidation sequence while holding `RunAccess` /
        // `BatonWorldTurn` (`S6`) so any invalidation during out-of-RunAccess
        // compilation is caught by `Opcode::ItuGuard`.
        let compile_itu_seq = itu_invalidation_seq().load(std::sync::atomic::Ordering::Acquire);
        let ops = ready_bytecode_ops(bc)
            .ok_or_else(|| ParallelCompileError::Define("bytecode ops not ready".into()))?;
        let shape = bc
            .params()
            .stack_shape()
            .ok_or_else(|| ParallelCompileError::Define("non-stack params".into()))?;
        let params_on_stack = match bc.params() {
            FunctionParams::Stack(_) => true,
            FunctionParams::Dynamic(_) => false,
            FunctionParams::Named(_) => bc.lexical() || bc.arglist().is_fixnum(),
        };
        if !params_on_stack || shape.rest().is_present() {
            return Err(ParallelCompileError::Define(
                "unsupported dynamic or &rest parameter shape".into(),
            ));
        }
        let params = ir::ParamShape {
            required: shape.required(),
            optional: shape.nonrest().saturating_sub(shape.required()),
            has_rest: false,
        };
        let constants = bc.constants().as_slice();
        let dynamic_prefix = bc.jit_runtime().patched_prefix();
        let cfg = analyze_cfg(
            ops,
            constants,
            bc.gnu_byte_offset_map(),
            params.native_arity(),
        )
        .map_err(|e| ParallelCompileError::Define(format!("cfg analyze failed: {e:?}")))?;
        let osr = match osr_target {
            Some((target_pc, stack_depth)) => {
                if stack_depth > u16::MAX as usize || target_pc > u32::MAX as usize {
                    return Err(ParallelCompileError::Define(
                        "OSR target_pc or stack_depth out of range".into(),
                    ));
                }
                if cfg.entry_depth.get(&target_pc).copied() != Some(stack_depth) {
                    return Err(ParallelCompileError::Define(
                        "OSR stack_depth does not match CFG entry depth".into(),
                    ));
                }
                Some(ir::OsrEntry {
                    entry_pc: target_pc as u32,
                    depth: stack_depth,
                    header: ir::Block(0),
                })
            }
            None => None,
        };
        let bits: Vec<ir::ValueBits> = constants
            .iter()
            .copied()
            .map(ir::ValueBits::from_value)
            .collect();
        let func = build::build(build::BuildInput {
            ops,
            constants: &bits,
            cfg: &cfg,
            params,
            dynamic_prefix,
            fused: None,
            osr,
        })
        .map_err(|e| ParallelCompileError::Define(format!("opt build failed: {e:?}")))?;
        let sqrt_sites = collect_sqrt_call_pcs(&func, constants);
        let (direct_call_specs, direct_call_by_pc) =
            collect_direct_call_sites(&func, constants, &sqrt_sites);
        Ok(Self {
            func,
            feedback: feedback.to_vec(),
            sqrt_sites,
            direct_call_specs,
            direct_call_by_pc,
            source_constants_len: constants.len(),
            compile_itu_seq,
            dynamic_prefix,
        })
    }

    #[cfg(test)]
    pub(crate) fn into_func_for_test(self) -> ir::Func {
        self.func
    }

    /// Run the `opt` passes and Cranelift codegen without dereferencing any
    /// Lisp heap object or holding `RunAccess`.
    pub(crate) fn compile(self) -> Result<CompiledLoopCode, ParallelCompileError> {
        self.compile_with_order(super::loop_compiler::ConsReadOrder::MainPlain)
    }

    /// Variant of [`Self::compile`] specifying whether cons `car`/`cdr` reads
    /// emit plain Main loads or owner-path `atomic_load`s (`#20299` Item 1).
    pub(crate) fn compile_with_order(
        mut self,
        cons_read_order: super::loop_compiler::ConsReadOrder,
    ) -> Result<CompiledLoopCode, ParallelCompileError> {
        let _ = passes::reps_lift::run(&mut self.func, &self.feedback);
        if self.func.osr.is_some() {
            let _ = passes::osr_entry::run(&mut self.func);
        }
        let float_stats = passes::float_lift::run(&mut self.func, &self.feedback, &self.sqrt_sites);
        let used_sqrt = float_stats.as_ref().is_ok_and(|s| s.lifted_sqrt > 0);
        let _ = passes::fold::run(&mut self.func);
        let _ = passes::bools::run(&mut self.func);
        let _ = passes::gvn::run(&mut self.func);
        let _ = passes::range::run(&mut self.func);
        let _ = passes::licm::run(&mut self.func);
        let _ = passes::reps::run(&mut self.func);
        let _ = passes::float_lift::unbox_floats(&mut self.func);

        let mut opts = SsaCompileOptions::for_source_constants(self.source_constants_len)
            .with_inlines_sqrt(used_sqrt)
            .with_cons_read_order(cons_read_order);
        opts.compile_itu_seq = Some(self.compile_itu_seq);
        compile_opt_ssa_with_direct_calls(
            &self.func,
            opts,
            self.direct_call_specs,
            &self.direct_call_by_pc,
        )
    }
}

/// Build an optimized pointer-free [`ir::Func`] from a [`ByteCodeFunction`] and
/// compile it to an `nmjit` [`CompiledLoopCode`].
///
/// Runs `Cfg::analyze` -> `opt::build::build` -> `reps_lift` -> `float_lift` ->
/// `fold` -> `bools` -> `gvn` -> `range` -> `licm` -> `reps` ->
/// `float_lift::unbox_floats` -> [`compile_opt_ssa`].
#[cfg(test)]
pub(crate) fn compile_bytecode_ssa(
    bc: &ByteCodeFunction,
    feedback: &[crate::emacs_core::jit::NumericFeedback],
) -> Result<CompiledLoopCode, ParallelCompileError> {
    SsaBuildSnapshot::capture(bc, feedback)?.compile()
}

#[cfg(test)]
pub(crate) fn compile_bytecode_ssa_with_order(
    bc: &ByteCodeFunction,
    feedback: &[crate::emacs_core::jit::NumericFeedback],
    cons_read_order: super::loop_compiler::ConsReadOrder,
) -> Result<CompiledLoopCode, ParallelCompileError> {
    SsaBuildSnapshot::capture(bc, feedback)?.compile_with_order(cons_read_order)
}

/// Compile a verified, pointer-free [`ir::Func`] directly into a finalized
/// `nmjit` [`CompiledLoopCode`].
pub(crate) fn compile_opt_ssa(
    func: &ir::Func,
    options: SsaCompileOptions,
) -> Result<CompiledLoopCode, ParallelCompileError> {
    compile_opt_ssa_with_direct_calls(func, options, Vec::new(), &HashMap::new())
}

/// Entry-point kind for a compiled `nmjit` SSA function (`Slice 3.3b`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompiledEntryKind {
    /// Normal bytecode function entry at `pc = 0`.
    FunctionEntry,
    /// On-Stack Replacement entry at loop header `(entry_pc, depth)`.
    /// Frameless pc-0 `DeoptReason::Fallback` is forbidden by construction:
    /// every in-body deopt site must carry a real `ir::FrameId`.
    OsrEntry { entry_pc: u32, depth: u16 },
}

/// Typed deopt emission target: OSR functions may only construct
/// [`DeoptTarget::Frame`], never [`DeoptTarget::FramelessFallback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeoptTarget {
    Frame(ir::FrameId),
    FramelessFallback,
}

fn compile_opt_ssa_with_direct_calls(
    func: &ir::Func,
    options: SsaCompileOptions,
    direct_call_specs: Vec<DirectCallSpec>,
    direct_call_by_pc: &HashMap<u32, usize>,
) -> Result<CompiledLoopCode, ParallelCompileError> {
    func.verify()
        .map_err(|e| ParallelCompileError::Define(format!("opt IR verify failed: {e:?}")))?;
    let entry_kind = match &func.osr {
        None => CompiledEntryKind::FunctionEntry,
        Some(osr) => {
            let depth = u16::try_from(osr.depth).map_err(|_| {
                ParallelCompileError::Define("OSR entry depth exceeds u16::MAX".into())
            })?;
            CompiledEntryKind::OsrEntry {
                entry_pc: osr.entry_pc,
                depth,
            }
        }
    };
    if !func.sink_recipes.owners.is_empty() {
        return Err(ParallelCompileError::Define(
            "sink recipes are deferred to Slice 3.5".into(),
        ));
    }
    if func.arity.has_rest {
        return Err(ParallelCompileError::Define(
            "&rest parameter consing is not supported in Slice 3.2a".into(),
        ));
    }

    let (min_constants_len, mut needs_world_heap, has_polls, has_calls) =
        validate_ssa_func(func, options.source_constants_len, entry_kind)?;
    // If `sqrt` was inlined or this is a Main-only OSR entry, require Main's
    // `world_heap != null` (parallel owners pass `world_heap == null` and
    // reject cleanly before executing any iteration).
    needs_world_heap |=
        options.inlines_sqrt || matches!(entry_kind, CompiledEntryKind::OsrEntry { .. });
    let poll_roots = compute_poll_roots(func);
    let max_poll_roots = poll_roots.values().map(Vec::len).max().unwrap_or(0);
    let has_itu_guard = func
        .insts
        .iter()
        .any(|inst| matches!(inst.op, ir::Opcode::ItuGuard(_)));
    let compile_itu_seq =
        if has_itu_guard {
            Some(options.compile_itu_seq.unwrap_or_else(|| {
                itu_invalidation_seq().load(std::sync::atomic::Ordering::Acquire)
            }))
        } else {
            None
        };

    let tramp = poll_trampoline()?;
    let call_tramps = if has_calls {
        Some(call_transition_trampolines()?)
    } else {
        None
    };

    let mut flag_builder = settings::builder();
    flag_builder
        .set("opt_level", "speed")
        .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
    flag_builder
        .set("preserve_frame_pointers", "true")
        .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
    let isa_builder =
        cranelift_native::builder().map_err(|e| ParallelCompileError::Module(e.to_string()))?;
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
    let c_conv = isa.default_call_conv();

    let mut jit_builder = JITBuilder::with_isa(isa, default_libcall_names());
    jit_builder.symbol("nmjit_poll_trampoline", tramp.addr() as *const u8);
    if needs_world_heap {
        jit_builder.symbol("nmjit_alloc_float", nmjit_alloc_float as *const u8);
        jit_builder.symbol("nmjit_aset_vector", nmjit_aset_vector as *const u8);
    }
    if let Some(ct) = call_tramps {
        jit_builder.symbol(
            "nmjit_call_general_trampoline",
            ct.call_general_addr() as *const u8,
        );
        jit_builder.symbol(
            "nmjit_resume_callee_deopt_trampoline",
            ct.resume_callee_deopt_addr() as *const u8,
        );
    }
    let mut memory = LoopExecutableMemory {
        module: ManuallyDrop::new(JITModule::new(jit_builder)),
    };
    let module = &mut *memory.module;
    if module.target_config().pointer_type() != types::I64 {
        return Err(ParallelCompileError::UnsupportedPointerWidth);
    }

    let mut poll_sig = Signature::new(CallConv::PreserveAll);
    poll_sig.params.push(AbiParam::new(types::I64));
    poll_sig.params.push(AbiParam::new(types::I64));
    let poll_id: FuncId = module
        .declare_function("nmjit_poll_trampoline", Linkage::Import, &poll_sig)
        .map_err(|e| ParallelCompileError::Module(e.to_string()))?;

    let (alloc_float_id, aset_vector_id) = if needs_world_heap {
        let mut af_sig = Signature::new(c_conv);
        af_sig.params.push(AbiParam::new(types::I64));
        af_sig.params.push(AbiParam::new(types::F64));
        af_sig.returns.push(AbiParam::new(types::I64));
        let af_id = module
            .declare_function("nmjit_alloc_float", Linkage::Import, &af_sig)
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;

        let mut av_sig = Signature::new(c_conv);
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.returns.push(AbiParam::new(types::I32));
        let av_id = module
            .declare_function("nmjit_aset_vector", Linkage::Import, &av_sig)
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        (Some(af_id), Some(av_id))
    } else {
        (None, None)
    };

    let (call_general_id, resume_callee_deopt_id) = if has_calls {
        let mut cg_sig = Signature::new(c_conv);
        for _ in 0..6 {
            cg_sig.params.push(AbiParam::new(types::I64));
        }
        cg_sig.returns.push(AbiParam::new(types::I64));
        let cg_id = module
            .declare_function("nmjit_call_general_trampoline", Linkage::Import, &cg_sig)
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;

        let mut rc_sig = Signature::new(c_conv);
        for _ in 0..7 {
            rc_sig.params.push(AbiParam::new(types::I64));
        }
        rc_sig.returns.push(AbiParam::new(types::I64));
        let rc_id = module
            .declare_function(
                "nmjit_resume_callee_deopt_trampoline",
                Linkage::Import,
                &rc_sig,
            )
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        (Some(cg_id), Some(rc_id))
    } else {
        (None, None)
    };

    let mut sig = Signature::new(c_conv);
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I64));
    sig.params.push(AbiParam::new(types::I64));
    sig.returns.push(AbiParam::new(types::I32));
    let func_id = module
        .declare_anonymous_function(&sig)
        .map_err(|e| ParallelCompileError::Module(e.to_string()))?;

    let mut context = module.make_context();
    context.func.signature = sig.clone();
    let poll_ref = module.declare_func_in_func(poll_id, &mut context.func);
    let alloc_float_ref =
        alloc_float_id.map(|id| module.declare_func_in_func(id, &mut context.func));
    let aset_vector_ref =
        aset_vector_id.map(|id| module.declare_func_in_func(id, &mut context.func));
    let call_general_ref =
        call_general_id.map(|id| module.declare_func_in_func(id, &mut context.func));
    let resume_callee_deopt_ref =
        resume_callee_deopt_id.map(|id| module.declare_func_in_func(id, &mut context.func));
    let direct_call_sig_ref = if has_calls && !direct_call_specs.is_empty() {
        Some(context.func.import_signature(sig))
    } else {
        None
    };

    let target_config = module.target_config();
    let mut deopt_descs = Vec::new();
    let mut fb_ctx = FunctionBuilderContext::new();
    let emitted_cons_reads = {
        let mut fb = FunctionBuilder::new(&mut context.func, &mut fb_ctx);
        let mut lower = SsaLowerer::new(
            &mut fb,
            func,
            options,
            poll_ref,
            alloc_float_ref,
            aset_vector_ref,
            call_general_ref,
            resume_callee_deopt_ref,
            direct_call_sig_ref,
            direct_call_by_pc,
            &direct_call_specs,
            needs_world_heap,
            has_calls,
            entry_kind,
            &poll_roots,
            max_poll_roots,
            compile_itu_seq,
            &mut deopt_descs,
            module.isa().name() != "x64",
        )?;
        lower.emit_all()?;
        let emitted_cons_reads = lower.emitted_cons_reads;
        fb.finalize(target_config);
        emitted_cons_reads
    };

    #[cfg(test)]
    let ir_text = context.func.display().to_string();

    module
        .define_function(func_id, &mut context)
        .map_err(|e| ParallelCompileError::Define(format!("{e:?}")))?;
    let compiled = context
        .compiled_code()
        .ok_or_else(|| ParallelCompileError::Finalize("missing compiled code".into()))?;
    let code_len = compiled.code_buffer().len();
    let srclocs = compiled.buffer.get_srclocs_sorted();
    let mut raw_maps: Vec<(u32, Option<u32>, Vec<u32>)> = Vec::new();
    for &(offset, _span, ref map) in compiled.buffer.user_stack_maps() {
        let offsets: Vec<u32> = map.entries().map(|(_ty, sp_off)| sp_off).collect();
        // Each poll `call` was tagged with `SourceLoc::new(poll_deopt_id)` and
        // `offset` is the call's return address (`range.start < offset <= range.end`).
        let poll_deopt_id = srclocs
            .iter()
            .find(|r| !r.loc.is_default() && r.start < offset && offset <= r.end)
            .map(|r| r.loc.bits());
        raw_maps.push((offset, poll_deopt_id, offsets));
    }
    module.clear_context(&mut context);
    module
        .finalize_definitions()
        .map_err(|e| ParallelCompileError::Finalize(e.to_string()))?;
    let code_ptr = module.get_finalized_function(func_id);
    let code_start = code_ptr as usize;
    let code_end = code_start + code_len;

    let mut safepoints: Vec<SafepointEntry> = raw_maps
        .into_iter()
        .map(|(offset, poll_deopt_id, sp_root_offsets)| {
            let deopt =
                poll_deopt_id.and_then(|id| deopt_descs.iter().find(|d| d.id == id).cloned());
            SafepointEntry {
                pc: code_start + offset as usize,
                sp_root_offsets,
                deopt,
            }
        })
        .collect();
    safepoints.sort_by_key(|s| s.pc);

    if std::env::var_os("NEOVM_JIT_PERF_MAP").is_some() {
        append_perf_map_entry(code_start, code_len, "nmjit_ssa_kernel");
    }

    if matches!(entry_kind, CompiledEntryKind::OsrEntry { .. }) {
        for desc in &deopt_descs {
            if desc.reason == DeoptReason::OsrEntryRejected {
                continue;
            }
            if !desc.resumable || desc.frames.len() != 1 || desc.reason == DeoptReason::Fallback {
                return Err(ParallelCompileError::Define(
                    "OSR compiled function emitted a non-resumable, multi-frame, or Fallback deopt descriptor"
                        .into(),
                ));
            }
        }
    }

    // SAFETY: finalized signature matches `NmjitLoopEntry` verbatim.
    let entry = unsafe { FinalizedLoopEntry { code: code_ptr }.call };

    let (compiled_nargs, compiled_optional, osr_entry) = match entry_kind {
        CompiledEntryKind::FunctionEntry => (func.arity.required, func.arity.optional, None),
        CompiledEntryKind::OsrEntry { entry_pc, depth } => {
            (usize::from(depth), 0, Some((entry_pc, depth)))
        }
    };

    Ok(CompiledLoopCode::from_compiled_parts(
        entry,
        code_start,
        code_end,
        compiled_nargs,
        compiled_optional,
        min_constants_len,
        false,
        emitted_cons_reads,
        true,
        options.inlines_sqrt,
        has_polls && options.emit_polls,
        has_calls,
        osr_entry,
        if has_calls {
            direct_call_specs
        } else {
            Vec::new()
        },
        safepoints,
        deopt_descs,
        Vec::new(),
        memory,
        #[cfg(test)]
        ir_text,
    ))
}

fn clif_type_for_rep(rep: ir::Rep) -> Result<types::Type, ParallelCompileError> {
    match rep {
        ir::Rep::Tagged | ir::Rep::TaggedFix | ir::Rep::RawInt | ir::Rep::RawPtr { .. } => {
            Ok(types::I64)
        }
        ir::Rep::RawF64 => Ok(types::F64),
        ir::Rep::Bool => Ok(types::I8),
        ir::Rep::RawWord | ir::Rep::NumPair | ir::Rep::Virtual(_) => Err(
            ParallelCompileError::Define(format!("unsupported SSA representation {rep:?}")),
        ),
    }
}

fn validate_ssa_func(
    func: &ir::Func,
    source_constants_len: usize,
    entry_kind: CompiledEntryKind,
) -> Result<(usize, bool, bool, bool), ParallelCompileError> {
    for val in &func.values {
        if !matches!(val.def, ir::ValueDef::Alias(_)) {
            clif_type_for_rep(val.rep)?;
        }
    }
    for frame in &func.frames {
        if frame.handlers != 0 || frame.binds != 0 {
            return Err(ParallelCompileError::Define(
                "frames with active handlers or dynamic binds are not supported in Slice 3.2c"
                    .into(),
            ));
        }
        if frame.stack.len() > MAX_DEOPT_SPILL_WORDS {
            return Err(ParallelCompileError::Define(format!(
                "deopt frame stack {} exceeds MAX_DEOPT_SPILL_WORDS ({MAX_DEOPT_SPILL_WORDS})",
                frame.stack.len()
            )));
        }
    }

    let mut min_constants_len = 0usize;
    let mut needs_world_heap = false;
    let mut has_polls = false;
    let mut has_calls = false;
    let array_offsets_ok = jit_layout::heap::plain_array_offsets().is_some();

    for (b_idx, block) in func.blocks.iter().enumerate() {
        let terminal_return_val = match block.term {
            ir::Term::Return(v) => Some(func.resolve(v).unwrap_or(v)),
            _ => None,
        };
        let last_inst = block.insts.last().copied();
        match &block.term {
            ir::Term::Unreachable
            | ir::Term::Jump(_)
            | ir::Term::Branch { .. }
            | ir::Term::Return(_)
            | ir::Term::Deopt(_) => {}
            ir::Term::Switch { .. } => {
                return Err(ParallelCompileError::Define(
                    "Term::Switch is not supported in Slice 3.2b".into(),
                ));
            }
        }
        let _ = b_idx;
        for &inst_id in &block.insts {
            let inst = &func.insts[inst_id.index()];
            // R1: Every instruction that may deopt mid-body MUST carry an
            // explicit `FrameId` so mid-body resumption never sees a synthetic
            // frameless `pc=0, operands=[]` descriptor. Pure frameless
            // `TypeTest(SYMBOL|OTHER_SYMBOL)` and `Eq` are permitted and emit
            // non-resumable `DeoptReason::Fallback` (`deopt_id = 0`) on
            // `SymbolWithPos`.
            let requires_explicit_frame =
                matches!(
                    inst.op,
                    ir::Opcode::FixAdd { checked: true }
                        | ir::Opcode::FixSub { checked: true }
                        | ir::Opcode::FixMul { checked: true }
                        | ir::Opcode::FixDiv
                        | ir::Opcode::FixRem
                        | ir::Opcode::CheckType(_)
                        | ir::Opcode::CheckNonZero
                        | ir::Opcode::CheckBounds
                        | ir::Opcode::CheckEq(_)
                        | ir::Opcode::CheckNoOverflow
                        | ir::Opcode::UnboxF64
                        | ir::Opcode::StoreVecElem
                        | ir::Opcode::ItuGuard(_)
                        | ir::Opcode::Poll
                        | ir::Opcode::Opaque(_)
                        | ir::Opcode::OpaqueBool(_)
                ) || (matches!(entry_kind, CompiledEntryKind::OsrEntry { .. })
                    && matches!(inst.op, ir::Opcode::TypeTest(_) | ir::Opcode::Eq));
            if requires_explicit_frame && inst.frame.is_none() {
                return Err(ParallelCompileError::Define(format!(
                    "deopting SSA opcode {:?} missing FrameId",
                    inst.op
                )));
            }
            match &inst.op {
                ir::Opcode::AllocFloat => {
                    // Terminal `AllocFloat` immediately feeding `Term::Return` is
                    // fused into `NmjitLoopExit::ReturnedF64` (zero native alloc);
                    // non-terminal `AllocFloat` uses `nmjit_alloc_float` under Main's
                    // `world_heap` prologue guard.
                    let is_terminal_return = Some(inst_id) == last_inst
                        && inst.result.is_some()
                        && inst.result.map(|v| func.resolve(v).unwrap_or(v)) == terminal_return_val;
                    if !is_terminal_return {
                        needs_world_heap = true;
                    }
                }
                ir::Opcode::StoreVecElem => {
                    needs_world_heap = true;
                }
                ir::Opcode::Const(idx) => {
                    let i = *idx as usize;
                    let bits = func
                        .consts
                        .get(i)
                        .ok_or_else(|| ParallelCompileError::Define("bad const index".into()))?;
                    if i < source_constants_len {
                        min_constants_len = min_constants_len.max(i + 1);
                    } else {
                        // SAFETY: checking immediate tag bits only, never dereferencing.
                        let needs_root = unsafe {
                            crate::emacs_core::jit::compile::value_needs_jit_gc_root(
                                Value::from_bits(bits.0 as usize),
                            )
                        };
                        if needs_root {
                            return Err(ParallelCompileError::Define(
                                "synthetic heap or uninterned-symbol constant outside source pool"
                                    .into(),
                            ));
                        }
                    }
                }
                ir::Opcode::EnvConst(idx) => {
                    min_constants_len = min_constants_len.max(*idx as usize + 1);
                }
                ir::Opcode::Arg(idx) => {
                    if matches!(entry_kind, CompiledEntryKind::OsrEntry { .. }) {
                        return Err(ParallelCompileError::Define(
                            "Opcode::Arg is invalid in an OSR entry function".into(),
                        ));
                    }
                    if (*idx as usize) >= func.arity.native_arity() {
                        return Err(ParallelCompileError::Define(
                            "arg index out of range".into(),
                        ));
                    }
                }
                ir::Opcode::OsrSlot(idx) => {
                    let CompiledEntryKind::OsrEntry { depth, .. } = entry_kind else {
                        return Err(ParallelCompileError::Define(
                            "Opcode::OsrSlot is only valid in an OSR entry function".into(),
                        ));
                    };
                    if *idx >= depth {
                        return Err(ParallelCompileError::Define(
                            "OSR slot index out of range".into(),
                        ));
                    }
                }
                ir::Opcode::BoolConst(_)
                | ir::Opcode::TagFix
                | ir::Opcode::UntagFix
                | ir::Opcode::UnboxF64
                | ir::Opcode::LoadF64
                | ir::Opcode::BoolToLisp
                | ir::Opcode::IsNonNil
                | ir::Opcode::FixAdd { .. }
                | ir::Opcode::FixSub { .. }
                | ir::Opcode::FixMul { .. }
                | ir::Opcode::FixDiv
                | ir::Opcode::FixRem
                | ir::Opcode::FixCmp(_)
                | ir::Opcode::FixMinMax(_)
                | ir::Opcode::F64Add
                | ir::Opcode::F64Sub
                | ir::Opcode::F64Mul
                | ir::Opcode::F64Div
                | ir::Opcode::F64Cmp(_)
                | ir::Opcode::F64FromFix
                | ir::Opcode::F64Neg
                | ir::Opcode::F64Sqrt
                | ir::Opcode::TypeTest(_)
                | ir::Opcode::Eq
                | ir::Opcode::Select
                | ir::Opcode::CheckType(_)
                | ir::Opcode::CheckNonZero
                | ir::Opcode::CheckBounds
                | ir::Opcode::CheckNoOverflow
                | ir::Opcode::Refine(_)
                | ir::Opcode::LoadCar
                | ir::Opcode::LoadCdr
                | ir::Opcode::ItuGuard(_)
                | ir::Opcode::PublishRoot => {}
                ir::Opcode::Poll => {
                    has_polls = true;
                }
                ir::Opcode::CheckEq(bits) => {
                    // SAFETY: inspecting immediate tag bits only, never dereferencing.
                    let needs_root = unsafe {
                        crate::emacs_core::jit::compile::value_needs_jit_gc_root(Value::from_bits(
                            bits.0 as usize,
                        ))
                    };
                    if needs_root {
                        return Err(ParallelCompileError::Define(
                            "CheckEq with heap-object or uninterned-symbol constant is not GC-independent".into(),
                        ));
                    }
                }
                ir::Opcode::LoadVecLen
                | ir::Opcode::LoadVecSlots
                | ir::Opcode::LoadVecElem
                | ir::Opcode::LoadRecTag => {
                    if !array_offsets_ok {
                        return Err(ParallelCompileError::AbiLayout);
                    }
                }
                ir::Opcode::Opaque(op) | ir::Opcode::OpaqueBool(op) => {
                    match classify_opaque_op(op, array_offsets_ok) {
                        OpaqueOpSupport::Unsupported => {
                            return Err(ParallelCompileError::Define(format!(
                                "unsupported opaque op {op:?} in Slice 3.2c"
                            )));
                        }
                        OpaqueOpSupport::Pure => {}
                        OpaqueOpSupport::SideEffecting => {
                            if let Op::Call(n) = *op {
                                if (n as usize) > MAX_NMJIT_CALL_ARGS
                                    || inst.args.len() != (n as usize) + 1
                                {
                                    return Err(ParallelCompileError::Define(format!(
                                        "Op::Call({n}) exceeds MAX_NMJIT_CALL_ARGS ({MAX_NMJIT_CALL_ARGS})"
                                    )));
                                }
                                has_calls = true;
                            }
                            needs_world_heap = true;
                        }
                    }
                }
                other => {
                    return Err(ParallelCompileError::Define(format!(
                        "unsupported SSA opcode {other:?} in Slice 3.2c"
                    )));
                }
            }
        }
    }
    Ok((min_constants_len, needs_world_heap, has_polls, has_calls))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpaqueOpSupport {
    Unsupported,
    Pure,
    SideEffecting,
}

fn classify_opaque_op(op: &Op, array_offsets_ok: bool) -> OpaqueOpSupport {
    match op {
        Op::Null
        | Op::Not
        | Op::Consp
        | Op::Listp
        | Op::Symbolp
        | Op::Integerp
        | Op::Numberp
        | Op::Stringp
        | Op::Eq
        | Op::Car
        | Op::Cdr
        | Op::CarSafe
        | Op::CdrSafe
        | Op::Add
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
        | Op::Min => OpaqueOpSupport::Pure,
        Op::Aref => {
            if array_offsets_ok {
                OpaqueOpSupport::Pure
            } else {
                OpaqueOpSupport::Unsupported
            }
        }
        Op::Aset => OpaqueOpSupport::SideEffecting,
        Op::Call(n) => {
            if (*n as usize) <= MAX_NMJIT_CALL_ARGS {
                OpaqueOpSupport::SideEffecting
            } else {
                OpaqueOpSupport::Unsupported
            }
        }
        _ => OpaqueOpSupport::Unsupported,
    }
}

/// Fail-closed side-effect classification over every [`ir::Opcode`] variant.
///
/// Only explicitly allowlisted pure opcodes (and `Opaque`/`OpaqueBool` ops
/// classified [`OpaqueOpSupport::Pure`] in [`classify_opaque_op`]) return
/// `false`. Any future mutator, call, allocation, or newly added `ir::Opcode`
/// variant either fails to compile here or is conservatively treated as
/// side-effecting (refusing frameless `DeoptReason::Fallback` pc-0 replay).
fn opcode_has_side_effect(op: &ir::Opcode) -> bool {
    match op {
        ir::Opcode::Const(_)
        | ir::Opcode::EnvConst(_)
        | ir::Opcode::Arg(_)
        | ir::Opcode::OsrSlot(_)
        | ir::Opcode::BoolConst(_)
        | ir::Opcode::TagFix
        | ir::Opcode::UntagFix
        | ir::Opcode::UnboxF64
        | ir::Opcode::BoolToLisp
        | ir::Opcode::IsNonNil
        | ir::Opcode::FixAdd { .. }
        | ir::Opcode::FixSub { .. }
        | ir::Opcode::FixMul { .. }
        | ir::Opcode::FixDiv
        | ir::Opcode::FixRem
        | ir::Opcode::FixCmp(_)
        | ir::Opcode::FixMinMax(_)
        | ir::Opcode::F64Add
        | ir::Opcode::F64Sub
        | ir::Opcode::F64Mul
        | ir::Opcode::F64Div
        | ir::Opcode::F64Cmp(_)
        | ir::Opcode::F64FromFix
        | ir::Opcode::F64Neg
        | ir::Opcode::F64Sqrt
        | ir::Opcode::TypeTest(_)
        | ir::Opcode::Eq
        | ir::Opcode::Select
        | ir::Opcode::CheckType(_)
        | ir::Opcode::CheckNonZero
        | ir::Opcode::CheckBounds
        | ir::Opcode::CheckEq(_)
        | ir::Opcode::CheckNoOverflow
        | ir::Opcode::Refine(_)
        | ir::Opcode::LoadCar
        | ir::Opcode::LoadCdr
        | ir::Opcode::LoadVecLen
        | ir::Opcode::LoadVecSlots
        | ir::Opcode::LoadVecElem
        | ir::Opcode::LoadRecTag
        | ir::Opcode::LoadSymValue(_)
        | ir::Opcode::LoadF64
        | ir::Opcode::InlineEntry(_)
        | ir::Opcode::ItuGuard(_)
        | ir::Opcode::Poll
        | ir::Opcode::PublishRoot => false,
        ir::Opcode::Opaque(inner) | ir::Opcode::OpaqueBool(inner) => {
            !matches!(classify_opaque_op(inner, true), OpaqueOpSupport::Pure)
        }
        ir::Opcode::Sink(_)
        | ir::Opcode::StoreCar
        | ir::Opcode::StoreCdr
        | ir::Opcode::StoreVecElem
        | ir::Opcode::StoreSymValue(_)
        | ir::Opcode::AllocCons
        | ir::Opcode::AllocFloat
        | ir::Opcode::Call { .. }
        | ir::Opcode::Builtin(_) => true,
    }
}

/// If `val` (through `Alias`/`Refine` chains) is an unboxed `Rep::RawF64`
/// loaded directly from an existing live `Rep::Tagged` `Float` value
/// (`LoadF64(src)` or `UnboxF64(src)` where `src` has `TypeSet::FLOAT`),
/// return the canonical `src` value so deopt can preserve its exact `eq`
/// identity (e.g., an `aref`'d vector element) without boxing a new float.
fn orig_float_source(func: &ir::Func, val: ir::Value) -> Option<ir::Value> {
    let mut cur = func.resolve(val)?;
    if func.values[cur.index()].rep != ir::Rep::RawF64 {
        return None;
    }
    for _ in 0..=func.values.len() {
        let ir::ValueDef::Inst(def_id) = func.values[cur.index()].def else {
            return None;
        };
        let inst = &func.insts[def_id.index()];
        match inst.op {
            ir::Opcode::Refine(_) => {
                cur = func.resolve(inst.args[0])?;
            }
            ir::Opcode::LoadF64 | ir::Opcode::UnboxF64 => {
                let src = func.resolve(inst.args[0])?;
                let src_data = &func.values[src.index()];
                if src_data.rep == ir::Rep::Tagged
                    && (inst.op == ir::Opcode::LoadF64
                        || src_data.ty.is_subset(opt_types::TypeSet::FLOAT))
                {
                    return Some(src);
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

/// Exact backward dataflow liveness analysis computing the set of canonical
/// heap-possible `Rep::Tagged` SSA values live across each `Opcode::Poll`.
fn compute_poll_roots(func: &ir::Func) -> HashMap<ir::Inst, Vec<ir::Value>> {
    let nblocks = func.blocks.len();
    let mut live_in: Vec<HashSet<ir::Value>> = vec![HashSet::new(); nblocks];
    let mut live_out: Vec<HashSet<ir::Value>> = vec![HashSet::new(); nblocks];

    let resolve = |v: ir::Value| func.resolve(v).unwrap_or(v);

    let add_frame = |set: &mut HashSet<ir::Value>, mut frame: Option<ir::FrameId>| {
        while let Some(fid) = frame {
            let f = &func.frames[fid.index()];
            for &v in &f.stack {
                let rv = resolve(v);
                set.insert(rv);
                if let Some(orig) = orig_float_source(func, rv) {
                    set.insert(orig);
                }
                if let Some(&orig_phi) = func.raw_f64_orig_tagged.get(&rv) {
                    set.insert(resolve(orig_phi));
                }
            }
            frame = f.parent;
        }
    };

    loop {
        let mut changed = false;
        for b_idx in (0..nblocks).rev() {
            let block = &func.blocks[b_idx];
            let mut out = HashSet::new();
            for edge in block.term.edges() {
                let succ = &func.blocks[edge.target.index()];
                for &v in &live_in[edge.target.index()] {
                    if !succ.params.contains(&v) {
                        out.insert(v);
                    }
                }
                for &arg in &edge.args {
                    out.insert(resolve(arg));
                }
            }
            match &block.term {
                ir::Term::Return(v) | ir::Term::Branch { flag: v, .. } => {
                    out.insert(resolve(*v));
                }
                ir::Term::Switch { value, table, .. } => {
                    out.insert(resolve(*value));
                    out.insert(resolve(*table));
                }
                ir::Term::Deopt(fid) => add_frame(&mut out, Some(*fid)),
                ir::Term::Jump(_) | ir::Term::Unreachable => {}
            }

            let mut cur = out.clone();
            for &inst_id in block.insts.iter().rev() {
                let inst = &func.insts[inst_id.index()];
                if let Some(res) = inst.result {
                    cur.remove(&resolve(res));
                }
                for &arg in &inst.args {
                    cur.insert(resolve(arg));
                }
                add_frame(&mut cur, inst.frame);
            }
            for &param in &block.params {
                cur.remove(&resolve(param));
            }

            if out != live_out[b_idx] || cur != live_in[b_idx] {
                live_out[b_idx] = out;
                live_in[b_idx] = cur;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Second pass: walk each block backwards to record the exact rooted set at
    // every safepoint (`Opcode::Poll` and `Opcode::Opaque(Op::Call(_))`).
    let mut poll_roots = HashMap::new();
    for (b_idx, block) in func.blocks.iter().enumerate() {
        let mut cur = live_out[b_idx].clone();
        for &inst_id in block.insts.iter().rev() {
            let inst = &func.insts[inst_id.index()];
            // Remove `inst.result` BEFORE capturing the safepoint's live-across
            // set: a call produces its result AFTER the safepoint, so it is not
            // defined or live before the call.
            if let Some(res) = inst.result {
                cur.remove(&resolve(res));
            }
            let is_safepoint = matches!(
                inst.op,
                ir::Opcode::Poll
                    | ir::Opcode::Opaque(Op::Call(_))
                    | ir::Opcode::OpaqueBool(Op::Call(_))
            );
            if is_safepoint {
                let mut rooted_set = cur.clone();
                if inst.op == ir::Opcode::Poll {
                    add_frame(&mut rooted_set, inst.frame);
                }
                let mut roots: Vec<ir::Value> = rooted_set
                    .into_iter()
                    .filter(|&v| {
                        let vd = &func.values[v.index()];
                        vd.rep == ir::Rep::Tagged && vd.ty.may_need_root()
                    })
                    .collect();
                roots.sort_unstable();
                poll_roots.insert(inst_id, roots);
            }
            for &arg in &inst.args {
                cur.insert(resolve(arg));
            }
            add_frame(&mut cur, inst.frame);
        }
    }
    poll_roots
}

struct SsaLowerer<'a, 'b> {
    fb: &'a mut FunctionBuilder<'b>,
    func: &'a ir::Func,
    options: SsaCompileOptions,
    poll_ref: cranelift_codegen::ir::FuncRef,
    alloc_float_ref: Option<cranelift_codegen::ir::FuncRef>,
    aset_vector_ref: Option<cranelift_codegen::ir::FuncRef>,
    call_general_ref: Option<cranelift_codegen::ir::FuncRef>,
    resume_callee_deopt_ref: Option<cranelift_codegen::ir::FuncRef>,
    direct_call_sig_ref: Option<cranelift_codegen::ir::SigRef>,
    direct_call_by_pc: &'a HashMap<u32, usize>,
    direct_call_specs: &'a [DirectCallSpec],
    needs_world_heap: bool,
    poll_roots: &'a HashMap<ir::Inst, Vec<ir::Value>>,
    /// Pre-allocated `ExplicitSlot`s: slot 0 = `callee_func`, slots `1..=max_poll_roots`
    /// = live heap roots across `Opcode::Poll` and `Op::Call(_)`.
    root_slots: Vec<StackSlot>,
    call_args_slot: Option<StackSlot>,
    call_result_slot: Option<StackSlot>,
    callee_deopt_slot: Option<StackSlot>,
    /// One [`NativeCallFrame`] plus its frozen call-table copy. Absent when
    /// this function has no direct-call sites.
    call_frame_slot: Option<StackSlot>,
    /// x64 publishes the frame with a plain store (TSO is Release). Every
    /// other ISA uses Cranelift's `atomic_store`, which is SeqCst.
    release_atomic: bool,
    vars: Vec<Option<Variable>>,
    clif_blocks: Vec<ClifBlock>,
    deopt_descs: &'a mut Vec<DeoptDesc>,
    next_deopt_id: u32,
    v_rt: Variable,
    v_args_ptr: Variable,
    v_nargs: Variable,
    v_out_result: Variable,
    v_callee: Variable,
    v_consts_ptr: Variable,
    v_poll_ptr: Variable,
    v_itu_ptr: Option<Variable>,
    compile_itu_seq: Option<u64>,
    err_blk: ClifBlock,
    signal_blk: ClifBlock,
    arity_deopt_blk: ClifBlock,
    entry_kind: CompiledEntryKind,
    /// True if this function contains any side-effecting opcode: native
    /// mutation (`StoreVecElem`, `Opaque(Op::Aset | Op::Setcar | Op::Setcdr |
    /// Op::VarSet(_))`) or any Lisp call (`CallGeneral`, `DirectCall`).
    /// No frameless `DeoptReason::Fallback` may be emitted when true (even
    /// across a loop back-edge) because `DirectCall` treats `Fallback` as
    /// pre-mutation and retries the callee from pc 0, and a caller cannot
    /// resume framelessly after a call (`S3'` / `N4`).
    has_side_effect: bool,
    emitted_cons_reads: bool,
}

impl<'a, 'b> SsaLowerer<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        fb: &'a mut FunctionBuilder<'b>,
        func: &'a ir::Func,
        options: SsaCompileOptions,
        poll_ref: cranelift_codegen::ir::FuncRef,
        alloc_float_ref: Option<cranelift_codegen::ir::FuncRef>,
        aset_vector_ref: Option<cranelift_codegen::ir::FuncRef>,
        call_general_ref: Option<cranelift_codegen::ir::FuncRef>,
        resume_callee_deopt_ref: Option<cranelift_codegen::ir::FuncRef>,
        direct_call_sig_ref: Option<cranelift_codegen::ir::SigRef>,
        direct_call_by_pc: &'a HashMap<u32, usize>,
        direct_call_specs: &'a [DirectCallSpec],
        needs_world_heap: bool,
        has_calls: bool,
        entry_kind: CompiledEntryKind,
        poll_roots: &'a HashMap<ir::Inst, Vec<ir::Value>>,
        max_poll_roots: usize,
        compile_itu_seq: Option<u64>,
        deopt_descs: &'a mut Vec<DeoptDesc>,
        release_atomic: bool,
    ) -> Result<Self, ParallelCompileError> {
        let total_root_slots = 1 + max_poll_roots;
        let root_slots = (0..total_root_slots)
            .map(|_| {
                fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3))
            })
            .collect();
        let call_args_slot = has_calls.then(|| {
            fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (MAX_NMJIT_CALL_ARGS * 8) as u32,
                3,
            ))
        });
        let call_result_slot = has_calls.then(|| {
            fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3))
        });
        let direct_sites = has_calls && direct_call_sig_ref.is_some();
        let callee_deopt_slot = direct_sites.then(|| {
            fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                std::mem::size_of::<NmjitDeoptOut>() as u32,
                3,
            ))
        });
        let call_frame_slot = direct_sites.then(|| {
            fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                NativeCallFrame::SLOT_BYTES,
                3,
            ))
        });

        let mut vars = vec![None; func.values.len()];
        for (i, vd) in func.values.iter().enumerate() {
            if matches!(vd.def, ir::ValueDef::Alias(_)) {
                continue;
            }
            let ty = clif_type_for_rep(vd.rep)?;
            vars[i] = Some(fb.declare_var(ty));
        }

        let mut clif_blocks = Vec::with_capacity(func.blocks.len());
        for block in &func.blocks {
            let cb = fb.create_block();
            if block.cold {
                fb.set_cold_block(cb);
            }
            for &param in &block.params {
                let p = func.resolve(param).unwrap_or(param);
                let ty = clif_type_for_rep(func.values[p.index()].rep)?;
                fb.append_block_param(cb, ty);
            }
            clif_blocks.push(cb);
        }

        let v_rt = fb.declare_var(types::I64);
        let v_args_ptr = fb.declare_var(types::I64);
        let v_nargs = fb.declare_var(types::I64);
        let v_out_result = fb.declare_var(types::I64);
        let v_callee = fb.declare_var(types::I64);
        let v_consts_ptr = fb.declare_var(types::I64);
        let v_poll_ptr = fb.declare_var(types::I64);
        let v_itu_ptr = compile_itu_seq.map(|_| fb.declare_var(types::I64));

        let err_blk = fb.create_block();
        fb.set_cold_block(err_blk);
        let signal_blk = fb.create_block();
        fb.set_cold_block(signal_blk);
        let arity_deopt_blk = fb.create_block();
        fb.set_cold_block(arity_deopt_blk);

        Ok(Self {
            fb,
            func,
            options,
            poll_ref,
            alloc_float_ref,
            aset_vector_ref,
            call_general_ref,
            resume_callee_deopt_ref,
            direct_call_sig_ref,
            direct_call_by_pc,
            direct_call_specs,
            needs_world_heap,
            poll_roots,
            root_slots,
            call_args_slot,
            call_result_slot,
            callee_deopt_slot,
            call_frame_slot,
            release_atomic,
            vars,
            clif_blocks,
            deopt_descs,
            next_deopt_id: 1,
            v_rt,
            v_args_ptr,
            v_nargs,
            v_out_result,
            v_callee,
            v_consts_ptr,
            v_poll_ptr,
            v_itu_ptr,
            compile_itu_seq,
            err_blk,
            signal_blk,
            arity_deopt_blk,
            entry_kind,
            has_side_effect: func
                .insts
                .iter()
                .any(|inst| opcode_has_side_effect(&inst.op)),
            emitted_cons_reads: false,
        })
    }

    fn resolve(&self, v: ir::Value) -> ir::Value {
        self.func.resolve(v).unwrap_or(v)
    }

    fn var_of(&self, v: ir::Value) -> Variable {
        let r = self.resolve(v);
        self.vars[r.index()].expect("canonical SSA value has declared CLIF variable")
    }

    fn use_val(&mut self, v: ir::Value) -> ClifValue {
        let var = self.var_of(v);
        self.fb.use_var(var)
    }

    fn def_val(&mut self, v: ir::Value, cv: ClifValue) {
        let var = self.var_of(v);
        self.fb.def_var(var, cv);
    }

    fn val_rep(&self, v: ir::Value) -> ir::Rep {
        self.func.values[self.resolve(v).index()].rep
    }

    fn val_ty(&self, v: ir::Value) -> opt_types::TypeSet {
        self.func.values[self.resolve(v).index()].ty
    }

    fn alloc_deopt_id(&mut self) -> u32 {
        let id = self.next_deopt_id;
        self.next_deopt_id = self.next_deopt_id.saturating_add(1);
        id
    }

    fn emit_all(&mut self) -> Result<(), ParallelCompileError> {
        // Prologue block.
        let prologue = self.fb.create_block();
        self.fb.append_block_params_for_function_params(prologue);
        self.fb.switch_to_block(prologue);
        let rt = self.fb.block_params(prologue)[0];
        let args_ptr = self.fb.block_params(prologue)[1];
        let nargs = self.fb.block_params(prologue)[2];
        let out_result = self.fb.block_params(prologue)[3];
        self.fb.def_var(self.v_rt, rt);
        self.fb.def_var(self.v_args_ptr, args_ptr);
        self.fb.def_var(self.v_nargs, nargs);
        self.fb.def_var(self.v_out_result, out_result);
        emit_note_caller_return(self.fb, rt);

        // Prologue entry check:
        // - `FunctionEntry`: `required <= nargs <= required + optional`
        // - `OsrEntry { depth, .. }`: exact `nargs == depth`
        let bad_arity = match self.entry_kind {
            CompiledEntryKind::FunctionEntry => {
                let min_args = self.func.arity.required as i64;
                let max_args = (self.func.arity.required + self.func.arity.optional) as i64;
                let too_few = self
                    .fb
                    .ins()
                    .icmp_imm(IntCC::UnsignedLessThan, nargs, min_args);
                let too_many = self
                    .fb
                    .ins()
                    .icmp_imm(IntCC::UnsignedGreaterThan, nargs, max_args);
                self.fb.ins().bor(too_few, too_many)
            }
            CompiledEntryKind::OsrEntry { depth, .. } => {
                self.fb
                    .ins()
                    .icmp_imm(IntCC::NotEqual, nargs, i64::from(depth))
            }
        };
        let after_arity = self.fb.create_block();
        self.fb
            .ins()
            .brif(bad_arity, self.arity_deopt_blk, &[], after_arity, &[]);

        self.fb.switch_to_block(after_arity);
        // Optional `world_heap != null` prologue guard when the body contains
        // non-terminal `AllocFloat`, vector `Aset`, or inlined `sqrt`: turn-free
        // parallel owner threads (which pass `world_heap == null`) deopt cleanly
        // at pc=0 with zero partial mutation, while Main under `BatonWorldTurn`
        // (having verified `sqrt` primitive cell + depth before entry) proceeds.
        if self.needs_world_heap {
            let heap_ptr = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_WORLD_HEAP,
            );
            let no_heap = self.fb.ins().icmp_imm(IntCC::Equal, heap_ptr, 0);
            let after_heap = self.fb.create_block();
            self.fb
                .ins()
                .brif(no_heap, self.arity_deopt_blk, &[], after_heap, &[]);
            self.fb.switch_to_block(after_heap);
        }
        let callee = emit_active_word(
            self.fb,
            rt,
            NativeCallFrame::OFF_FUNC_BITS,
            OwnerRuntimeV2::OFF_CALLEE_FUNC,
        );
        self.fb.def_var(self.v_callee, callee);
        let consts_ptr = emit_active_word(
            self.fb,
            rt,
            NativeCallFrame::OFF_CONSTS_PTR,
            OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
        );
        self.fb.def_var(self.v_consts_ptr, consts_ptr);
        let poll_ptr = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_POLL_WORD_PTR,
        );
        self.fb.def_var(self.v_poll_ptr, poll_ptr);

        if let Some(v_itu_ptr) = self.v_itu_ptr {
            let wb_ptr = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_WORLD_BASES,
            );
            let itu_ptr = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                wb_ptr,
                WorldBases::OFF_ITU_INVALIDATION_SEQ_PTR,
            );
            self.fb.def_var(v_itu_ptr, itu_ptr);
        }

        let entry_cb = self.clif_blocks[self.func.entry.index()];
        self.fb.ins().jump(entry_cb, &[]);

        // Emit every SSA block in IR order.
        for b_idx in 0..self.func.blocks.len() {
            self.emit_block(b_idx)?;
        }

        // Shared error exit block.
        self.fb.switch_to_block(self.err_blk);
        let err_ret = self
            .fb
            .ins()
            .iconst(types::I32, NmjitLoopExit::Error as i64);
        self.fb.ins().return_(&[err_ret]);

        // Shared signal/throw exit block (`Slice 3.2c`).
        self.fb.switch_to_block(self.signal_blk);
        let sig_ret = self
            .fb
            .ins()
            .iconst(types::I32, NmjitLoopExit::Signal as i64);
        self.fb.ins().return_(&[sig_ret]);

        // Prologue entry-rejection deopt block:
        // - `FunctionEntry`: non-resumable pc-0 `DeoptReason::Fallback`.
        // - `OsrEntry`: non-resumable `DeoptReason::OsrEntryRejected` (zero
        //   loop iterations ran; caller resumes at `target_pc`, never `pc = 0`).
        let prologue_reason = match self.entry_kind {
            CompiledEntryKind::FunctionEntry => DeoptReason::Fallback,
            CompiledEntryKind::OsrEntry { .. } => DeoptReason::OsrEntryRejected,
        };
        let arity_deopt_id = self.alloc_deopt_id();
        self.deopt_descs.push(DeoptDesc {
            id: arity_deopt_id,
            reason: prologue_reason,
            resumable: false,
            frames: Vec::new(),
        });
        self.fb.switch_to_block(self.arity_deopt_blk);
        let rt_val = self.fb.use_var(self.v_rt);
        emit_deopt_return(self.fb, rt_val, arity_deopt_id, prologue_reason, &[]);

        self.fb.seal_all_blocks();
        Ok(())
    }

    fn emit_block(&mut self, b_idx: usize) -> Result<(), ParallelCompileError> {
        let cb = self.clif_blocks[b_idx];
        self.fb.switch_to_block(cb);

        // Bind IR block parameters from Cranelift block params.
        let param_count = self.func.blocks[b_idx].params.len();
        for p_idx in 0..param_count {
            let ir_param = self.func.blocks[b_idx].params[p_idx];
            let clif_param = self.fb.block_params(cb)[p_idx];
            self.def_val(ir_param, clif_param);
        }

        let inst_ids = self.func.blocks[b_idx].insts.clone();
        let term = self.func.blocks[b_idx].term.clone();
        // Fuse terminal `v = AllocFloat(raw_f64); Return(v)` directly into
        // `NmjitLoopExit::ReturnedF64` (zero native heap allocation).
        if let (Some(&last_id), ir::Term::Return(ret_val)) = (inst_ids.last(), &term) {
            let last_inst = &self.func.insts[last_id.index()];
            if last_inst.op == ir::Opcode::AllocFloat
                && last_inst.result.map(|v| self.resolve(v)) == Some(self.resolve(*ret_val))
            {
                let raw_arg = last_inst.args[0];
                for &inst_id in &inst_ids[..inst_ids.len() - 1] {
                    self.emit_inst(inst_id)?;
                }
                let out_ptr = self.fb.use_var(self.v_out_result);
                let f_val = self.use_val(raw_arg);
                let bits = self
                    .fb
                    .ins()
                    .bitcast(types::I64, MemFlagsData::new(), f_val);
                self.fb
                    .ins()
                    .store(MemFlagsData::trusted(), bits, out_ptr, 0);
                let ret = self
                    .fb
                    .ins()
                    .iconst(types::I32, NmjitLoopExit::ReturnedF64 as i64);
                self.fb.ins().return_(&[ret]);
                return Ok(());
            }
        }
        for inst_id in inst_ids {
            self.emit_inst(inst_id)?;
        }

        self.emit_term(&term)
    }

    fn edge_args(&mut self, edge: &ir::Edge) -> Vec<BlockArg> {
        edge.args
            .iter()
            .map(|&v| BlockArg::Value(self.use_val(v)))
            .collect()
    }

    fn emit_term(&mut self, term: &ir::Term) -> Result<(), ParallelCompileError> {
        match term {
            ir::Term::Unreachable => {
                self.fb.ins().trap(TrapCode::unwrap_user(1));
            }
            ir::Term::Jump(edge) => {
                let args = self.edge_args(edge);
                let target = self.clif_blocks[edge.target.index()];
                self.fb.ins().jump(target, &args);
            }
            ir::Term::Branch {
                flag,
                if_true,
                if_false,
            } => {
                let cond = self.use_val(*flag);
                let t_args = self.edge_args(if_true);
                let f_args = self.edge_args(if_false);
                let t_cb = self.clif_blocks[if_true.target.index()];
                let f_cb = self.clif_blocks[if_false.target.index()];
                self.fb.ins().brif(cond, t_cb, &t_args, f_cb, &f_args);
            }
            ir::Term::Return(val) => {
                let out_ptr = self.fb.use_var(self.v_out_result);
                let cv = self.use_val(*val);
                let (word, exit_code) = match self.val_rep(*val) {
                    ir::Rep::Tagged | ir::Rep::TaggedFix => (cv, NmjitLoopExit::Returned),
                    ir::Rep::RawInt => (emit_tag_fixnum(self.fb, cv), NmjitLoopExit::Returned),
                    ir::Rep::Bool => {
                        let t_val = self.fb.ins().iconst(types::I64, Value::T.bits() as i64);
                        let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                        (
                            self.fb.ins().select(cv, t_val, nil_val),
                            NmjitLoopExit::Returned,
                        )
                    }
                    ir::Rep::RawF64 => (
                        self.fb.ins().bitcast(types::I64, MemFlagsData::new(), cv),
                        NmjitLoopExit::ReturnedF64,
                    ),
                    other => {
                        return Err(ParallelCompileError::Define(format!(
                            "unsupported return rep {other:?}"
                        )));
                    }
                };
                self.fb
                    .ins()
                    .store(MemFlagsData::trusted(), word, out_ptr, 0);
                let ret = self.fb.ins().iconst(types::I32, exit_code as i64);
                self.fb.ins().return_(&[ret]);
            }
            ir::Term::Deopt(fid) => {
                self.emit_deopt_here(*fid, DeoptReason::TypeOrOverflow)?;
            }
            ir::Term::Switch { .. } => {
                return Err(ParallelCompileError::Define(
                    "Term::Switch unsupported in Slice 3.2a".into(),
                ));
            }
        }
        Ok(())
    }

    fn resolve_deopt_target(
        &self,
        frame: Option<ir::FrameId>,
    ) -> Result<DeoptTarget, ParallelCompileError> {
        match frame {
            Some(fid) => Ok(DeoptTarget::Frame(fid)),
            None => {
                if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. }) {
                    return Err(ParallelCompileError::Define(
                        "frameless Fallback deopt forbidden in OSR entry function".into(),
                    ));
                }
                if self.has_side_effect {
                    return Err(ParallelCompileError::Define(
                        "frameless Fallback deopt forbidden in side-effecting function".into(),
                    ));
                }
                Ok(DeoptTarget::FramelessFallback)
            }
        }
    }

    /// Create a cold deopt block that materializes `frame` and returns
    /// `NmjitLoopExit::Deopt`, without leaving the caller's current block.
    fn create_cold_deopt_block(
        &mut self,
        frame: Option<ir::FrameId>,
        reason: DeoptReason,
    ) -> Result<ClifBlock, ParallelCompileError> {
        let target = self.resolve_deopt_target(frame)?;
        let saved = self.fb.current_block().expect("active block");
        let cold = self.fb.create_block();
        self.fb.set_cold_block(cold);
        self.fb.switch_to_block(cold);
        match target {
            DeoptTarget::Frame(fid) => {
                let deopt_id = self.alloc_deopt_id();
                self.emit_deopt_here_with_id(fid, reason, deopt_id)?;
            }
            DeoptTarget::FramelessFallback => {
                // R1: Frameless deopts MUST NEVER emit a resumable descriptor or
                // resume mid-body with an empty operand stack — emit a clean
                // `DeoptReason::Fallback` (`deopt_id = 0`) so Main re-runs from pc 0.
                let rt_val = self.fb.use_var(self.v_rt);
                emit_deopt_return(self.fb, rt_val, 0, DeoptReason::Fallback, &[]);
            }
        }
        self.fb.switch_to_block(saved);
        Ok(cold)
    }

    /// Emit deopt materialization in the current block for `fid` (caller-first
    /// order if `parent` chain is present).
    fn emit_deopt_here(
        &mut self,
        fid: ir::FrameId,
        reason: DeoptReason,
    ) -> Result<(), ParallelCompileError> {
        let deopt_id = self.alloc_deopt_id();
        self.emit_deopt_here_with_id(fid, reason, deopt_id)
    }

    fn emit_deopt_here_with_id(
        &mut self,
        fid: ir::FrameId,
        reason: DeoptReason,
        deopt_id: u32,
    ) -> Result<(), ParallelCompileError> {
        let mut chain = Vec::new();
        let mut cur = Some(fid);
        while let Some(id) = cur {
            chain.push(id);
            cur = self.func.frames[id.index()].parent;
        }
        chain.reverse(); // caller-first order (`peer #17985 #8`)

        let mut spill_vals: Vec<ClifValue> = Vec::new();
        let mut frame_descs: Vec<DeoptFrameDesc> = Vec::with_capacity(chain.len());
        // R2: Deduplicate `RawF64` SSA values per deopt site so multiple stack
        // slots carrying the same canonical `RawF64` share ONE spill slot and
        // box ONE `FloatObj` (`(eq y z)` -> `t` on deopt).
        let mut f64_spill_slots: HashMap<ir::Value, u16> = HashMap::new();
        let mut f64_orig_spill_slots: HashMap<ir::Value, DeoptValueLoc> = HashMap::new();

        for frame_id in chain {
            let f = &self.func.frames[frame_id.index()];
            let mut operands = Vec::with_capacity(f.stack.len());
            for &ir_val in &f.stack {
                let canonical = self.resolve(ir_val);
                let rep = self.val_rep(canonical);
                if rep == ir::Rep::RawF64 {
                    // R2: If this `RawF64` came directly from `LoadF64` /
                    // `UnboxF64` of a live `Rep::Tagged` float (e.g. an `aref`
                    // vector element), spill the original `FloatObj` word so
                    // `(eq elem (aref v i))` stays `t` with zero re-boxing!
                    if let Some(orig_tagged) = orig_float_source(self.func, canonical) {
                        let idx = spill_vals.len();
                        if idx >= MAX_DEOPT_SPILL_WORDS {
                            return Err(ParallelCompileError::Define(
                                "deopt spill exceeds MAX_DEOPT_SPILL_WORDS".into(),
                            ));
                        }
                        let orig_cv = self.use_val(orig_tagged);
                        spill_vals.push(orig_cv);
                        operands.push(DeoptValueLoc::SpillSlot(idx as u16));
                        continue;
                    }
                    // B2: If this `RawF64` is a promoted loop phi with a
                    // companion `Rep::Tagged` `orig_phi` (carrying the entry
                    // `FloatObj` before reassignment, or `nil` after), spill
                    // both so zero-trip / iter-0 deopts preserve exact `eq`
                    // identity and post-reassignment deopts box lazily once.
                    if let Some(&orig_phi) = self.func.raw_f64_orig_tagged.get(&canonical) {
                        if let Some(&existing) = f64_orig_spill_slots.get(&canonical) {
                            operands.push(existing);
                            continue;
                        }
                        let idx = spill_vals.len();
                        if idx + 1 >= MAX_DEOPT_SPILL_WORDS {
                            return Err(ParallelCompileError::Define(
                                "deopt spill exceeds MAX_DEOPT_SPILL_WORDS".into(),
                            ));
                        }
                        let orig_cv = self.use_val(self.resolve(orig_phi));
                        let f64_cv = self.use_val(canonical);
                        let f64_bits =
                            self.fb
                                .ins()
                                .bitcast(types::I64, MemFlagsData::new(), f64_cv);
                        spill_vals.push(orig_cv);
                        spill_vals.push(f64_bits);
                        let loc = DeoptValueLoc::TaggedOrF64SpillSlot {
                            tagged_slot: idx as u16,
                            f64_slot: (idx + 1) as u16,
                        };
                        f64_orig_spill_slots.insert(canonical, loc);
                        operands.push(loc);
                        continue;
                    }
                    if let Some(&existing_slot) = f64_spill_slots.get(&canonical) {
                        operands.push(DeoptValueLoc::UnboxedF64SpillSlot(existing_slot));
                        continue;
                    }
                }
                let idx = spill_vals.len();
                if idx >= MAX_DEOPT_SPILL_WORDS {
                    return Err(ParallelCompileError::Define(
                        "deopt spill exceeds MAX_DEOPT_SPILL_WORDS".into(),
                    ));
                }
                let cv = self.use_val(canonical);
                let (word, loc) = match rep {
                    ir::Rep::Tagged | ir::Rep::TaggedFix => {
                        (cv, DeoptValueLoc::SpillSlot(idx as u16))
                    }
                    ir::Rep::RawInt => (
                        emit_tag_fixnum(self.fb, cv),
                        DeoptValueLoc::SpillSlot(idx as u16),
                    ),
                    ir::Rep::Bool => {
                        let t_val = self.fb.ins().iconst(types::I64, Value::T.bits() as i64);
                        let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                        (
                            self.fb.ins().select(cv, t_val, nil_val),
                            DeoptValueLoc::SpillSlot(idx as u16),
                        )
                    }
                    ir::Rep::RawF64 => {
                        let slot = idx as u16;
                        f64_spill_slots.insert(canonical, slot);
                        (
                            self.fb.ins().bitcast(types::I64, MemFlagsData::new(), cv),
                            DeoptValueLoc::UnboxedF64SpillSlot(slot),
                        )
                    }
                    other => {
                        return Err(ParallelCompileError::Define(format!(
                            "cannot materialize rep {other:?} in deopt frame"
                        )));
                    }
                };
                spill_vals.push(word);
                operands.push(loc);
            }
            frame_descs.push(DeoptFrameDesc {
                func_source: DeoptFuncSource::CalleeFunc,
                bytecode_pc: f.pc as usize,
                operands,
                bind_depth: u32::from(f.binds),
                handler_depth: u32::from(f.handlers),
            });
        }

        self.deopt_descs.push(DeoptDesc {
            id: deopt_id,
            reason,
            resumable: true,
            frames: frame_descs,
        });
        let rt_val = self.fb.use_var(self.v_rt);
        emit_deopt_return(self.fb, rt_val, deopt_id, reason, &spill_vals);
        Ok(())
    }

    /// Branch to a cold deopt block if `cond != 0`, otherwise continue in a
    /// freshly created fallthrough block.
    fn guard_deopt_if(
        &mut self,
        cond: ClifValue,
        frame: Option<ir::FrameId>,
        reason: DeoptReason,
    ) -> Result<(), ParallelCompileError> {
        let cold = self.create_cold_deopt_block(frame, reason)?;
        let cont = self.fb.create_block();
        self.fb.ins().brif(cond, cold, &[], cont, &[]);
        self.fb.switch_to_block(cont);
        Ok(())
    }

    /// Branch to a cold deopt block if `cond == 0` (i.e. guard requires `cond != 0`).
    fn guard_require(
        &mut self,
        cond: ClifValue,
        frame: Option<ir::FrameId>,
        reason: DeoptReason,
    ) -> Result<(), ParallelCompileError> {
        let cold = self.create_cold_deopt_block(frame, reason)?;
        let cont = self.fb.create_block();
        self.fb.ins().brif(cond, cont, &[], cold, &[]);
        self.fb.switch_to_block(cont);
        Ok(())
    }

    fn emit_as_raw_int(&mut self, v: ir::Value) -> ClifValue {
        let cv = self.use_val(v);
        match self.val_rep(v) {
            ir::Rep::RawInt => cv,
            ir::Rep::Tagged | ir::Rep::TaggedFix => {
                self.fb.ins().sshr_imm(cv, i64::from(FIXNUM_SHIFT))
            }
            other => unreachable!("expected fixnum rep, got {other:?}"),
        }
    }

    fn emit_from_raw_int(&mut self, raw: ClifValue, out_rep: ir::Rep) -> ClifValue {
        match out_rep {
            ir::Rep::RawInt => raw,
            ir::Rep::Tagged | ir::Rep::TaggedFix => emit_tag_fixnum(self.fb, raw),
            other => unreachable!("expected fixnum output rep, got {other:?}"),
        }
    }

    fn emit_fixnum_range_guard(
        &mut self,
        raw: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<(), ParallelCompileError> {
        let hi = self.fb.ins().icmp_imm(
            IntCC::SignedGreaterThan,
            raw,
            TaggedValue::MOST_POSITIVE_FIXNUM,
        );
        let lo = self.fb.ins().icmp_imm(
            IntCC::SignedLessThan,
            raw,
            TaggedValue::MOST_NEGATIVE_FIXNUM,
        );
        let ovf = self.fb.ins().bor(hi, lo);
        self.guard_deopt_if(ovf, frame, DeoptReason::TypeOrOverflow)
    }

    fn emit_is_fixnum(&mut self, tagged: ClifValue) -> ClifValue {
        let masked = self.fb.ins().band_imm(tagged, FIXNUM_CHECK_MASK as i64);
        self.fb
            .ins()
            .icmp_imm(IntCC::Equal, masked, FIXNUM_CHECK_VALUE as i64)
    }

    fn emit_veclike_tag_eq(&mut self, tagged: ClifValue, want: VecLikeType) -> ClifValue {
        let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
        let is_vec = self
            .fb
            .ins()
            .icmp_imm(IntCC::Equal, tag, TAG_VECLIKE as i64);
        let check_blk = self.fb.create_block();
        let merge_blk = self.fb.create_block();
        self.fb.append_block_param(merge_blk, types::I8);
        let zero = self.fb.ins().iconst(types::I8, 0);
        self.fb
            .ins()
            .brif(is_vec, check_blk, &[], merge_blk, &[BlockArg::Value(zero)]);

        self.fb.switch_to_block(check_blk);
        let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_VECLIKE as i64));
        let kind = self.fb.ins().load(
            types::I8,
            MemFlagsData::trusted(),
            ptr,
            VECLIKE_TYPE_TAG_OFFSET,
        );
        let matched = self.fb.ins().icmp_imm(IntCC::Equal, kind, want as i64);
        self.fb.ins().jump(merge_blk, &[BlockArg::Value(matched)]);

        self.fb.switch_to_block(merge_blk);
        self.fb.block_params(merge_blk)[0]
    }

    /// Emit an `I8` (`0` or `1`) membership test for `ts` on a tagged `Value`.
    /// Deopts conservatively on `SymbolWithPos` when testing symbol membership
    /// so `symbols-with-pos-enabled` is honored faithfully to GNU Emacs 31.1.
    fn emit_type_test(
        &mut self,
        tagged: ClifValue,
        ts: opt_types::TypeSet,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        use opt_types::{TypeKind, TypeSet};

        if ts.is_bottom() {
            return Ok(self.fb.ins().iconst(types::I8, 0));
        }
        if ts == TypeSet::TOP {
            return Ok(self.fb.ins().iconst(types::I8, 1));
        }
        if ts == TypeSet::FIXNUM {
            return Ok(self.emit_is_fixnum(tagged));
        }
        if ts == TypeSet::NIL {
            return Ok(self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, tagged, Value::NIL.bits() as i64));
        }
        if ts == TypeSet::T {
            return Ok(self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, tagged, Value::T.bits() as i64));
        }
        if ts == TypeSet::CONS {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            return Ok(self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64));
        }
        if ts == TypeSet::LIST {
            let is_nil = self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, tagged, Value::NIL.bits() as i64);
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let is_cons = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
            return Ok(self.fb.ins().bor(is_nil, is_cons));
        }
        if ts == TypeSet::STRING {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            return Ok(self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_STRING as i64));
        }
        if ts == TypeSet::FLOAT {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            return Ok(self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_FLOAT as i64));
        }
        if ts == TypeSet::VECTOR {
            return Ok(self.emit_veclike_tag_eq(tagged, VecLikeType::Vector));
        }
        if ts == TypeSet::RECORD {
            return Ok(self.emit_veclike_tag_eq(tagged, VecLikeType::Record));
        }
        if ts == TypeSet::BIGNUM {
            return Ok(self.emit_veclike_tag_eq(tagged, VecLikeType::Bignum));
        }
        if ts == TypeSet::MARKER {
            return Ok(self.emit_veclike_tag_eq(tagged, VecLikeType::Marker));
        }
        if ts == TypeSet::SYMBOL {
            // GNU `symbolp`: TAG_SYMBOL is always a symbol; SymbolWithPos
            // depends on dynamic `symbols-with-pos-enabled` -> deopt on it.
            let is_swp = self.emit_veclike_tag_eq(tagged, VecLikeType::SymbolWithPos);
            self.guard_deopt_if(is_swp, frame, DeoptReason::TypeOrOverflow)?;
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            return Ok(self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_SYMBOL as i64));
        }
        if ts == TypeSet::INTEGER {
            let is_fix = self.emit_is_fixnum(tagged);
            let is_big = self.emit_veclike_tag_eq(tagged, VecLikeType::Bignum);
            return Ok(self.fb.ins().bor(is_fix, is_big));
        }
        if ts == TypeSet::NUMBER {
            let is_fix = self.emit_is_fixnum(tagged);
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let is_flt = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_FLOAT as i64);
            let is_big = self.emit_veclike_tag_eq(tagged, VecLikeType::Bignum);
            let a = self.fb.ins().bor(is_fix, is_flt);
            return Ok(self.fb.ins().bor(a, is_big));
        }

        // General kind-set disjunction.
        let mut acc = self.fb.ins().iconst(types::I8, 0);
        if ts.contains(TypeKind::Fixnum) {
            let k = self.emit_is_fixnum(tagged);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Nil) {
            let k = self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, tagged, Value::NIL.bits() as i64);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::T) {
            let k = self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, tagged, Value::T.bits() as i64);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::OtherSymbol) {
            let is_swp = self.emit_veclike_tag_eq(tagged, VecLikeType::SymbolWithPos);
            self.guard_deopt_if(is_swp, frame, DeoptReason::TypeOrOverflow)?;
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let is_sym = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_SYMBOL as i64);
            let not_nil = self
                .fb
                .ins()
                .icmp_imm(IntCC::NotEqual, tagged, Value::NIL.bits() as i64);
            let not_t = self
                .fb
                .ins()
                .icmp_imm(IntCC::NotEqual, tagged, Value::T.bits() as i64);
            let a = self.fb.ins().band(is_sym, not_nil);
            let k = self.fb.ins().band(a, not_t);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Cons) {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let k = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::String) {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let k = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_STRING as i64);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Float) {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let k = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_FLOAT as i64);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Vector) {
            let k = self.emit_veclike_tag_eq(tagged, VecLikeType::Vector);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Record) {
            let k = self.emit_veclike_tag_eq(tagged, VecLikeType::Record);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Bignum) {
            let k = self.emit_veclike_tag_eq(tagged, VecLikeType::Bignum);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::Marker) {
            let k = self.emit_veclike_tag_eq(tagged, VecLikeType::Marker);
            acc = self.fb.ins().bor(acc, k);
        }
        if ts.contains(TypeKind::OtherVeclike) {
            let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
            let is_vl = self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, tag, TAG_VECLIKE as i64);
            let is_vec = self.emit_veclike_tag_eq(tagged, VecLikeType::Vector);
            let is_rec = self.emit_veclike_tag_eq(tagged, VecLikeType::Record);
            let is_big = self.emit_veclike_tag_eq(tagged, VecLikeType::Bignum);
            let is_mrk = self.emit_veclike_tag_eq(tagged, VecLikeType::Marker);
            let a = self.fb.ins().bor(is_vec, is_rec);
            let b = self.fb.ins().bor(is_big, is_mrk);
            let known = self.fb.ins().bor(a, b);
            let not_known = self.fb.ins().icmp_imm(IntCC::Equal, known, 0);
            let k = self.fb.ins().band(is_vl, not_known);
            acc = self.fb.ins().bor(acc, k);
        }
        Ok(acc)
    }

    fn emit_eq_bool(
        &mut self,
        a: ClifValue,
        b: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let exact = self.fb.ins().icmp(IntCC::Equal, a, b);
        let check_swp = self.fb.create_block();
        let merge = self.fb.create_block();
        self.fb.append_block_param(merge, types::I8);
        let one = self.fb.ins().iconst(types::I8, 1);
        self.fb
            .ins()
            .brif(exact, merge, &[BlockArg::Value(one)], check_swp, &[]);

        // Non-identical words: GNU `eq` returns nil unless either operand is a
        // `SymbolWithPos` (when `symbols-with-pos-enabled` is non-nil).
        self.fb.switch_to_block(check_swp);
        let a_swp = self.emit_veclike_tag_eq(a, VecLikeType::SymbolWithPos);
        let b_swp = self.emit_veclike_tag_eq(b, VecLikeType::SymbolWithPos);
        let any_swp = self.fb.ins().bor(a_swp, b_swp);
        self.guard_deopt_if(any_swp, frame, DeoptReason::TypeOrOverflow)?;
        let zero = self.fb.ins().iconst(types::I8, 0);
        self.fb.ins().jump(merge, &[BlockArg::Value(zero)]);

        self.fb.switch_to_block(merge);
        Ok(self.fb.block_params(merge)[0])
    }

    fn emit_cons_field_load(&mut self, tagged_cons: ClifValue, offset: i32) -> ClifValue {
        self.emitted_cons_reads = true;
        let disp = offset - TAG_CONS as i32;
        match self.options.cons_read_order {
            super::loop_compiler::ConsReadOrder::MainPlain => {
                self.fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), tagged_cons, disp)
            }
            super::loop_compiler::ConsReadOrder::OwnerAtomic => {
                let addr = self.fb.ins().iadd_imm(tagged_cons, disp as i64);
                self.fb
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), addr)
            }
        }
    }

    fn emit_car_cdr(
        &mut self,
        arg: ir::Value,
        offset: i32,
        safe: bool,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let v = self.use_val(arg);
        let ty = self.val_ty(arg);
        if ty.is_subset(opt_types::TypeSet::CONS) {
            return Ok(self.emit_cons_field_load(v, offset));
        }

        let tag = self.fb.ins().band_imm(v, TAG_MASK as i64);
        let is_cons = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
        let cons_blk = self.fb.create_block();
        let non_cons_blk = self.fb.create_block();
        let merge_blk = self.fb.create_block();
        self.fb.append_block_param(merge_blk, types::I64);
        self.fb
            .ins()
            .brif(is_cons, cons_blk, &[], non_cons_blk, &[]);

        self.fb.switch_to_block(cons_blk);
        let loaded = self.emit_cons_field_load(v, offset);
        self.fb.ins().jump(merge_blk, &[BlockArg::Value(loaded)]);

        self.fb.switch_to_block(non_cons_blk);
        if !safe && !ty.is_subset(opt_types::TypeSet::LIST) {
            let is_nil = self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, v, Value::NIL.bits() as i64);
            self.guard_require(is_nil, frame, DeoptReason::TypeOrOverflow)?;
        }
        let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
        self.fb.ins().jump(merge_blk, &[BlockArg::Value(nil_val)]);

        self.fb.switch_to_block(merge_blk);
        Ok(self.fb.block_params(merge_blk)[0])
    }

    fn emit_inst(&mut self, inst_id: ir::Inst) -> Result<(), ParallelCompileError> {
        let inst = self.func.insts[inst_id.index()].clone();
        let res = inst.result;
        let out_rep = res.map(|v| self.val_rep(v));

        let computed: Option<ClifValue> = match &inst.op {
            ir::Opcode::Const(idx) => {
                let i = *idx as usize;
                let word = if i < self.options.source_constants_len {
                    let base = self.fb.use_var(self.v_consts_ptr);
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), base, (i as i32) * 8)
                } else {
                    let bits = self.func.consts[i].0;
                    self.fb.ins().iconst(types::I64, bits as i64)
                };
                Some(match out_rep.unwrap() {
                    ir::Rep::RawInt => self.fb.ins().sshr_imm(word, i64::from(FIXNUM_SHIFT)),
                    ir::Rep::Bool => {
                        self.fb
                            .ins()
                            .icmp_imm(IntCC::NotEqual, word, Value::NIL.bits() as i64)
                    }
                    _ => word,
                })
            }
            ir::Opcode::EnvConst(idx) => {
                let base = self.fb.use_var(self.v_consts_ptr);
                let word = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    base,
                    (*idx as i32) * 8,
                );
                Some(word)
            }
            ir::Opcode::OsrSlot(idx) => {
                let args_ptr = self.fb.use_var(self.v_args_ptr);
                let word = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    args_ptr,
                    (*idx as i32) * 8,
                );
                Some(word)
            }
            ir::Opcode::Arg(idx) => {
                let i = *idx as usize;
                let args_ptr = self.fb.use_var(self.v_args_ptr);
                let word = if i < self.func.arity.required {
                    self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        args_ptr,
                        (i as i32) * 8,
                    )
                } else {
                    let nargs = self.fb.use_var(self.v_nargs);
                    let present =
                        self.fb
                            .ins()
                            .icmp_imm(IntCC::UnsignedGreaterThan, nargs, i as i64);
                    let load_blk = self.fb.create_block();
                    let merge_blk = self.fb.create_block();
                    self.fb.append_block_param(merge_blk, types::I64);
                    let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                    self.fb.ins().brif(
                        present,
                        load_blk,
                        &[],
                        merge_blk,
                        &[BlockArg::Value(nil_val)],
                    );
                    self.fb.switch_to_block(load_blk);
                    let loaded = self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        args_ptr,
                        (i as i32) * 8,
                    );
                    self.fb.ins().jump(merge_blk, &[BlockArg::Value(loaded)]);
                    self.fb.switch_to_block(merge_blk);
                    self.fb.block_params(merge_blk)[0]
                };
                Some(word)
            }
            ir::Opcode::BoolConst(b) => Some(self.fb.ins().iconst(types::I8, i64::from(*b))),
            ir::Opcode::TagFix => {
                let raw = self.emit_as_raw_int(inst.args[0]);
                Some(emit_tag_fixnum(self.fb, raw))
            }
            ir::Opcode::UntagFix => {
                let tagged = self.use_val(inst.args[0]);
                Some(self.fb.ins().sshr_imm(tagged, i64::from(FIXNUM_SHIFT)))
            }
            ir::Opcode::LoadF64 => {
                let arg = inst.args[0];
                let tagged = self.use_val(arg);
                if !self.val_ty(arg).is_subset(opt_types::TypeSet::FLOAT) {
                    let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
                    let is_flt = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_FLOAT as i64);
                    self.guard_require(is_flt, inst.frame, DeoptReason::TypeOrOverflow)?;
                }
                let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_FLOAT as i64));
                Some(self.fb.ins().load(
                    types::F64,
                    MemFlagsData::trusted(),
                    ptr,
                    FLOAT_VALUE_OFFSET,
                ))
            }
            ir::Opcode::UnboxF64 => {
                let arg = inst.args[0];
                let tagged = self.use_val(arg);
                if self.val_ty(arg).is_subset(opt_types::TypeSet::FLOAT) {
                    let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_FLOAT as i64));
                    Some(self.fb.ins().load(
                        types::F64,
                        MemFlagsData::trusted(),
                        ptr,
                        FLOAT_VALUE_OFFSET,
                    ))
                } else {
                    // Accept both `Float` and exact-precision `Fixnum` (GNU
                    // `extract_float` for `sqrt` etc.); deopt on anything else.
                    let tag = self.fb.ins().band_imm(tagged, TAG_MASK as i64);
                    let is_flt = self.fb.ins().icmp_imm(IntCC::Equal, tag, TAG_FLOAT as i64);
                    let flt_blk = self.fb.create_block();
                    let fix_blk = self.fb.create_block();
                    let join_blk = self.fb.create_block();
                    self.fb.append_block_param(join_blk, types::F64);
                    self.fb.ins().brif(is_flt, flt_blk, &[], fix_blk, &[]);
                    self.fb.switch_to_block(flt_blk);
                    let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_FLOAT as i64));
                    let fv = self.fb.ins().load(
                        types::F64,
                        MemFlagsData::trusted(),
                        ptr,
                        FLOAT_VALUE_OFFSET,
                    );
                    self.fb.ins().jump(join_blk, &[BlockArg::Value(fv)]);
                    self.fb.switch_to_block(fix_blk);
                    let is_fix = self.emit_is_fixnum(tagged);
                    self.guard_require(is_fix, inst.frame, DeoptReason::TypeOrOverflow)?;
                    let raw_i = self.fb.ins().sshr_imm(tagged, i64::from(FIXNUM_SHIFT));
                    let converted = self.fb.ins().fcvt_from_sint(types::F64, raw_i);
                    self.fb.ins().jump(join_blk, &[BlockArg::Value(converted)]);
                    self.fb.switch_to_block(join_blk);
                    Some(self.fb.block_params(join_blk)[0])
                }
            }
            ir::Opcode::AllocFloat => {
                let raw_f = self.use_val(inst.args[0]);
                let rt = self.fb.use_var(self.v_rt);
                let af_ref = self
                    .alloc_float_ref
                    .expect("AllocFloat helper declared when needs_world_heap");
                let call = self.fb.ins().call(af_ref, &[rt, raw_f]);
                Some(self.fb.inst_results(call)[0])
            }
            ir::Opcode::StoreVecElem => {
                let vec = self.use_val(inst.args[0]);
                let idx = self.require_fixnum_raw(inst.args[1], inst.frame)?;
                let item = self.use_val(inst.args[2]);
                let rt = self.fb.use_var(self.v_rt);
                let av_ref = self
                    .aset_vector_ref
                    .expect("Aset helper declared when needs_world_heap");
                let call = self.fb.ins().call(av_ref, &[rt, vec, idx, item]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, inst.frame, DeoptReason::TypeOrOverflow)?;
                if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. }) {
                    let rt_ptr = self.fb.use_var(self.v_rt);
                    let one = self.fb.ins().iconst(types::I32, 1);
                    self.fb.ins().store(
                        MemFlagsData::trusted(),
                        one,
                        rt_ptr,
                        OwnerRuntimeV2::OFF_OSR_PROGRESS,
                    );
                }
                inst.result.map(|_| item)
            }
            ir::Opcode::BoolToLisp => {
                let flag = self.use_val(inst.args[0]);
                let t_val = self.fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                Some(self.fb.ins().select(flag, t_val, nil_val))
            }
            ir::Opcode::IsNonNil => {
                let arg = inst.args[0];
                let cv = self.use_val(arg);
                Some(match self.val_rep(arg) {
                    ir::Rep::Bool => cv,
                    ir::Rep::RawInt | ir::Rep::RawF64 => self.fb.ins().iconst(types::I8, 1),
                    _ => self
                        .fb
                        .ins()
                        .icmp_imm(IntCC::NotEqual, cv, Value::NIL.bits() as i64),
                })
            }
            ir::Opcode::Refine(_) => Some(self.use_val(inst.args[0])),
            ir::Opcode::Select => {
                let cond = self.use_val(inst.args[0]);
                let a = self.use_val(inst.args[1]);
                let b = self.use_val(inst.args[2]);
                Some(self.fb.ins().select(cond, a, b))
            }
            ir::Opcode::FixAdd { checked } => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let sum = self.fb.ins().iadd(a, b);
                if *checked {
                    self.emit_fixnum_range_guard(sum, inst.frame)?;
                }
                Some(self.emit_from_raw_int(sum, out_rep.unwrap()))
            }
            ir::Opcode::FixSub { checked } => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let diff = self.fb.ins().isub(a, b);
                if *checked {
                    self.emit_fixnum_range_guard(diff, inst.frame)?;
                }
                Some(self.emit_from_raw_int(diff, out_rep.unwrap()))
            }
            ir::Opcode::FixMul { checked } => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let prod = if *checked {
                    let (lo, ovf) = self.fb.ins().smul_overflow(a, b);
                    self.guard_deopt_if(ovf, inst.frame, DeoptReason::TypeOrOverflow)?;
                    self.emit_fixnum_range_guard(lo, inst.frame)?;
                    lo
                } else {
                    self.fb.ins().imul(a, b)
                };
                Some(self.emit_from_raw_int(prod, out_rep.unwrap()))
            }
            ir::Opcode::FixDiv => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let is_zero = self.fb.ins().icmp_imm(IntCC::Equal, b, 0);
                let is_min =
                    self.fb
                        .ins()
                        .icmp_imm(IntCC::Equal, a, TaggedValue::MOST_NEGATIVE_FIXNUM);
                let is_neg1 = self.fb.ins().icmp_imm(IntCC::Equal, b, -1);
                let min_div_neg1 = self.fb.ins().band(is_min, is_neg1);
                let bad = self.fb.ins().bor(is_zero, min_div_neg1);
                self.guard_deopt_if(bad, inst.frame, DeoptReason::TypeOrOverflow)?;
                let q = self.fb.ins().sdiv(a, b);
                Some(self.emit_from_raw_int(q, out_rep.unwrap()))
            }
            ir::Opcode::FixRem => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let is_zero = self.fb.ins().icmp_imm(IntCC::Equal, b, 0);
                self.guard_deopt_if(is_zero, inst.frame, DeoptReason::TypeOrOverflow)?;
                let r = self.fb.ins().srem(a, b);
                Some(self.emit_from_raw_int(r, out_rep.unwrap()))
            }
            ir::Opcode::FixCmp(cmp) => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let cc = match cmp {
                    ir::Cmp::Eq => IntCC::Equal,
                    ir::Cmp::Ne => IntCC::NotEqual,
                    ir::Cmp::Lt => IntCC::SignedLessThan,
                    ir::Cmp::Le => IntCC::SignedLessThanOrEqual,
                    ir::Cmp::Gt => IntCC::SignedGreaterThan,
                    ir::Cmp::Ge => IntCC::SignedGreaterThanOrEqual,
                };
                let flag = self.fb.ins().icmp(cc, a, b);
                Some(self.emit_bool_for_rep(flag, out_rep.unwrap()))
            }
            ir::Opcode::FixMinMax(mm) => {
                let a = self.emit_as_raw_int(inst.args[0]);
                let b = self.emit_as_raw_int(inst.args[1]);
                let cc = match mm {
                    ir::MinMax::Min => IntCC::SignedLessThan,
                    ir::MinMax::Max => IntCC::SignedGreaterThan,
                };
                let pick_a = self.fb.ins().icmp(cc, a, b);
                let raw = self.fb.ins().select(pick_a, a, b);
                Some(self.emit_from_raw_int(raw, out_rep.unwrap()))
            }
            ir::Opcode::F64Add => {
                let a = self.use_val(inst.args[0]);
                let b = self.use_val(inst.args[1]);
                Some(self.fb.ins().fadd(a, b))
            }
            ir::Opcode::F64Sub => {
                let a = self.use_val(inst.args[0]);
                let b = self.use_val(inst.args[1]);
                Some(self.fb.ins().fsub(a, b))
            }
            ir::Opcode::F64Mul => {
                let a = self.use_val(inst.args[0]);
                let b = self.use_val(inst.args[1]);
                Some(self.fb.ins().fmul(a, b))
            }
            ir::Opcode::F64Div => {
                let a = self.use_val(inst.args[0]);
                let b = self.use_val(inst.args[1]);
                Some(self.fb.ins().fdiv(a, b))
            }
            ir::Opcode::F64Cmp(cmp) => {
                let a = self.use_val(inst.args[0]);
                let b = self.use_val(inst.args[1]);
                let cc = match cmp {
                    ir::Cmp::Eq => FloatCC::Equal,
                    ir::Cmp::Ne => FloatCC::NotEqual,
                    ir::Cmp::Lt => FloatCC::LessThan,
                    ir::Cmp::Le => FloatCC::LessThanOrEqual,
                    ir::Cmp::Gt => FloatCC::GreaterThan,
                    ir::Cmp::Ge => FloatCC::GreaterThanOrEqual,
                };
                let flag = self.fb.ins().fcmp(cc, a, b);
                Some(self.emit_bool_for_rep(flag, out_rep.unwrap()))
            }
            ir::Opcode::F64FromFix => {
                let raw = self.emit_as_raw_int(inst.args[0]);
                Some(self.fb.ins().fcvt_from_sint(types::F64, raw))
            }
            ir::Opcode::F64Neg => {
                // Exact IEEE-754 sign-bit flip without CLIF `fneg` NaN-sign rewriting.
                let x = self.use_val(inst.args[0]);
                let bits = self.fb.ins().bitcast(types::I64, MemFlagsData::new(), x);
                let sign_bit = self.fb.ins().iconst(types::I64, i64::MIN);
                let flipped = self.fb.ins().bxor(bits, sign_bit);
                Some(
                    self.fb
                        .ins()
                        .bitcast(types::F64, MemFlagsData::new(), flipped),
                )
            }
            ir::Opcode::F64Sqrt => {
                let x = self.use_val(inst.args[0]);
                Some(self.fb.ins().sqrt(x))
            }
            ir::Opcode::TypeTest(ts) => {
                let arg = inst.args[0];
                let cv = self.use_val(arg);
                let flag = match self.val_rep(arg) {
                    ir::Rep::RawInt => self.fb.ins().iconst(
                        types::I8,
                        i64::from(ts.contains(opt_types::TypeKind::Fixnum)),
                    ),
                    ir::Rep::RawF64 => self.fb.ins().iconst(
                        types::I8,
                        i64::from(ts.contains(opt_types::TypeKind::Float)),
                    ),
                    _ => self.emit_type_test(cv, *ts, inst.frame)?,
                };
                Some(self.emit_bool_for_rep(flag, out_rep.unwrap()))
            }
            ir::Opcode::Eq => {
                let a = self.use_val(inst.args[0]);
                let b = self.use_val(inst.args[1]);
                let flag = self.emit_eq_bool(a, b, inst.frame)?;
                Some(self.emit_bool_for_rep(flag, out_rep.unwrap()))
            }
            ir::Opcode::CheckType(ts) => {
                let arg = inst.args[0];
                let cv = self.use_val(arg);
                match self.val_rep(arg) {
                    ir::Rep::RawInt => {
                        if !ts.contains(opt_types::TypeKind::Fixnum) {
                            let one = self.fb.ins().iconst(types::I8, 1);
                            self.guard_deopt_if(one, inst.frame, DeoptReason::TypeOrOverflow)?;
                        }
                    }
                    ir::Rep::RawF64 => {
                        if !ts.contains(opt_types::TypeKind::Float) {
                            let one = self.fb.ins().iconst(types::I8, 1);
                            self.guard_deopt_if(one, inst.frame, DeoptReason::TypeOrOverflow)?;
                        }
                    }
                    _ => {
                        let ok = self.emit_type_test(cv, *ts, inst.frame)?;
                        self.guard_require(ok, inst.frame, DeoptReason::TypeOrOverflow)?;
                    }
                }
                res.map(|_| cv)
            }
            ir::Opcode::CheckNonZero => {
                let raw = self.emit_as_raw_int(inst.args[0]);
                let is_zero = self.fb.ins().icmp_imm(IntCC::Equal, raw, 0);
                self.guard_deopt_if(is_zero, inst.frame, DeoptReason::TypeOrOverflow)?;
                res.map(|_| self.use_val(inst.args[0]))
            }
            ir::Opcode::CheckBounds => {
                // args: [idx, len] (both RawInt or TaggedFix)
                let idx = self.emit_as_raw_int(inst.args[0]);
                let len = self.emit_as_raw_int(inst.args[1]);
                let neg = self.fb.ins().icmp_imm(IntCC::SignedLessThan, idx, 0);
                let oob = self
                    .fb
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, idx, len);
                let bad = self.fb.ins().bor(neg, oob);
                self.guard_deopt_if(bad, inst.frame, DeoptReason::TypeOrOverflow)?;
                res.map(|_| self.use_val(inst.args[0]))
            }
            ir::Opcode::CheckEq(bits) => {
                let cv = self.use_val(inst.args[0]);
                let eq = self.fb.ins().icmp_imm(IntCC::Equal, cv, bits.0 as i64);
                self.guard_require(eq, inst.frame, DeoptReason::TypeOrOverflow)?;
                res.map(|_| cv)
            }
            ir::Opcode::CheckNoOverflow => {
                let raw = self.emit_as_raw_int(inst.args[0]);
                self.emit_fixnum_range_guard(raw, inst.frame)?;
                res.map(|_| self.use_val(inst.args[0]))
            }
            ir::Opcode::LoadCar => {
                Some(self.emit_car_cdr(inst.args[0], CONS_CAR_OFFSET, false, inst.frame)?)
            }
            ir::Opcode::LoadCdr => {
                Some(self.emit_car_cdr(inst.args[0], CONS_CDR_OFFSET, false, inst.frame)?)
            }
            ir::Opcode::LoadVecLen => {
                let offs = jit_layout::heap::plain_array_offsets()
                    .ok_or(ParallelCompileError::AbiLayout)?;
                let tagged = self.use_val(inst.args[0]);
                let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_VECLIKE as i64));
                let len = self
                    .fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), ptr, offs.length);
                Some(self.emit_from_raw_int(len, out_rep.unwrap()))
            }
            ir::Opcode::LoadVecSlots => {
                let offs = jit_layout::heap::plain_array_offsets()
                    .ok_or(ParallelCompileError::AbiLayout)?;
                let tagged = self.use_val(inst.args[0]);
                let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_VECLIKE as i64));
                Some(
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ptr, offs.slots),
                )
            }
            ir::Opcode::LoadVecElem => {
                let offs = jit_layout::heap::plain_array_offsets()
                    .ok_or(ParallelCompileError::AbiLayout)?;
                let slots = self.use_val(inst.args[0]);
                let idx = self.emit_as_raw_int(inst.args[1]);
                let byte_off = self.fb.ins().ishl_imm(idx, offs.element_shift);
                let elem_ptr = self.fb.ins().iadd(slots, byte_off);
                Some(
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), elem_ptr, 0),
                )
            }
            ir::Opcode::LoadRecTag => {
                let offs = jit_layout::heap::plain_array_offsets()
                    .ok_or(ParallelCompileError::AbiLayout)?;
                let tagged = self.use_val(inst.args[0]);
                let ptr = self.fb.ins().iadd_imm(tagged, -(TAG_VECLIKE as i64));
                let len = self
                    .fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), ptr, offs.length);
                let empty = self.fb.ins().icmp_imm(IntCC::Equal, len, 0);
                self.guard_deopt_if(empty, inst.frame, DeoptReason::TypeOrOverflow)?;
                let slots =
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ptr, offs.slots);
                Some(
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), slots, 0),
                )
            }
            ir::Opcode::ItuGuard(_) => {
                let itu_ptr = self.fb.use_var(self.v_itu_ptr.expect("itu_ptr declared"));
                let compile_seq = self
                    .compile_itu_seq
                    .expect("compile_itu_seq captured when ItuGuard present");
                let cur = self
                    .fb
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), itu_ptr);
                // R4: Compare against the compile-time sequence so both
                // pre-call invalidations (between compile and call) AND
                // mid-activation invalidations deopt AT the guard's exact pc.
                let changed = self
                    .fb
                    .ins()
                    .icmp_imm(IntCC::NotEqual, cur, compile_seq as i64);
                // Deopt AT this guard's exact `frame.pc` (never after it!).
                self.guard_deopt_if(changed, inst.frame, DeoptReason::ItuGuardInvalidated)?;
                None
            }
            ir::Opcode::Poll => {
                if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. }) {
                    let rt_ptr = self.fb.use_var(self.v_rt);
                    let one = self.fb.ins().iconst(types::I32, 1);
                    self.fb.ins().store(
                        MemFlagsData::trusted(),
                        one,
                        rt_ptr,
                        OwnerRuntimeV2::OFF_OSR_PROGRESS,
                    );
                }
                if self.options.emit_polls {
                    self.emit_poll_safepoint(inst_id, inst.frame)?;
                }
                None
            }
            ir::Opcode::PublishRoot => None,
            ir::Opcode::Opaque(Op::Call(n)) | ir::Opcode::OpaqueBool(Op::Call(n)) => {
                Some(self.emit_call_op(inst_id, inst.pc, *n as usize, &inst.args, out_rep)?)
            }
            ir::Opcode::Opaque(op) => self.emit_opaque_op(op, &inst.args, out_rep, inst.frame)?,
            ir::Opcode::OpaqueBool(op) => {
                self.emit_opaque_op(op, &inst.args, out_rep, inst.frame)?
            }
            other => {
                return Err(ParallelCompileError::Define(format!(
                    "unsupported SSA opcode {other:?}"
                )));
            }
        };

        if let (Some(res_id), Some(cv)) = (res, computed) {
            self.def_val(res_id, cv);
        }
        Ok(())
    }

    fn emit_bool_for_rep(&mut self, flag: ClifValue, rep: ir::Rep) -> ClifValue {
        match rep {
            ir::Rep::Bool => flag,
            ir::Rep::Tagged | ir::Rep::TaggedFix => {
                let t_val = self.fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                self.fb.ins().select(flag, t_val, nil_val)
            }
            other => unreachable!("unexpected boolean output rep {other:?}"),
        }
    }

    /// Cold-only `UserStackMap` + `CallConv::PreserveAll` poll emission (`D1` / `Q3`).
    fn emit_poll_safepoint(
        &mut self,
        inst_id: ir::Inst,
        frame: Option<ir::FrameId>,
    ) -> Result<(), ParallelCompileError> {
        let poll_ptr = self.fb.use_var(self.v_poll_ptr);
        let poll_word = self
            .fb
            .ins()
            .load(types::I64, MemFlagsData::trusted(), poll_ptr, 0);

        let cold_poll = self.fb.create_block();
        self.fb.set_cold_block(cold_poll);
        let cold_poll_deopt = self.fb.create_block();
        self.fb.set_cold_block(cold_poll_deopt);
        let hot_cont = self.fb.create_block();

        self.fb.ins().brif(poll_word, cold_poll, &[], hot_cont, &[]);

        // Cold poll block: spill `callee_func` (slot 0) + live heap roots ONLY here.
        self.fb.switch_to_block(cold_poll);
        let roots = self
            .poll_roots
            .get(&inst_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let callee = self.fb.use_var(self.v_callee);
        self.fb
            .ins()
            .stack_store(types::I64, callee, self.root_slots[0], 0);
        for (i, &rv) in roots.iter().enumerate() {
            let cv = self.use_val(rv);
            self.fb
                .ins()
                .stack_store(types::I64, cv, self.root_slots[1 + i], 0);
        }

        // Pre-allocate this poll's `deopt_id` so we can tag the poll `call`
        // with `SourceLoc::new(poll_deopt_id)` and bind each `SafepointEntry`
        // 1-to-1 to its exact `DeoptDesc` (`R3`).
        let poll_deopt_id = frame.map(|_| self.alloc_deopt_id());

        let rt = self.fb.use_var(self.v_rt);
        let sp = self.fb.ins().get_stack_pointer(types::I64);
        let call_inst = self.fb.ins().call(self.poll_ref, &[rt, sp]);
        if let Some(id) = poll_deopt_id {
            self.fb.func.set_srcloc(call_inst, SourceLoc::new(id));
        }
        for slot_idx in 0..=roots.len() {
            self.fb.func.dfg.append_user_stack_map_entry(
                call_inst,
                UserStackMapEntry {
                    ty: types::I64,
                    slot: self.root_slots[slot_idx],
                    offset: 0,
                },
            );
        }

        // Reload `callee_func`, refreshed `callee_constants_ptr`, and EVERY
        // spilled root (write-back safe across moving GC!).
        let reloaded_callee =
            self.fb
                .ins()
                .stack_load(types::I64, types::I64, self.root_slots[0], 0);
        self.fb.def_var(self.v_callee, reloaded_callee);
        let reloaded_consts = emit_active_word(
            self.fb,
            rt,
            NativeCallFrame::OFF_CONSTS_PTR,
            OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
        );
        self.fb.def_var(self.v_consts_ptr, reloaded_consts);
        // `B1'`: `on_poll` refreshes `rt.poll_word_ptr` via
        // `refresh_after_transition`; reload `v_poll_ptr` so subsequent
        // back-edge polls immediately observe `ALWAYS_POLL_ONE` or restored
        // `ASYNC_ATTENTION`.
        let reloaded_poll = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_POLL_WORD_PTR,
        );
        self.fb.def_var(self.v_poll_ptr, reloaded_poll);
        for (i, &rv) in roots.iter().enumerate() {
            let reloaded =
                self.fb
                    .ins()
                    .stack_load(types::I64, types::I64, self.root_slots[1 + i], 0);
            self.def_val(rv, reloaded);
        }

        let poll_status = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_LAST_POLL_STATUS,
        );
        let is_continue = self.fb.ins().icmp_imm(IntCC::Equal, poll_status, 0);
        let poll_not_cont = self.fb.create_block();
        self.fb.set_cold_block(poll_not_cont);
        self.fb
            .ins()
            .brif(is_continue, hot_cont, &[], poll_not_cont, &[]);

        self.fb.switch_to_block(poll_not_cont);
        let is_deopt = self.fb.ins().icmp_imm(IntCC::Equal, poll_status, 1);
        self.fb
            .ins()
            .brif(is_deopt, cold_poll_deopt, &[], self.err_blk, &[]);

        // Cold poll deopt materializes the frame using the freshly reloaded roots.
        self.fb.switch_to_block(cold_poll_deopt);
        if let (Some(fid), Some(id)) = (frame, poll_deopt_id) {
            self.emit_deopt_here_with_id(fid, DeoptReason::InterruptOrClosing, id)?;
        } else {
            if self.has_side_effect {
                return Err(ParallelCompileError::Define(
                    "frameless poll Fallback deopt forbidden in side-effecting function".into(),
                ));
            }
            let rt_val = self.fb.use_var(self.v_rt);
            emit_deopt_return(self.fb, rt_val, 0, DeoptReason::Fallback, &[]);
        }

        self.fb.switch_to_block(hot_cont);
        Ok(())
    }

    /// Inline fast-path lowering for pure/read-only `Opcode::Opaque(op)` and
    /// `Opcode::OpaqueBool(op)` ops left unspecialized by earlier `opt/` passes.
    fn emit_opaque_op(
        &mut self,
        op: &Op,
        args: &[ir::Value],
        out_rep: Option<ir::Rep>,
        frame: Option<ir::FrameId>,
    ) -> Result<Option<ClifValue>, ParallelCompileError> {
        use opt_types::TypeSet;

        let out = out_rep.unwrap_or(ir::Rep::Tagged);
        let val = match op {
            Op::Null | Op::Not => {
                let cv = self.use_val(args[0]);
                let flag = self
                    .fb
                    .ins()
                    .icmp_imm(IntCC::Equal, cv, Value::NIL.bits() as i64);
                self.emit_bool_for_rep(flag, out)
            }
            Op::Consp => {
                let cv = self.use_val(args[0]);
                let flag = self.emit_type_test(cv, TypeSet::CONS, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Listp => {
                let cv = self.use_val(args[0]);
                let flag = self.emit_type_test(cv, TypeSet::LIST, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Symbolp => {
                let cv = self.use_val(args[0]);
                let flag = self.emit_type_test(cv, TypeSet::SYMBOL, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Integerp => {
                let cv = self.use_val(args[0]);
                let flag = self.emit_type_test(cv, TypeSet::INTEGER, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Numberp => {
                let cv = self.use_val(args[0]);
                let flag = self.emit_type_test(cv, TypeSet::NUMBER, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Stringp => {
                let cv = self.use_val(args[0]);
                let flag = self.emit_type_test(cv, TypeSet::STRING, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Eq => {
                let a = self.use_val(args[0]);
                let b = self.use_val(args[1]);
                let flag = self.emit_eq_bool(a, b, frame)?;
                self.emit_bool_for_rep(flag, out)
            }
            Op::Car => self.emit_car_cdr(args[0], CONS_CAR_OFFSET, false, frame)?,
            Op::Cdr => self.emit_car_cdr(args[0], CONS_CDR_OFFSET, false, frame)?,
            Op::CarSafe => self.emit_car_cdr(args[0], CONS_CAR_OFFSET, true, frame)?,
            Op::CdrSafe => self.emit_car_cdr(args[0], CONS_CDR_OFFSET, true, frame)?,
            Op::Add1 | Op::Sub1 | Op::Negate => {
                let a = self.require_fixnum_raw(args[0], frame)?;
                let raw = match op {
                    Op::Add1 => self.fb.ins().iadd_imm(a, 1),
                    Op::Sub1 => self.fb.ins().iadd_imm(a, -1),
                    Op::Negate => self.fb.ins().ineg(a),
                    _ => unreachable!(),
                };
                self.emit_fixnum_range_guard(raw, frame)?;
                self.emit_from_raw_int(raw, out)
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem | Op::Max | Op::Min => {
                let a = self.require_fixnum_raw(args[0], frame)?;
                let b = self.require_fixnum_raw(args[1], frame)?;
                let raw = match op {
                    Op::Add => {
                        let s = self.fb.ins().iadd(a, b);
                        self.emit_fixnum_range_guard(s, frame)?;
                        s
                    }
                    Op::Sub => {
                        let d = self.fb.ins().isub(a, b);
                        self.emit_fixnum_range_guard(d, frame)?;
                        d
                    }
                    Op::Mul => {
                        let (lo, ovf) = self.fb.ins().smul_overflow(a, b);
                        self.guard_deopt_if(ovf, frame, DeoptReason::TypeOrOverflow)?;
                        self.emit_fixnum_range_guard(lo, frame)?;
                        lo
                    }
                    Op::Div => {
                        let is_zero = self.fb.ins().icmp_imm(IntCC::Equal, b, 0);
                        let is_min = self.fb.ins().icmp_imm(
                            IntCC::Equal,
                            a,
                            TaggedValue::MOST_NEGATIVE_FIXNUM,
                        );
                        let is_neg1 = self.fb.ins().icmp_imm(IntCC::Equal, b, -1);
                        let min_neg1 = self.fb.ins().band(is_min, is_neg1);
                        let bad = self.fb.ins().bor(is_zero, min_neg1);
                        self.guard_deopt_if(bad, frame, DeoptReason::TypeOrOverflow)?;
                        self.fb.ins().sdiv(a, b)
                    }
                    Op::Rem => {
                        let is_zero = self.fb.ins().icmp_imm(IntCC::Equal, b, 0);
                        self.guard_deopt_if(is_zero, frame, DeoptReason::TypeOrOverflow)?;
                        self.fb.ins().srem(a, b)
                    }
                    Op::Max => {
                        let gt = self.fb.ins().icmp(IntCC::SignedGreaterThan, a, b);
                        self.fb.ins().select(gt, a, b)
                    }
                    Op::Min => {
                        let lt = self.fb.ins().icmp(IntCC::SignedLessThan, a, b);
                        self.fb.ins().select(lt, a, b)
                    }
                    _ => unreachable!(),
                };
                self.emit_from_raw_int(raw, out)
            }
            Op::Eqlsign | Op::Lss | Op::Gtr | Op::Leq | Op::Geq => {
                let a = self.require_fixnum_raw(args[0], frame)?;
                let b = self.require_fixnum_raw(args[1], frame)?;
                let cc = match op {
                    Op::Eqlsign => IntCC::Equal,
                    Op::Lss => IntCC::SignedLessThan,
                    Op::Gtr => IntCC::SignedGreaterThan,
                    Op::Leq => IntCC::SignedLessThanOrEqual,
                    Op::Geq => IntCC::SignedGreaterThanOrEqual,
                    _ => unreachable!(),
                };
                let flag = self.fb.ins().icmp(cc, a, b);
                self.emit_bool_for_rep(flag, out)
            }
            Op::Aref => {
                let offs = jit_layout::heap::plain_array_offsets()
                    .ok_or(ParallelCompileError::AbiLayout)?;
                let arr = self.use_val(args[0]);
                let idx = self.require_fixnum_raw(args[1], frame)?;
                let is_vec = self.emit_veclike_tag_eq(arr, VecLikeType::Vector);
                let is_rec = self.emit_veclike_tag_eq(arr, VecLikeType::Record);
                let is_plain = self.fb.ins().bor(is_vec, is_rec);
                self.guard_require(is_plain, frame, DeoptReason::TypeOrOverflow)?;
                let ptr = self.fb.ins().iadd_imm(arr, -(TAG_VECLIKE as i64));
                let len = self
                    .fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), ptr, offs.length);
                let neg = self.fb.ins().icmp_imm(IntCC::SignedLessThan, idx, 0);
                let oob = self
                    .fb
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, idx, len);
                let bad = self.fb.ins().bor(neg, oob);
                self.guard_deopt_if(bad, frame, DeoptReason::TypeOrOverflow)?;
                let slots =
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ptr, offs.slots);
                let byte_off = self.fb.ins().ishl_imm(idx, offs.element_shift);
                let elem_ptr = self.fb.ins().iadd(slots, byte_off);
                self.fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), elem_ptr, 0)
            }
            Op::Aset => {
                let vec = self.use_val(args[0]);
                let idx = self.require_fixnum_raw(args[1], frame)?;
                let item = self.use_val(args[2]);
                let rt = self.fb.use_var(self.v_rt);
                let av_ref = self
                    .aset_vector_ref
                    .expect("Aset helper declared when needs_world_heap");
                let call = self.fb.ins().call(av_ref, &[rt, vec, idx, item]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                item
            }
            other => {
                return Err(ParallelCompileError::Define(format!(
                    "unsupported opaque op {other:?}"
                )));
            }
        };
        Ok(Some(val))
    }

    fn emit_as_tagged(&mut self, arg: ir::Value) -> Result<ClifValue, ParallelCompileError> {
        let cv = self.use_val(arg);
        match self.val_rep(arg) {
            ir::Rep::Tagged | ir::Rep::TaggedFix => Ok(cv),
            ir::Rep::RawInt => Ok(emit_tag_fixnum(self.fb, cv)),
            ir::Rep::Bool => {
                let t_val = self.fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                Ok(self.fb.ins().select(cv, t_val, nil_val))
            }
            ir::Rep::RawF64 => {
                let rt = self.fb.use_var(self.v_rt);
                let af_ref = self
                    .alloc_float_ref
                    .expect("alloc_float_ref declared when needs_world_heap");
                let call = self.fb.ins().call(af_ref, &[rt, cv]);
                Ok(self.fb.inst_results(call)[0])
            }
            other => Err(ParallelCompileError::Define(format!(
                "cannot box argument rep {other:?} for Op::Call"
            ))),
        }
    }

    fn active_word(&mut self, rt: ClifValue, frame_off: i32, header_off: i32) -> ClifValue {
        emit_active_word(self.fb, rt, frame_off, header_off)
    }

    /// Publish `frame` at `rt.call_frame`. x64's plain store is Release under
    /// TSO; other ISAs use the SeqCst `atomic_store`. Same-thread walkers and
    /// the safepoint stop both observe the word after this store.
    fn publish_call_frame(&mut self, rt: ClifValue, frame: ClifValue) {
        if self.release_atomic {
            let addr = self
                .fb
                .ins()
                .iadd_imm(rt, i64::from(OwnerRuntimeV2::OFF_CALL_FRAME));
            self.fb
                .ins()
                .atomic_store(MemFlagsData::trusted(), frame, addr);
        } else {
            self.fb.ins().store(
                MemFlagsData::trusted(),
                frame,
                rt,
                OwnerRuntimeV2::OFF_CALL_FRAME,
            );
        }
    }

    fn store_frame(&mut self, val: ClifValue, frame: ClifValue, off: i32) {
        self.fb
            .ins()
            .store(MemFlagsData::trusted(), val, frame, off);
    }

    /// Copy up to [`MAX_DIRECT_CALL_SLOTS`] rows. `skip` jumps to the
    /// continuation without writing. A copied non-leaf row whose nested table
    /// pointer is the source table is retargeted at `to` so self-recursion
    /// reads the frozen copy.
    fn emit_frozen_row_copy(
        &mut self,
        src: ClifValue,
        dst: ClifValue,
        capped_len: ClifValue,
        skip: ClifValue,
        words: usize,
        stride: i64,
        rewrites: &[(i32, ClifValue, ClifValue)],
    ) {
        let header = self.fb.create_block();
        self.fb.append_block_param(header, types::I64);
        let done = self.fb.create_block();
        let zero = self.fb.ins().iconst(types::I64, 0);
        self.fb
            .ins()
            .brif(skip, done, &[], header, &[BlockArg::Value(zero)]);

        self.fb.switch_to_block(header);
        let index = self.fb.block_params(header)[0];
        let more = self
            .fb
            .ins()
            .icmp(IntCC::UnsignedLessThan, index, capped_len);
        let body = self.fb.create_block();
        self.fb.ins().brif(more, body, &[], done, &[]);

        self.fb.switch_to_block(body);
        let byte_off = self.fb.ins().imul_imm(index, stride);
        let src_row = self.fb.ins().iadd(src, byte_off);
        let dst_row = self.fb.ins().iadd(dst, byte_off);
        for word in 0..words {
            let off = (word * 8) as i32;
            let loaded = self
                .fb
                .ins()
                .load(types::I64, MemFlagsData::trusted(), src_row, off);
            self.fb
                .ins()
                .store(MemFlagsData::trusted(), loaded, dst_row, off);
        }
        for &(field_off, from, to) in rewrites {
            let nested =
                self.fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), dst_row, field_off);
            let same = self.fb.ins().icmp(IntCC::Equal, nested, from);
            let live = self.fb.ins().icmp_imm(IntCC::NotEqual, from, 0);
            let rewrite = self.fb.ins().band(same, live);
            let chosen = self.fb.ins().select(rewrite, to, nested);
            self.fb
                .ins()
                .store(MemFlagsData::trusted(), chosen, dst_row, field_off);
        }
        let next = self.fb.ins().iadd_imm(index, 1);
        self.fb.ins().jump(header, &[BlockArg::Value(next)]);
        self.fb.seal_block(header);
        self.fb.seal_block(body);
        self.fb.switch_to_block(done);
    }

    /// Cap `len` at [`MAX_DIRECT_CALL_SLOTS`]. `skip` is true when `src` is
    /// null or `len` is zero. The snapshot pointer is the frozen `dst` only
    /// when the copy runs.
    fn capped_snapshot(
        &mut self,
        src: ClifValue,
        len: ClifValue,
        dst: ClifValue,
    ) -> (ClifValue, ClifValue, ClifValue, ClifValue) {
        let max_rows = self
            .fb
            .ins()
            .iconst(types::I64, MAX_DIRECT_CALL_SLOTS as i64);
        let too_many = self
            .fb
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, len, max_rows);
        let capped = self.fb.ins().select(too_many, max_rows, len);
        let src_dead = self.fb.ins().icmp_imm(IntCC::Equal, src, 0);
        let len_zero = self.fb.ins().icmp_imm(IntCC::Equal, len, 0);
        let skip = self.fb.ins().bor(src_dead, len_zero);
        let zero = self.fb.ins().iconst(types::I64, 0);
        let snap_ptr = self.fb.ins().select(skip, zero, dst);
        let snap_len = self.fb.ins().select(skip, zero, capped);
        (capped, skip, snap_ptr, snap_len)
    }

    /// One guard for leaf and non-leaf: poll, function epoch, owner (G, E),
    /// Lisp depth, then the native stack floor. A miss jumps to `general_blk`
    /// without incrementing depth. Leaves the builder in the body block.
    ///
    /// Both admission words zero means this activation is Main. r2 never
    /// stores a non-zero stamp, so the compare arm stays cold and production
    /// direct calls are not refused.
    fn emit_direct_guard(&mut self, rt: ClifValue, fill_epoch: ClifValue, general_blk: ClifBlock) {
        let trusted = MemFlagsData::trusted();
        let poll_ptr =
            self.fb
                .ins()
                .load(types::I64, trusted, rt, OwnerRuntimeV2::OFF_POLL_WORD_PTR);
        let poll = self.fb.ins().load(types::I64, trusted, poll_ptr, 0);
        let poll_clear = self.fb.ins().icmp_imm(IntCC::Equal, poll, 0);
        let epoch_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(poll_clear, epoch_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(epoch_blk);
        let bases = self
            .fb
            .ins()
            .load(types::I64, trusted, rt, OwnerRuntimeV2::OFF_WORLD_BASES);
        let epoch_ptr = self.fb.ins().load(
            types::I64,
            trusted,
            bases,
            WorldBases::OFF_FUNCTION_EPOCH_PTR,
        );
        let epoch = self.fb.ins().load(types::I64, trusted, epoch_ptr, 0);
        let epoch_ok = self.fb.ins().icmp(IntCC::Equal, epoch, fill_epoch);
        let owner_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(epoch_ok, owner_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(owner_blk);
        let adm_g = self.fb.ins().load(
            types::I64,
            trusted,
            rt,
            OwnerRuntimeV2::OFF_OWNER_ADMISSION_G,
        );
        let adm_e = self.fb.ins().load(
            types::I64,
            trusted,
            rt,
            OwnerRuntimeV2::OFF_OWNER_ADMISSION_E,
        );
        let g_zero = self.fb.ins().icmp_imm(IntCC::Equal, adm_g, 0);
        let e_zero = self.fb.ins().icmp_imm(IntCC::Equal, adm_e, 0);
        let both_zero = self.fb.ins().band(g_zero, e_zero);
        let match_blk = self.fb.create_block();
        self.fb.set_cold_block(match_blk);
        let depth_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(both_zero, depth_blk, &[], match_blk, &[]);

        self.fb.switch_to_block(match_blk);
        let frame = self
            .fb
            .ins()
            .load(types::I64, trusted, rt, OwnerRuntimeV2::OFF_CALL_FRAME);
        let frame_live = self.fb.ins().icmp_imm(IntCC::NotEqual, frame, 0);
        let cmp_blk = self.fb.create_block();
        self.fb.set_cold_block(cmp_blk);
        self.fb
            .ins()
            .brif(frame_live, cmp_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(cmp_blk);
        let frame_g =
            self.fb
                .ins()
                .load(types::I64, trusted, frame, NativeCallFrame::OFF_ADMISSION_G);
        let frame_e =
            self.fb
                .ins()
                .load(types::I64, trusted, frame, NativeCallFrame::OFF_ADMISSION_E);
        let g_ok = self.fb.ins().icmp(IntCC::Equal, frame_g, adm_g);
        let e_ok = self.fb.ins().icmp(IntCC::Equal, frame_e, adm_e);
        let stamp_ok = self.fb.ins().band(g_ok, e_ok);
        self.fb
            .ins()
            .brif(stamp_ok, depth_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(depth_blk);
        let native_depth =
            self.fb
                .ins()
                .load(types::I32, trusted, rt, OwnerRuntimeV2::OFF_NATIVE_DEPTH);
        let depth_limit =
            self.fb
                .ins()
                .load(types::I32, trusted, rt, OwnerRuntimeV2::OFF_DEPTH_LIMIT);
        let over = self
            .fb
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, native_depth, depth_limit);
        let stack_blk = self.fb.create_block();
        self.fb.ins().brif(over, general_blk, &[], stack_blk, &[]);

        self.fb.switch_to_block(stack_blk);
        let limit =
            self.fb
                .ins()
                .load(types::I64, trusted, rt, OwnerRuntimeV2::OFF_JIT_STACK_LIMIT);
        let limit_off = self.fb.ins().icmp_imm(IntCC::Equal, limit, 0);
        let body = self.fb.create_block();
        let probe_blk = self.fb.create_block();
        self.fb.ins().brif(limit_off, body, &[], probe_blk, &[]);

        self.fb.switch_to_block(probe_blk);
        let sp = self.fb.ins().get_stack_pointer(types::I64);
        let low = self.fb.ins().icmp(IntCC::UnsignedLessThan, sp, limit);
        self.fb.ins().brif(low, general_blk, &[], body, &[]);

        self.fb.switch_to_block(body);
    }

    /// GNU's bytecode-stack charge for one direct call (`charge_frame_of_bytes`).
    ///
    /// The cost is the live callee's populated word, not a compile-time
    /// constant. A frame that does not fit misses to `general_blk` without
    /// storing and without incrementing depth, so the interpreter raises
    /// `Bytecode stack overflow`. Returns the position to restore after the
    /// call. The builder is left in the block that published the new position.
    fn emit_bytecode_stack_charge(
        &mut self,
        rt: ClifValue,
        general_blk: ClifBlock,
        slot_idx: usize,
        kind: NativeCallKind,
    ) -> ClifValue {
        let trusted = MemFlagsData::trusted();
        let (frame_off, header_off) = match kind {
            NativeCallKind::Leaf => (
                NativeCallFrame::OFF_SNAP_LEAF_FRAME_BYTES,
                OwnerRuntimeV2::OFF_LEAF_FRAME_BYTES,
            ),
            NativeCallKind::MainNonLeaf => (
                NativeCallFrame::OFF_SNAP_NONLEAF_FRAME_BYTES,
                OwnerRuntimeV2::OFF_NONLEAF_FRAME_BYTES,
            ),
            NativeCallKind::Owner => {
                unreachable!("r2 does not emit an owner direct-call frame");
            }
        };
        let ptr = self.active_word(rt, frame_off, header_off);
        let ptr_live = self.fb.ins().icmp_imm(IntCC::NotEqual, ptr, 0);
        let load_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(ptr_live, load_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(load_blk);
        let cost = self.fb.ins().load(
            types::I64,
            trusted,
            ptr,
            (slot_idx * std::mem::size_of::<usize>()) as i32,
        );
        let saved = self.fb.ins().load(
            types::I64,
            trusted,
            rt,
            OwnerRuntimeV2::OFF_BYTECODE_STACK_POSITION,
        );
        let limit = self.fb.ins().iconst(
            types::I64,
            crate::emacs_core::bytecode::vm::BC_STACK_POSITION_LIMIT as i64,
        );
        let after = self.fb.ins().iadd(saved, cost);
        let over = self.fb.ins().icmp(IntCC::UnsignedGreaterThan, after, limit);
        let too_big = self.fb.ins().icmp(IntCC::UnsignedGreaterThan, cost, limit);
        let reject = self.fb.ins().bor(over, too_big);
        let charged = self.fb.create_block();
        self.fb.ins().brif(reject, general_blk, &[], charged, &[]);

        self.fb.switch_to_block(charged);
        self.fb.ins().store(
            trusted,
            after,
            rt,
            OwnerRuntimeV2::OFF_BYTECODE_STACK_POSITION,
        );
        saved
    }

    fn restore_bytecode_stack(&mut self, rt: ClifValue, saved: ClifValue) {
        self.fb.ins().store(
            MemFlagsData::trusted(),
            saved,
            rt,
            OwnerRuntimeV2::OFF_BYTECODE_STACK_POSITION,
        );
    }

    /// Frame-cost row the callee will use for its own direct calls.
    ///
    /// The outermost activation copies `nested_*[slot]` from the header. A
    /// nested activation copies the costs frozen into its snapshot, which
    /// for a self-recursive slot are that function's own costs.
    fn nested_frame_bytes_src(
        &mut self,
        rt: ClifValue,
        caller_frame: ClifValue,
        slot_idx: usize,
        leaf: bool,
    ) -> ClifValue {
        let trusted = MemFlagsData::trusted();
        let outer = self.fb.create_block();
        let nested = self.fb.create_block();
        let join = self.fb.create_block();
        self.fb.append_block_param(join, types::I64);
        let is_outer = self.fb.ins().icmp_imm(IntCC::Equal, caller_frame, 0);
        self.fb.ins().brif(is_outer, outer, &[], nested, &[]);

        self.fb.switch_to_block(outer);
        let header_off = if leaf {
            OwnerRuntimeV2::OFF_NESTED_LEAF_FRAME_BYTES
        } else {
            OwnerRuntimeV2::OFF_NESTED_NONLEAF_FRAME_BYTES
        };
        let base = self.fb.ins().load(types::I64, trusted, rt, header_off);
        let base_live = self.fb.ins().icmp_imm(IntCC::NotEqual, base, 0);
        let zero = self.fb.ins().iconst(types::I64, 0);
        let row = self.fb.ins().iadd_imm(
            base,
            (slot_idx * MAX_DIRECT_CALL_SLOTS * std::mem::size_of::<usize>()) as i64,
        );
        let src = self.fb.ins().select(base_live, row, zero);
        self.fb.ins().jump(join, &[BlockArg::Value(src)]);
        self.fb.seal_block(outer);

        self.fb.switch_to_block(nested);
        let frame_off = if leaf {
            NativeCallFrame::OFF_SNAP_LEAF_FRAME_BYTES
        } else {
            NativeCallFrame::OFF_SNAP_NONLEAF_FRAME_BYTES
        };
        let src = self
            .fb
            .ins()
            .load(types::I64, trusted, caller_frame, frame_off);
        self.fb.ins().jump(join, &[BlockArg::Value(src)]);
        self.fb.seal_block(nested);

        self.fb.switch_to_block(join);
        self.fb.block_params(join)[0]
    }

    /// Shared direct-call body. Leaf and non-leaf both push one
    /// [`NativeCallFrame`], run the same guard before this body, and increment
    /// `native_depth`. The header's callee, constants, deopt buffer, and call
    /// tables stay the outermost activation.
    ///
    /// The frame is popped, and depth decremented, immediately after
    /// `call_indirect` returns and before exit classification. `slot_idx` is
    /// the caller's slot in the caller's table.
    #[allow(clippy::too_many_arguments)]
    fn emit_direct_call_body(
        &mut self,
        rt: ClifValue,
        entry_base: ClifValue,
        callee_entry: ClifValue,
        sig_ref: cranelift_codegen::ir::SigRef,
        call_args_ptr: ClifValue,
        nargs_val: ClifValue,
        call_result_ptr: ClifValue,
        callee_deopt_slot: StackSlot,
        slot_idx: usize,
        roots: &[ir::Value],
        resume_ref: cranelift_codegen::ir::FuncRef,
        after_call: ClifBlock,
        general_blk: ClifBlock,
        kind: NativeCallKind,
        checked_epoch: ClifValue,
        #[cfg(test)] hot_base: Option<usize>,
    ) {
        let trusted = MemFlagsData::trusted();
        let saved_position = self.emit_bytecode_stack_charge(rt, general_blk, slot_idx, kind);
        let depth = self
            .fb
            .ins()
            .load(types::I32, trusted, rt, OwnerRuntimeV2::OFF_NATIVE_DEPTH);
        let deeper = self.fb.ins().iadd_imm(depth, 1);
        self.fb
            .ins()
            .store(trusted, deeper, rt, OwnerRuntimeV2::OFF_NATIVE_DEPTH);

        let frame_slot = self
            .call_frame_slot
            .expect("call_frame_slot allocated when a direct-call site exists");
        let frame_ptr = self.fb.ins().stack_addr(types::I64, frame_slot, 0);
        let prev = self
            .fb
            .ins()
            .load(types::I64, trusted, rt, OwnerRuntimeV2::OFF_CALL_FRAME);
        self.store_frame(prev, frame_ptr, NativeCallFrame::OFF_PREV);
        // i64 store covers the u8 discriminant and the 7-byte pad. func_bits
        // begins at offset 16, so the pad write does not reach it.
        let kind_bits = self.fb.ins().iconst(types::I64, i64::from(kind as u8));
        self.store_frame(kind_bits, frame_ptr, NativeCallFrame::OFF_KIND);

        let callee_func_bits = self.fb.ins().load(
            types::I64,
            trusted,
            entry_base,
            NmjitDirectCallEntry::OFF_FUNC_BITS,
        );
        let callee_consts_ptr = self.fb.ins().load(
            types::I64,
            trusted,
            entry_base,
            NmjitDirectCallEntry::OFF_CONSTS_PTR,
        );
        self.store_frame(callee_func_bits, frame_ptr, NativeCallFrame::OFF_FUNC_BITS);
        self.store_frame(
            callee_consts_ptr,
            frame_ptr,
            NativeCallFrame::OFF_CONSTS_PTR,
        );
        let sym_bits = self
            .direct_call_specs
            .get(slot_idx)
            .map(|spec| Value::from_sym_id(spec.sym_id).bits() as i64)
            .unwrap_or(0);
        let sym = self.fb.ins().iconst(types::I64, sym_bits);
        self.store_frame(sym, frame_ptr, NativeCallFrame::OFF_CALLEE_SYM);

        let zero = self.fb.ins().iconst(types::I64, 0);
        match kind {
            NativeCallKind::Leaf => {
                self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_SNAP_LEAF_PTR);
                self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_SNAP_LEAF_LEN);
                self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_SNAP_NONLEAF_PTR);
                self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_SNAP_NONLEAF_LEN);
                self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_SNAP_LEAF_FRAME_BYTES);
                self.store_frame(
                    zero,
                    frame_ptr,
                    NativeCallFrame::OFF_SNAP_NONLEAF_FRAME_BYTES,
                );
            }
            NativeCallKind::MainNonLeaf => {
                let leaf_src = self.fb.ins().load(
                    types::I64,
                    trusted,
                    entry_base,
                    MainNonLeafDirectCallEntry::OFF_NESTED_LEAF_PTR,
                );
                let leaf_len = self.fb.ins().load(
                    types::I64,
                    trusted,
                    entry_base,
                    MainNonLeafDirectCallEntry::OFF_NESTED_LEAF_LEN,
                );
                let nonleaf_src = self.fb.ins().load(
                    types::I64,
                    trusted,
                    entry_base,
                    MainNonLeafDirectCallEntry::OFF_NESTED_NONLEAF_PTR,
                );
                let nonleaf_len = self.fb.ins().load(
                    types::I64,
                    trusted,
                    entry_base,
                    MainNonLeafDirectCallEntry::OFF_NESTED_NONLEAF_LEN,
                );
                let leaf_dst = self
                    .fb
                    .ins()
                    .iadd_imm(frame_ptr, i64::from(NativeCallFrame::LEAF_COPY_OFF));
                let nonleaf_dst = self
                    .fb
                    .ins()
                    .iadd_imm(frame_ptr, i64::from(NativeCallFrame::NONLEAF_COPY_OFF));
                let (leaf_capped, leaf_skip, leaf_snap_ptr, leaf_snap_len) =
                    self.capped_snapshot(leaf_src, leaf_len, leaf_dst);
                self.emit_frozen_row_copy(
                    leaf_src,
                    leaf_dst,
                    leaf_capped,
                    leaf_skip,
                    NmjitDirectCallEntry::SIZE / 8,
                    NmjitDirectCallEntry::SIZE as i64,
                    &[],
                );
                let (nl_capped, nl_skip, nl_snap_ptr, nl_snap_len) =
                    self.capped_snapshot(nonleaf_src, nonleaf_len, nonleaf_dst);
                self.emit_frozen_row_copy(
                    nonleaf_src,
                    nonleaf_dst,
                    nl_capped,
                    nl_skip,
                    MainNonLeafDirectCallEntry::SIZE / 8,
                    MainNonLeafDirectCallEntry::SIZE as i64,
                    &[
                        (
                            MainNonLeafDirectCallEntry::OFF_NESTED_LEAF_PTR,
                            leaf_src,
                            leaf_dst,
                        ),
                        (
                            MainNonLeafDirectCallEntry::OFF_NESTED_NONLEAF_PTR,
                            nonleaf_src,
                            nonleaf_dst,
                        ),
                    ],
                );
                self.store_frame(leaf_snap_ptr, frame_ptr, NativeCallFrame::OFF_SNAP_LEAF_PTR);
                self.store_frame(leaf_snap_len, frame_ptr, NativeCallFrame::OFF_SNAP_LEAF_LEN);
                self.store_frame(
                    nl_snap_ptr,
                    frame_ptr,
                    NativeCallFrame::OFF_SNAP_NONLEAF_PTR,
                );
                self.store_frame(
                    nl_snap_len,
                    frame_ptr,
                    NativeCallFrame::OFF_SNAP_NONLEAF_LEN,
                );
                let leaf_bytes_src = self.nested_frame_bytes_src(rt, prev, slot_idx, true);
                let nonleaf_bytes_src = self.nested_frame_bytes_src(rt, prev, slot_idx, false);
                let leaf_bytes_dst = self
                    .fb
                    .ins()
                    .iadd_imm(frame_ptr, i64::from(NativeCallFrame::FRAME_BYTES_LEAF_OFF));
                let nonleaf_bytes_dst = self.fb.ins().iadd_imm(
                    frame_ptr,
                    i64::from(NativeCallFrame::FRAME_BYTES_NONLEAF_OFF),
                );
                let max_rows = self
                    .fb
                    .ins()
                    .iconst(types::I64, MAX_DIRECT_CALL_SLOTS as i64);
                let (leaf_n, leaf_skip, leaf_bytes_ptr, _) =
                    self.capped_snapshot(leaf_bytes_src, max_rows, leaf_bytes_dst);
                self.emit_frozen_row_copy(
                    leaf_bytes_src,
                    leaf_bytes_dst,
                    leaf_n,
                    leaf_skip,
                    1,
                    std::mem::size_of::<usize>() as i64,
                    &[],
                );
                let (nl_n, nl_skip, nl_bytes_ptr, _) =
                    self.capped_snapshot(nonleaf_bytes_src, max_rows, nonleaf_bytes_dst);
                self.emit_frozen_row_copy(
                    nonleaf_bytes_src,
                    nonleaf_bytes_dst,
                    nl_n,
                    nl_skip,
                    1,
                    std::mem::size_of::<usize>() as i64,
                    &[],
                );
                self.store_frame(
                    leaf_bytes_ptr,
                    frame_ptr,
                    NativeCallFrame::OFF_SNAP_LEAF_FRAME_BYTES,
                );
                self.store_frame(
                    nl_bytes_ptr,
                    frame_ptr,
                    NativeCallFrame::OFF_SNAP_NONLEAF_FRAME_BYTES,
                );
            }
            NativeCallKind::Owner => {
                unreachable!("r2 does not emit an owner direct-call frame");
            }
        }
        self.store_frame(
            checked_epoch,
            frame_ptr,
            NativeCallFrame::OFF_SNAP_FILL_EPOCH,
        );
        self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_CALLER_RET_PC);
        self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_ADMISSION_G);
        self.store_frame(zero, frame_ptr, NativeCallFrame::OFF_ADMISSION_E);

        let callee_deopt_ptr = self.fb.ins().stack_addr(types::I64, callee_deopt_slot, 0);
        let zero_i32 = self.fb.ins().iconst(types::I32, 0);
        let fallback_i32 = self
            .fb
            .ins()
            .iconst(types::I32, DeoptReason::Fallback as i64);
        self.fb
            .ins()
            .stack_store(types::I64, zero_i32, callee_deopt_slot, 0);
        self.fb
            .ins()
            .stack_store(types::I64, fallback_i32, callee_deopt_slot, 4);
        self.store_frame(callee_deopt_ptr, frame_ptr, NativeCallFrame::OFF_DEOPT_OUT);

        let one_i64 = self.fb.ins().iconst(types::I64, 1);
        self.fb.ins().store(
            trusted,
            one_i64,
            rt,
            OwnerRuntimeV2::OFF_DIRECT_CALL_EXECUTED,
        );

        let spilled_callee = self.fb.use_var(self.v_callee);
        self.fb
            .ins()
            .stack_store(types::I64, spilled_callee, self.root_slots[0], 0);
        for (i, &rv) in roots.iter().enumerate() {
            let cv = self.use_val(rv);
            self.fb
                .ins()
                .stack_store(types::I64, cv, self.root_slots[1 + i], 0);
        }
        let caller_sp = self.fb.ins().get_stack_pointer(types::I64);
        self.store_frame(caller_sp, frame_ptr, NativeCallFrame::OFF_CALLER_SP);
        self.publish_call_frame(rt, frame_ptr);

        let call = self.fb.ins().call_indirect(
            sig_ref,
            callee_entry,
            &[rt, call_args_ptr, nargs_val, call_result_ptr],
        );
        for slot_i in 0..=roots.len() {
            self.fb.func.dfg.append_user_stack_map_entry(
                call,
                UserStackMapEntry {
                    ty: types::I64,
                    slot: self.root_slots[slot_i],
                    offset: 0,
                },
            );
        }
        let exit_code = self.fb.inst_results(call)[0];
        // Pop before classification. slot_idx indexes the caller's table.
        self.publish_call_frame(rt, prev);
        let depth_now =
            self.fb
                .ins()
                .load(types::I32, trusted, rt, OwnerRuntimeV2::OFF_NATIVE_DEPTH);
        let shallower = self.fb.ins().iadd_imm(depth_now, -1);
        self.fb
            .ins()
            .store(trusted, shallower, rt, OwnerRuntimeV2::OFF_NATIVE_DEPTH);
        let reloaded_callee =
            self.fb
                .ins()
                .stack_load(types::I64, types::I64, self.root_slots[0], 0);
        self.fb.def_var(self.v_callee, reloaded_callee);
        for (i, &rv) in roots.iter().enumerate() {
            let reloaded =
                self.fb
                    .ins()
                    .stack_load(types::I64, types::I64, self.root_slots[1 + i], 0);
            self.def_val(rv, reloaded);
        }
        let active_func = self.active_word(
            rt,
            NativeCallFrame::OFF_FUNC_BITS,
            OwnerRuntimeV2::OFF_CALLEE_FUNC,
        );
        self.fb.def_var(self.v_callee, active_func);
        let active_consts = self.active_word(
            rt,
            NativeCallFrame::OFF_CONSTS_PTR,
            OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
        );
        self.fb.def_var(self.v_consts_ptr, active_consts);
        let reloaded_poll =
            self.fb
                .ins()
                .load(types::I64, trusted, rt, OwnerRuntimeV2::OFF_POLL_WORD_PTR);
        self.fb.def_var(self.v_poll_ptr, reloaded_poll);
        #[cfg(test)]
        if let Some(base) = hot_base {
            let n = self.fb.func.dfg.num_insts().saturating_sub(base);
            if let Ok(n) = u32::try_from(n) {
                super::runtime_v2::NONLEAF_HOT_CLIF_INSTS
                    .fetch_max(n, std::sync::atomic::Ordering::Relaxed);
            }
        }

        let is_ret =
            self.fb
                .ins()
                .icmp_imm(IntCC::Equal, exit_code, NmjitLoopExit::Returned as i64);
        let direct_ok_blk = self.fb.create_block();
        let direct_cold_blk = self.fb.create_block();
        self.fb.set_cold_block(direct_cold_blk);
        self.fb
            .ins()
            .brif(is_ret, direct_ok_blk, &[], direct_cold_blk, &[]);

        self.fb.switch_to_block(direct_ok_blk);
        self.restore_bytecode_stack(rt, saved_position);
        let result_slot = self
            .call_result_slot
            .expect("call_result_slot allocated when has_calls");
        let direct_res = self
            .fb
            .ins()
            .stack_load(types::I64, types::I64, result_slot, 0);
        self.fb
            .ins()
            .jump(after_call, &[BlockArg::Value(direct_res)]);

        self.fb.switch_to_block(direct_cold_blk);
        let is_f64 =
            self.fb
                .ins()
                .icmp_imm(IntCC::Equal, exit_code, NmjitLoopExit::ReturnedF64 as i64);
        let box_f64_blk = self.fb.create_block();
        self.fb.set_cold_block(box_f64_blk);
        let check_deopt_blk = self.fb.create_block();
        self.fb.set_cold_block(check_deopt_blk);
        self.fb
            .ins()
            .brif(is_f64, box_f64_blk, &[], check_deopt_blk, &[]);

        self.fb.switch_to_block(box_f64_blk);
        self.restore_bytecode_stack(rt, saved_position);
        let raw_f64 = self
            .fb
            .ins()
            .stack_load(types::I64, types::F64, result_slot, 0);
        let af_ref = self
            .alloc_float_ref
            .expect("alloc_float_ref declared when needs_world_heap");
        let boxed_call = self.fb.ins().call(af_ref, &[rt, raw_f64]);
        let boxed_val = self.fb.inst_results(boxed_call)[0];
        let boxed_ok = self.fb.ins().icmp_imm(IntCC::NotEqual, boxed_val, 0);
        self.fb.ins().brif(
            boxed_ok,
            after_call,
            &[BlockArg::Value(boxed_val)],
            self.err_blk,
            &[],
        );

        self.fb.switch_to_block(check_deopt_blk);
        let is_deopt = self
            .fb
            .ins()
            .icmp_imm(IntCC::Equal, exit_code, NmjitLoopExit::Deopt as i64);
        let classify_deopt_blk = self.fb.create_block();
        self.fb.set_cold_block(classify_deopt_blk);
        let direct_err_blk = self.fb.create_block();
        self.fb.set_cold_block(direct_err_blk);
        self.fb
            .ins()
            .brif(is_deopt, classify_deopt_blk, &[], direct_err_blk, &[]);
        self.fb.switch_to_block(direct_err_blk);
        self.restore_bytecode_stack(rt, saved_position);
        self.fb.ins().jump(self.err_blk, &[]);

        self.fb.switch_to_block(classify_deopt_blk);
        let c_deopt_id = self
            .fb
            .ins()
            .stack_load(types::I64, types::I32, callee_deopt_slot, 0);
        let c_reason = self
            .fb
            .ins()
            .stack_load(types::I64, types::I32, callee_deopt_slot, 4);
        // A poll quit is `InterruptOrClosing` with a real id. Resuming it
        // as a mid-body deopt drops the quit. The frame is already popped
        // and depth already decremented, so returning `Deopt` with id 0
        // propagates the quit. The outermost handler returns `poll_flow`
        // before it reads `deopt_out`.
        let is_quit = self.fb.ins().icmp_imm(
            IntCC::Equal,
            c_reason,
            DeoptReason::InterruptOrClosing as i64,
        );
        let propagate_quit_blk = self.fb.create_block();
        self.fb.set_cold_block(propagate_quit_blk);
        let classify_resume_blk = self.fb.create_block();
        self.fb.set_cold_block(classify_resume_blk);
        self.fb
            .ins()
            .brif(is_quit, propagate_quit_blk, &[], classify_resume_blk, &[]);
        self.fb.switch_to_block(propagate_quit_blk);
        self.restore_bytecode_stack(rt, saved_position);
        emit_deopt_return(self.fb, rt, 0, DeoptReason::InterruptOrClosing, &[]);
        self.fb.switch_to_block(classify_resume_blk);
        let id_zero = self.fb.ins().icmp_imm(IntCC::Equal, c_deopt_id, 0);
        let is_fallback =
            self.fb
                .ins()
                .icmp_imm(IntCC::Equal, c_reason, DeoptReason::Fallback as i64);
        let pre_mutation = self.fb.ins().bor(id_zero, is_fallback);
        let resume_callee_blk = self.fb.create_block();
        self.fb.set_cold_block(resume_callee_blk);
        let note_fallback_blk = self.fb.create_block();
        self.fb.set_cold_block(note_fallback_blk);
        self.fb
            .ins()
            .brif(pre_mutation, note_fallback_blk, &[], resume_callee_blk, &[]);

        self.fb.switch_to_block(note_fallback_blk);
        self.restore_bytecode_stack(rt, saved_position);
        let fallback_slot = self.fb.ins().iconst(types::I64, (slot_idx + 1) as i64);
        self.fb.ins().store(
            MemFlagsData::trusted(),
            fallback_slot,
            rt,
            OwnerRuntimeV2::OFF_DIRECT_FALLBACK_SLOT,
        );
        self.fb.ins().jump(general_blk, &[]);

        self.fb.switch_to_block(resume_callee_blk);
        let cur_callee = self.fb.use_var(self.v_callee);
        self.fb
            .ins()
            .stack_store(types::I64, cur_callee, self.root_slots[0], 0);
        for (i, &rv) in roots.iter().enumerate() {
            let cv = self.use_val(rv);
            self.fb
                .ins()
                .stack_store(types::I64, cv, self.root_slots[1 + i], 0);
        }
        let sp = self.fb.ins().get_stack_pointer(types::I64);
        let slot_val = self.fb.ins().iconst(types::I64, slot_idx as i64);
        let rc_inst = self.fb.ins().call(
            resume_ref,
            &[
                rt,
                sp,
                slot_val,
                call_args_ptr,
                nargs_val,
                callee_deopt_ptr,
                call_result_ptr,
            ],
        );
        for slot_i in 0..=roots.len() {
            self.fb.func.dfg.append_user_stack_map_entry(
                rc_inst,
                UserStackMapEntry {
                    ty: types::I64,
                    slot: self.root_slots[slot_i],
                    offset: 0,
                },
            );
        }
        let rc_status = self.fb.inst_results(rc_inst)[0];
        let rc_reloaded_callee =
            self.fb
                .ins()
                .stack_load(types::I64, types::I64, self.root_slots[0], 0);
        self.fb.def_var(self.v_callee, rc_reloaded_callee);
        let rc_active_func = self.active_word(
            rt,
            NativeCallFrame::OFF_FUNC_BITS,
            OwnerRuntimeV2::OFF_CALLEE_FUNC,
        );
        self.fb.def_var(self.v_callee, rc_active_func);
        let rc_reloaded_consts = self.active_word(
            rt,
            NativeCallFrame::OFF_CONSTS_PTR,
            OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
        );
        self.fb.def_var(self.v_consts_ptr, rc_reloaded_consts);
        let rc_reloaded_poll = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_POLL_WORD_PTR,
        );
        self.fb.def_var(self.v_poll_ptr, rc_reloaded_poll);
        for (i, &rv) in roots.iter().enumerate() {
            let reloaded =
                self.fb
                    .ins()
                    .stack_load(types::I64, types::I64, self.root_slots[1 + i], 0);
            self.def_val(rv, reloaded);
        }
        self.restore_bytecode_stack(rt, saved_position);
        let rc_ok = self
            .fb
            .ins()
            .icmp_imm(IntCC::Equal, rc_status, NmjitCallStatus::Ok as i64);
        let rc_ok_blk = self.fb.create_block();
        let rc_non_ok_blk = self.fb.create_block();
        self.fb.set_cold_block(rc_non_ok_blk);
        self.fb
            .ins()
            .brif(rc_ok, rc_ok_blk, &[], rc_non_ok_blk, &[]);
        self.fb.switch_to_block(rc_ok_blk);
        let rc_res = self
            .fb
            .ins()
            .stack_load(types::I64, types::I64, result_slot, 0);
        self.fb.ins().jump(after_call, &[BlockArg::Value(rc_res)]);
        self.fb.switch_to_block(rc_non_ok_blk);
        let rc_sig =
            self.fb
                .ins()
                .icmp_imm(IntCC::Equal, rc_status, NmjitCallStatus::Signal as i64);
        self.fb
            .ins()
            .brif(rc_sig, self.signal_blk, &[], self.err_blk, &[]);
    }

    /// Main-only non-leaf direct call, taken when the leaf slot's entry is 0.
    ///
    /// Main non-leaf direct call. The active frame's snapshot is the table;
    /// the header table is only the outermost activation. The shared guard
    /// is poll, epoch, owner stamp, depth, then stack floor.
    #[allow(clippy::too_many_arguments)]
    fn emit_nonleaf_direct_call(
        &mut self,
        rt: ClifValue,
        slot_idx: usize,
        sig_ref: cranelift_codegen::ir::SigRef,
        call_args_ptr: ClifValue,
        nargs_val: ClifValue,
        call_result_ptr: ClifValue,
        callee_deopt_slot: StackSlot,
        roots: &[ir::Value],
        resume_ref: cranelift_codegen::ir::FuncRef,
        after_call: ClifBlock,
        general_blk: ClifBlock,
    ) {
        #[cfg(test)]
        let hot_base = self.fb.func.dfg.num_insts();
        let nl_ptr = self.active_word(
            rt,
            NativeCallFrame::OFF_SNAP_NONLEAF_PTR,
            OwnerRuntimeV2::OFF_MAIN_NONLEAF_CALLS_PTR,
        );
        let nl_len = self.active_word(
            rt,
            NativeCallFrame::OFF_SNAP_NONLEAF_LEN,
            OwnerRuntimeV2::OFF_MAIN_NONLEAF_CALLS_LEN,
        );
        let slot_ok = self
            .fb
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, nl_len, slot_idx as i64);
        let ptr_ok = self.fb.ins().icmp_imm(IntCC::NotEqual, nl_ptr, 0);
        let table_ok = self.fb.ins().band(slot_ok, ptr_ok);
        let check_entry_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(table_ok, check_entry_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(check_entry_blk);
        let entry_offset = (slot_idx * MainNonLeafDirectCallEntry::SIZE) as i64;
        let entry_base = self.fb.ins().iadd_imm(nl_ptr, entry_offset);
        let callee_entry = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            entry_base,
            MainNonLeafDirectCallEntry::OFF_ENTRY,
        );
        let has_entry = self.fb.ins().icmp_imm(IntCC::NotEqual, callee_entry, 0);
        let guard_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(has_entry, guard_blk, &[], general_blk, &[]);

        self.fb.switch_to_block(guard_blk);
        let fill_epoch = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            entry_base,
            MainNonLeafDirectCallEntry::OFF_FILL_EPOCH,
        );
        self.emit_direct_guard(rt, fill_epoch, general_blk);
        self.emit_direct_call_body(
            rt,
            entry_base,
            callee_entry,
            sig_ref,
            call_args_ptr,
            nargs_val,
            call_result_ptr,
            callee_deopt_slot,
            slot_idx,
            roots,
            resume_ref,
            after_call,
            general_blk,
            NativeCallKind::MainNonLeaf,
            fill_epoch,
            #[cfg(test)]
            Some(hot_base),
        );
    }

    /// Lower `Op::Call(nargs)` with:
    /// - Leaf fast path: the active frame's leaf table (the header table when
    ///   no frame is pushed). The same guard as a non-leaf runs before the
    ///   call, and the call carries the caller's stack map.
    /// - Main non-leaf fast path: the active frame's non-leaf snapshot. A null
    ///   table misses to `CallGeneral`. Owners never fill that table.
    /// - Cold / general path (`CallGeneral` & `ResumeCalleeDeopt`): spills live
    ///   heap roots into `root_slots`, invokes the Cranelift transition
    ///   trampoline with a `UserStackMap` covering `root_slots[0..=roots.len()]`,
    ///   reloads post-GC roots + `callee_constants_ptr`, and propagates any
    ///   escaped Lisp signal via `signal_blk`.
    fn emit_call_op(
        &mut self,
        inst_id: ir::Inst,
        call_pc: u32,
        nargs: usize,
        args: &[ir::Value],
        out_rep: Option<ir::Rep>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let rt = self.fb.use_var(self.v_rt);
        let call_args_slot = self
            .call_args_slot
            .expect("call_args_slot allocated when has_calls");
        let call_result_slot = self
            .call_result_slot
            .expect("call_result_slot allocated when has_calls");
        let call_general_ref = self
            .call_general_ref
            .expect("call_general_ref declared when has_calls");

        // Stage callee and arguments as tagged `Value`s.
        let callee_tagged = self.emit_as_tagged(args[0])?;
        let mut staged_args = Vec::with_capacity(nargs);
        for &a in &args[1..=nargs] {
            staged_args.push(self.emit_as_tagged(a)?);
        }
        for (i, &av) in staged_args.iter().enumerate() {
            self.fb
                .ins()
                .stack_store(types::I64, av, call_args_slot, (i as i32) * 8);
        }
        let call_args_ptr = self.fb.ins().stack_addr(types::I64, call_args_slot, 0);
        let call_result_ptr = self.fb.ins().stack_addr(types::I64, call_result_slot, 0);
        let nargs_val = self.fb.ins().iconst(types::I64, nargs as i64);

        let roots: Vec<ir::Value> = self.poll_roots.get(&inst_id).cloned().unwrap_or_default();

        let after_call = self.fb.create_block();
        self.fb.append_block_param(after_call, types::I64);
        let general_blk = self.fb.create_block();

        let direct_slot = self.direct_call_by_pc.get(&call_pc).copied();
        if let (Some(slot_idx), Some(sig_ref), Some(callee_deopt_slot), Some(resume_ref)) = (
            direct_slot,
            self.direct_call_sig_ref,
            self.callee_deopt_slot,
            self.resume_callee_deopt_ref,
        ) {
            self.fb.set_cold_block(general_blk);
            let dc_ptr = self.active_word(
                rt,
                NativeCallFrame::OFF_SNAP_LEAF_PTR,
                OwnerRuntimeV2::OFF_DIRECT_CALLS_PTR,
            );
            let dc_len = self.active_word(
                rt,
                NativeCallFrame::OFF_SNAP_LEAF_LEN,
                OwnerRuntimeV2::OFF_DIRECT_CALLS_LEN,
            );
            let slot_ok =
                self.fb
                    .ins()
                    .icmp_imm(IntCC::UnsignedGreaterThan, dc_len, slot_idx as i64);
            let ptr_ok = self.fb.ins().icmp_imm(IntCC::NotEqual, dc_ptr, 0);
            let table_ok = self.fb.ins().band(slot_ok, ptr_ok);
            let check_entry_blk = self.fb.create_block();
            self.fb
                .ins()
                .brif(table_ok, check_entry_blk, &[], general_blk, &[]);

            self.fb.switch_to_block(check_entry_blk);
            let entry_offset = (slot_idx * NmjitDirectCallEntry::SIZE) as i64;
            let entry_base = self.fb.ins().iadd_imm(dc_ptr, entry_offset);
            let callee_entry = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                entry_base,
                NmjitDirectCallEntry::OFF_ENTRY,
            );
            let has_entry = self.fb.ins().icmp_imm(IntCC::NotEqual, callee_entry, 0);
            let direct_blk = self.fb.create_block();
            let nonleaf_blk = self.fb.create_block();
            self.fb
                .ins()
                .brif(has_entry, direct_blk, &[], nonleaf_blk, &[]);

            // Leaf and non-leaf share one guard. A leaf is still a bounded
            // straight-line body: `populate_direct_calls` clears leaf entries
            // whenever `!ctx.maybe_quit_hot_ok()`, so a quit runs at most one
            // such body before the next poll. The guard's poll check is what
            // refuses the direct path once that word is set.
            self.fb.switch_to_block(direct_blk);
            let fill_epoch = self.active_word(
                rt,
                NativeCallFrame::OFF_SNAP_FILL_EPOCH,
                OwnerRuntimeV2::OFF_DIRECT_CALLS_EPOCH,
            );
            self.emit_direct_guard(rt, fill_epoch, general_blk);
            self.emit_direct_call_body(
                rt,
                entry_base,
                callee_entry,
                sig_ref,
                call_args_ptr,
                nargs_val,
                call_result_ptr,
                callee_deopt_slot,
                slot_idx,
                &roots,
                resume_ref,
                after_call,
                general_blk,
                NativeCallKind::Leaf,
                fill_epoch,
                #[cfg(test)]
                None,
            );

            // Leaf entry is 0. A compiled non-leaf, if Main filled one, is
            // checked here. A null table (owners, or no fill) misses to
            // CallGeneral without an owner branch.
            self.fb.switch_to_block(nonleaf_blk);
            self.emit_nonleaf_direct_call(
                rt,
                slot_idx,
                sig_ref,
                call_args_ptr,
                nargs_val,
                call_result_ptr,
                callee_deopt_slot,
                &roots,
                resume_ref,
                after_call,
                general_blk,
            );
        } else {
            self.fb.ins().jump(general_blk, &[]);
        }

        // General `Op::Call(nargs)` transition (`UserStackMap` safepoint).
        self.fb.switch_to_block(general_blk);
        let cur_callee = self.fb.use_var(self.v_callee);
        self.fb
            .ins()
            .stack_store(types::I64, cur_callee, self.root_slots[0], 0);
        for (i, &rv) in roots.iter().enumerate() {
            let cv = self.use_val(rv);
            self.fb
                .ins()
                .stack_store(types::I64, cv, self.root_slots[1 + i], 0);
        }
        let sp = self.fb.ins().get_stack_pointer(types::I64);
        let cg_inst = self.fb.ins().call(
            call_general_ref,
            &[
                rt,
                sp,
                callee_tagged,
                call_args_ptr,
                nargs_val,
                call_result_ptr,
            ],
        );
        for slot_i in 0..=roots.len() {
            self.fb.func.dfg.append_user_stack_map_entry(
                cg_inst,
                UserStackMapEntry {
                    ty: types::I64,
                    slot: self.root_slots[slot_i],
                    offset: 0,
                },
            );
        }
        let cg_status = self.fb.inst_results(cg_inst)[0];
        let cg_reloaded_callee =
            self.fb
                .ins()
                .stack_load(types::I64, types::I64, self.root_slots[0], 0);
        self.fb.def_var(self.v_callee, cg_reloaded_callee);
        let cg_active_func = self.active_word(
            rt,
            NativeCallFrame::OFF_FUNC_BITS,
            OwnerRuntimeV2::OFF_CALLEE_FUNC,
        );
        self.fb.def_var(self.v_callee, cg_active_func);
        let cg_reloaded_consts = self.active_word(
            rt,
            NativeCallFrame::OFF_CONSTS_PTR,
            OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
        );
        self.fb.def_var(self.v_consts_ptr, cg_reloaded_consts);
        // `B1'`: reload `v_poll_ptr` after `on_call` so if the callee set
        // `quit-flag` (or bound `throw-on-input`), the caller's very next
        // back-edge poll reads `&ALWAYS_POLL_ONE` and exits within 1 iteration
        // (matching GNU `src/bytecode.c:861-866`).
        let cg_reloaded_poll = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_POLL_WORD_PTR,
        );
        self.fb.def_var(self.v_poll_ptr, cg_reloaded_poll);
        for (i, &rv) in roots.iter().enumerate() {
            let reloaded =
                self.fb
                    .ins()
                    .stack_load(types::I64, types::I64, self.root_slots[1 + i], 0);
            self.def_val(rv, reloaded);
        }
        let cg_ok = self
            .fb
            .ins()
            .icmp_imm(IntCC::Equal, cg_status, NmjitCallStatus::Ok as i64);
        let cg_ok_blk = self.fb.create_block();
        let cg_non_ok_blk = self.fb.create_block();
        self.fb.set_cold_block(cg_non_ok_blk);
        self.fb
            .ins()
            .brif(cg_ok, cg_ok_blk, &[], cg_non_ok_blk, &[]);
        self.fb.switch_to_block(cg_ok_blk);
        let cg_res = self
            .fb
            .ins()
            .stack_load(types::I64, types::I64, call_result_slot, 0);
        self.fb.ins().jump(after_call, &[BlockArg::Value(cg_res)]);
        self.fb.switch_to_block(cg_non_ok_blk);
        let cg_sig =
            self.fb
                .ins()
                .icmp_imm(IntCC::Equal, cg_status, NmjitCallStatus::Signal as i64);
        self.fb
            .ins()
            .brif(cg_sig, self.signal_blk, &[], self.err_blk, &[]);

        self.fb.switch_to_block(after_call);
        let raw_res = self.fb.block_params(after_call)[0];
        Ok(match out_rep {
            Some(ir::Rep::Bool) => {
                self.fb
                    .ins()
                    .icmp_imm(IntCC::NotEqual, raw_res, Value::NIL.bits() as i64)
            }
            _ => raw_res,
        })
    }

    fn require_fixnum_raw(
        &mut self,
        arg: ir::Value,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let cv = self.use_val(arg);
        match self.val_rep(arg) {
            ir::Rep::RawInt => Ok(cv),
            ir::Rep::TaggedFix => Ok(self.fb.ins().sshr_imm(cv, i64::from(FIXNUM_SHIFT))),
            ir::Rep::Tagged => {
                if !self.val_ty(arg).is_subset(opt_types::TypeSet::FIXNUM) {
                    let is_fix = self.emit_is_fixnum(cv);
                    self.guard_require(is_fix, frame, DeoptReason::TypeOrOverflow)?;
                }
                Ok(self.fb.ins().sshr_imm(cv, i64::from(FIXNUM_SHIFT)))
            }
            other => Err(ParallelCompileError::Define(format!(
                "expected fixnum/tagged rep, got {other:?}"
            ))),
        }
    }
}
