//! Slice 3.1 looping `nmjit` Cranelift `0.134.3` compiler (`JIT-MODERN-r1` D1, Q2, Q3, Q4).
//!
//! Compiles eligible bytecode loops (counted integer loops such as
//! `r1-hot-loop` / `p4-loop-rem`, uncounted cons pointer chases such as
//! `listlen`, and `Op::ItuGuard`-protected loops) using:
//! - **Three-tier loop polls (`Q2`)**:
//!   - Counted loops: 255-stride strip mining + `PreserveAll` cold poll (`<= +1% Ir/iter`).
//!   - Small call-free uncounted loops (`<= 32` IR ops): `4×` loop unroll + 1
//!     `PreserveAll` poll per 4 hops (`<= 0%` net `Ir/step`).
//!   - Large/call-bearing uncounted loops: plain `load+test poll_word` + `PreserveAll`.
//! - **Manual cold-only `UserStackMap` (`D1`)**: NEVER calls
//!   `cranelift-frontend::declare_value_needs_stack_map`. Allocates `ExplicitSlot`s
//!   once, emits `stack_store` ONLY inside cold poll blocks, registers entries
//!   directly via `dfg.append_user_stack_map_entry`, and reloads roots on resume
//!   (write-back safe).
//! - **Cranelift-compiled `CallConv::PreserveAll` trampoline (`Q3`)**: invoked
//!   via ordinary `call` (NEVER `try_call`, per `aarch64/abi.rs:1194-1199`).
//! - **`Op::ItuGuard` invalidation (`Q4` / `peer #17985`)**: prologue snapshots
//!   `ITU_INVALIDATION_SEQ` via `atomic_load` (`mov` on `x86_64`, `ldar` on
//!   `aarch64`); each guard checks `cur != entry` and deopts **AT the guard's
//!   own `bytecode_pc`** (never after it).

use std::mem::ManuallyDrop;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData, Signature, StackSlotData, StackSlotKind,
    UserStackMapEntry, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module, default_libcall_names};

/// Memory ordering for cons `car`/`cdr` loads emitted by `nmjit` (`#20299`
/// Item 1).
///
/// Main is the sole cons writer, so Main-compiled entries emit plain `load`
/// instructions (preserving Cranelift alias analysis / redundant-load
/// elimination and aarch64 offset-folded `ldr`). Parallel owners can read cons
/// cells concurrently with Main's `Release` stores, so owner-compiled entries
/// emit `atomic_load`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ConsReadOrder {
    /// Main thread: sole cons writer, plain `load`.
    #[default]
    MainPlain,
    /// Parallel owner: concurrent with Main's `Release` cons stores, `atomic_load`.
    OwnerAtomic,
}

use super::ParallelCompileError;
use super::runtime_v2::{
    DeoptDesc, DeoptFrameDesc, DeoptFuncSource, DeoptReason, DeoptValueLoc, DirectCallSpec,
    NmjitDeoptOut, NmjitLoopExit, OwnerRuntimeV2, SafepointEntry, WorldBases,
};
use super::trampoline::{append_perf_map_entry, poll_trampoline};
use crate::emacs_core::bytecode::function_slots::FunctionParamsExt as _;
use crate::emacs_core::bytecode::{ByteCodeFunction, ByteCodeFunctionExt as _, FunctionParams, Op};
use crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops;
use crate::emacs_core::jit::RuntimeStateTieringExt as _;
use neovm_value::tagged::header::ConsCell;
use neovm_value::tagged::value::{
    FIXNUM_CHECK_MASK, FIXNUM_CHECK_VALUE, FIXNUM_SHIFT, TAG_CONS, TAG_MASK, TaggedValue,
};
use neovm_value::value::Value;

const CONS_CDR_OFFSET: i32 = ConsCell::CDR_OFFSET as i32;
const STRIP_MINING_STRIDE: i64 = 255;

/// Uniform C-ABI signature for Slice 3.1 compiled looping `nmjit` kernels.
///
/// # Safety
///
/// - `rt` must point to a live [`OwnerRuntimeV2`] for the active owner thread.
/// - `args_ptr` must point to `nargs` live, rooted tagged `Value` words.
/// - `out_result` must point to a writable 8-byte output word.
pub(crate) type NmjitLoopEntry = unsafe extern "C" fn(
    rt: *mut OwnerRuntimeV2,
    args_ptr: *const usize,
    nargs: usize,
    out_result: *mut usize,
) -> i32;

// Executable-code ABI view matching `native.rs::FinalizedEntry` (zero transmute).
pub(super) union FinalizedLoopEntry {
    pub(super) code: *const u8,
    pub(super) call: NmjitLoopEntry,
}
const _: () = assert!(size_of::<*const u8>() == size_of::<NmjitLoopEntry>());

/// Poll strategy for counted fixnum loops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CountedPollMode {
    /// Production Tier-A: 255-stride strip mining + `PreserveAll` cold poll.
    StripMined255,
    /// Benchmark/gate control: no loop poll emitted (used to measure exact
    /// poll-on vs poll-off `Ir/iter` overhead).
    Disabled,
}

/// Poll strategy for small call-free uncounted loops (`Q2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UncountedPollMode {
    /// Production Tier-B: `4×` unroll + 1 `PreserveAll` poll per 4 hops.
    Unrolled4,
    /// Production Tier-C / comparison baseline: plain `load+test poll_word` +
    /// `PreserveAll` every step.
    PerStep,
    /// Benchmark/gate control: bare unpolled loop.
    Disabled,
}

/// How a compiled template reads a bytecode constant operand at runtime.
///
/// Compiled code is shared per template (`Arc<RuntimeState>`) across all
/// `make-closure` instances and MUST NEVER bake closure-captured constants or
/// heap pointers into machine code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConstSource {
    /// Load tagged `Value` live from `rt.callee_constants_ptr[idx]` once in the
    /// kernel prologue (covers both `make-closure` captures AND live `aset`
    /// mutations on the bytecode constants vector).
    Slot(u32),
    /// Explicit immediate fixnum (used by synthetic unit-test plans).
    Fixnum(i64),
    /// Explicit immediate tagged `Value` (`Op::Nil`, `Op::True`, or unit-test plans).
    Immediate(Value),
}

impl ConstSource {
    #[inline]
    pub(crate) fn min_constants_len(self) -> usize {
        match self {
            Self::Slot(idx) => idx as usize + 1,
            Self::Fixnum(_) | Self::Immediate(_) => 0,
        }
    }
}

/// Accumulator body operation for a counted integer loop `(while (< i n) ...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CountedAccOp {
    /// `acc = acc + (i % modulus)` (`r1-hot-loop` / `p4-loop-rem`, modulus > 0).
    /// When `speculated_modulus` is `Some(m)`, the prologue verifies the live
    /// constant equals `m` (deopting on `aset` mutation) and lets Cranelift
    /// strength-reduce `srem` against constant `m`.
    RemConst {
        modulus: ConstSource,
        speculated_modulus: Option<i64>,
    },
    /// `acc = acc + i`.
    AddIndex,
    /// `acc = acc + delta`.
    AddConst(ConstSource),
    /// Count-only loop returning a constant `Value` (e.g., `p4-const-string`).
    CountOnly { return_val: ConstSource },
}

/// Optional `Op::ItuGuard` check placed inside a compiled loop (`Q4` / `peer #17985`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItuGuardSite {
    pub(crate) site_id: u32,
    /// Exact bytecode `pc` OF the `Op::ItuGuard` instruction itself (never after it!).
    pub(crate) guard_bytecode_pc: usize,
}

/// Compilation plan for a Slice 3.1 looping `nmjit` kernel.
///
/// Per-template: contains NO closure-specific `func_val` and bakes NO heap
/// pointers for bytecode-classified functions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NmjitLoopPlan {
    /// 1-arg counted fixnum loop `(lambda (n) ...)`.
    CountedFixnumAcc {
        acc_init: ConstSource,
        i_init: ConstSource,
        op: CountedAccOp,
        poll_mode: CountedPollMode,
        itu_guard: Option<ItuGuardSite>,
        /// Extra rooted `Value`s kept live across safepoints in `ExplicitSlot`s
        /// (empty for bytecode-classified kernels; used by unit tests proving
        /// `UserStackMap` enumeration and write-back).
        extra_roots: Vec<Value>,
        /// Bytecode PC of loop header (used for `DeoptDesc` on interrupt/overflow).
        loop_header_pc: usize,
    },
    /// 1-arg uncounted cons pointer chase `(lambda (p) (let ((acc 0)) (while (consp p) (setq acc (1+ acc)) (setq p (cdr p))) acc))`.
    UncountedConsListLen {
        acc_init: ConstSource,
        poll_mode: UncountedPollMode,
        loop_header_pc: usize,
    },
}

impl NmjitLoopPlan {
    pub(crate) fn nargs(&self) -> usize {
        match self {
            Self::CountedFixnumAcc { .. } | Self::UncountedConsListLen { .. } => 1,
        }
    }

    pub(crate) fn min_constants_len(&self) -> usize {
        match self {
            Self::CountedFixnumAcc {
                acc_init,
                i_init,
                op,
                ..
            } => {
                let op_min = match *op {
                    CountedAccOp::RemConst { modulus, .. } => modulus.min_constants_len(),
                    CountedAccOp::AddIndex => 0,
                    CountedAccOp::AddConst(src) => src.min_constants_len(),
                    CountedAccOp::CountOnly { return_val } => return_val.min_constants_len(),
                };
                acc_init
                    .min_constants_len()
                    .max(i_init.min_constants_len())
                    .max(op_min)
            }
            Self::UncountedConsListLen { acc_init, .. } => acc_init.min_constants_len(),
        }
    }

    /// Deopt-to-pc-0 purity invariant (`N3`):
    ///
    /// Both Main (`apply.rs::run_nmjit_dispatch_on_main`) and parallel owners
    /// (`owner_local.rs::try_nmjit_loop`) handle `NmjitLoopExit::Deopt` by
    /// re-running the bytecode call from pc 0 in the interpreter. That is
    /// semantically exact ONLY when every compiled loop is strictly
    /// side-effect-free (no heap allocation, no cons/vector/symbol mutation,
    /// no I/O) before every deopt point.
    ///
    /// Every Slice 3.1 `NmjitLoopPlan` variant (`CountedFixnumAcc`,
    /// `UncountedConsListLen`) performs pure register arithmetic and read-only
    /// cons `cdr` loads; any future mutating plan MUST either return `false`
    /// here or reconstruct the bytecode frame at `DeoptDesc::bytecode_pc`.
    pub(crate) const fn is_pure_before_deopt(&self) -> bool {
        match self {
            Self::CountedFixnumAcc { .. } | Self::UncountedConsListLen { .. } => true,
        }
    }

    pub(crate) fn collect_reloc_roots(&self) -> Vec<Value> {
        let mut roots = Vec::new();
        let mut push_if_rooted = |v: Value| {
            if crate::emacs_core::jit::compile::value_needs_jit_gc_root(v) && !roots.contains(&v) {
                roots.push(v);
            }
        };
        match self {
            Self::CountedFixnumAcc {
                op, extra_roots, ..
            } => {
                if let CountedAccOp::CountOnly {
                    return_val: ConstSource::Immediate(v),
                } = *op
                {
                    push_if_rooted(v);
                }
                for r in extra_roots {
                    push_if_rooted(*r);
                }
            }
            Self::UncountedConsListLen { .. } => {}
        }
        roots
    }
}

/// Own finalized executable memory for a compiled looping `nmjit` kernel.
pub(super) struct LoopExecutableMemory {
    pub(super) module: ManuallyDrop<JITModule>,
}

impl Drop for LoopExecutableMemory {
    fn drop(&mut self) {
        // SAFETY: unique owner dropped only after `NmjitCodeRegistry::reclaim_with_grace`
        // proves via `&mut EraGraceReceipt` (`AllStopped`) AND stop-time stack-scan
        // liveness (`D2`) that zero stopped stacks contain any frame inside this code
        // span, or on terminal registry drop.
        unsafe { ManuallyDrop::take(&mut self.module).free_memory() }
    }
}

/// Finalized Slice 3.1 looping `nmjit` code object with `UserStackMap`
/// safepoints, companion `DeoptDesc`s, and GC relocation roots.
pub(crate) struct CompiledLoopCode {
    entry: NmjitLoopEntry,
    code_start: usize,
    code_end: usize,
    nargs: usize,
    optional_nargs: usize,
    has_rest: bool,
    min_constants_len: usize,
    is_cons_listlen: bool,
    has_cons_reads: bool,
    supports_mid_body_deopt: bool,
    inlined_pure_subrs: u16,
    has_polls: bool,
    has_calls: bool,
    is_speculative_direct_call_leaf: bool,
    speculative_dc_misses: Option<Box<std::sync::atomic::AtomicU8>>,
    osr_entry: Option<(u32, u16)>,
    direct_call_specs: Box<[DirectCallSpec]>,
    _call_site_slots: Box<[super::runtime_v2::NmjitCallSiteSlot]>,
    deopt_count: std::sync::atomic::AtomicU32,
    safepoints: Vec<SafepointEntry>,
    deopt_descs: Vec<DeoptDesc>,
    reloc_roots: Vec<Value>,
    _memory: LoopExecutableMemory,
    #[cfg(test)]
    ir_text: String,
}

// SAFETY: `CompiledLoopCode` owns immutable finalized executable pages and
// read-only metadata; `NmjitCodeRegistry` synchronizes retirement and grace
// reclamation under `Mutex<RegistryState>` and `&mut EraGraceReceipt`.
unsafe impl Send for CompiledLoopCode {}

impl CompiledLoopCode {
    /// Copy the finalized entry pointer for execution while the registry
    /// retains this code object alive until stop-time stack-scan liveness +
    /// `EraGraceReceipt` prove zero live frames remain.
    ///
    /// # Safety
    ///
    /// Caller must ensure this [`CompiledLoopCode`] stays alive in
    /// [`super::registry::NmjitCodeRegistry`] for the entire native call (and
    /// any stop that inspects the active stack frame).
    #[inline]
    pub(crate) unsafe fn raw_entry(&self) -> NmjitLoopEntry {
        self.entry
    }

    #[inline]
    pub(crate) fn code_span(&self) -> (usize, usize) {
        (self.code_start, self.code_end)
    }

    #[inline]
    pub(crate) fn nargs(&self) -> usize {
        self.nargs
    }

    #[inline]
    pub(crate) fn optional_nargs(&self) -> usize {
        self.optional_nargs
    }

    #[inline]
    pub(crate) fn has_rest(&self) -> bool {
        self.has_rest
    }

    #[inline]
    pub(crate) fn min_constants_len(&self) -> usize {
        self.min_constants_len
    }

    #[inline]
    pub(crate) fn is_cons_listlen(&self) -> bool {
        self.is_cons_listlen
    }

    #[inline]
    pub(crate) fn has_cons_reads(&self) -> bool {
        self.has_cons_reads
    }

    #[inline]
    pub(crate) fn supports_mid_body_deopt(&self) -> bool {
        self.supports_mid_body_deopt
    }

    /// True iff this compiled leaf has NO safepoint polls, NO calls, and is
    /// not an OSR entry, so another `nmjit` kernel can invoke it via the
    /// zero-spill `DirectCall` fast path (`Slice 3.2c`).
    #[inline]
    pub(crate) fn is_direct_call_leaf(&self) -> bool {
        !self.has_polls && !self.has_calls && self.osr_entry.is_none()
    }

    /// True iff this compiled straight-line bind-free function has calls only
    /// on cold branches guarded by `in_direct_call_leaf` mid-body deopt, so
    /// callers may speculatively invoke it via `DirectCall`.
    #[inline]
    pub(crate) fn is_speculative_direct_call_leaf(&self) -> bool {
        self.is_speculative_direct_call_leaf
    }

    /// Stable raw address of this leaf's heap-pinned `AtomicU8` miss counter
    /// (0 when `!is_speculative_direct_call_leaf`). Remains valid until
    /// `CompiledLoopCode` is reclaimed under `EraGraceReceipt`.
    #[inline]
    pub(crate) fn speculative_dc_misses_addr(&self) -> usize {
        self.speculative_dc_misses
            .as_deref()
            .map_or(0, |a| std::ptr::from_ref(a) as usize)
    }

    /// Record a `DirectCallSpeculation` deopt on this leaf. Returns `true`
    /// on the exact transition (`1 -> 2`) that disqualifies speculative
    /// `DirectCall` binding for this leaf.
    #[inline]
    pub(crate) fn record_speculative_dc_miss(&self) -> bool {
        let Some(counter) = self.speculative_dc_misses.as_deref() else {
            return false;
        };
        let prev = counter.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if prev >= 2 {
            // Avoid wrapping past u8::MAX on repeated cold races.
            counter.store(2, std::sync::atomic::Ordering::Release);
            false
        } else {
            prev == 1
        }
    }

    #[inline]
    pub(crate) fn osr_entry(&self) -> Option<(u32, u16)> {
        self.osr_entry
    }

    #[inline]
    pub(crate) fn direct_call_specs_raw(&self) -> (usize, usize) {
        if self.direct_call_specs.is_empty() {
            (0, 0)
        } else {
            (
                self.direct_call_specs.as_ptr() as usize,
                self.direct_call_specs.len(),
            )
        }
    }

    #[inline]
    pub(crate) fn inlined_pure_subrs(&self) -> u16 {
        self.inlined_pure_subrs
    }

    #[inline]
    pub(crate) fn inlines_sqrt(&self) -> bool {
        (self.inlined_pure_subrs & super::runtime_v2::PURE_SUBR_BIT_SQRT) != 0
    }

    #[inline]
    pub(crate) fn record_deopt(&self) -> u32 {
        self.deopt_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_compiled_parts(
        entry: NmjitLoopEntry,
        code_start: usize,
        code_end: usize,
        nargs: usize,
        optional_nargs: usize,
        has_rest: bool,
        min_constants_len: usize,
        is_cons_listlen: bool,
        has_cons_reads: bool,
        supports_mid_body_deopt: bool,
        inlined_pure_subrs: u16,
        has_polls: bool,
        has_calls: bool,
        is_speculative_direct_call_leaf: bool,
        osr_entry: Option<(u32, u16)>,
        direct_call_specs: Vec<DirectCallSpec>,
        call_site_slots: Box<[super::runtime_v2::NmjitCallSiteSlot]>,
        safepoints: Vec<SafepointEntry>,
        deopt_descs: Vec<DeoptDesc>,
        reloc_roots: Vec<Value>,
        memory: LoopExecutableMemory,
        #[cfg(test)] ir_text: String,
    ) -> Self {
        Self {
            entry,
            code_start,
            code_end,
            nargs,
            optional_nargs,
            has_rest,
            min_constants_len,
            is_cons_listlen,
            has_cons_reads,
            supports_mid_body_deopt,
            inlined_pure_subrs,
            has_polls,
            has_calls,
            is_speculative_direct_call_leaf,
            speculative_dc_misses: is_speculative_direct_call_leaf
                .then(|| Box::new(std::sync::atomic::AtomicU8::new(0))),
            osr_entry,
            direct_call_specs: direct_call_specs.into_boxed_slice(),
            _call_site_slots: call_site_slots,
            deopt_count: std::sync::atomic::AtomicU32::new(0),
            safepoints,
            deopt_descs,
            reloc_roots,
            _memory: memory,
            #[cfg(test)]
            ir_text,
        }
    }

    #[inline]
    pub(crate) fn safepoints(&self) -> &[SafepointEntry] {
        &self.safepoints
    }

    #[inline]
    pub(crate) fn deopt_desc(&self, id: u32) -> Option<&DeoptDesc> {
        self.deopt_descs.iter().find(|d| d.id == id)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn deopt_descs(&self) -> &[DeoptDesc] {
        &self.deopt_descs
    }

    #[inline]
    pub(crate) fn reloc_roots(&self) -> &[Value] {
        &self.reloc_roots
    }

    #[cfg(test)]
    pub(crate) fn ir_text(&self) -> &str {
        &self.ir_text
    }

    /// Compile a [`NmjitLoopPlan`] with Cranelift `0.134.3` (`opt_level = speed`,
    /// `preserve_frame_pointers = true`, manual cold-only `UserStackMap`,
    /// `CallConv::PreserveAll` trampoline).
    pub(crate) fn compile(plan: &NmjitLoopPlan) -> Result<Self, ParallelCompileError> {
        Self::compile_with_order(plan, ConsReadOrder::MainPlain)
    }

    pub(crate) fn compile_with_order(
        plan: &NmjitLoopPlan,
        cons_read_order: ConsReadOrder,
    ) -> Result<Self, ParallelCompileError> {
        debug_assert!(
            plan.is_pure_before_deopt(),
            "Slice 3.1 nmjit deopt re-runs from bytecode pc 0 and requires plans to be side-effect-free before every deopt point (N3)"
        );
        let tramp = poll_trampoline()?;

        let mut flag_builder = settings::builder();
        flag_builder
            .set("opt_level", "speed")
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        flag_builder
            .set("preserve_frame_pointers", "true")
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        flag_builder
            .set(
                "enable_verifier",
                if cfg!(debug_assertions) {
                    "true"
                } else {
                    "false"
                },
            )
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        let isa_builder =
            cranelift_native::builder().map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;
        let c_conv = isa.default_call_conv();

        let mut jit_builder = JITBuilder::with_isa(isa, default_libcall_names());
        jit_builder.symbol("nmjit_poll_trampoline", tramp.addr() as *const u8);
        let mut memory = LoopExecutableMemory {
            module: ManuallyDrop::new(JITModule::new(jit_builder)),
        };
        let module = &mut *memory.module;
        let ptr_ty = module.target_config().pointer_type();
        if ptr_ty != types::I64 {
            return Err(ParallelCompileError::UnsupportedPointerWidth);
        }

        // Import PreserveAll trampoline (void return per PreserveAll ABI;
        // status written to `OwnerRuntimeV2::last_poll_status`):
        //   PreserveAll fn(rt: I64, caller_sp: I64)
        let mut poll_sig = Signature::new(CallConv::PreserveAll);
        poll_sig.params.push(AbiParam::new(types::I64));
        poll_sig.params.push(AbiParam::new(types::I64));
        let poll_id = module
            .declare_function("nmjit_poll_trampoline", Linkage::Import, &poll_sig)
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;

        // Export kernel:
        //   extern "C" fn(rt: I64, args_ptr: I64, nargs: I64, out_result: I64) -> I32
        let mut sig = Signature::new(c_conv);
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I32));
        let func_id = module
            .declare_function("nmjit_loop_kernel", Linkage::Local, &sig)
            .map_err(|e| ParallelCompileError::Module(e.to_string()))?;

        let mut context = module.make_context();
        context.func.signature = sig;
        let poll_ref = module.declare_func_in_func(poll_id, &mut context.func);

        let deopt_descs = match plan {
            NmjitLoopPlan::CountedFixnumAcc {
                acc_init,
                i_init,
                op,
                poll_mode,
                itu_guard,
                extra_roots,
                loop_header_pc,
            } => emit_counted_fixnum_acc(
                &mut context.func,
                module.target_config(),
                poll_ref,
                *acc_init,
                *i_init,
                *op,
                *poll_mode,
                *itu_guard,
                extra_roots,
                *loop_header_pc,
            ),
            NmjitLoopPlan::UncountedConsListLen {
                acc_init,
                poll_mode,
                loop_header_pc,
            } => emit_uncounted_cons_listlen(
                &mut context.func,
                module.target_config(),
                poll_ref,
                *acc_init,
                *poll_mode,
                *loop_header_pc,
                cons_read_order,
            ),
        };

        #[cfg(test)]
        let ir_text = context.func.display().to_string();

        module
            .define_function(func_id, &mut context)
            .map_err(|e| ParallelCompileError::Define(e.to_string()))?;
        let compiled = context
            .compiled_code()
            .ok_or_else(|| ParallelCompileError::Finalize("missing compiled code".into()))?;
        let code_len = compiled.code_buffer().len();
        let mut raw_maps: Vec<(u32, Vec<u32>)> = Vec::new();
        for &(offset, _span, ref map) in compiled.buffer.user_stack_maps() {
            let offsets: Vec<u32> = map.entries().map(|(_ty, sp_off)| sp_off).collect();
            raw_maps.push((offset, offsets));
        }
        module.clear_context(&mut context);
        module
            .finalize_definitions()
            .map_err(|e| ParallelCompileError::Finalize(e.to_string()))?;
        let code_ptr = module.get_finalized_function(func_id);
        let code_start = code_ptr as usize;
        let code_end = code_start + code_len;

        // Attach companion deopt descriptor (first interrupt/poll deopt) to each
        // safepoint entry and sort by exact finalized return PC.
        let poll_deopt = deopt_descs
            .iter()
            .find(|d| d.reason == DeoptReason::InterruptOrClosing)
            .cloned();
        let mut safepoints: Vec<SafepointEntry> = raw_maps
            .into_iter()
            .map(|(offset, sp_root_offsets)| SafepointEntry {
                pc: code_start + offset as usize,
                sp_root_offsets,
                deopt: poll_deopt.clone(),
            })
            .collect();
        safepoints.sort_by_key(|s| s.pc);

        if std::env::var_os("NEOVM_JIT_PERF_MAP").is_some() {
            append_perf_map_entry(code_start, code_len, "nmjit_loop_kernel");
        }

        // SAFETY: finalized signature matches `NmjitLoopEntry` verbatim.
        let entry = unsafe { FinalizedLoopEntry { code: code_ptr }.call };

        let is_cons_listlen = matches!(plan, NmjitLoopPlan::UncountedConsListLen { .. });
        Ok(Self {
            entry,
            code_start,
            code_end,
            nargs: plan.nargs(),
            optional_nargs: 0,
            has_rest: false,
            min_constants_len: plan.min_constants_len(),
            is_cons_listlen,
            has_cons_reads: is_cons_listlen,
            supports_mid_body_deopt: false,
            inlined_pure_subrs: 0,
            has_polls: !safepoints.is_empty(),
            has_calls: false,
            is_speculative_direct_call_leaf: false,
            speculative_dc_misses: None,
            osr_entry: None,
            direct_call_specs: Box::new([]),
            _call_site_slots: Box::new([]),
            deopt_count: std::sync::atomic::AtomicU32::new(0),
            safepoints,
            deopt_descs,
            reloc_roots: plan.collect_reloc_roots(),
            _memory: memory,
            #[cfg(test)]
            ir_text,
        })
    }
}

/// Emit fixnum tagging: `((raw as i64) << FIXNUM_SHIFT) | FIXNUM_CHECK_VALUE`.
pub(super) fn emit_tag_fixnum(
    b: &mut FunctionBuilder<'_>,
    raw: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let shifted = b.ins().ishl_imm(raw, i64::from(FIXNUM_SHIFT));
    b.ins().bor_imm(shifted, FIXNUM_CHECK_VALUE as i64)
}

/// Emit cold deopt write to `rt.deopt_out` and return `NmjitLoopExit::Deopt`.
pub(super) fn emit_deopt_return(
    b: &mut FunctionBuilder<'_>,
    rt: cranelift_codegen::ir::Value,
    deopt_id: u32,
    reason: DeoptReason,
    spills: &[cranelift_codegen::ir::Value],
) {
    let out_ptr = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_DEOPT_OUT,
    );
    let id_val = b.ins().iconst(types::I32, i64::from(deopt_id));
    let reason_val = b.ins().iconst(types::I32, i64::from(reason as u32));
    let len_val = b.ins().iconst(types::I32, spills.len() as i64);
    b.ins().store(
        MemFlagsData::trusted(),
        id_val,
        out_ptr,
        NmjitDeoptOut::OFF_DEOPT_ID,
    );
    b.ins().store(
        MemFlagsData::trusted(),
        reason_val,
        out_ptr,
        NmjitDeoptOut::OFF_REASON,
    );
    b.ins().store(
        MemFlagsData::trusted(),
        len_val,
        out_ptr,
        NmjitDeoptOut::OFF_SPILL_LEN,
    );
    for (idx, &val) in spills.iter().enumerate() {
        let off = NmjitDeoptOut::OFF_SPILL_WORDS + (idx as i32) * 8;
        b.ins().store(MemFlagsData::trusted(), val, out_ptr, off);
    }
    let ret = b.ins().iconst(types::I32, NmjitLoopExit::Deopt as i64);
    b.ins().return_(&[ret]);
}

/// Emit prologue load of a `ConstSource` as a tagged `Value` word.
fn emit_load_const_tagged(
    b: &mut FunctionBuilder<'_>,
    consts_ptr: cranelift_codegen::ir::Value,
    src: ConstSource,
) -> cranelift_codegen::ir::Value {
    match src {
        ConstSource::Slot(idx) => {
            let off = (idx as i32).checked_mul(8).expect("const slot offset");
            b.ins()
                .load(types::I64, MemFlagsData::trusted(), consts_ptr, off)
        }
        ConstSource::Fixnum(v) => b.ins().iconst(types::I64, Value::fixnum(v).bits() as i64),
        ConstSource::Immediate(v) => b.ins().iconst(types::I64, v.bits() as i64),
    }
}

/// Emit prologue load + fixnum tag check + unbox of a `ConstSource`, branching
/// to `deopt_blk` if the runtime constant is not a fixnum.
fn emit_load_const_fixnum(
    b: &mut FunctionBuilder<'_>,
    consts_ptr: cranelift_codegen::ir::Value,
    src: ConstSource,
    deopt_blk: cranelift_codegen::ir::Block,
) -> cranelift_codegen::ir::Value {
    match src {
        ConstSource::Fixnum(v) => b.ins().iconst(types::I64, v),
        ConstSource::Slot(_) | ConstSource::Immediate(_) => {
            let tagged = emit_load_const_tagged(b, consts_ptr, src);
            let tag_bits = b.ins().band_imm(tagged, FIXNUM_CHECK_MASK as i64);
            let is_fix = b
                .ins()
                .icmp_imm(IntCC::Equal, tag_bits, FIXNUM_CHECK_VALUE as i64);
            let next_blk = b.create_block();
            b.ins().brif(is_fix, next_blk, &[], deopt_blk, &[]);
            b.switch_to_block(next_blk);
            b.seal_block(next_blk);
            b.ins().sshr_imm(tagged, i64::from(FIXNUM_SHIFT))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_counted_fixnum_acc(
    func: &mut cranelift_codegen::ir::Function,
    target_cfg: cranelift_codegen::isa::TargetFrontendConfig,
    poll_ref: cranelift_codegen::ir::FuncRef,
    acc_init: ConstSource,
    i_init: ConstSource,
    op: CountedAccOp,
    poll_mode: CountedPollMode,
    itu_guard: Option<ItuGuardSite>,
    extra_roots: &[Value],
    loop_header_pc: usize,
) -> Vec<DeoptDesc> {
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(func, &mut fb_ctx);

    let deopt_id_type = 0u32;
    let deopt_id_poll = 1u32;
    let deopt_id_itu = 2u32;

    let loop_operands = match op {
        // `CountOnly` bytecode frames hold 2 slots `(n, i)`, not 3 (`T2`).
        CountedAccOp::CountOnly { .. } => {
            vec![DeoptValueLoc::SpillSlot(0), DeoptValueLoc::SpillSlot(1)]
        }
        CountedAccOp::RemConst { .. } | CountedAccOp::AddIndex | CountedAccOp::AddConst(_) => {
            vec![
                DeoptValueLoc::SpillSlot(0),
                DeoptValueLoc::SpillSlot(1),
                DeoptValueLoc::SpillSlot(2),
            ]
        }
    };

    let mut descs = vec![
        DeoptDesc {
            id: deopt_id_type,
            reason: DeoptReason::TypeOrOverflow,
            resumable: false,
            frames: vec![DeoptFrameDesc {
                func_source: DeoptFuncSource::CalleeFunc,
                bytecode_pc: 0,
                operands: vec![DeoptValueLoc::SpillSlot(0)],
                bind_depth: 0,
                handler_depth: 0,
            }],
        },
        DeoptDesc {
            id: deopt_id_poll,
            reason: DeoptReason::InterruptOrClosing,
            resumable: false,
            frames: vec![DeoptFrameDesc {
                func_source: DeoptFuncSource::CalleeFunc,
                bytecode_pc: loop_header_pc,
                operands: loop_operands.clone(),
                bind_depth: 0,
                handler_depth: 0,
            }],
        },
    ];
    if let Some(guard) = itu_guard {
        descs.push(DeoptDesc {
            id: deopt_id_itu,
            reason: DeoptReason::ItuGuardInvalidated,
            resumable: false,
            frames: vec![DeoptFrameDesc {
                func_source: DeoptFuncSource::CalleeFunc,
                // CRITICAL (`peer #17985`): resume AT the guard's own pc, never after it.
                bytecode_pc: guard.guard_bytecode_pc,
                operands: loop_operands,
                bind_depth: 0,
                handler_depth: 0,
            }],
        });
    }

    // Pre-allocate `ExplicitSlot`s once for every live tagged root across cold
    // polls (NEVER call `declare_value_needs_stack_map`!):
    // - slot 0: live `callee_func` (loaded from `rt.callee_func`)
    // - slot 1 (when `CountOnly`): live `return_val` (loaded from `ConstSource`)
    // - trailing slots: any synthetic `extra_roots` (unit tests)
    let has_return_root = matches!(op, CountedAccOp::CountOnly { .. });
    let total_roots = 1 + usize::from(has_return_root) + extra_roots.len();

    let root_slots: Vec<cranelift_codegen::ir::StackSlot> = (0..total_roots)
        .map(|_| b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3)))
        .collect();
    let root_vars: Vec<cranelift_frontend::Variable> = (0..total_roots)
        .map(|_| b.declare_var(types::I64))
        .collect();

    let v_acc = b.declare_var(types::I64);
    let v_i = b.declare_var(types::I64);
    let v_n = b.declare_var(types::I64);
    let v_n_tagged = b.declare_var(types::I64);
    let v_op_param = b.declare_var(types::I64);
    let v_poll_ptr = b.declare_var(types::I64);
    let v_itu_ptr = b.declare_var(types::I64);
    let v_itu_entry = b.declare_var(types::I64);

    let entry = b.create_block();
    let outer_hdr = b.create_block();
    let inner_hdr = b.create_block();
    let inner_body = b.create_block();
    let outer_poll = b.create_block();
    let cold_poll = b.create_block();
    let cold_deopt_type = b.create_block();
    let cold_deopt_poll = b.create_block();
    let cold_deopt_itu = b.create_block();
    let exit_blk = b.create_block();
    let err_blk = b.create_block();

    b.set_cold_block(cold_poll);
    b.set_cold_block(cold_deopt_type);
    b.set_cold_block(cold_deopt_poll);
    b.set_cold_block(cold_deopt_itu);
    b.set_cold_block(err_blk);

    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    b.seal_block(entry);

    let rt = b.block_params(entry)[0];
    let args_ptr = b.block_params(entry)[1];
    let nargs = b.block_params(entry)[2];
    let out_result = b.block_params(entry)[3];

    // Initialize `v_n_tagged` to `nil` so `cold_deopt_type` always sees a
    // well-defined Value even if the arity check fails.
    let nil_bits = b.ins().iconst(types::I64, Value::NIL.bits() as i64);
    b.def_var(v_n_tagged, nil_bits);

    // Arity check (`nargs == 1`) + fixnum tag check on `args[0]`.
    let arity_ok = b.ins().icmp_imm(IntCC::Equal, nargs, 1);
    let load_arg_blk = b.create_block();
    b.ins()
        .brif(arity_ok, load_arg_blk, &[], cold_deopt_type, &[]);

    b.switch_to_block(load_arg_blk);
    b.seal_block(load_arg_blk);
    let arg0 = b
        .ins()
        .load(types::I64, MemFlagsData::trusted(), args_ptr, 0);
    b.def_var(v_n_tagged, arg0);
    let tag_bits = b.ins().band_imm(arg0, FIXNUM_CHECK_MASK as i64);
    let is_fixnum = b
        .ins()
        .icmp_imm(IntCC::Equal, tag_bits, FIXNUM_CHECK_VALUE as i64);
    let init_blk = b.create_block();
    b.ins().brif(is_fixnum, init_blk, &[], cold_deopt_type, &[]);

    b.switch_to_block(init_blk);
    b.seal_block(init_blk);
    let n_raw = b.ins().sshr_imm(arg0, i64::from(FIXNUM_SHIFT));
    b.def_var(v_n, n_raw);

    // Load live per-callee constants vector pointer once in the prologue.
    let consts_ptr = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
    );
    let acc0 = emit_load_const_fixnum(&mut b, consts_ptr, acc_init, cold_deopt_type);
    let i0 = emit_load_const_fixnum(&mut b, consts_ptr, i_init, cold_deopt_type);
    b.def_var(v_acc, acc0);
    b.def_var(v_i, i0);

    // Load and validate any per-op constant once in the prologue.
    match op {
        CountedAccOp::RemConst {
            modulus,
            speculated_modulus,
        } => {
            let m_val = emit_load_const_fixnum(&mut b, consts_ptr, modulus, cold_deopt_type);
            let m_pos = b.ins().icmp_imm(IntCC::SignedGreaterThan, m_val, 0);
            let m_ok_blk = b.create_block();
            b.ins().brif(m_pos, m_ok_blk, &[], cold_deopt_type, &[]);
            b.switch_to_block(m_ok_blk);
            b.seal_block(m_ok_blk);
            if let Some(m_spec) = speculated_modulus {
                let m_matches = b.ins().icmp_imm(IntCC::Equal, m_val, m_spec);
                let spec_ok_blk = b.create_block();
                b.ins()
                    .brif(m_matches, spec_ok_blk, &[], cold_deopt_type, &[]);
                b.switch_to_block(spec_ok_blk);
                b.seal_block(spec_ok_blk);
            }
            b.def_var(v_op_param, m_val);
        }
        CountedAccOp::AddConst(delta) => {
            let d_val = emit_load_const_fixnum(&mut b, consts_ptr, delta, cold_deopt_type);
            b.def_var(v_op_param, d_val);
        }
        CountedAccOp::AddIndex | CountedAccOp::CountOnly { .. } => {
            let zero = b.ins().iconst(types::I64, 0);
            b.def_var(v_op_param, zero);
        }
    }

    // Load live `callee_func` from `rt.callee_func` (zero baked heap pointers!).
    let live_fn = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_CALLEE_FUNC,
    );
    b.def_var(root_vars[0], live_fn);
    let mut root_cursor = 1usize;
    if let CountedAccOp::CountOnly { return_val } = op {
        let ret_word = emit_load_const_tagged(&mut b, consts_ptr, return_val);
        b.def_var(root_vars[root_cursor], ret_word);
        root_cursor += 1;
    }
    for &val in extra_roots {
        let c = b.ins().iconst(types::I64, val.bits() as i64);
        b.def_var(root_vars[root_cursor], c);
        root_cursor += 1;
    }

    // Hoist poll_word_ptr once in prologue (Offset 0 of OwnerRuntimeV2).
    let poll_ptr = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_POLL_WORD_PTR,
    );
    b.def_var(v_poll_ptr, poll_ptr);

    // If `Op::ItuGuard` is present, snapshot `ITU_INVALIDATION_SEQ` with Acquire
    // ordering via `WorldBases::itu_invalidation_seq_ptr`.
    if itu_guard.is_some() {
        let wb = b.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_WORLD_BASES,
        );
        let itu_ptr = b.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            wb,
            WorldBases::OFF_ITU_INVALIDATION_SEQ_PTR,
        );
        let entry_seq = b
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), itu_ptr);
        b.def_var(v_itu_ptr, itu_ptr);
        b.def_var(v_itu_entry, entry_seq);
    } else {
        let zero = b.ins().iconst(types::I64, 0);
        b.def_var(v_itu_ptr, zero);
        b.def_var(v_itu_entry, zero);
    }

    b.ins().jump(outer_hdr, &[]);

    // Outer loop header: check `i < n`, compute `chunk_end = min(n, i + 255)`.
    b.switch_to_block(outer_hdr);
    let cur_i = b.use_var(v_i);
    let cur_n = b.use_var(v_n);
    let outer_cond = b.ins().icmp(IntCC::SignedLessThan, cur_i, cur_n);
    let chunk_setup = b.create_block();
    b.ins().brif(outer_cond, chunk_setup, &[], exit_blk, &[]);

    b.switch_to_block(chunk_setup);
    b.seal_block(chunk_setup);
    let chunk_end = match poll_mode {
        CountedPollMode::StripMined255 => {
            let plus = b.ins().iadd_imm(cur_i, STRIP_MINING_STRIDE);
            let lt = b.ins().icmp(IntCC::SignedLessThan, plus, cur_n);
            b.ins().select(lt, plus, cur_n)
        }
        CountedPollMode::Disabled => cur_n,
    };
    b.append_block_param(inner_hdr, types::I64);
    b.ins().jump(inner_hdr, &[chunk_end.into()]);

    // Inner hot loop: ZERO poll instructions!
    b.switch_to_block(inner_hdr);
    let inner_end = b.block_params(inner_hdr)[0];
    let ii = b.use_var(v_i);
    let inner_cond = b.ins().icmp(IntCC::SignedLessThan, ii, inner_end);
    b.ins().brif(inner_cond, inner_body, &[], outer_poll, &[]);

    b.switch_to_block(inner_body);
    b.seal_block(inner_body);

    // Optional `Op::ItuGuard` check inside the loop (`Q4` / `peer #17985`).
    if itu_guard.is_some() {
        let itu_ptr = b.use_var(v_itu_ptr);
        let entry_seq = b.use_var(v_itu_entry);
        let cur_seq = b
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), itu_ptr);
        let same = b.ins().icmp(IntCC::Equal, cur_seq, entry_seq);
        let after_guard = b.create_block();
        b.ins().brif(same, after_guard, &[], cold_deopt_itu, &[]);
        b.switch_to_block(after_guard);
        b.seal_block(after_guard);
    }

    let acc_cur = b.use_var(v_acc);
    match op {
        CountedAccOp::RemConst {
            speculated_modulus, ..
        } => {
            // When `speculated_modulus` is `Some(m)` (verified equal in the
            // prologue), pass constant `m` to Cranelift so `srem` is
            // strength-reduced to a magic multiply; otherwise use the runtime
            // `v_op_param` register loaded from `callee_constants_ptr`.
            let term = if let Some(m) = speculated_modulus {
                let i_known_nonneg = matches!(i_init, ConstSource::Fixnum(v) if v >= 0);
                if m > 0 && (m & (m - 1)) == 0 && i_known_nonneg {
                    b.ins().band_imm(ii, m - 1)
                } else {
                    let mc = b.ins().iconst(types::I64, m);
                    b.ins().srem(ii, mc)
                }
            } else {
                let m_reg = b.use_var(v_op_param);
                b.ins().srem(ii, m_reg)
            };
            let next_acc = b.ins().iadd(acc_cur, term);
            // Fixnum range check (signed 62-bit fixnum).
            let hi = b.ins().icmp_imm(
                IntCC::SignedGreaterThan,
                next_acc,
                TaggedValue::MOST_POSITIVE_FIXNUM,
            );
            let lo = b.ins().icmp_imm(
                IntCC::SignedLessThan,
                next_acc,
                TaggedValue::MOST_NEGATIVE_FIXNUM,
            );
            let ovf = b.ins().bor(hi, lo);
            let ok_blk = b.create_block();
            b.ins().brif(ovf, cold_deopt_type, &[], ok_blk, &[]);
            b.switch_to_block(ok_blk);
            b.seal_block(ok_blk);
            b.def_var(v_acc, next_acc);
        }
        CountedAccOp::AddIndex => {
            let next_acc = b.ins().iadd(acc_cur, ii);
            let hi = b.ins().icmp_imm(
                IntCC::SignedGreaterThan,
                next_acc,
                TaggedValue::MOST_POSITIVE_FIXNUM,
            );
            let lo = b.ins().icmp_imm(
                IntCC::SignedLessThan,
                next_acc,
                TaggedValue::MOST_NEGATIVE_FIXNUM,
            );
            let ovf = b.ins().bor(hi, lo);
            let ok_blk = b.create_block();
            b.ins().brif(ovf, cold_deopt_type, &[], ok_blk, &[]);
            b.switch_to_block(ok_blk);
            b.seal_block(ok_blk);
            b.def_var(v_acc, next_acc);
        }
        CountedAccOp::AddConst(_) => {
            let delta = b.use_var(v_op_param);
            let next_acc = b.ins().iadd(acc_cur, delta);
            let hi = b.ins().icmp_imm(
                IntCC::SignedGreaterThan,
                next_acc,
                TaggedValue::MOST_POSITIVE_FIXNUM,
            );
            let lo = b.ins().icmp_imm(
                IntCC::SignedLessThan,
                next_acc,
                TaggedValue::MOST_NEGATIVE_FIXNUM,
            );
            let ovf = b.ins().bor(hi, lo);
            let ok_blk = b.create_block();
            b.ins().brif(ovf, cold_deopt_type, &[], ok_blk, &[]);
            b.switch_to_block(ok_blk);
            b.seal_block(ok_blk);
            b.def_var(v_acc, next_acc);
        }
        CountedAccOp::CountOnly { .. } => {}
    }

    let next_i = b.ins().iadd_imm(ii, 1);
    b.def_var(v_i, next_i);
    b.ins().jump(inner_hdr, &[inner_end.into()]);

    // Outer poll check: runs once per 255 iterations (`<= +0.1% Ir/iter`).
    b.switch_to_block(outer_poll);
    b.seal_block(outer_poll);
    match poll_mode {
        CountedPollMode::StripMined255 => {
            let pp = b.use_var(v_poll_ptr);
            let pw = b.ins().load(types::I64, MemFlagsData::trusted(), pp, 0);
            b.ins().brif(pw, cold_poll, &[], outer_hdr, &[]);
        }
        CountedPollMode::Disabled => {
            b.ins().jump(outer_hdr, &[]);
        }
    }

    // Cold poll block: spill live roots ONLY here, emit `UserStackMapEntry` on
    // the ordinary `call nmjit_poll_trampoline(rt, sp)`, reload roots on resume!
    b.switch_to_block(cold_poll);
    b.seal_block(cold_poll);
    for (idx, &slot) in root_slots.iter().enumerate() {
        let rv = b.use_var(root_vars[idx]);
        b.ins().stack_store(types::I64, rv, slot, 0);
    }
    let sp = b.ins().get_stack_pointer(types::I64);
    let call_inst = b.ins().call(poll_ref, &[rt, sp]);
    for &slot in &root_slots {
        b.func.dfg.append_user_stack_map_entry(
            call_inst,
            UserStackMapEntry {
                ty: types::I64,
                slot,
                offset: 0,
            },
        );
    }
    let poll_status = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_LAST_POLL_STATUS,
    );
    // Reload roots from ExplicitSlots so any collector write-back is observed!
    for (idx, &slot) in root_slots.iter().enumerate() {
        let reloaded = b.ins().stack_load(types::I64, types::I64, slot, 0);
        b.def_var(root_vars[idx], reloaded);
    }
    let is_cont = b.ins().icmp_imm(IntCC::Equal, poll_status, 0);
    let poll_non_cont = b.create_block();
    b.ins().brif(is_cont, outer_hdr, &[], poll_non_cont, &[]);

    b.switch_to_block(poll_non_cont);
    b.seal_block(poll_non_cont);
    let is_deopt = b.ins().icmp_imm(IntCC::Equal, poll_status, 1);
    b.ins().brif(is_deopt, cold_deopt_poll, &[], err_blk, &[]);

    // Normal exit: write tagged result to `*out_result` and return `Returned`.
    b.switch_to_block(exit_blk);
    b.seal_block(exit_blk);
    let res_word = match op {
        CountedAccOp::CountOnly { .. } => b.use_var(root_vars[1]),
        _ => {
            let final_acc = b.use_var(v_acc);
            emit_tag_fixnum(&mut b, final_acc)
        }
    };
    b.ins()
        .store(MemFlagsData::trusted(), res_word, out_result, 0);
    let ok_ret = b.ins().iconst(types::I32, NmjitLoopExit::Returned as i64);
    b.ins().return_(&[ok_ret]);

    // Cold deopt: type mismatch or overflow.
    b.switch_to_block(cold_deopt_type);
    b.seal_block(cold_deopt_type);
    let n_tag_t = b.use_var(v_n_tagged);
    emit_deopt_return(
        &mut b,
        rt,
        deopt_id_type,
        DeoptReason::TypeOrOverflow,
        &[n_tag_t],
    );

    // Cold deopt: interrupt or closing observed at safepoint poll.
    b.switch_to_block(cold_deopt_poll);
    b.seal_block(cold_deopt_poll);
    let n_tag_p = b.use_var(v_n_tagged);
    let i_p = b.use_var(v_i);
    let i_tag_p = emit_tag_fixnum(&mut b, i_p);
    match op {
        CountedAccOp::CountOnly { .. } => emit_deopt_return(
            &mut b,
            rt,
            deopt_id_poll,
            DeoptReason::InterruptOrClosing,
            &[n_tag_p, i_tag_p],
        ),
        CountedAccOp::RemConst { .. } | CountedAccOp::AddIndex | CountedAccOp::AddConst(_) => {
            let acc_p = b.use_var(v_acc);
            let acc_tag_p = emit_tag_fixnum(&mut b, acc_p);
            emit_deopt_return(
                &mut b,
                rt,
                deopt_id_poll,
                DeoptReason::InterruptOrClosing,
                &[n_tag_p, acc_tag_p, i_tag_p],
            );
        }
    }

    // Cold deopt: `Op::ItuGuard` invalidated -> resume AT `guard_bytecode_pc`!
    b.switch_to_block(cold_deopt_itu);
    b.seal_block(cold_deopt_itu);
    let n_tag_g = b.use_var(v_n_tagged);
    let i_g = b.use_var(v_i);
    let i_tag_g = emit_tag_fixnum(&mut b, i_g);
    match op {
        CountedAccOp::CountOnly { .. } => emit_deopt_return(
            &mut b,
            rt,
            deopt_id_itu,
            DeoptReason::ItuGuardInvalidated,
            &[n_tag_g, i_tag_g],
        ),
        CountedAccOp::RemConst { .. } | CountedAccOp::AddIndex | CountedAccOp::AddConst(_) => {
            let acc_g = b.use_var(v_acc);
            let acc_tag_g = emit_tag_fixnum(&mut b, acc_g);
            emit_deopt_return(
                &mut b,
                rt,
                deopt_id_itu,
                DeoptReason::ItuGuardInvalidated,
                &[n_tag_g, acc_tag_g, i_tag_g],
            );
        }
    }

    // Fatal protocol error from poll trampoline.
    b.switch_to_block(err_blk);
    b.seal_block(err_blk);
    let err_ret = b.ins().iconst(types::I32, NmjitLoopExit::Error as i64);
    b.ins().return_(&[err_ret]);

    b.seal_block(outer_hdr);
    b.seal_block(inner_hdr);
    b.finalize(target_cfg);

    descs
}

fn emit_uncounted_cons_listlen(
    func: &mut cranelift_codegen::ir::Function,
    target_cfg: cranelift_codegen::isa::TargetFrontendConfig,
    poll_ref: cranelift_codegen::ir::FuncRef,
    acc_init: ConstSource,
    poll_mode: UncountedPollMode,
    loop_header_pc: usize,
    cons_read_order: ConsReadOrder,
) -> Vec<DeoptDesc> {
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(func, &mut fb_ctx);

    let deopt_id_arity = 0u32;
    let deopt_id_poll = 1u32;

    let descs = vec![
        DeoptDesc {
            id: deopt_id_arity,
            reason: DeoptReason::TypeOrOverflow,
            resumable: false,
            frames: vec![DeoptFrameDesc {
                func_source: DeoptFuncSource::CalleeFunc,
                bytecode_pc: 0,
                operands: vec![],
                bind_depth: 0,
                handler_depth: 0,
            }],
        },
        DeoptDesc {
            id: deopt_id_poll,
            reason: DeoptReason::InterruptOrClosing,
            resumable: false,
            frames: vec![DeoptFrameDesc {
                func_source: DeoptFuncSource::CalleeFunc,
                bytecode_pc: loop_header_pc,
                operands: vec![DeoptValueLoc::SpillSlot(0), DeoptValueLoc::SpillSlot(1)],
                bind_depth: 0,
                handler_depth: 0,
            }],
        },
    ];

    // ExplicitSlots for live tagged roots: `[p, callee_func]`.
    let sl_p = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
    let sl_fn = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));

    let v_p = b.declare_var(types::I64);
    let v_cnt = b.declare_var(types::I64);
    let v_fn = b.declare_var(types::I64);
    let v_poll_ptr = b.declare_var(types::I64);

    let entry = b.create_block();
    let hdr = b.create_block();
    let cold_poll = b.create_block();
    let cold_deopt_arity = b.create_block();
    let cold_deopt_poll = b.create_block();
    let exit_blk = b.create_block();
    let err_blk = b.create_block();

    b.set_cold_block(cold_poll);
    b.set_cold_block(cold_deopt_arity);
    b.set_cold_block(cold_deopt_poll);
    b.set_cold_block(err_blk);

    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    b.seal_block(entry);

    let rt = b.block_params(entry)[0];
    let args_ptr = b.block_params(entry)[1];
    let nargs = b.block_params(entry)[2];
    let out_result = b.block_params(entry)[3];

    let arity_ok = b.ins().icmp_imm(IntCC::Equal, nargs, 1);
    let init_blk = b.create_block();
    b.ins().brif(arity_ok, init_blk, &[], cold_deopt_arity, &[]);

    b.switch_to_block(init_blk);
    b.seal_block(init_blk);
    // Load live `acc_init` from `callee_constants_ptr` and verify it is fixnum 0
    // (guards against both closure captures and `aset` mutations on `consts[0]`).
    let consts_ptr = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
    );
    let cnt0 = emit_load_const_fixnum(&mut b, consts_ptr, acc_init, cold_deopt_arity);
    let is_zero = b.ins().icmp_imm(IntCC::Equal, cnt0, 0);
    let body_init_blk = b.create_block();
    b.ins()
        .brif(is_zero, body_init_blk, &[], cold_deopt_arity, &[]);

    b.switch_to_block(body_init_blk);
    b.seal_block(body_init_blk);
    let p0 = b
        .ins()
        .load(types::I64, MemFlagsData::trusted(), args_ptr, 0);
    let fn0 = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_CALLEE_FUNC,
    );
    let pp = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_POLL_WORD_PTR,
    );
    b.def_var(v_p, p0);
    b.def_var(v_cnt, cnt0);
    b.def_var(v_fn, fn0);
    b.def_var(v_poll_ptr, pp);
    b.ins().jump(hdr, &[]);

    // Helper: check `(val & TAG_MASK) == TAG_CONS` and load `cdr` at `[val - TAG_CONS + CONS_CDR_OFFSET]`.
    let cdr_disp = CONS_CDR_OFFSET - (TAG_CONS as i32);
    let emit_cdr_load = |b: &mut FunctionBuilder<'_>,
                         ptr: cranelift_codegen::ir::Value|
     -> cranelift_codegen::ir::Value {
        match cons_read_order {
            ConsReadOrder::MainPlain => {
                b.ins()
                    .load(types::I64, MemFlagsData::trusted(), ptr, cdr_disp)
            }
            ConsReadOrder::OwnerAtomic => {
                let addr = b.ins().iadd_imm(ptr, cdr_disp as i64);
                b.ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), addr)
            }
        }
    };

    b.switch_to_block(hdr);
    let p = b.use_var(v_p);
    let cnt = b.use_var(v_cnt);
    let tag0 = b.ins().band_imm(p, TAG_MASK as i64);
    let is_cons0 = b.ins().icmp_imm(IntCC::Equal, tag0, TAG_CONS as i64);
    let step0 = b.create_block();
    b.ins().brif(is_cons0, step0, &[], exit_blk, &[]);

    b.switch_to_block(step0);
    b.seal_block(step0);
    let p1 = emit_cdr_load(&mut b, p);
    let c1 = b.ins().iadd_imm(cnt, 1);
    b.def_var(v_p, p1);
    b.def_var(v_cnt, c1);

    match poll_mode {
        UncountedPollMode::Disabled => {
            b.ins().jump(hdr, &[]);
        }
        UncountedPollMode::PerStep => {
            let poll_ptr = b.use_var(v_poll_ptr);
            let pw = b
                .ins()
                .load(types::I64, MemFlagsData::trusted(), poll_ptr, 0);
            b.ins().brif(pw, cold_poll, &[], hdr, &[]);
        }
        UncountedPollMode::Unrolled4 => {
            // Tier-B (`Q2`): 4× unrolled cons chase + ONE `load+test poll_word`
            // per 4 hops! Eliminates 3/4 back-edge jumps, beating bare loop.
            let s1 = b.create_block();
            let s2 = b.create_block();
            let s3 = b.create_block();

            let t1 = b.ins().band_imm(p1, TAG_MASK as i64);
            let is_c1 = b.ins().icmp_imm(IntCC::Equal, t1, TAG_CONS as i64);
            b.ins().brif(is_c1, s1, &[], exit_blk, &[]);

            b.switch_to_block(s1);
            b.seal_block(s1);
            let p2 = emit_cdr_load(&mut b, p1);
            let c2 = b.ins().iadd_imm(c1, 1);
            b.def_var(v_p, p2);
            b.def_var(v_cnt, c2);
            let t2 = b.ins().band_imm(p2, TAG_MASK as i64);
            let is_c2 = b.ins().icmp_imm(IntCC::Equal, t2, TAG_CONS as i64);
            b.ins().brif(is_c2, s2, &[], exit_blk, &[]);

            b.switch_to_block(s2);
            b.seal_block(s2);
            let p3 = emit_cdr_load(&mut b, p2);
            let c3 = b.ins().iadd_imm(c2, 1);
            b.def_var(v_p, p3);
            b.def_var(v_cnt, c3);
            let t3 = b.ins().band_imm(p3, TAG_MASK as i64);
            let is_c3 = b.ins().icmp_imm(IntCC::Equal, t3, TAG_CONS as i64);
            b.ins().brif(is_c3, s3, &[], exit_blk, &[]);

            b.switch_to_block(s3);
            b.seal_block(s3);
            let p4 = emit_cdr_load(&mut b, p3);
            let c4 = b.ins().iadd_imm(c3, 1);
            b.def_var(v_p, p4);
            b.def_var(v_cnt, c4);

            // Match the bytecode interpreter's 256-back-branch poll cadence (`N4`):
            // 64 × 4-hop iterations = 256 cons hops between `poll_word` checks,
            // so `ALWAYS_POLL_ONE` (`while-no-input`) does not poll host input
            // every 4 hops, and the hot path avoids loading `poll_word` on 63/64
            // iterations.
            let poll_check = b.create_block();
            let stride_rem = b.ins().band_imm(c4, 255);
            b.ins().brif(stride_rem, hdr, &[], poll_check, &[]);

            b.switch_to_block(poll_check);
            b.seal_block(poll_check);
            let poll_ptr = b.use_var(v_poll_ptr);
            let pw = b
                .ins()
                .load(types::I64, MemFlagsData::trusted(), poll_ptr, 0);
            b.ins().brif(pw, cold_poll, &[], hdr, &[]);
        }
    }

    // Cold poll block: spill live cons pointer `p` + `func_val` ONLY here,
    // attach `UserStackMapEntry` to ordinary `call`, reload on resume!
    b.switch_to_block(cold_poll);
    b.seal_block(cold_poll);
    let p_live = b.use_var(v_p);
    let fn_live = b.use_var(v_fn);
    b.ins().stack_store(types::I64, p_live, sl_p, 0);
    b.ins().stack_store(types::I64, fn_live, sl_fn, 0);
    let sp = b.ins().get_stack_pointer(types::I64);
    let call_inst = b.ins().call(poll_ref, &[rt, sp]);
    b.func.dfg.append_user_stack_map_entry(
        call_inst,
        UserStackMapEntry {
            ty: types::I64,
            slot: sl_p,
            offset: 0,
        },
    );
    b.func.dfg.append_user_stack_map_entry(
        call_inst,
        UserStackMapEntry {
            ty: types::I64,
            slot: sl_fn,
            offset: 0,
        },
    );
    let status = b.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        rt,
        OwnerRuntimeV2::OFF_LAST_POLL_STATUS,
    );
    let p_reloaded = b.ins().stack_load(types::I64, types::I64, sl_p, 0);
    let fn_reloaded = b.ins().stack_load(types::I64, types::I64, sl_fn, 0);
    b.def_var(v_p, p_reloaded);
    b.def_var(v_fn, fn_reloaded);
    let is_cont = b.ins().icmp_imm(IntCC::Equal, status, 0);
    let non_cont = b.create_block();
    b.ins().brif(is_cont, hdr, &[], non_cont, &[]);

    b.switch_to_block(non_cont);
    b.seal_block(non_cont);
    let is_deopt = b.ins().icmp_imm(IntCC::Equal, status, 1);
    b.ins().brif(is_deopt, cold_deopt_poll, &[], err_blk, &[]);

    // Normal exit: return tagged fixnum `cnt`.
    b.switch_to_block(exit_blk);
    b.seal_block(exit_blk);
    let final_cnt = b.use_var(v_cnt);
    let res = emit_tag_fixnum(&mut b, final_cnt);
    b.ins().store(MemFlagsData::trusted(), res, out_result, 0);
    let ok_ret = b.ins().iconst(types::I32, NmjitLoopExit::Returned as i64);
    b.ins().return_(&[ok_ret]);

    b.switch_to_block(cold_deopt_arity);
    b.seal_block(cold_deopt_arity);
    emit_deopt_return(&mut b, rt, deopt_id_arity, DeoptReason::TypeOrOverflow, &[]);

    b.switch_to_block(cold_deopt_poll);
    b.seal_block(cold_deopt_poll);
    let p_d = b.use_var(v_p);
    let c_d = b.use_var(v_cnt);
    let c_tag_d = emit_tag_fixnum(&mut b, c_d);
    emit_deopt_return(
        &mut b,
        rt,
        deopt_id_poll,
        DeoptReason::InterruptOrClosing,
        &[p_d, c_tag_d],
    );

    b.switch_to_block(err_blk);
    b.seal_block(err_blk);
    let err_ret = b.ins().iconst(types::I32, NmjitLoopExit::Error as i64);
    b.ins().return_(&[err_ret]);

    b.seal_block(hdr);
    b.finalize(target_cfg);

    descs
}

/// Helper: extract an in-bounds `Op::Constant(idx)` slot index.
fn op_const_slot(op: &Op, consts_len: usize) -> Option<u32> {
    match *op {
        Op::Constant(idx) if (idx as usize) < consts_len => Some(u32::from(idx)),
        _ => None,
    }
}

/// Result of classifying a [`ByteCodeFunction`] for Slice 3.1 `nmjit`.
pub(crate) enum NmjitLoopClassification {
    Eligible(NmjitLoopPlan),
    /// Lazy bytecode ops have not been decoded yet; caller must NOT mark the
    /// function permanently ineligible.
    NotYetDecoded,
    /// Decoded and permanently ineligible for Slice 3.1 looping kernels.
    Ineligible,
}

/// Classify a materialized [`ByteCodeFunction`] template into a per-template
/// Slice 3.1 [`NmjitLoopPlan`] if it matches an eligible counted fixnum loop
/// (including `r1-hot-loop` / `p4-loop-rem`, `p4-const-string`, sum-to-N, and
/// `make-closure` templates over any of these) or uncounted cons-chase
/// `listlen` loop.
///
/// Every `Op::Constant(idx)` operand is encoded as `ConstSource::Slot(idx)` so
/// the compiled code loads constants live from `rt.callee_constants_ptr[idx]`
/// in the kernel prologue — NEVER baking closure captures or heap pointers!
pub(crate) fn classify_nmjit_loop(bc: &ByteCodeFunction) -> NmjitLoopClassification {
    if bc.env().is_some() {
        return NmjitLoopClassification::Ineligible;
    }
    let Some(shape) = bc.params().stack_shape() else {
        return NmjitLoopClassification::Ineligible;
    };
    let params_on_stack = match bc.params() {
        FunctionParams::Stack(_) => true,
        FunctionParams::Dynamic(_) => false,
        FunctionParams::Named(_) => bc.lexical() || bc.arglist().is_fixnum(),
    };
    if !params_on_stack
        || shape.rest().is_present()
        || shape.required() != 1
        || shape.nonrest() != 1
    {
        return NmjitLoopClassification::Ineligible;
    }
    let Some(ops) = ready_bytecode_ops(bc) else {
        return NmjitLoopClassification::NotYetDecoded;
    };
    let consts = bc.constants().as_slice();
    let patched_prefix = bc.jit_runtime().patched_prefix();

    // Pattern 1: `(lambda (n) (let ((acc C0) (i C1)) (while (< i n) (setq acc (+ acc (% i M))) (setq i (1+ i))) acc))`
    // (or `(+ acc i)`).
    if ops.len() >= 14 {
        if let Some(c0) = op_const_slot(&ops[0], consts.len()) {
            let acc_init = ConstSource::Slot(c0);
            let i_init = match &ops[1] {
                Op::Dup => Some(acc_init),
                op => op_const_slot(op, consts.len()).map(ConstSource::Slot),
            };
            if let Some(i_init) = i_init {
                if matches!(ops[2], Op::Dup | Op::StackRef(0))
                    && ops[3] == Op::StackRef(3)
                    && ops[4] == Op::Lss
                    && let Op::GotoIfNil(exit_pc) = ops[5]
                {
                    let exit_idx = exit_pc as usize;
                    // Sub-pattern 1a: `(+ acc (% i M))`
                    if exit_idx == 14
                        && ops.len() >= 16
                        && ops[6] == Op::StackRef(1)
                        && ops[7] == Op::StackRef(1)
                        && let Some(cm) = op_const_slot(&ops[8], consts.len())
                        && ops[9] == Op::Rem
                        && ops[10] == Op::Add
                        && ops[11] == Op::StackSet(2)
                        && ops[12] == Op::Add1
                        && ops[13] == Op::Goto(2)
                        && matches!(
                            &ops[14..],
                            [Op::StackRef(1), Op::Return]
                                | [Op::Pop, Op::Return]
                                | [Op::StackRef(1), Op::DiscardN(_), Op::Return]
                        )
                    {
                        // Speculate constant modulus only for unpatched slots
                        // (so closure-captured moduli use dynamic `srem` while
                        // `r1-hot-loop`'s constant 7 keeps magic-multiply
                        // strength reduction AND still guards against `aset`).
                        let speculated_modulus = if (cm as usize) >= patched_prefix {
                            consts[cm as usize].as_fixnum().filter(|&m| m > 0)
                        } else {
                            None
                        };
                        return NmjitLoopClassification::Eligible(
                            NmjitLoopPlan::CountedFixnumAcc {
                                acc_init,
                                i_init,
                                op: CountedAccOp::RemConst {
                                    modulus: ConstSource::Slot(cm),
                                    speculated_modulus,
                                },
                                poll_mode: CountedPollMode::StripMined255,
                                itu_guard: None,
                                extra_roots: Vec::new(),
                                loop_header_pc: 2,
                            },
                        );
                    }
                    // Sub-pattern 1b: `(+ acc i)`
                    if exit_idx == 12
                        && ops.len() >= 14
                        && ops[6] == Op::StackRef(1)
                        && ops[7] == Op::StackRef(1)
                        && ops[8] == Op::Add
                        && ops[9] == Op::StackSet(2)
                        && ops[10] == Op::Add1
                        && ops[11] == Op::Goto(2)
                        && matches!(
                            &ops[12..],
                            [Op::StackRef(1), Op::Return]
                                | [Op::Pop, Op::Return]
                                | [Op::StackRef(1), Op::DiscardN(_), Op::Return]
                        )
                    {
                        return NmjitLoopClassification::Eligible(
                            NmjitLoopPlan::CountedFixnumAcc {
                                acc_init,
                                i_init,
                                op: CountedAccOp::AddIndex,
                                poll_mode: CountedPollMode::StripMined255,
                                itu_guard: None,
                                extra_roots: Vec::new(),
                                loop_header_pc: 2,
                            },
                        );
                    }
                }
            }
        }
    }

    // Pattern 2: `(lambda (n) (let ((i C0)) (while (< i n) (setq i (1+ i))) CONST))`
    if ops.len() == 9
        && let Some(c0) = op_const_slot(&ops[0], consts.len())
        && matches!(ops[1], Op::Dup | Op::StackRef(0))
        && ops[2] == Op::StackRef(2)
        && ops[3] == Op::Lss
        && ops[4] == Op::GotoIfNil(7)
        && ops[5] == Op::Add1
        && ops[6] == Op::Goto(1)
        && ops[8] == Op::Return
    {
        let return_val = match ops[7] {
            Op::Constant(idx) if (idx as usize) < consts.len() => {
                Some(ConstSource::Slot(u32::from(idx)))
            }
            Op::Nil => Some(ConstSource::Immediate(Value::NIL)),
            Op::True => Some(ConstSource::Immediate(Value::T)),
            _ => None,
        };
        if let Some(return_val) = return_val {
            return NmjitLoopClassification::Eligible(NmjitLoopPlan::CountedFixnumAcc {
                acc_init: ConstSource::Fixnum(0),
                i_init: ConstSource::Slot(c0),
                op: CountedAccOp::CountOnly { return_val },
                poll_mode: CountedPollMode::StripMined255,
                itu_guard: None,
                extra_roots: Vec::new(),
                loop_header_pc: 1,
            });
        }
    }

    // Pattern 3: `(lambda (p) (let ((acc 0)) (while (consp p) (setq acc (1+ acc)) (setq p (cdr p))) acc))`
    if ops.len() >= 10
        && let Some(c0) = op_const_slot(&ops[0], consts.len())
        && (consts[c0 as usize].as_fixnum() == Some(0) || (c0 as usize) < patched_prefix)
        && ops[1] == Op::StackRef(1)
        && ops[2] == Op::Consp
        && ops[3] == Op::GotoIfNil(9)
        && ops[4] == Op::Add1
        && ops[5] == Op::StackRef(1)
        && ops[6] == Op::Cdr
        && ops[7] == Op::StackSet(2)
        && ops[8] == Op::Goto(1)
        && matches!(&ops[9..], [Op::Return] | [Op::StackRef(0), Op::Return])
    {
        return NmjitLoopClassification::Eligible(NmjitLoopPlan::UncountedConsListLen {
            acc_init: ConstSource::Slot(c0),
            poll_mode: UncountedPollMode::Unrolled4,
            loop_header_pc: 1,
        });
    }

    NmjitLoopClassification::Ineligible
}
