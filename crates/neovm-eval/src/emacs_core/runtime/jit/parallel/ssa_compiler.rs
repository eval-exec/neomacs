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
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};

use super::ParallelCompileError;
use super::loop_compiler::{
    CompiledLoopCode, FinalizedLoopEntry, LoopExecutableMemory, emit_deopt_return, emit_tag_fixnum,
};
use super::runtime_v2::{
    CALL_KIND_APPLY, CALL_KIND_DIRECT_BUILTIN, CALL_KIND_NORMAL, CALL_KIND_UNBIND,
    CALL_KIND_VARBIND, CALL_KIND_VARSET, DeoptDesc, DeoptFrameDesc, DeoptFuncSource, DeoptReason,
    DeoptValueLoc, DirectCallSpec, IC_FLAG_DIRECT_BUILTIN, IC_FLAG_DYNAMIC_CALLEE,
    IC_FLAG_KNOWN_SUBR, IC_KIND_LEAF, MAX_DEOPT_SPILL_WORDS, MAX_DIRECT_CALL_SLOTS,
    MAX_NMJIT_CALL_ARGS, NMJIT_CBSYM_A_BOBP, NMJIT_CBSYM_A_BOLP, NMJIT_CBSYM_A_CHAR_AFTER_0,
    NMJIT_CBSYM_A_CHAR_BEFORE_0, NMJIT_CBSYM_A_CURRENT_BUFFER, NMJIT_CBSYM_A_EOBP,
    NMJIT_CBSYM_A_EOLP, NMJIT_CBSYM_A_FOLLOWING_CHAR, NMJIT_CBSYM_A_MATCH_BEGINNING,
    NMJIT_CBSYM_A_MATCH_END, NMJIT_CBSYM_A_POINT, NMJIT_CBSYM_A_POINT_MAX, NMJIT_CBSYM_A_POINT_MIN,
    NMJIT_CBSYM_A_PRECEDING_CHAR, NmjitCallSiteSlot, NmjitCallStatus, NmjitDeoptOut,
    NmjitDirectCallEntry, NmjitLoopExit, OwnerRuntimeV2, PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P,
    PURE_SUBR_BIT_CL_TYPE_OF, PURE_SUBR_BIT_FBOUNDP, PURE_SUBR_BIT_GETHASH,
    PURE_SUBR_BIT_PLIST_GET, PURE_SUBR_BIT_RECORDP, PURE_SUBR_BIT_SQRT,
    PURE_SUBR_BIT_SYMBOL_WITH_POS_P, PURE_SUBR_BIT_TYPE_OF, PURE_SUBR_BIT_VECTORP, SafepointEntry,
    WorldBases, itu_invalidation_seq, nmjit_alloc_cons, nmjit_alloc_float, nmjit_aref_slow,
    nmjit_arith_generic, nmjit_aset_vector, nmjit_assq, nmjit_cbsym_a0, nmjit_cbsym_a1,
    nmjit_cl_type_of, nmjit_concat, nmjit_cons_rest_args, nmjit_elt, nmjit_equal, nmjit_fboundp,
    nmjit_get, nmjit_gethash, nmjit_length, nmjit_member, nmjit_memq, nmjit_nconc, nmjit_nreverse,
    nmjit_nth, nmjit_nthcdr, nmjit_plist_get, nmjit_pop_handler, nmjit_push_catch,
    nmjit_push_condition_case, nmjit_put, nmjit_save_current_buffer, nmjit_save_excursion,
    nmjit_save_restriction, nmjit_setcar, nmjit_setcdr, nmjit_string_equal, nmjit_string_lessp,
    nmjit_substring, nmjit_switch_lookup, nmjit_symbol_function, nmjit_symbol_value, nmjit_type_of,
    nmjit_unbind, nmjit_unwind_protect_pop, nmjit_varbind, nmjit_varref, nmjit_varset,
};
use super::trampoline::{append_perf_map_entry, call_transition_trampolines, poll_trampoline};
use crate::emacs_core::bytecode::function_slots::FunctionParamsExt as _;
use crate::emacs_core::bytecode::{
    ArithGenericKind, ByteCodeFunction, ByteCodeFunctionExt as _, FunctionParams, Op,
};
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
pub(super) const MAX_NMJIT_LIST_ARGS: u16 = 64;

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
    /// Use fast straight-line Cranelift settings (`opt_level="none"`,
    /// `regalloc_algorithm="fast"`) instead of full `speed` + `ion` regalloc.
    pub(crate) fast_compile: bool,
    /// Diagnostic metadata for `NEOVM_JIT_PERF_MAP=1` (zero cost when unset).
    pub(crate) perf_source_id: u64,
    pub(crate) perf_ops_len: usize,
}

impl SsaCompileOptions {
    pub(crate) const fn for_source_constants(source_constants_len: usize) -> Self {
        Self {
            source_constants_len,
            emit_polls: true,
            compile_itu_seq: None,
            inlines_sqrt: false,
            cons_read_order: super::loop_compiler::ConsReadOrder::MainPlain,
            fast_compile: false,
            perf_source_id: 0,
            perf_ops_len: 0,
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

fn build_nmjit_isa(fast: bool) -> Result<cranelift_codegen::isa::OwnedTargetIsa, String> {
    let mut flag_builder = settings::builder();
    flag_builder
        .set("opt_level", if fast { "none" } else { "speed" })
        .map_err(|e| e.to_string())?;
    if fast {
        flag_builder
            .set("regalloc_algorithm", "single_pass")
            .map_err(|e| e.to_string())?;
    }
    flag_builder
        .set("preserve_frame_pointers", "true")
        .map_err(|e| e.to_string())?;
    flag_builder
        .set(
            "enable_verifier",
            if cfg!(debug_assertions) {
                "true"
            } else {
                "false"
            },
        )
        .map_err(|e| e.to_string())?;
    let isa_builder = cranelift_native::builder().map_err(|e| e.to_string())?;
    isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| e.to_string())
}

fn nmjit_cached_isa_speed() -> Result<cranelift_codegen::isa::OwnedTargetIsa, ParallelCompileError>
{
    static ISA: std::sync::OnceLock<Result<cranelift_codegen::isa::OwnedTargetIsa, String>> =
        std::sync::OnceLock::new();
    match ISA.get_or_init(|| build_nmjit_isa(false)) {
        Ok(isa) => Ok(std::sync::Arc::clone(isa)),
        Err(e) => Err(ParallelCompileError::Module(e.clone())),
    }
}

fn nmjit_cached_isa_fast() -> Result<cranelift_codegen::isa::OwnedTargetIsa, ParallelCompileError> {
    static ISA: std::sync::OnceLock<Result<cranelift_codegen::isa::OwnedTargetIsa, String>> =
        std::sync::OnceLock::new();
    match ISA.get_or_init(|| build_nmjit_isa(true)) {
        Ok(isa) => Ok(std::sync::Arc::clone(isa)),
        Err(e) => Err(ParallelCompileError::Module(e.clone())),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlinedPureSubr {
    Recordp,
    TypeOf,
    ClTypeOf,
    SymbolWithPosP,
    Fboundp,
    PlistGet,
    Vectorp,
    ByteCodeFunctionP,
    Gethash,
}

impl InlinedPureSubr {
    #[inline]
    fn bit(self) -> u16 {
        match self {
            Self::Recordp => PURE_SUBR_BIT_RECORDP,
            Self::TypeOf => PURE_SUBR_BIT_TYPE_OF,
            Self::ClTypeOf => PURE_SUBR_BIT_CL_TYPE_OF,
            Self::SymbolWithPosP => PURE_SUBR_BIT_SYMBOL_WITH_POS_P,
            Self::Fboundp => PURE_SUBR_BIT_FBOUNDP,
            Self::PlistGet => PURE_SUBR_BIT_PLIST_GET,
            Self::Vectorp => PURE_SUBR_BIT_VECTORP,
            Self::ByteCodeFunctionP => PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P,
            Self::Gethash => PURE_SUBR_BIT_GETHASH,
        }
    }
}

/// Recognize an `Op::Call(1|2|3)` targeting a static (non-`EnvConst`) bare
/// canonical symbol naming one of the zero-safepoint pure primitive subrs
/// (`recordp`, `type-of`, `cl-type-of`, `symbol-with-pos-p`, `fboundp`,
/// `plist-get`, `vectorp`, `byte-code-function-p`, `gethash`).
fn detect_inlined_pure_subr(func: &ir::Func, inst: &ir::InstData) -> Option<InlinedPureSubr> {
    let nargs = match inst.op {
        ir::Opcode::Opaque(Op::Call(n)) | ir::Opcode::OpaqueBool(Op::Call(n)) => n,
        _ => return None,
    };
    if inst.args.len() != (nargs as usize) + 1 {
        return None;
    }
    let callee_val = func.resolve(inst.args[0])?;
    let ir::ValueDef::Inst(def_id) = func.values[callee_val.index()].def else {
        return None;
    };
    let ir::Opcode::Const(cidx) = func.insts[def_id.index()].op else {
        return None;
    };
    let idx = cidx as usize;
    if idx < func.dynamic_prefix {
        return None;
    }
    let bits = func.consts.get(idx)?.0;
    // SAFETY: inspecting bare canonical symbol tag bits only (never dereferencing heap).
    let val = unsafe { Value::from_bits(bits as usize) };
    let sym_id = val.as_bare_symbol_id()?;
    if !neovm_value::intern::is_canonical_id(sym_id) {
        return None;
    }
    let name = neovm_value::intern::resolve_sym(sym_id);
    match (nargs, name) {
        (1, "recordp") => Some(InlinedPureSubr::Recordp),
        (1, "type-of") => Some(InlinedPureSubr::TypeOf),
        (1, "cl-type-of") => Some(InlinedPureSubr::ClTypeOf),
        (1, "symbol-with-pos-p") => Some(InlinedPureSubr::SymbolWithPosP),
        (1, "fboundp") => Some(InlinedPureSubr::Fboundp),
        (2, "plist-get") => Some(InlinedPureSubr::PlistGet),
        (1, "vectorp") => Some(InlinedPureSubr::Vectorp),
        (1, "byte-code-function-p") => Some(InlinedPureSubr::ByteCodeFunctionP),
        (2 | 3, "gethash") => Some(InlinedPureSubr::Gethash),
        _ => None,
    }
}

/// Allocate pinned per-call-site [`NmjitCallSiteSlot`]s for:
/// - static bare-canonical-symbol `Op::Call(n)` sites (`flags = 0`, or
///   `IC_FLAG_KNOWN_SUBR` when the symbol is a canonical built-in Subr so
///   native code skips emitting the inline `IC_KIND_LEAF` diamond),
/// - dynamic or constant-`ByteCodeFunction` / `Subr` `Op::Call(n)` sites
///   (`flags = IC_FLAG_DYNAMIC_CALLEE`, monomorphic callee-bits check),
/// - `Op::CallBuiltinSym(sym, n)` and static `Op::CallBuiltin(idx, n)` sites
///   (`flags = IC_FLAG_DIRECT_BUILTIN`, screened builtin cache).
///
/// Returns the boxed slice (kept alive inside `CompiledLoopCode`) and a
/// `pc -> (raw slot address, flags)` map.
fn collect_ic_call_sites(
    func: &ir::Func,
    known_subr_call_pcs: &HashSet<u32>,
) -> (Box<[NmjitCallSiteSlot]>, HashMap<u32, (usize, u8)>) {
    let mut slots: Vec<NmjitCallSiteSlot> = Vec::new();
    let mut pc_to_idx: HashMap<u32, (usize, u8)> = HashMap::new();
    for inst in &func.insts {
        if pc_to_idx.contains_key(&inst.pc) {
            continue;
        }
        match inst.op {
            ir::Opcode::Opaque(Op::Call(n)) | ir::Opcode::OpaqueBool(Op::Call(n)) => {
                if (n as usize) > MAX_NMJIT_CALL_ARGS
                    || inst.args.len() != (n as usize) + 1
                    || detect_inlined_pure_subr(func, inst).is_some()
                {
                    continue;
                }
                let static_sym = func.resolve(inst.args[0]).and_then(|callee_val| {
                    let ir::ValueDef::Inst(def_id) = func.values[callee_val.index()].def else {
                        return None;
                    };
                    let ir::Opcode::Const(cidx) = func.insts[def_id.index()].op else {
                        return None;
                    };
                    let idx = cidx as usize;
                    if idx < func.dynamic_prefix {
                        return None;
                    }
                    let bits = func.consts.get(idx)?.0;
                    // SAFETY: inspecting bare canonical symbol tag bits only (never dereferencing heap).
                    let val = unsafe { Value::from_bits(bits as usize) };
                    let sym_id = val.as_bare_symbol_id()?;
                    neovm_value::intern::is_canonical_id(sym_id).then_some(sym_id)
                });
                let (sym_id, flags) = match static_sym {
                    Some(sym_id) => {
                        let f = if known_subr_call_pcs.contains(&inst.pc) {
                            IC_FLAG_KNOWN_SUBR
                        } else {
                            0u8
                        };
                        (sym_id, f)
                    }
                    None => (
                        unsafe { neovm_value::intern::SymId::from_raw(u32::MAX) },
                        IC_FLAG_DYNAMIC_CALLEE,
                    ),
                };
                let slot_idx = slots.len();
                slots.push(NmjitCallSiteSlot::new(sym_id, n as u8, flags));
                pc_to_idx.insert(inst.pc, (slot_idx, flags));
            }
            ir::Opcode::Opaque(Op::CallBuiltinSym(sym, n))
            | ir::Opcode::OpaqueBool(Op::CallBuiltinSym(sym, n)) => {
                if (n as usize) > MAX_NMJIT_CALL_ARGS
                    || inst.args.len() != (n as usize)
                    || !neovm_value::intern::is_canonical_id(sym)
                    || detect_inlined_cbsym(sym, n).is_some()
                {
                    continue;
                }
                let slot_idx = slots.len();
                slots.push(NmjitCallSiteSlot::new(sym, n, IC_FLAG_DIRECT_BUILTIN));
                pc_to_idx.insert(inst.pc, (slot_idx, IC_FLAG_DIRECT_BUILTIN));
            }
            ir::Opcode::Opaque(Op::CallBuiltin(cidx, n))
            | ir::Opcode::OpaqueBool(Op::CallBuiltin(cidx, n)) => {
                let idx = cidx as usize;
                if (n as usize) > MAX_NMJIT_CALL_ARGS
                    || inst.args.len() != (n as usize)
                    || idx < func.dynamic_prefix
                {
                    continue;
                }
                let Some(bits) = func.consts.get(idx).map(|b| b.0) else {
                    continue;
                };
                // SAFETY: inspecting bare canonical symbol tag bits only (never dereferencing heap).
                let val = unsafe { Value::from_bits(bits as usize) };
                let Some(sym_id) = val.as_bare_symbol_id() else {
                    continue;
                };
                if !neovm_value::intern::is_canonical_id(sym_id) {
                    continue;
                }
                let slot_idx = slots.len();
                slots.push(NmjitCallSiteSlot::new(sym_id, n, IC_FLAG_DIRECT_BUILTIN));
                pc_to_idx.insert(inst.pc, (slot_idx, IC_FLAG_DIRECT_BUILTIN));
            }
            _ => continue,
        }
    }
    let boxed = slots.into_boxed_slice();
    let base_ptr = boxed.as_ptr() as usize;
    let by_pc = pc_to_idx
        .into_iter()
        .map(|(pc, (idx, flags))| {
            (
                pc,
                (
                    base_ptr + idx * std::mem::size_of::<NmjitCallSiteSlot>(),
                    flags,
                ),
            )
        })
        .collect();
    (boxed, by_pc)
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
            || detect_inlined_pure_subr(func, inst).is_some()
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
/// Pointer-free POD plan for inlining an immediate-key `Op::Switch` table
/// directly in Cranelift (captured on Main while the jump-table constant is
/// live; zero GC pointers baked into generated code).
#[derive(Clone, Debug)]
struct InlineSwitchData {
    const_idx: u32,
    epoch: u64,
    /// `(immediate_key_bits, raw_target_byte_addr)` pairs.
    entries: Vec<(u64, i64)>,
}

/// Capture `Op::Call(n)` PCs whose static constant callee symbol is a canonical
/// built-in Subr on the current Main thread (`lookup_global_subr_entry`).
fn collect_known_subr_call_pcs(func: &ir::Func, constants: &[Value]) -> HashSet<u32> {
    let mut pcs = HashSet::new();
    for inst in &func.insts {
        let (ir::Opcode::Opaque(Op::Call(n)) | ir::Opcode::OpaqueBool(Op::Call(n))) = inst.op
        else {
            continue;
        };
        if (n as usize) > MAX_NMJIT_CALL_ARGS || inst.args.len() != (n as usize) + 1 {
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
        let idx = cidx as usize;
        if idx < func.dynamic_prefix {
            continue;
        }
        let Some(val) = constants.get(idx).copied() else {
            continue;
        };
        let Some(sym_id) = val.as_bare_symbol_id() else {
            continue;
        };
        if neovm_value::intern::is_canonical_id(sym_id)
            && crate::emacs_core::eval::lookup_global_subr_entry(sym_id).is_some()
        {
            pcs.insert(inst.pc);
        }
    }
    pcs
}

/// Capture immediate-key `Term::Switch` plans (`block_idx -> InlineSwitchData`)
/// on Main using `neovm_value::value::switch_plan::switch_inline_plan`.
fn collect_inline_switches(
    func: &ir::Func,
    constants: &[Value],
) -> HashMap<usize, InlineSwitchData> {
    use neovm_value::value::switch_plan::InlineKeyNode;
    const MAX_INLINE_SWITCH_NODES: usize = 64;
    let mut out = HashMap::new();
    for (bidx, bdata) in func.blocks.iter().enumerate() {
        let ir::Term::Switch { table, cases, .. } = &bdata.term else {
            continue;
        };
        let Some(table_v) = func.resolve(*table) else {
            continue;
        };
        let ir::ValueDef::Inst(def_id) = func.values[table_v.index()].def else {
            continue;
        };
        let ir::Opcode::Const(cidx) = func.insts[def_id.index()].op else {
            continue;
        };
        let idx = cidx as usize;
        if idx < func.dynamic_prefix {
            continue;
        }
        let Some(table_val) = constants.get(idx).copied() else {
            continue;
        };
        let Some(ht) = table_val.as_hash_table() else {
            continue;
        };
        let Some(plan) = ht.switch_inline_plan(MAX_INLINE_SWITCH_NODES) else {
            continue;
        };
        let mut entries = Vec::with_capacity(plan.keys().len());
        let mut all_imm = true;
        for key in plan.keys() {
            if key.program().len() != 1 {
                all_imm = false;
                break;
            }
            let InlineKeyNode::Imm(bits) = key.program()[0] else {
                all_imm = false;
                break;
            };
            let target_addr = key.target();
            if !cases.iter().any(|c| c.key == target_addr) {
                all_imm = false;
                break;
            }
            entries.push((bits as u64, target_addr));
        }
        if all_imm && !entries.is_empty() {
            out.insert(
                bidx,
                InlineSwitchData {
                    const_idx: cidx,
                    epoch: plan.epoch(),
                    entries,
                },
            );
        }
    }
    out
}

pub(crate) struct SsaBuildSnapshot {
    func: ir::Func,
    feedback: Vec<crate::emacs_core::jit::NumericFeedback>,
    sqrt_sites: HashSet<u32>,
    known_subr_call_pcs: HashSet<u32>,
    inline_switches: HashMap<usize, InlineSwitchData>,
    inline_varref_syms: HashMap<u16, neovm_value::intern::SymId>,
    direct_call_specs: Vec<DirectCallSpec>,
    direct_call_by_pc: HashMap<u32, usize>,
    source_constants_len: usize,
    source_id: u64,
    ops_len: usize,
    has_float_const: bool,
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
        if !params_on_stack {
            return Err(ParallelCompileError::Define(
                "unsupported dynamic parameter shape".into(),
            ));
        }
        let params = ir::ParamShape {
            required: shape.required(),
            optional: shape.nonrest().saturating_sub(shape.required()),
            has_rest: shape.rest().is_present(),
        };
        let constants = bc.constants().as_slice();
        let dynamic_prefix = bc.jit_runtime().patched_prefix();
        let cfg = analyze_cfg(
            ops,
            constants,
            bc.executable_gnu_byte_offset_map(),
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
        let func = build::build_allowing_osr_binds(build::BuildInput {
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
        let known_subr_call_pcs = collect_known_subr_call_pcs(&func, constants);
        let inline_switches = collect_inline_switches(&func, constants);
        let mut inline_varref_syms = HashMap::new();
        for inst in &func.insts {
            if let ir::Opcode::Opaque(Op::VarRef(idx)) | ir::Opcode::OpaqueBool(Op::VarRef(idx)) =
                &inst.op
                && usize::from(*idx) >= dynamic_prefix
                && let Some(sym_id) = constants
                    .get(usize::from(*idx))
                    .and_then(|c| c.as_bare_symbol_id())
                    .filter(|&id| neovm_value::intern::is_canonical_id(id))
            {
                inline_varref_syms.insert(*idx, sym_id);
            }
        }
        let has_poll = func
            .insts
            .iter()
            .any(|inst| matches!(inst.op, ir::Opcode::Poll));
        let has_float_const = constants.iter().any(|c| c.is_float());
        let has_binds_or_handlers = func.insts.iter().any(|inst| {
            matches!(
                inst.op,
                ir::Opcode::Opaque(
                    Op::VarBind(_)
                        | Op::Unbind(_)
                        | Op::SaveCurrentBuffer
                        | Op::SaveExcursion
                        | Op::SaveRestriction
                        | Op::UnwindProtectPop
                        | Op::PushCatch(_)
                        | Op::PushConditionCase(_)
                        | Op::PushConditionCaseRaw(_)
                        | Op::PopHandler
                        | Op::Throw
                )
            )
        });
        // Populate per-entry `DirectCall` tables ONLY for compact, bind/handler-free
        // numeric/kernel loops (e.g. `elb-advance` / nbody). General Elisp loops
        // (`> 80` insts or with `let`/handlers) use Main's zero-entry-cost
        // `NmjitCallSiteSlot` IC on `run_nmjit_fast_on_main`, avoiding
        // `execute_nmjit_main_dispatch_with_era` per-call setup completely.
        let (direct_call_specs, direct_call_by_pc) = if has_poll
            && !has_binds_or_handlers
            && (func.insts.len() <= 80 || has_float_const || !sqrt_sites.is_empty())
        {
            collect_direct_call_sites(&func, constants, &sqrt_sites)
        } else {
            (Vec::new(), HashMap::new())
        };
        Ok(Self {
            func,
            feedback: feedback.to_vec(),
            sqrt_sites,
            known_subr_call_pcs,
            inline_switches,
            inline_varref_syms,
            direct_call_specs,
            direct_call_by_pc,
            source_constants_len: constants.len(),
            source_id: bc.runtime().as_ref().map_or(0, |rt| rt.compiled_id_word()),
            ops_len: ops.len(),
            has_float_const,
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
        let has_poll = self
            .func
            .insts
            .iter()
            .any(|inst| matches!(inst.op, ir::Opcode::Poll));
        let general_call_count = self
            .func
            .insts
            .iter()
            .filter(|inst| match &inst.op {
                ir::Opcode::Call { .. } => true,
                ir::Opcode::Opaque(op) | ir::Opcode::OpaqueBool(op) => match op {
                    Op::Call(_) => detect_inlined_pure_subr(&self.func, inst).is_none(),
                    Op::CallBuiltinSym(sym, n) => detect_inlined_cbsym(*sym, *n).is_none(),
                    Op::CallBuiltin(_, _) | Op::Apply(_) | Op::Fset => true,
                    _ => false,
                },
                _ => false,
            })
            .count();
        let has_binds_or_handlers = self.func.insts.iter().any(|inst| {
            matches!(
                inst.op,
                ir::Opcode::Opaque(
                    Op::VarBind(_)
                        | Op::Unbind(_)
                        | Op::SaveCurrentBuffer
                        | Op::SaveExcursion
                        | Op::SaveRestriction
                        | Op::PushCatch(_)
                        | Op::PushConditionCase(_)
                        | Op::PushConditionCaseRaw(_)
                        | Op::PopHandler
                        | Op::UnwindProtectPop
                        | Op::Throw
                )
            )
        });
        let has_general_call = general_call_count > 0;
        let has_float_feedback = self.has_float_const
            || !self.sqrt_sites.is_empty()
            || self
                .feedback
                .iter()
                .any(|fb| *fb == crate::emacs_core::jit::NumericFeedback::Float);
        // Run full SSA optimization passes + Cranelift `opt_level="speed"` (`ion`)
        // ONLY on compact bind/handler-free numeric/float loops (`<= 120` insts)
        // and tiny call/bind/handler-free float or pure leaves (`<= 60` insts).
        // Larger, call-bearing, or bind/handler-bearing functions use
        // `fast_compile` (Zero-SSABuilder home-slot lowering + `single_pass`)
        // so `EgraphPass`/`regalloc2::ion` never stall `nmjit-bg` and missing
        // feedback never turns marker/float ops into hard fixnum deopt traps.
        let run_full_ssa_passes = self.func.insts.len() <= 120
            && !has_binds_or_handlers
            && (has_float_feedback || (has_poll && !has_general_call));
        let fast_cranelift = !run_full_ssa_passes
            && !(self.func.insts.len() <= 60 && !has_general_call && !has_binds_or_handlers);
        let used_sqrt = if run_full_ssa_passes {
            let _ = passes::reps_lift::run(&mut self.func, &self.feedback);
            if self.func.osr.is_some() {
                let _ = passes::osr_entry::run(&mut self.func);
            }
            let float_stats =
                passes::float_lift::run(&mut self.func, &self.feedback, &self.sqrt_sites);
            let used = float_stats.as_ref().is_ok_and(|s| s.lifted_sqrt > 0);
            let _ = passes::fold::run(&mut self.func);
            let _ = passes::bools::run(&mut self.func);
            let _ = passes::gvn::run(&mut self.func);
            let _ = passes::range::run(&mut self.func);
            let _ = passes::licm::run(&mut self.func);
            let _ = passes::reps::run(&mut self.func);
            let _ = passes::float_lift::unbox_floats(&mut self.func);
            used
        } else {
            if self.func.osr.is_some() {
                let _ = passes::osr_entry::run(&mut self.func);
            }
            false
        };

        let mut opts = SsaCompileOptions::for_source_constants(self.source_constants_len)
            .with_inlines_sqrt(used_sqrt)
            .with_cons_read_order(cons_read_order);
        opts.compile_itu_seq = Some(self.compile_itu_seq);
        opts.fast_compile = fast_cranelift;
        opts.perf_source_id = self.source_id;
        opts.perf_ops_len = self.ops_len;
        compile_opt_ssa_with_direct_calls(
            &self.func,
            opts,
            self.direct_call_specs,
            &self.direct_call_by_pc,
            &self.known_subr_call_pcs,
            &self.inline_switches,
            &self.inline_varref_syms,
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
    let empty_subr_pcs = HashSet::new();
    let empty_switches = HashMap::new();
    let empty_varrefs = HashMap::new();
    compile_opt_ssa_with_direct_calls(
        func,
        options,
        Vec::new(),
        &HashMap::new(),
        &empty_subr_pcs,
        &empty_switches,
        &empty_varrefs,
    )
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
    known_subr_call_pcs: &HashSet<u32>,
    inline_switches: &HashMap<usize, InlineSwitchData>,
    inline_varref_syms: &HashMap<u16, neovm_value::intern::SymId>,
) -> Result<CompiledLoopCode, ParallelCompileError> {
    #[cfg(debug_assertions)]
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
    let validation = validate_ssa_func(func, options.source_constants_len, entry_kind)?;
    let min_constants_len = validation.min_constants_len;
    let mut needs_world_heap = validation.needs_world_heap || func.arity.has_rest;
    let needs_pure_helpers = validation.needs_pure_helpers;
    let needs_ctx_helpers = validation.needs_ctx_helpers;
    let needs_aref_slow = validation.needs_aref_slow;
    let needs_arith_generic = validation.needs_arith_generic;
    let has_polls = validation.has_polls;
    let has_calls = validation.has_calls;
    let has_unbind = validation.has_unbind;
    let has_call_general = has_calls || has_unbind;
    let has_binds = validation.has_binds;
    let has_handlers = validation.has_handlers;
    let all_calls_have_frames = func.insts.iter().all(|inst| match &inst.op {
        ir::Opcode::Opaque(op) | ir::Opcode::OpaqueBool(op) => match op {
            Op::Call(_) if detect_inlined_pure_subr(func, inst).is_some() => true,
            Op::CallBuiltinSym(sym, n) if detect_inlined_cbsym(*sym, *n).is_some() => true,
            Op::Call(_)
            | Op::CallBuiltin(_, _)
            | Op::CallBuiltinSym(_, _)
            | Op::Apply(_)
            | Op::Fset => inst.frame.is_some(),
            _ => true,
        },
        _ => true,
    });
    let is_speculative_direct_call_leaf = !has_polls
        && !has_binds
        && !has_handlers
        && !has_unbind
        && has_calls
        && all_calls_have_frames
        && matches!(entry_kind, CompiledEntryKind::FunctionEntry);
    let inlined_pure_subrs = validation.inlined_pure_subrs
        | if options.inlines_sqrt {
            PURE_SUBR_BIT_SQRT
        } else {
            0
        };
    // If any pure subr was inlined, dynamic binds/handlers exist, or this is a
    // Main-only OSR entry, require Main's `world_heap != null`.
    needs_world_heap |= inlined_pure_subrs != 0
        || needs_ctx_helpers
        || has_binds
        || has_handlers
        || matches!(entry_kind, CompiledEntryKind::OsrEntry { .. });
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
    let call_tramps = if has_call_general {
        Some(call_transition_trampolines()?)
    } else {
        None
    };
    let (call_site_slots, ic_slot_by_pc) = if has_calls {
        collect_ic_call_sites(func, known_subr_call_pcs)
    } else {
        (Box::new([]) as Box<[NmjitCallSiteSlot]>, HashMap::new())
    };

    let isa = if options.fast_compile {
        nmjit_cached_isa_fast()?
    } else {
        nmjit_cached_isa_speed()?
    };
    let c_conv = isa.default_call_conv();

    let mut jit_builder = JITBuilder::with_isa(isa, default_libcall_names());
    jit_builder.symbol("nmjit_poll_trampoline", tramp.addr() as *const u8);
    if needs_world_heap {
        jit_builder.symbol("nmjit_alloc_float", nmjit_alloc_float as *const u8);
        jit_builder.symbol("nmjit_aset_vector", nmjit_aset_vector as *const u8);
        jit_builder.symbol("nmjit_alloc_cons", nmjit_alloc_cons as *const u8);
        jit_builder.symbol("nmjit_setcar", nmjit_setcar as *const u8);
        jit_builder.symbol("nmjit_setcdr", nmjit_setcdr as *const u8);
        jit_builder.symbol("nmjit_nconc", nmjit_nconc as *const u8);
        jit_builder.symbol("nmjit_concat", nmjit_concat as *const u8);
        jit_builder.symbol("nmjit_cons_rest_args", nmjit_cons_rest_args as *const u8);
        jit_builder.symbol("nmjit_substring", nmjit_substring as *const u8);
    }
    if needs_pure_helpers {
        jit_builder.symbol("nmjit_length", nmjit_length as *const u8);
        jit_builder.symbol("nmjit_nth", nmjit_nth as *const u8);
        jit_builder.symbol("nmjit_nthcdr", nmjit_nthcdr as *const u8);
        jit_builder.symbol("nmjit_memq", nmjit_memq as *const u8);
        jit_builder.symbol("nmjit_assq", nmjit_assq as *const u8);
        jit_builder.symbol("nmjit_equal", nmjit_equal as *const u8);
        jit_builder.symbol("nmjit_string_equal", nmjit_string_equal as *const u8);
        jit_builder.symbol("nmjit_string_lessp", nmjit_string_lessp as *const u8);
        jit_builder.symbol("nmjit_switch_lookup", nmjit_switch_lookup as *const u8);
        jit_builder.symbol("nmjit_type_of", nmjit_type_of as *const u8);
        jit_builder.symbol("nmjit_cl_type_of", nmjit_cl_type_of as *const u8);
        jit_builder.symbol("nmjit_gethash", nmjit_gethash as *const u8);
    }
    if needs_aref_slow {
        jit_builder.symbol("nmjit_aref_slow", nmjit_aref_slow as *const u8);
    }
    if needs_arith_generic {
        jit_builder.symbol("nmjit_arith_generic", nmjit_arith_generic as *const u8);
    }
    if needs_ctx_helpers {
        jit_builder.symbol("nmjit_varref", nmjit_varref as *const u8);
        jit_builder.symbol("nmjit_varset", nmjit_varset as *const u8);
        jit_builder.symbol("nmjit_get", nmjit_get as *const u8);
        jit_builder.symbol("nmjit_symbol_function", nmjit_symbol_function as *const u8);
        jit_builder.symbol("nmjit_symbol_value", nmjit_symbol_value as *const u8);
        jit_builder.symbol("nmjit_fboundp", nmjit_fboundp as *const u8);
        jit_builder.symbol("nmjit_plist_get", nmjit_plist_get as *const u8);
        jit_builder.symbol("nmjit_varbind", nmjit_varbind as *const u8);
        jit_builder.symbol("nmjit_unbind", nmjit_unbind as *const u8);
        jit_builder.symbol(
            "nmjit_save_current_buffer",
            nmjit_save_current_buffer as *const u8,
        );
        jit_builder.symbol("nmjit_save_excursion", nmjit_save_excursion as *const u8);
        jit_builder.symbol(
            "nmjit_save_restriction",
            nmjit_save_restriction as *const u8,
        );
        jit_builder.symbol(
            "nmjit_unwind_protect_pop",
            nmjit_unwind_protect_pop as *const u8,
        );
        jit_builder.symbol("nmjit_push_catch", nmjit_push_catch as *const u8);
        jit_builder.symbol(
            "nmjit_push_condition_case",
            nmjit_push_condition_case as *const u8,
        );
        jit_builder.symbol("nmjit_pop_handler", nmjit_pop_handler as *const u8);
        jit_builder.symbol("nmjit_elt", nmjit_elt as *const u8);
        jit_builder.symbol("nmjit_nreverse", nmjit_nreverse as *const u8);
        jit_builder.symbol("nmjit_member", nmjit_member as *const u8);
        jit_builder.symbol("nmjit_put", nmjit_put as *const u8);
        jit_builder.symbol("nmjit_cbsym_a0", nmjit_cbsym_a0 as *const u8);
        jit_builder.symbol("nmjit_cbsym_a1", nmjit_cbsym_a1 as *const u8);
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

    let mut helper_ids = NmjitHelperIds::default();
    let mut sig_rt_i64_to_i32 = Signature::new(c_conv);
    sig_rt_i64_to_i32.params.push(AbiParam::new(types::I64));
    sig_rt_i64_to_i32.params.push(AbiParam::new(types::I64));
    sig_rt_i64_to_i32.returns.push(AbiParam::new(types::I32));

    let mut sig_rt_2i64_to_i32 = Signature::new(c_conv);
    sig_rt_2i64_to_i32.params.push(AbiParam::new(types::I64));
    sig_rt_2i64_to_i32.params.push(AbiParam::new(types::I64));
    sig_rt_2i64_to_i32.params.push(AbiParam::new(types::I64));
    sig_rt_2i64_to_i32.returns.push(AbiParam::new(types::I32));

    if needs_world_heap {
        let mut af_sig = Signature::new(c_conv);
        af_sig.params.push(AbiParam::new(types::I64));
        af_sig.params.push(AbiParam::new(types::F64));
        af_sig.returns.push(AbiParam::new(types::I64));
        helper_ids.alloc_float = Some(
            module
                .declare_function("nmjit_alloc_float", Linkage::Import, &af_sig)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );

        let mut av_sig = Signature::new(c_conv);
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.params.push(AbiParam::new(types::I64));
        av_sig.returns.push(AbiParam::new(types::I32));
        helper_ids.aset_vector = Some(
            module
                .declare_function("nmjit_aset_vector", Linkage::Import, &av_sig)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );

        let mut ac_sig = Signature::new(c_conv);
        ac_sig.params.push(AbiParam::new(types::I64));
        ac_sig.params.push(AbiParam::new(types::I64));
        ac_sig.params.push(AbiParam::new(types::I64));
        ac_sig.returns.push(AbiParam::new(types::I64));
        helper_ids.alloc_cons = Some(
            module
                .declare_function("nmjit_alloc_cons", Linkage::Import, &ac_sig)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.setcar = Some(
            module
                .declare_function("nmjit_setcar", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.setcdr = Some(
            module
                .declare_function("nmjit_setcdr", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.nconc = Some(
            module
                .declare_function("nmjit_nconc", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.concat = Some(
            module
                .declare_function("nmjit_concat", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        let mut sig_cons_rest = Signature::new(c_conv);
        for _ in 0..4 {
            sig_cons_rest.params.push(AbiParam::new(types::I64));
        }
        sig_cons_rest.returns.push(AbiParam::new(types::I64));
        helper_ids.cons_rest_args = Some(
            module
                .declare_function("nmjit_cons_rest_args", Linkage::Import, &sig_cons_rest)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.substring = Some(
            module
                .declare_function("nmjit_substring", Linkage::Import, &av_sig)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
    }
    if needs_pure_helpers {
        helper_ids.length = Some(
            module
                .declare_function("nmjit_length", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.nth = Some(
            module
                .declare_function("nmjit_nth", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.nthcdr = Some(
            module
                .declare_function("nmjit_nthcdr", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.memq = Some(
            module
                .declare_function("nmjit_memq", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.assq = Some(
            module
                .declare_function("nmjit_assq", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.equal = Some(
            module
                .declare_function("nmjit_equal", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.string_equal = Some(
            module
                .declare_function("nmjit_string_equal", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.string_lessp = Some(
            module
                .declare_function("nmjit_string_lessp", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.switch_lookup = Some(
            module
                .declare_function("nmjit_switch_lookup", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.type_of = Some(
            module
                .declare_function("nmjit_type_of", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.cl_type_of = Some(
            module
                .declare_function("nmjit_cl_type_of", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        let mut sig_rt_3i64_to_i32 = Signature::new(c_conv);
        sig_rt_3i64_to_i32.params.push(AbiParam::new(types::I64));
        sig_rt_3i64_to_i32.params.push(AbiParam::new(types::I64));
        sig_rt_3i64_to_i32.params.push(AbiParam::new(types::I64));
        sig_rt_3i64_to_i32.params.push(AbiParam::new(types::I64));
        sig_rt_3i64_to_i32.returns.push(AbiParam::new(types::I32));
        helper_ids.gethash = Some(
            module
                .declare_function("nmjit_gethash", Linkage::Import, &sig_rt_3i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
    }
    if needs_ctx_helpers {
        helper_ids.varref = Some(
            module
                .declare_function("nmjit_varref", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.varset = Some(
            module
                .declare_function("nmjit_varset", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.get = Some(
            module
                .declare_function("nmjit_get", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.symbol_function = Some(
            module
                .declare_function("nmjit_symbol_function", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.symbol_value = Some(
            module
                .declare_function("nmjit_symbol_value", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.fboundp = Some(
            module
                .declare_function("nmjit_fboundp", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.plist_get = Some(
            module
                .declare_function("nmjit_plist_get", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        let mut sig_rt_to_i32 = Signature::new(c_conv);
        sig_rt_to_i32.params.push(AbiParam::new(types::I64));
        sig_rt_to_i32.returns.push(AbiParam::new(types::I32));
        helper_ids.varbind = Some(
            module
                .declare_function("nmjit_varbind", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.unbind = Some(
            module
                .declare_function("nmjit_unbind", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.save_current_buffer = Some(
            module
                .declare_function("nmjit_save_current_buffer", Linkage::Import, &sig_rt_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.save_excursion = Some(
            module
                .declare_function("nmjit_save_excursion", Linkage::Import, &sig_rt_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.save_restriction = Some(
            module
                .declare_function("nmjit_save_restriction", Linkage::Import, &sig_rt_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        let mut sig_rt_3i64_to_i32 = Signature::new(c_conv);
        for _ in 0..4 {
            sig_rt_3i64_to_i32.params.push(AbiParam::new(types::I64));
        }
        sig_rt_3i64_to_i32.returns.push(AbiParam::new(types::I32));
        helper_ids.unwind_protect_pop = Some(
            module
                .declare_function(
                    "nmjit_unwind_protect_pop",
                    Linkage::Import,
                    &sig_rt_i64_to_i32,
                )
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.push_catch = Some(
            module
                .declare_function("nmjit_push_catch", Linkage::Import, &sig_rt_3i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.push_condition_case = Some(
            module
                .declare_function(
                    "nmjit_push_condition_case",
                    Linkage::Import,
                    &sig_rt_3i64_to_i32,
                )
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.pop_handler = Some(
            module
                .declare_function("nmjit_pop_handler", Linkage::Import, &sig_rt_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.elt = Some(
            module
                .declare_function("nmjit_elt", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.nreverse = Some(
            module
                .declare_function("nmjit_nreverse", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.member = Some(
            module
                .declare_function("nmjit_member", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.put = Some(
            module
                .declare_function("nmjit_put", Linkage::Import, &sig_rt_3i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.cbsym_a0 = Some(
            module
                .declare_function("nmjit_cbsym_a0", Linkage::Import, &sig_rt_i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
        helper_ids.cbsym_a1 = Some(
            module
                .declare_function("nmjit_cbsym_a1", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
    }
    if needs_aref_slow {
        helper_ids.aref_slow = Some(
            module
                .declare_function("nmjit_aref_slow", Linkage::Import, &sig_rt_2i64_to_i32)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
    }
    if needs_arith_generic {
        let mut sig_arith = Signature::new(c_conv);
        for _ in 0..4 {
            sig_arith.params.push(AbiParam::new(types::I64));
        }
        sig_arith.returns.push(AbiParam::new(types::I32));
        helper_ids.arith_generic = Some(
            module
                .declare_function("nmjit_arith_generic", Linkage::Import, &sig_arith)
                .map_err(|e| ParallelCompileError::Module(e.to_string()))?,
        );
    }

    let (call_general_id, resume_callee_deopt_id) = if has_call_general {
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
    let helpers = helper_ids.declare_in_func(module, &mut context.func);
    let call_general_ref =
        call_general_id.map(|id| module.declare_func_in_func(id, &mut context.func));
    let resume_callee_deopt_ref =
        resume_callee_deopt_id.map(|id| module.declare_func_in_func(id, &mut context.func));
    // Expand inline `IC_KIND_LEAF` native `call_indirect` fast paths only for
    // non-subr `Op::Call` sites in functions with `<= 32` eligible sites and
    // `<= 512` insts; known built-in Subr sites (`IC_FLAG_KNOWN_SUBR`),
    // `Op::CallBuiltin*` sites (`IC_FLAG_DIRECT_BUILTIN`), and larger bodies
    // keep the 2-instruction `call_site_slot_ptr` handoff to `on_call` with
    // zero CFG bloat.
    let normal_ic_site_count = ic_slot_by_pc
        .values()
        .filter(|&&(_, flags)| (flags & (IC_FLAG_DIRECT_BUILTIN | IC_FLAG_KNOWN_SUBR)) == 0)
        .count();
    let inline_ic_leaves =
        normal_ic_site_count > 0 && normal_ic_site_count <= 8 && func.insts.len() <= 120;
    let direct_call_sig_ref = if has_calls && (!direct_call_specs.is_empty() || inline_ic_leaves) {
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
            helpers,
            call_general_ref,
            resume_callee_deopt_ref,
            direct_call_sig_ref,
            direct_call_by_pc,
            &ic_slot_by_pc,
            inline_switches,
            inline_varref_syms,
            needs_world_heap,
            has_call_general,
            has_polls || has_call_general,
            is_speculative_direct_call_leaf,
            entry_kind,
            &poll_roots,
            max_poll_roots,
            compile_itu_seq,
            &mut deopt_descs,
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
        let kind = match entry_kind {
            CompiledEntryKind::FunctionEntry => "entry".to_string(),
            CompiledEntryKind::OsrEntry { entry_pc, depth } => {
                format!("osr@{entry_pc}d{depth}")
            }
        };
        let label = format!(
            "nmjit_ssa_{kind}_id{}_ops{}_insts{}_fast{}_ic{}",
            options.perf_source_id,
            options.perf_ops_len,
            func.insts.len(),
            u8::from(options.fast_compile),
            normal_ic_site_count,
        );
        append_perf_map_entry(code_start, code_len, &label);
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

    let (compiled_nargs, compiled_optional, compiled_has_rest, osr_entry) = match entry_kind {
        CompiledEntryKind::FunctionEntry => (
            func.arity.required,
            func.arity.optional,
            func.arity.has_rest,
            None,
        ),
        CompiledEntryKind::OsrEntry { entry_pc, depth } => {
            (usize::from(depth), 0, false, Some((entry_pc, depth)))
        }
    };

    Ok(CompiledLoopCode::from_compiled_parts(
        entry,
        code_start,
        code_end,
        compiled_nargs,
        compiled_optional,
        compiled_has_rest,
        min_constants_len,
        false,
        emitted_cons_reads,
        true,
        inlined_pure_subrs,
        has_polls && options.emit_polls,
        has_calls || has_binds || has_handlers || has_unbind,
        is_speculative_direct_call_leaf,
        osr_entry,
        if has_calls {
            direct_call_specs
        } else {
            Vec::new()
        },
        call_site_slots,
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

#[derive(Clone, Copy, Default)]
struct NmjitHelperIds {
    alloc_float: Option<FuncId>,
    aset_vector: Option<FuncId>,
    alloc_cons: Option<FuncId>,
    setcar: Option<FuncId>,
    setcdr: Option<FuncId>,
    nconc: Option<FuncId>,
    length: Option<FuncId>,
    nth: Option<FuncId>,
    nthcdr: Option<FuncId>,
    memq: Option<FuncId>,
    assq: Option<FuncId>,
    equal: Option<FuncId>,
    string_equal: Option<FuncId>,
    string_lessp: Option<FuncId>,
    switch_lookup: Option<FuncId>,
    varref: Option<FuncId>,
    varset: Option<FuncId>,
    get: Option<FuncId>,
    symbol_function: Option<FuncId>,
    symbol_value: Option<FuncId>,
    type_of: Option<FuncId>,
    cl_type_of: Option<FuncId>,
    gethash: Option<FuncId>,
    fboundp: Option<FuncId>,
    plist_get: Option<FuncId>,
    concat: Option<FuncId>,
    cons_rest_args: Option<FuncId>,
    substring: Option<FuncId>,
    varbind: Option<FuncId>,
    unbind: Option<FuncId>,
    save_current_buffer: Option<FuncId>,
    save_excursion: Option<FuncId>,
    save_restriction: Option<FuncId>,
    unwind_protect_pop: Option<FuncId>,
    push_catch: Option<FuncId>,
    push_condition_case: Option<FuncId>,
    pop_handler: Option<FuncId>,
    elt: Option<FuncId>,
    nreverse: Option<FuncId>,
    member: Option<FuncId>,
    put: Option<FuncId>,
    cbsym_a0: Option<FuncId>,
    cbsym_a1: Option<FuncId>,
    aref_slow: Option<FuncId>,
    arith_generic: Option<FuncId>,
}

impl NmjitHelperIds {
    fn declare_in_func(
        self,
        module: &mut JITModule,
        func: &mut cranelift_codegen::ir::Function,
    ) -> NmjitHelperRefs {
        let mut decl = |id: Option<FuncId>| id.map(|i| module.declare_func_in_func(i, func));
        NmjitHelperRefs {
            alloc_float: decl(self.alloc_float),
            aset_vector: decl(self.aset_vector),
            alloc_cons: decl(self.alloc_cons),
            setcar: decl(self.setcar),
            setcdr: decl(self.setcdr),
            nconc: decl(self.nconc),
            length: decl(self.length),
            nth: decl(self.nth),
            nthcdr: decl(self.nthcdr),
            memq: decl(self.memq),
            assq: decl(self.assq),
            equal: decl(self.equal),
            string_equal: decl(self.string_equal),
            string_lessp: decl(self.string_lessp),
            switch_lookup: decl(self.switch_lookup),
            varref: decl(self.varref),
            varset: decl(self.varset),
            get: decl(self.get),
            symbol_function: decl(self.symbol_function),
            symbol_value: decl(self.symbol_value),
            type_of: decl(self.type_of),
            cl_type_of: decl(self.cl_type_of),
            gethash: decl(self.gethash),
            fboundp: decl(self.fboundp),
            plist_get: decl(self.plist_get),
            concat: decl(self.concat),
            cons_rest_args: decl(self.cons_rest_args),
            substring: decl(self.substring),
            varbind: decl(self.varbind),
            unbind: decl(self.unbind),
            save_current_buffer: decl(self.save_current_buffer),
            save_excursion: decl(self.save_excursion),
            save_restriction: decl(self.save_restriction),
            unwind_protect_pop: decl(self.unwind_protect_pop),
            push_catch: decl(self.push_catch),
            push_condition_case: decl(self.push_condition_case),
            pop_handler: decl(self.pop_handler),
            elt: decl(self.elt),
            nreverse: decl(self.nreverse),
            member: decl(self.member),
            put: decl(self.put),
            cbsym_a0: decl(self.cbsym_a0),
            cbsym_a1: decl(self.cbsym_a1),
            aref_slow: decl(self.aref_slow),
            arith_generic: decl(self.arith_generic),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct NmjitHelperRefs {
    alloc_float: Option<cranelift_codegen::ir::FuncRef>,
    aset_vector: Option<cranelift_codegen::ir::FuncRef>,
    alloc_cons: Option<cranelift_codegen::ir::FuncRef>,
    setcar: Option<cranelift_codegen::ir::FuncRef>,
    setcdr: Option<cranelift_codegen::ir::FuncRef>,
    nconc: Option<cranelift_codegen::ir::FuncRef>,
    length: Option<cranelift_codegen::ir::FuncRef>,
    nth: Option<cranelift_codegen::ir::FuncRef>,
    nthcdr: Option<cranelift_codegen::ir::FuncRef>,
    memq: Option<cranelift_codegen::ir::FuncRef>,
    assq: Option<cranelift_codegen::ir::FuncRef>,
    equal: Option<cranelift_codegen::ir::FuncRef>,
    string_equal: Option<cranelift_codegen::ir::FuncRef>,
    string_lessp: Option<cranelift_codegen::ir::FuncRef>,
    switch_lookup: Option<cranelift_codegen::ir::FuncRef>,
    varref: Option<cranelift_codegen::ir::FuncRef>,
    varset: Option<cranelift_codegen::ir::FuncRef>,
    get: Option<cranelift_codegen::ir::FuncRef>,
    symbol_function: Option<cranelift_codegen::ir::FuncRef>,
    symbol_value: Option<cranelift_codegen::ir::FuncRef>,
    type_of: Option<cranelift_codegen::ir::FuncRef>,
    cl_type_of: Option<cranelift_codegen::ir::FuncRef>,
    gethash: Option<cranelift_codegen::ir::FuncRef>,
    fboundp: Option<cranelift_codegen::ir::FuncRef>,
    plist_get: Option<cranelift_codegen::ir::FuncRef>,
    concat: Option<cranelift_codegen::ir::FuncRef>,
    cons_rest_args: Option<cranelift_codegen::ir::FuncRef>,
    substring: Option<cranelift_codegen::ir::FuncRef>,
    varbind: Option<cranelift_codegen::ir::FuncRef>,
    unbind: Option<cranelift_codegen::ir::FuncRef>,
    save_current_buffer: Option<cranelift_codegen::ir::FuncRef>,
    save_excursion: Option<cranelift_codegen::ir::FuncRef>,
    save_restriction: Option<cranelift_codegen::ir::FuncRef>,
    unwind_protect_pop: Option<cranelift_codegen::ir::FuncRef>,
    push_catch: Option<cranelift_codegen::ir::FuncRef>,
    push_condition_case: Option<cranelift_codegen::ir::FuncRef>,
    pop_handler: Option<cranelift_codegen::ir::FuncRef>,
    elt: Option<cranelift_codegen::ir::FuncRef>,
    nreverse: Option<cranelift_codegen::ir::FuncRef>,
    member: Option<cranelift_codegen::ir::FuncRef>,
    put: Option<cranelift_codegen::ir::FuncRef>,
    cbsym_a0: Option<cranelift_codegen::ir::FuncRef>,
    cbsym_a1: Option<cranelift_codegen::ir::FuncRef>,
    aref_slow: Option<cranelift_codegen::ir::FuncRef>,
    arith_generic: Option<cranelift_codegen::ir::FuncRef>,
}

struct SsaValidationSummary {
    min_constants_len: usize,
    needs_world_heap: bool,
    needs_pure_helpers: bool,
    needs_ctx_helpers: bool,
    needs_aref_slow: bool,
    needs_arith_generic: bool,
    has_polls: bool,
    has_calls: bool,
    has_unbind: bool,
    has_binds: bool,
    has_handlers: bool,
    inlined_pure_subrs: u16,
}

/// Recognize zero-safepoint Tier-A `Op::CallBuiltinSym(sym, nargs)` queries
/// (GNU inline buffer/match opcodes: `point`, `point-min`, `point-max`, `bolp`,
/// `eolp`, `bobp`, `eobp`, `following-char`, `preceding-char`, 0-arg `char-after`
/// / `char-before`, `current-buffer`, 1-arg `match-beginning` / `match-end`).
#[inline]
pub(super) fn detect_inlined_cbsym(
    sym: neovm_value::intern::SymId,
    nargs: u8,
) -> Option<(u64, u8)> {
    if !neovm_value::intern::is_canonical_id(sym) {
        return None;
    }
    match (neovm_value::intern::resolve_sym(sym), nargs) {
        ("point", 0) => Some((NMJIT_CBSYM_A_POINT, 0)),
        ("point-min", 0) => Some((NMJIT_CBSYM_A_POINT_MIN, 0)),
        ("point-max", 0) => Some((NMJIT_CBSYM_A_POINT_MAX, 0)),
        ("bolp", 0) => Some((NMJIT_CBSYM_A_BOLP, 0)),
        ("eolp", 0) => Some((NMJIT_CBSYM_A_EOLP, 0)),
        ("bobp", 0) => Some((NMJIT_CBSYM_A_BOBP, 0)),
        ("eobp", 0) => Some((NMJIT_CBSYM_A_EOBP, 0)),
        ("following-char", 0) => Some((NMJIT_CBSYM_A_FOLLOWING_CHAR, 0)),
        ("preceding-char", 0) => Some((NMJIT_CBSYM_A_PRECEDING_CHAR, 0)),
        ("char-after", 0) => Some((NMJIT_CBSYM_A_CHAR_AFTER_0, 0)),
        ("char-before", 0) => Some((NMJIT_CBSYM_A_CHAR_BEFORE_0, 0)),
        ("current-buffer", 0) => Some((NMJIT_CBSYM_A_CURRENT_BUFFER, 0)),
        ("match-beginning", 1) => Some((NMJIT_CBSYM_A_MATCH_BEGINNING, 1)),
        ("match-end", 1) => Some((NMJIT_CBSYM_A_MATCH_END, 1)),
        _ => None,
    }
}

fn switch_frame_for_block(func: &ir::Func, block: ir::Block) -> Option<ir::FrameId> {
    func.source_states.iter().rev().find_map(|state| {
        let s = state.as_ref()?;
        (s.block == block).then_some(s.frame)
    })
}

fn validate_ssa_func(
    func: &ir::Func,
    source_constants_len: usize,
    entry_kind: CompiledEntryKind,
) -> Result<SsaValidationSummary, ParallelCompileError> {
    for val in &func.values {
        if !matches!(val.def, ir::ValueDef::Alias(_)) {
            clif_type_for_rep(val.rep)?;
        }
    }
    let mut has_binds = false;
    let mut has_handlers = false;
    for frame in &func.frames {
        if frame.handlers != 0 {
            has_handlers = true;
        }
        if frame.binds != 0 {
            has_binds = true;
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
    let mut needs_pure_helpers = false;
    let mut needs_ctx_helpers = false;
    let mut needs_aref_slow = false;
    let mut needs_arith_generic = false;
    let mut has_polls = false;
    let mut has_calls = false;
    let mut has_unbind = false;
    let mut inlined_pure_subrs: u16 = 0;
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
                if switch_frame_for_block(func, ir::Block(b_idx as u32)).is_none() {
                    return Err(ParallelCompileError::Define(
                        "Term::Switch missing source FrameId".into(),
                    ));
                }
                needs_pure_helpers = true;
            }
        }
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
                        | ir::Opcode::StoreCar
                        | ir::Opcode::StoreCdr
                        | ir::Opcode::StoreVecElem
                        | ir::Opcode::LoadSymValue(_)
                        | ir::Opcode::StoreSymValue(_)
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
                ir::Opcode::AllocCons
                | ir::Opcode::StoreCar
                | ir::Opcode::StoreCdr
                | ir::Opcode::StoreVecElem => {
                    needs_world_heap = true;
                }
                ir::Opcode::LoadSymValue(sym) => {
                    if Value::from_sym_id(*sym).is_heap_object() {
                        return Err(ParallelCompileError::Define(
                            "SymValue opcode with uninterned heap symbol is not GC-independent"
                                .into(),
                        ));
                    }
                    needs_ctx_helpers = true;
                    needs_world_heap = true;
                }
                ir::Opcode::StoreSymValue(sym) => {
                    if Value::from_sym_id(*sym).is_heap_object() {
                        return Err(ParallelCompileError::Define(
                            "SymValue opcode with uninterned heap symbol is not GC-independent"
                                .into(),
                        ));
                    }
                    needs_ctx_helpers = true;
                    needs_world_heap = true;
                    has_unbind = true;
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
                        OpaqueOpSupport::Pure => match *op {
                            Op::Length
                            | Op::Nth
                            | Op::Nthcdr
                            | Op::Memq
                            | Op::Assq
                            | Op::Equal
                            | Op::StringEqual
                            | Op::StringLessp => {
                                needs_pure_helpers = true;
                            }
                            Op::VarRef(idx) => {
                                min_constants_len = min_constants_len.max(idx as usize + 1);
                                needs_ctx_helpers = true;
                                needs_world_heap = true;
                            }
                            Op::Get | Op::SymbolFunction | Op::SymbolValue => {
                                needs_ctx_helpers = true;
                                needs_world_heap = true;
                            }
                            Op::Aref => {
                                needs_aref_slow = true;
                            }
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
                            | Op::Min => {
                                needs_arith_generic = true;
                            }
                            _ => {}
                        },
                        OpaqueOpSupport::SideEffecting => {
                            match *op {
                                Op::Call(n) => {
                                    if let Some(subr) = detect_inlined_pure_subr(func, inst) {
                                        inlined_pure_subrs |= subr.bit();
                                        match subr {
                                            InlinedPureSubr::TypeOf
                                            | InlinedPureSubr::ClTypeOf
                                            | InlinedPureSubr::Gethash => needs_pure_helpers = true,
                                            InlinedPureSubr::Fboundp
                                            | InlinedPureSubr::PlistGet => {
                                                needs_ctx_helpers = true;
                                            }
                                            InlinedPureSubr::Recordp
                                            | InlinedPureSubr::SymbolWithPosP
                                            | InlinedPureSubr::Vectorp
                                            | InlinedPureSubr::ByteCodeFunctionP => {}
                                        }
                                    } else {
                                        if (n as usize) > MAX_NMJIT_CALL_ARGS
                                            || inst.args.len() != (n as usize) + 1
                                        {
                                            return Err(ParallelCompileError::Define(format!(
                                                "Op::Call({n}) exceeds MAX_NMJIT_CALL_ARGS ({MAX_NMJIT_CALL_ARGS})"
                                            )));
                                        }
                                        has_calls = true;
                                    }
                                }
                                Op::CallBuiltin(idx, n) => {
                                    if (n as usize) > MAX_NMJIT_CALL_ARGS
                                        || inst.args.len() != n as usize
                                    {
                                        return Err(ParallelCompileError::Define(format!(
                                            "Op::CallBuiltin({idx}, {n}) exceeds MAX_NMJIT_CALL_ARGS ({MAX_NMJIT_CALL_ARGS})"
                                        )));
                                    }
                                    min_constants_len = min_constants_len.max(idx as usize + 1);
                                    has_calls = true;
                                }
                                Op::CallBuiltinSym(sym, n) => {
                                    if (n as usize) > MAX_NMJIT_CALL_ARGS
                                        || inst.args.len() != n as usize
                                    {
                                        return Err(ParallelCompileError::Define(format!(
                                            "Op::CallBuiltinSym({n}) exceeds MAX_NMJIT_CALL_ARGS ({MAX_NMJIT_CALL_ARGS})"
                                        )));
                                    }
                                    if Value::from_sym_id(sym).is_heap_object() {
                                        return Err(ParallelCompileError::Define(
                                            "Op::CallBuiltinSym with uninterned heap symbol is not GC-independent"
                                                .into(),
                                        ));
                                    }
                                    if detect_inlined_cbsym(sym, n).is_some() {
                                        needs_ctx_helpers = true;
                                    } else {
                                        has_calls = true;
                                    }
                                }
                                Op::Apply(n) => {
                                    if (n as usize) > MAX_NMJIT_CALL_ARGS
                                        || inst.args.len() != (n as usize) + 1
                                    {
                                        return Err(ParallelCompileError::Define(format!(
                                            "Op::Apply({n}) exceeds MAX_NMJIT_CALL_ARGS ({MAX_NMJIT_CALL_ARGS})"
                                        )));
                                    }
                                    has_calls = true;
                                }
                                Op::Fset => {
                                    has_calls = true;
                                }
                                Op::Set | Op::Elt | Op::Nreverse | Op::Member | Op::Put => {
                                    needs_ctx_helpers = true;
                                }
                                Op::VarSet(idx) => {
                                    min_constants_len = min_constants_len.max(idx as usize + 1);
                                    needs_ctx_helpers = true;
                                    has_unbind = true;
                                }
                                Op::VarBind(idx) => {
                                    min_constants_len = min_constants_len.max(idx as usize + 1);
                                    needs_ctx_helpers = true;
                                    has_binds = true;
                                    has_unbind = true;
                                }
                                Op::Unbind(_) => {
                                    needs_ctx_helpers = true;
                                    has_binds = true;
                                    has_unbind = true;
                                }
                                Op::SaveCurrentBuffer
                                | Op::SaveExcursion
                                | Op::SaveRestriction
                                | Op::UnwindProtectPop => {
                                    needs_ctx_helpers = true;
                                    has_binds = true;
                                }
                                Op::PushCatch(_)
                                | Op::PushConditionCase(_)
                                | Op::PushConditionCaseRaw(_)
                                | Op::PopHandler => {
                                    needs_ctx_helpers = true;
                                    has_handlers = true;
                                }
                                Op::Throw => {
                                    has_handlers = true;
                                }
                                _ => {}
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
    Ok(SsaValidationSummary {
        min_constants_len,
        needs_world_heap,
        needs_pure_helpers,
        needs_ctx_helpers,
        needs_aref_slow,
        needs_arith_generic,
        has_polls,
        has_calls,
        has_unbind,
        has_binds,
        has_handlers,
        inlined_pure_subrs,
    })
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
        | Op::Min
        | Op::Length
        | Op::Nth
        | Op::Nthcdr
        | Op::Memq
        | Op::Assq
        | Op::Equal
        | Op::StringEqual
        | Op::StringLessp
        | Op::Get
        | Op::SymbolFunction
        | Op::SymbolValue
        | Op::VarRef(_) => OpaqueOpSupport::Pure,
        Op::Aref => {
            if array_offsets_ok {
                OpaqueOpSupport::Pure
            } else {
                OpaqueOpSupport::Unsupported
            }
        }
        Op::Aset
        | Op::Cons
        | Op::Setcar
        | Op::Setcdr
        | Op::Nconc
        | Op::Elt
        | Op::Nreverse
        | Op::Member
        | Op::Substring
        | Op::Set
        | Op::Fset
        | Op::Put
        | Op::VarSet(_)
        | Op::VarBind(_)
        | Op::Unbind(_)
        | Op::SaveCurrentBuffer
        | Op::SaveExcursion
        | Op::SaveRestriction
        | Op::UnwindProtectPop
        | Op::PushCatch(_)
        | Op::PushConditionCase(_)
        | Op::PushConditionCaseRaw(_)
        | Op::PopHandler
        | Op::Throw => OpaqueOpSupport::SideEffecting,
        Op::List(0) => OpaqueOpSupport::Pure,
        Op::List(n) | Op::Concat(n) => {
            if *n <= MAX_NMJIT_LIST_ARGS {
                OpaqueOpSupport::SideEffecting
            } else {
                OpaqueOpSupport::Unsupported
            }
        }
        Op::Call(n) | Op::Apply(n) => {
            if (*n as usize) <= MAX_NMJIT_CALL_ARGS {
                OpaqueOpSupport::SideEffecting
            } else {
                OpaqueOpSupport::Unsupported
            }
        }
        Op::CallBuiltin(_, n) | Op::CallBuiltinSym(_, n) => {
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
        ir::Opcode::Opaque(inner) | ir::Opcode::OpaqueBool(inner) => match inner {
            Op::CallBuiltinSym(sym, n) if detect_inlined_cbsym(*sym, *n).is_some() => false,
            _ => !matches!(classify_opaque_op(inner, true), OpaqueOpSupport::Pure),
        },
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
/// heap-possible `Rep::Tagged` SSA values live across each safepoint
/// (`Opcode::Poll` and call ops), using dense `u64` bitsets over rootable
/// values so compilation stays linear even on large functions.
fn compute_poll_roots(func: &ir::Func) -> HashMap<ir::Inst, Vec<ir::Value>> {
    let nblocks = func.blocks.len();
    let nvals = func.values.len();
    let resolved: Vec<u32> = (0..nvals)
        .map(|i| {
            let v = ir::Value(i as u32);
            func.resolve(v).unwrap_or(v).index() as u32
        })
        .collect();
    let has_any_raw_f64 = func.values.iter().any(|vd| vd.rep == ir::Rep::RawF64);
    let orig_float: Vec<u32> = if has_any_raw_f64 {
        (0..nvals)
            .map(|i| {
                orig_float_source(func, ir::Value(i as u32))
                    .map_or(u32::MAX, |orig| resolved[orig.index()])
            })
            .collect()
    } else {
        Vec::new()
    };

    // Map only heap-possible `Rep::Tagged` canonical values to dense bit indices.
    let mut root_bit = vec![u32::MAX; nvals];
    let mut bit_to_val: Vec<ir::Value> = Vec::new();
    for (i, vd) in func.values.iter().enumerate() {
        let rv = resolved[i] as usize;
        if rv == i && vd.rep == ir::Rep::Tagged && vd.ty.may_need_root() {
            root_bit[i] = bit_to_val.len() as u32;
            bit_to_val.push(ir::Value(i as u32));
        }
    }
    let num_bits = bit_to_val.len();
    if num_bits == 0 {
        // Still populate empty vectors for every safepoint so callers can
        // index `poll_roots.get(&inst_id)` uniformly.
        let mut empty = HashMap::new();
        for block in &func.blocks {
            for &inst_id in &block.insts {
                let inst = &func.insts[inst_id.index()];
                if is_poll_root_safepoint(func, inst) {
                    empty.insert(inst_id, Vec::new());
                }
            }
        }
        return empty;
    }
    let words = num_bits.div_ceil(64);

    #[inline(always)]
    fn set_bit(bits: &mut [u64], idx: u32) {
        if idx != u32::MAX {
            let i = idx as usize;
            bits[i >> 6] |= 1u64 << (i & 63);
        }
    }
    #[inline(always)]
    fn clear_bit(bits: &mut [u64], idx: u32) {
        if idx != u32::MAX {
            let i = idx as usize;
            bits[i >> 6] &= !(1u64 << (i & 63));
        }
    }

    let add_frame_bits = |bits: &mut [u64], mut frame: Option<ir::FrameId>| {
        while let Some(fid) = frame {
            let f = &func.frames[fid.index()];
            for &v in &f.stack {
                let rv = resolved[v.index()] as usize;
                set_bit(bits, root_bit[rv]);
                if has_any_raw_f64 {
                    let orig = orig_float[rv];
                    if orig != u32::MAX {
                        set_bit(bits, root_bit[orig as usize]);
                    }
                    if let Some(&orig_phi) = func.raw_f64_orig_tagged.get(&ir::Value(rv as u32)) {
                        let rp = resolved[orig_phi.index()] as usize;
                        set_bit(bits, root_bit[rp]);
                    }
                }
            }
            frame = f.parent;
        }
    };

    // Precompute per-block `gen`, `kill`, `term_uses`, and `succs` once.
    let mut gen_bits = vec![0u64; nblocks * words];
    let mut kill_bits = vec![0u64; nblocks * words];
    let mut term_uses = vec![0u64; nblocks * words];
    let mut succs: Vec<smallvec::SmallVec<[usize; 2]>> = Vec::with_capacity(nblocks);

    for (b_idx, block) in func.blocks.iter().enumerate() {
        let base = b_idx * words;
        let tu = &mut term_uses[base..base + words];
        let mut s = smallvec::SmallVec::<[usize; 2]>::new();
        for edge in block.term.edges() {
            s.push(edge.target.index());
            for &arg in &edge.args {
                set_bit(tu, root_bit[resolved[arg.index()] as usize]);
            }
        }
        match &block.term {
            ir::Term::Return(v) | ir::Term::Branch { flag: v, .. } => {
                set_bit(tu, root_bit[resolved[v.index()] as usize]);
            }
            ir::Term::Switch { value, table, .. } => {
                set_bit(tu, root_bit[resolved[value.index()] as usize]);
                set_bit(tu, root_bit[resolved[table.index()] as usize]);
                add_frame_bits(tu, switch_frame_for_block(func, ir::Block(b_idx as u32)));
            }
            ir::Term::Deopt(fid) => add_frame_bits(tu, Some(*fid)),
            ir::Term::Jump(_) | ir::Term::Unreachable => {}
        }
        succs.push(s);

        let g = &mut gen_bits[base..base + words];
        let k = &mut kill_bits[base..base + words];
        for &inst_id in block.insts.iter().rev() {
            let inst = &func.insts[inst_id.index()];
            if let Some(res) = inst.result {
                let rb = root_bit[resolved[res.index()] as usize];
                clear_bit(g, rb);
                set_bit(k, rb);
            }
            for &arg in &inst.args {
                set_bit(g, root_bit[resolved[arg.index()] as usize]);
            }
            add_frame_bits(g, inst.frame);
        }
        for &param in &block.params {
            let rb = root_bit[resolved[param.index()] as usize];
            clear_bit(g, rb);
            set_bit(k, rb);
        }
    }

    let mut live_in = vec![0u64; nblocks * words];
    let mut live_out = vec![0u64; nblocks * words];
    loop {
        let mut changed = false;
        for b_idx in (0..nblocks).rev() {
            let base = b_idx * words;
            for w in 0..words {
                let mut out_w = term_uses[base + w];
                for &succ_idx in &succs[b_idx] {
                    out_w |= live_in[succ_idx * words + w];
                }
                let in_w = gen_bits[base + w] | (out_w & !kill_bits[base + w]);
                if out_w != live_out[base + w] || in_w != live_in[base + w] {
                    live_out[base + w] = out_w;
                    live_in[base + w] = in_w;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Second pass: walk each block backwards to record the exact rooted set at
    // every safepoint (`Opcode::Poll` and call ops).
    let mut poll_roots = HashMap::new();
    let mut cur = vec![0u64; words];
    let mut rooted_tmp = vec![0u64; words];
    for (b_idx, block) in func.blocks.iter().enumerate() {
        let base = b_idx * words;
        cur.copy_from_slice(&live_out[base..base + words]);
        for &inst_id in block.insts.iter().rev() {
            let inst = &func.insts[inst_id.index()];
            if let Some(res) = inst.result {
                clear_bit(&mut cur, root_bit[resolved[res.index()] as usize]);
            }
            if is_poll_root_safepoint(func, inst) {
                let need_frame = inst.op == ir::Opcode::Poll
                    || inst
                        .frame
                        .is_some_and(|fid| func.frames[fid.index()].handlers > 0);
                let src: &[u64] = if need_frame {
                    rooted_tmp.copy_from_slice(&cur);
                    add_frame_bits(&mut rooted_tmp, inst.frame);
                    &rooted_tmp
                } else {
                    &cur
                };
                let mut roots: Vec<ir::Value> = Vec::new();
                for (w, &bits_w) in src.iter().enumerate() {
                    let mut m = bits_w;
                    while m != 0 {
                        let tz = m.trailing_zeros() as usize;
                        roots.push(bit_to_val[(w << 6) + tz]);
                        m &= m - 1;
                    }
                }
                poll_roots.insert(inst_id, roots);
            }
            for &arg in &inst.args {
                set_bit(&mut cur, root_bit[resolved[arg.index()] as usize]);
            }
            add_frame_bits(&mut cur, inst.frame);
        }
    }
    poll_roots
}

#[inline]
fn is_poll_root_safepoint(func: &ir::Func, inst: &ir::InstData) -> bool {
    match &inst.op {
        ir::Opcode::Poll | ir::Opcode::StoreSymValue(_) => true,
        ir::Opcode::Opaque(op) | ir::Opcode::OpaqueBool(op) => match op {
            Op::Call(_) => detect_inlined_pure_subr(func, inst).is_none(),
            Op::CallBuiltinSym(sym, n) => detect_inlined_cbsym(*sym, *n).is_none(),
            Op::CallBuiltin(_, _)
            | Op::Apply(_)
            | Op::Fset
            | Op::Unbind(_)
            | Op::VarBind(_)
            | Op::VarSet(_) => true,
            _ => false,
        },
        _ => false,
    }
}

/// Compute Reverse Post-Order (RPO) of reachable blocks from `func.entry`.
/// In valid SSA, every dominator strictly precedes every dominated block in RPO.
fn compute_rpo_blocks(func: &ir::Func) -> Vec<usize> {
    let nblocks = func.blocks.len();
    let mut visited = vec![false; nblocks];
    let mut postorder = Vec::with_capacity(nblocks);
    let entry = func.entry.index();
    let mut stack: Vec<(usize, bool)> = Vec::with_capacity(nblocks);
    stack.push((entry, false));
    while let Some((b_idx, expanded)) = stack.pop() {
        if expanded {
            postorder.push(b_idx);
            continue;
        }
        if visited[b_idx] {
            continue;
        }
        visited[b_idx] = true;
        stack.push((b_idx, true));
        for edge in func.blocks[b_idx].term.edges() {
            let target = edge.target.index();
            if !visited[target] {
                stack.push((target, false));
            }
        }
    }
    postorder.reverse();
    postorder
}

struct SsaLowerer<'a, 'b> {
    fb: &'a mut FunctionBuilder<'b>,
    func: &'a ir::Func,
    options: SsaCompileOptions,
    poll_ref: cranelift_codegen::ir::FuncRef,
    helpers: NmjitHelperRefs,
    call_general_ref: Option<cranelift_codegen::ir::FuncRef>,
    resume_callee_deopt_ref: Option<cranelift_codegen::ir::FuncRef>,
    direct_call_sig_ref: Option<cranelift_codegen::ir::SigRef>,
    direct_call_by_pc: &'a HashMap<u32, usize>,
    ic_slot_by_pc: &'a HashMap<u32, (usize, u8)>,
    inline_switches: &'a HashMap<usize, InlineSwitchData>,
    inline_varref_syms: &'a HashMap<u16, neovm_value::intern::SymId>,
    normal_ic_site_count: usize,
    needs_world_heap: bool,
    has_transitions: bool,
    is_speculative_direct_call_leaf: bool,
    poll_roots: &'a HashMap<ir::Inst, Vec<ir::Value>>,
    /// Pre-allocated `ExplicitSlot`s: slot 0 = `callee_func`; when
    /// `!use_home_slots`, slots `1..=max_poll_roots` hold spilled heap roots
    /// across `Opcode::Poll` and `Op::Call(_)`.
    root_slots: Vec<StackSlot>,
    /// When `options.fast_compile` is true, every `is_poll_rooted` SSA value
    /// gets a dedicated `ExplicitSlot` here (bypassing Cranelift `SSABuilder`
    /// completely — zero `declare_var`, zero artificial phi nodes, zero
    /// pre-call root copies, zero post-call reloads, while remaining 100%
    /// moving-GC writeback safe via `UserStackMap`).
    use_home_slots: bool,
    home_slots: Vec<Option<StackSlot>>,
    /// Per-basic-block cache for `home_slots` values, cleared on every block
    /// boundary and safepoint via `cached_val_indices` (O(used_in_block)).
    block_val_cache: Vec<Option<ClifValue>>,
    cached_val_indices: Vec<usize>,
    /// Per-basic-block cache for `rt.callee_constants_ptr` (eliminates
    /// cross-block `SSABuilder` phi nodes for `consts_ptr`).
    block_consts_ptr: Option<ClifValue>,
    call_args_slot: Option<StackSlot>,
    call_result_slot: Option<StackSlot>,
    callee_deopt_slot: Option<StackSlot>,
    vars: Vec<Option<Variable>>,
    clif_vals: Vec<Option<ClifValue>>,
    clif_blocks: Vec<Option<ClifBlock>>,
    rpo_blocks: Vec<usize>,
    deopt_descs: &'a mut Vec<DeoptDesc>,
    next_deopt_id: u32,
    c_rt: Option<ClifValue>,
    c_args_ptr: Option<ClifValue>,
    c_nargs: Option<ClifValue>,
    c_out_result: Option<ClifValue>,
    c_itu_ptr: Option<ClifValue>,
    has_itu_ptr: bool,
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
        helpers: NmjitHelperRefs,
        call_general_ref: Option<cranelift_codegen::ir::FuncRef>,
        resume_callee_deopt_ref: Option<cranelift_codegen::ir::FuncRef>,
        direct_call_sig_ref: Option<cranelift_codegen::ir::SigRef>,
        direct_call_by_pc: &'a HashMap<u32, usize>,
        ic_slot_by_pc: &'a HashMap<u32, (usize, u8)>,
        inline_switches: &'a HashMap<usize, InlineSwitchData>,
        inline_varref_syms: &'a HashMap<u16, neovm_value::intern::SymId>,
        needs_world_heap: bool,
        has_calls: bool,
        has_transitions: bool,
        is_speculative_direct_call_leaf: bool,
        entry_kind: CompiledEntryKind,
        poll_roots: &'a HashMap<ir::Inst, Vec<ir::Value>>,
        max_poll_roots: usize,
        compile_itu_seq: Option<u64>,
        deopt_descs: &'a mut Vec<DeoptDesc>,
    ) -> Result<Self, ParallelCompileError> {
        let use_home_slots = options.fast_compile;
        let total_root_slots = if use_home_slots {
            1
        } else {
            1 + max_poll_roots
        };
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
        let callee_deopt_slot = (has_calls && direct_call_sig_ref.is_some()).then(|| {
            fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                std::mem::size_of::<NmjitDeoptOut>() as u32,
                3,
            ))
        });

        // On `fast_compile`, every `is_poll_rooted` value gets a dedicated
        // `home_slot` in the `UserStackMap` (0 Cranelift `Variable`s, 0
        // `SSABuilder` phi nodes). On optimizing `speed` compiles, keep
        // Cranelift `Variable`s for `regalloc2::ion` register allocation.
        let mut is_poll_rooted = vec![false; func.values.len()];
        for roots in poll_roots.values() {
            for &r in roots {
                is_poll_rooted[r.index()] = true;
            }
        }
        let mut vars = vec![None; func.values.len()];
        let mut home_slots = vec![None; func.values.len()];
        let mut clif_vals = vec![None; func.values.len()];
        for (i, vd) in func.values.iter().enumerate() {
            if matches!(vd.def, ir::ValueDef::Alias(_)) || !is_poll_rooted[i] {
                continue;
            }
            if use_home_slots {
                home_slots[i] = Some(fb.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    8,
                    3,
                )));
            } else {
                let ty = clif_type_for_rep(vd.rep)?;
                vars[i] = Some(fb.declare_var(ty));
            }
        }

        let rpo_blocks = compute_rpo_blocks(func);
        let mut clif_blocks = vec![None; func.blocks.len()];
        for &b_idx in &rpo_blocks {
            let block = &func.blocks[b_idx];
            let cb = fb.create_block();
            if block.cold {
                fb.set_cold_block(cb);
            }
            for &param in &block.params {
                let p = func.resolve(param).unwrap_or(param);
                let ty = clif_type_for_rep(func.values[p.index()].rep)?;
                let cp = fb.append_block_param(cb, ty);
                if vars[p.index()].is_none() && home_slots[p.index()].is_none() {
                    clif_vals[p.index()] = Some(cp);
                }
            }
            clif_blocks[b_idx] = Some(cb);
        }

        let has_itu_ptr = compile_itu_seq.is_some();

        let err_blk = fb.create_block();
        fb.set_cold_block(err_blk);
        let signal_blk = fb.create_block();
        fb.set_cold_block(signal_blk);
        let arity_deopt_blk = fb.create_block();
        fb.set_cold_block(arity_deopt_blk);

        let normal_ic_site_count = ic_slot_by_pc
            .values()
            .filter(|&&(_, flags)| (flags & (IC_FLAG_DIRECT_BUILTIN | IC_FLAG_KNOWN_SUBR)) == 0)
            .count();

        Ok(Self {
            fb,
            func,
            options,
            poll_ref,
            helpers,
            call_general_ref,
            resume_callee_deopt_ref,
            direct_call_sig_ref,
            direct_call_by_pc,
            ic_slot_by_pc,
            inline_switches,
            inline_varref_syms,
            normal_ic_site_count,
            needs_world_heap,
            has_transitions,
            is_speculative_direct_call_leaf,
            poll_roots,
            root_slots,
            use_home_slots,
            home_slots,
            block_val_cache: vec![None; func.values.len()],
            cached_val_indices: Vec::new(),
            block_consts_ptr: None,
            call_args_slot,
            call_result_slot,
            callee_deopt_slot,
            vars,
            clif_vals,
            clif_blocks,
            rpo_blocks,
            deopt_descs,
            next_deopt_id: 1,
            c_rt: None,
            c_args_ptr: None,
            c_nargs: None,
            c_out_result: None,
            c_itu_ptr: None,
            has_itu_ptr,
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

    #[inline(always)]
    fn rt_val(&self) -> ClifValue {
        self.c_rt.expect("rt initialized in prologue")
    }

    #[inline(always)]
    fn args_ptr_val(&self) -> ClifValue {
        self.c_args_ptr.expect("args_ptr initialized in prologue")
    }

    #[inline(always)]
    fn nargs_val(&self) -> ClifValue {
        self.c_nargs.expect("nargs initialized in prologue")
    }

    #[inline(always)]
    fn out_result_val(&self) -> ClifValue {
        self.c_out_result
            .expect("out_result initialized in prologue")
    }

    fn resolve(&self, v: ir::Value) -> ir::Value {
        self.func.resolve(v).unwrap_or(v)
    }

    #[inline]
    fn clear_block_cache(&mut self) {
        for idx in self.cached_val_indices.drain(..) {
            self.block_val_cache[idx] = None;
        }
        self.block_consts_ptr = None;
    }

    #[inline]
    fn save_block_cache(&self) -> (usize, Option<ClifValue>) {
        (self.cached_val_indices.len(), self.block_consts_ptr)
    }

    #[inline]
    fn restore_block_cache(&mut self, saved: (usize, Option<ClifValue>)) {
        while self.cached_val_indices.len() > saved.0 {
            if let Some(idx) = self.cached_val_indices.pop() {
                self.block_val_cache[idx] = None;
            }
        }
        self.block_consts_ptr = saved.1;
    }

    #[inline]
    fn consts_ptr_val(&mut self) -> ClifValue {
        if let Some(p) = self.block_consts_ptr {
            return p;
        }
        let rt = self.rt_val();
        let p = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
        );
        self.block_consts_ptr = Some(p);
        p
    }

    #[inline]
    fn callee_val(&mut self) -> ClifValue {
        if self.use_home_slots {
            self.fb
                .ins()
                .stack_load(types::I64, types::I64, self.root_slots[0], 0)
        } else {
            let rt = self.rt_val();
            self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_CALLEE_FUNC,
            )
        }
    }

    #[inline]
    fn spill_roots_before_safepoint(&mut self, roots: &[ir::Value]) {
        if self.use_home_slots {
            return;
        }
        let rt = self.rt_val();
        let callee = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_CALLEE_FUNC,
        );
        self.fb
            .ins()
            .stack_store(types::I64, callee, self.root_slots[0], 0);
        for (i, &rv) in roots.iter().enumerate() {
            let cv = self.use_val(rv);
            self.fb
                .ins()
                .stack_store(types::I64, cv, self.root_slots[1 + i], 0);
        }
    }

    #[inline]
    fn attach_safepoint_stack_map(
        &mut self,
        call_inst: cranelift_codegen::ir::Inst,
        roots: &[ir::Value],
    ) {
        self.fb.func.dfg.append_user_stack_map_entry(
            call_inst,
            UserStackMapEntry {
                ty: types::I64,
                slot: self.root_slots[0],
                offset: 0,
            },
        );
        if self.use_home_slots {
            for &rv in roots {
                let r = self.resolve(rv);
                let slot = self.home_slots[r.index()].expect("poll-rooted home slot");
                self.fb.func.dfg.append_user_stack_map_entry(
                    call_inst,
                    UserStackMapEntry {
                        ty: types::I64,
                        slot,
                        offset: 0,
                    },
                );
            }
        } else {
            for slot_i in 1..=roots.len() {
                self.fb.func.dfg.append_user_stack_map_entry(
                    call_inst,
                    UserStackMapEntry {
                        ty: types::I64,
                        slot: self.root_slots[slot_i],
                        offset: 0,
                    },
                );
            }
        }
    }

    #[inline]
    fn attach_call_args_to_stack_map(
        &mut self,
        call_inst: cranelift_codegen::ir::Inst,
        call_args_slot: StackSlot,
        nargs: usize,
    ) {
        for i in 0..nargs {
            self.fb.func.dfg.append_user_stack_map_entry(
                call_inst,
                UserStackMapEntry {
                    ty: types::I64,
                    slot: call_args_slot,
                    offset: (i * 8) as u32,
                },
            );
        }
    }

    #[inline]
    fn reload_roots_after_safepoint(&mut self, roots: &[ir::Value]) {
        self.clear_block_cache();
        if self.use_home_slots {
            return;
        }
        let rt = self.rt_val();
        let reloaded_callee =
            self.fb
                .ins()
                .stack_load(types::I64, types::I64, self.root_slots[0], 0);
        self.fb.ins().store(
            MemFlagsData::trusted(),
            reloaded_callee,
            rt,
            OwnerRuntimeV2::OFF_CALLEE_FUNC,
        );
        for (i, &rv) in roots.iter().enumerate() {
            let reloaded =
                self.fb
                    .ins()
                    .stack_load(types::I64, types::I64, self.root_slots[1 + i], 0);
            self.def_val(rv, reloaded);
        }
    }

    fn use_val(&mut self, v: ir::Value) -> ClifValue {
        let r = self.resolve(v);
        let idx = r.index();
        if let Some(slot) = self.home_slots[idx] {
            if let Some(cv) = self.block_val_cache[idx] {
                return cv;
            }
            let cv = self.fb.ins().stack_load(types::I64, types::I64, slot, 0);
            self.block_val_cache[idx] = Some(cv);
            self.cached_val_indices.push(idx);
            cv
        } else if let Some(var) = self.vars[idx] {
            self.fb.use_var(var)
        } else {
            self.clif_vals[idx].expect("canonical SSA value defined in dominating block")
        }
    }

    fn def_val(&mut self, v: ir::Value, cv: ClifValue) {
        let r = self.resolve(v);
        let idx = r.index();
        if let Some(slot) = self.home_slots[idx] {
            self.fb.ins().stack_store(types::I64, cv, slot, 0);
            if self.block_val_cache[idx].is_none() {
                self.cached_val_indices.push(idx);
            }
            self.block_val_cache[idx] = Some(cv);
        } else if let Some(var) = self.vars[idx] {
            self.fb.def_var(var, cv);
        } else {
            self.clif_vals[idx] = Some(cv);
        }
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
        self.c_rt = Some(rt);
        self.c_args_ptr = Some(args_ptr);
        self.c_nargs = Some(nargs);
        self.c_out_result = Some(out_result);

        // Prologue entry check:
        // - `FunctionEntry`: `required <= nargs <= required + optional`
        // - `OsrEntry { depth, .. }`: exact `nargs == depth`
        let bad_arity = match self.entry_kind {
            CompiledEntryKind::FunctionEntry => {
                let min_args = self.func.arity.required as i64;
                let too_few = self
                    .fb
                    .ins()
                    .icmp_imm(IntCC::UnsignedLessThan, nargs, min_args);
                if self.func.arity.has_rest {
                    too_few
                } else {
                    let max_args = (self.func.arity.required + self.func.arity.optional) as i64;
                    let too_many =
                        self.fb
                            .ins()
                            .icmp_imm(IntCC::UnsignedGreaterThan, nargs, max_args);
                    self.fb.ins().bor(too_few, too_many)
                }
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
        if self.use_home_slots {
            let callee = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_CALLEE_FUNC,
            );
            self.fb
                .ins()
                .stack_store(types::I64, callee, self.root_slots[0], 0);
        }

        if self.has_itu_ptr {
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
            self.c_itu_ptr = Some(itu_ptr);
        }

        let entry_cb = self.clif_blocks[self.func.entry.index()].expect("entry block reachable");
        self.fb.ins().jump(entry_cb, &[]);

        // Emit every reachable SSA block in Reverse Post-Order (RPO) so every
        // dominating definition precedes all its uses for direct `ClifValue`
        // lookup without `SSABuilder` phis.
        let rpo = self.rpo_blocks.clone();
        for b_idx in rpo {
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
        let rt_val = self.rt_val();
        emit_deopt_return(self.fb, rt_val, arity_deopt_id, prologue_reason, &[]);

        self.fb.seal_all_blocks();
        Ok(())
    }

    fn emit_block(&mut self, b_idx: usize) -> Result<(), ParallelCompileError> {
        let cb = self.clif_blocks[b_idx].expect("reachable block");
        self.fb.switch_to_block(cb);
        self.clear_block_cache();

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
                let out_ptr = self.out_result_val();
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

        self.emit_term(ir::Block(b_idx as u32), &term)
    }

    fn edge_args(&mut self, edge: &ir::Edge) -> Vec<BlockArg> {
        edge.args
            .iter()
            .map(|&v| BlockArg::Value(self.use_val(v)))
            .collect()
    }

    fn emit_term(&mut self, block: ir::Block, term: &ir::Term) -> Result<(), ParallelCompileError> {
        match term {
            ir::Term::Unreachable => {
                self.fb.ins().trap(TrapCode::unwrap_user(1));
            }
            ir::Term::Jump(edge) => {
                let args = self.edge_args(edge);
                let target = self.clif_blocks[edge.target.index()].expect("reachable jump target");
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
                let t_cb = self.clif_blocks[if_true.target.index()].expect("reachable true target");
                let f_cb =
                    self.clif_blocks[if_false.target.index()].expect("reachable false target");
                self.fb.ins().brif(cond, t_cb, &t_args, f_cb, &f_args);
            }
            ir::Term::Return(val) => {
                let out_ptr = self.out_result_val();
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
            ir::Term::Switch {
                value,
                table,
                cases,
                default,
            } => {
                let switch_frame = switch_frame_for_block(self.func, block).ok_or_else(|| {
                    ParallelCompileError::Define("Term::Switch missing source FrameId".into())
                })?;
                let dispatch = self.emit_as_tagged(*value)?;
                let table_val = self.emit_as_tagged(*table)?;
                let rt = self.rt_val();
                let sw_ref = self
                    .helpers
                    .switch_lookup
                    .expect("switch_lookup helper declared when Term::Switch present");

                let miss_blk = self.fb.create_block();
                let non_miss_blk = self.fb.create_block();
                let hit_blk = self.fb.create_block();
                let deopt_blk = self.fb.create_block();
                self.fb.set_cold_block(deopt_blk);
                let saved_sw_cache = self.save_block_cache();

                // Build shared case landing blocks once so both the inline
                // immediate switch and the slow helper switch jump directly.
                let mut landings = Vec::new();
                let mut case_entry_by_key: HashMap<i64, ClifBlock> =
                    HashMap::with_capacity(cases.len());
                for case in cases {
                    let target =
                        self.clif_blocks[case.edge.target.index()].expect("reachable switch case");
                    let entry_blk = if case.edge.args.is_empty() {
                        target
                    } else {
                        let b = self.fb.create_block();
                        landings.push((b, target, &case.edge));
                        b
                    };
                    case_entry_by_key.insert(case.key, entry_blk);
                }

                if let Some(inline_sw) = self.inline_switches.get(&block.index()) {
                    let slow_sw_blk = self.fb.create_block();
                    self.fb.set_cold_block(slow_sw_blk);
                    let check_epoch_blk = self.fb.create_block();
                    let inline_dispatch_blk = self.fb.create_block();

                    let consts_ptr = self.consts_ptr_val();
                    let expected_table = self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        consts_ptr,
                        (inline_sw.const_idx as i32) * 8,
                    );
                    let swp_u8 = self.fb.ins().load(
                        types::I8,
                        MemFlagsData::trusted(),
                        rt,
                        OwnerRuntimeV2::OFF_SYMBOLS_WITH_POS_ENABLED,
                    );
                    let swp_i64 = self.fb.ins().uextend(types::I64, swp_u8);
                    let tbl_diff = self.fb.ins().bxor(table_val, expected_table);
                    let guard1 = self.fb.ins().bor(tbl_diff, swp_i64);
                    let guard1_ok = self.fb.ins().icmp_imm(IntCC::Equal, guard1, 0);
                    self.fb
                        .ins()
                        .brif(guard1_ok, check_epoch_blk, &[], slow_sw_blk, &[]);

                    self.fb.switch_to_block(check_epoch_blk);
                    let table_ptr = self.fb.ins().band_imm(table_val, !(TAG_MASK as i64));
                    let cur_epoch = self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        table_ptr,
                        neovm_value::value::switch_plan::SWITCH_EPOCH_OFFSET as i32,
                    );
                    let epoch_ok =
                        self.fb
                            .ins()
                            .icmp_imm(IntCC::Equal, cur_epoch, inline_sw.epoch as i64);
                    self.fb
                        .ins()
                        .brif(epoch_ok, inline_dispatch_blk, &[], slow_sw_blk, &[]);

                    self.fb.switch_to_block(inline_dispatch_blk);
                    let mut imm_switch = Switch::new();
                    for &(key_bits, target_addr) in &inline_sw.entries {
                        if let Some(&entry_blk) = case_entry_by_key.get(&target_addr) {
                            imm_switch.set_entry(key_bits as u128, entry_blk);
                        }
                    }
                    imm_switch.emit(self.fb, dispatch, miss_blk);

                    self.fb.switch_to_block(slow_sw_blk);
                }

                let call = self.fb.ins().call(sw_ref, &[rt, table_val, dispatch]);
                let status = self.fb.inst_results(call)[0];

                let is_miss = self.fb.ins().icmp_imm(IntCC::Equal, status, 0);
                self.fb
                    .ins()
                    .brif(is_miss, miss_blk, &[], non_miss_blk, &[]);

                self.fb.switch_to_block(miss_blk);
                let default_args = self.edge_args(default);
                let default_target =
                    self.clif_blocks[default.target.index()].expect("reachable switch default");
                self.fb.ins().jump(default_target, &default_args);
                self.restore_block_cache(saved_sw_cache);

                self.fb.switch_to_block(non_miss_blk);
                let is_hit = self.fb.ins().icmp_imm(IntCC::Equal, status, 1);
                self.fb.ins().brif(is_hit, hit_blk, &[], deopt_blk, &[]);

                self.fb.switch_to_block(hit_blk);
                let raw_addr = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_HELPER_OUT,
                );
                let mut switch = Switch::new();
                for case in cases {
                    if let Some(&entry_blk) = case_entry_by_key.get(&case.key) {
                        switch.set_entry(case.key as u64 as u128, entry_blk);
                    }
                }
                switch.emit(self.fb, raw_addr, deopt_blk);

                for (landing_blk, target, edge) in landings {
                    self.fb.switch_to_block(landing_blk);
                    let args = self.edge_args(edge);
                    self.fb.ins().jump(target, &args);
                    self.restore_block_cache(saved_sw_cache);
                }

                self.fb.switch_to_block(deopt_blk);
                self.emit_deopt_here(switch_frame, DeoptReason::TypeOrOverflow)?;
                self.restore_block_cache(saved_sw_cache);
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
        let saved_cache = self.save_block_cache();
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
                let rt_val = self.rt_val();
                emit_deopt_return(self.fb, rt_val, 0, DeoptReason::Fallback, &[]);
            }
        }
        self.fb.switch_to_block(saved);
        self.restore_block_cache(saved_cache);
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
        let rt_val = self.rt_val();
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
                    let base = self.consts_ptr_val();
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
                let base = self.consts_ptr_val();
                let word = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    base,
                    (*idx as i32) * 8,
                );
                Some(word)
            }
            ir::Opcode::OsrSlot(idx) => {
                let args_ptr = self.args_ptr_val();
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
                let args_ptr = self.args_ptr_val();
                let nonrest = self.func.arity.required + self.func.arity.optional;
                let word = if self.func.arity.has_rest && i == nonrest {
                    let nargs = self.nargs_val();
                    let present =
                        self.fb
                            .ins()
                            .icmp_imm(IntCC::UnsignedGreaterThan, nargs, i as i64);
                    let cons_blk = self.fb.create_block();
                    let merge_blk = self.fb.create_block();
                    self.fb.append_block_param(merge_blk, types::I64);
                    let nil_val = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                    self.fb.ins().brif(
                        present,
                        cons_blk,
                        &[],
                        merge_blk,
                        &[BlockArg::Value(nil_val)],
                    );
                    self.fb.switch_to_block(cons_blk);
                    let rt = self.rt_val();
                    let start_val = self.fb.ins().iconst(types::I64, i as i64);
                    let h = self
                        .helpers
                        .cons_rest_args
                        .expect("cons_rest_args helper declared when has_rest");
                    let call = self.fb.ins().call(h, &[rt, args_ptr, start_val, nargs]);
                    let rest_list = self.fb.inst_results(call)[0];
                    self.fb.ins().jump(merge_blk, &[BlockArg::Value(rest_list)]);
                    self.fb.switch_to_block(merge_blk);
                    self.fb.block_params(merge_blk)[0]
                } else if i < self.func.arity.required {
                    self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        args_ptr,
                        (i as i32) * 8,
                    )
                } else {
                    let nargs = self.nargs_val();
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
                let rt = self.rt_val();
                let af_ref = self
                    .helpers
                    .alloc_float
                    .expect("AllocFloat helper declared when needs_world_heap");
                let call = self.fb.ins().call(af_ref, &[rt, raw_f]);
                Some(self.fb.inst_results(call)[0])
            }
            ir::Opcode::AllocCons => {
                let car = self.emit_as_tagged(inst.args[0])?;
                let cdr = self.emit_as_tagged(inst.args[1])?;
                let cons = self.emit_alloc_cons_words(car, cdr);
                Some(self.emit_tagged_for_rep(cons, out_rep.unwrap_or(ir::Rep::Tagged)))
            }
            ir::Opcode::StoreCar => {
                let newcar =
                    self.emit_setcar_or_setcdr(inst.args[0], inst.args[1], false, inst.frame)?;
                inst.result
                    .map(|_| self.emit_tagged_for_rep(newcar, out_rep.unwrap_or(ir::Rep::Tagged)))
            }
            ir::Opcode::StoreCdr => {
                let newcdr =
                    self.emit_setcar_or_setcdr(inst.args[0], inst.args[1], true, inst.frame)?;
                inst.result
                    .map(|_| self.emit_tagged_for_rep(newcdr, out_rep.unwrap_or(ir::Rep::Tagged)))
            }
            ir::Opcode::StoreVecElem => {
                let vec = self.use_val(inst.args[0]);
                let idx = self.require_fixnum_raw(inst.args[1], inst.frame)?;
                let item = self.emit_as_tagged(inst.args[2])?;
                let rt = self.rt_val();
                let av_ref = self
                    .helpers
                    .aset_vector
                    .expect("Aset helper declared when needs_world_heap");
                let call = self.fb.ins().call(av_ref, &[rt, vec, idx, item]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, inst.frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                inst.result
                    .map(|_| self.emit_tagged_for_rep(item, out_rep.unwrap_or(ir::Rep::Tagged)))
            }
            ir::Opcode::LoadSymValue(sym) => {
                let sym_bits = self
                    .fb
                    .ins()
                    .iconst(types::I64, Value::from_sym_id(*sym).bits() as i64);
                let val = if neovm_value::intern::is_canonical_id(*sym) {
                    self.emit_inline_varref(*sym, sym_bits, inst.frame)?
                } else {
                    let helper = self
                        .helpers
                        .varref
                        .expect("varref helper declared when LoadSymValue present");
                    self.emit_helper_call_1(helper, sym_bits, inst.frame)?
                };
                Some(self.emit_tagged_for_rep(val, out_rep.unwrap_or(ir::Rep::Tagged)))
            }
            ir::Opcode::StoreSymValue(sym) => {
                let sym_bits = self
                    .fb
                    .ins()
                    .iconst(types::I64, Value::from_sym_id(*sym).bits() as i64);
                let val = self.emit_as_tagged(inst.args[0])?;
                let rt = self.rt_val();
                let helper = self
                    .helpers
                    .varset
                    .expect("varset helper declared when StoreSymValue present");
                let call = self.fb.ins().call(helper, &[rt, sym_bits, val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                let slow_blk = self.fb.create_block();
                let cont_blk = self.fb.create_block();
                self.fb.append_block_param(cont_blk, types::I64);
                self.fb.set_cold_block(slow_blk);
                self.fb
                    .ins()
                    .brif(failed, slow_blk, &[], cont_blk, &[BlockArg::Value(val)]);
                self.fb.switch_to_block(slow_blk);
                let slow_val = self.emit_call_op(
                    inst_id,
                    inst.pc,
                    1,
                    &inst.args[..1],
                    None,
                    CALL_KIND_VARSET,
                    Some(sym_bits),
                )?;
                self.fb.ins().jump(cont_blk, &[BlockArg::Value(slow_val)]);
                self.fb.switch_to_block(cont_blk);
                self.clear_block_cache();
                self.emit_mark_osr_progress();
                let merged_val = self.fb.block_params(cont_blk)[0];
                inst.result.map(|_| {
                    self.emit_tagged_for_rep(merged_val, out_rep.unwrap_or(ir::Rep::Tagged))
                })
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
                let itu_ptr = self.c_itu_ptr.expect("itu_ptr initialized in prologue");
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
                self.emit_mark_osr_progress();
                if self.options.emit_polls {
                    self.emit_poll_safepoint(inst_id, inst.frame)?;
                }
                None
            }
            ir::Opcode::PublishRoot => None,
            ir::Opcode::Opaque(Op::Call(n)) | ir::Opcode::OpaqueBool(Op::Call(n)) => {
                if let Some(subr) = detect_inlined_pure_subr(self.func, &inst) {
                    Some(self.emit_inlined_pure_subr(subr, &inst.args, out_rep, inst.frame)?)
                } else {
                    Some(self.emit_call_op(
                        inst_id,
                        inst.pc,
                        *n as usize,
                        &inst.args,
                        out_rep,
                        CALL_KIND_NORMAL,
                        None,
                    )?)
                }
            }
            ir::Opcode::Opaque(Op::Apply(n)) | ir::Opcode::OpaqueBool(Op::Apply(n)) => {
                Some(self.emit_call_op(
                    inst_id,
                    inst.pc,
                    *n as usize,
                    &inst.args,
                    out_rep,
                    CALL_KIND_APPLY,
                    None,
                )?)
            }
            ir::Opcode::Opaque(Op::Fset) | ir::Opcode::OpaqueBool(Op::Fset) => {
                let callee = self
                    .fb
                    .ins()
                    .iconst(types::I64, Value::symbol("fset").bits() as i64);
                Some(self.emit_call_op(
                    inst_id,
                    inst.pc,
                    2,
                    &inst.args,
                    out_rep,
                    CALL_KIND_DIRECT_BUILTIN,
                    Some(callee),
                )?)
            }
            ir::Opcode::Opaque(Op::CallBuiltin(idx, n))
            | ir::Opcode::OpaqueBool(Op::CallBuiltin(idx, n)) => {
                let callee = self.emit_load_const_slot(*idx);
                Some(self.emit_call_op(
                    inst_id,
                    inst.pc,
                    *n as usize,
                    &inst.args,
                    out_rep,
                    CALL_KIND_DIRECT_BUILTIN,
                    Some(callee),
                )?)
            }
            ir::Opcode::Opaque(Op::CallBuiltinSym(sym, n))
            | ir::Opcode::OpaqueBool(Op::CallBuiltinSym(sym, n)) => {
                if let Some((which, arity)) = detect_inlined_cbsym(*sym, *n) {
                    let out = out_rep.unwrap_or(ir::Rep::Tagged);
                    let which_val = self.fb.ins().iconst(types::I64, which as i64);
                    let v = if arity == 0 {
                        let h = self.helpers.cbsym_a0.expect("cbsym_a0 helper declared");
                        self.emit_helper_call_1(h, which_val, inst.frame)?
                    } else {
                        let arg0 = self.emit_as_tagged(inst.args[0])?;
                        let h = self.helpers.cbsym_a1.expect("cbsym_a1 helper declared");
                        self.emit_helper_call_2(h, which_val, arg0, inst.frame)?
                    };
                    Some(self.emit_tagged_for_rep(v, out))
                } else {
                    let callee = self
                        .fb
                        .ins()
                        .iconst(types::I64, Value::from_sym_id(*sym).bits() as i64);
                    Some(self.emit_call_op(
                        inst_id,
                        inst.pc,
                        *n as usize,
                        &inst.args,
                        out_rep,
                        CALL_KIND_DIRECT_BUILTIN,
                        Some(callee),
                    )?)
                }
            }
            ir::Opcode::Opaque(Op::Unbind(n)) => {
                let rt = self.rt_val();
                let count = self.fb.ins().iconst(types::I64, i64::from(*n));
                let h = self.helpers.unbind.expect("unbind helper declared");
                let call = self.fb.ins().call(h, &[rt, count]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                let slow_blk = self.fb.create_block();
                let cont_blk = self.fb.create_block();
                self.fb.set_cold_block(slow_blk);
                self.fb.ins().brif(failed, slow_blk, &[], cont_blk, &[]);
                self.fb.switch_to_block(slow_blk);
                let count_fixnum = self
                    .fb
                    .ins()
                    .iconst(types::I64, Value::fixnum(i64::from(*n)).bits() as i64);
                let _ = self.emit_call_op(
                    inst_id,
                    inst.pc,
                    0,
                    &[],
                    None,
                    CALL_KIND_UNBIND,
                    Some(count_fixnum),
                )?;
                self.fb.ins().jump(cont_blk, &[]);
                self.fb.switch_to_block(cont_blk);
                self.clear_block_cache();
                self.emit_mark_osr_progress();
                None
            }
            ir::Opcode::Opaque(Op::VarSet(idx)) => {
                let sym_bits = self.emit_load_const_slot(*idx);
                let val = self.emit_as_tagged(inst.args[0])?;
                let rt = self.rt_val();
                let h = self.helpers.varset.expect("varset helper declared");
                let call = self.fb.ins().call(h, &[rt, sym_bits, val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                let slow_blk = self.fb.create_block();
                let cont_blk = self.fb.create_block();
                self.fb.set_cold_block(slow_blk);
                self.fb.ins().brif(failed, slow_blk, &[], cont_blk, &[]);
                self.fb.switch_to_block(slow_blk);
                let _ = self.emit_call_op(
                    inst_id,
                    inst.pc,
                    1,
                    &inst.args[..1],
                    None,
                    CALL_KIND_VARSET,
                    Some(sym_bits),
                )?;
                self.fb.ins().jump(cont_blk, &[]);
                self.fb.switch_to_block(cont_blk);
                self.clear_block_cache();
                self.emit_mark_osr_progress();
                None
            }
            ir::Opcode::Opaque(Op::VarBind(idx)) => {
                let sym_bits = self.emit_load_const_slot(*idx);
                let val = self.emit_as_tagged(inst.args[0])?;
                let rt = self.rt_val();
                let h = self.helpers.varbind.expect("varbind helper declared");
                let call = self.fb.ins().call(h, &[rt, sym_bits, val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                let slow_blk = self.fb.create_block();
                let cont_blk = self.fb.create_block();
                self.fb.set_cold_block(slow_blk);
                self.fb.ins().brif(failed, slow_blk, &[], cont_blk, &[]);
                self.fb.switch_to_block(slow_blk);
                let _ = self.emit_call_op(
                    inst_id,
                    inst.pc,
                    1,
                    &inst.args[..1],
                    None,
                    CALL_KIND_VARBIND,
                    Some(sym_bits),
                )?;
                self.fb.ins().jump(cont_blk, &[]);
                self.fb.switch_to_block(cont_blk);
                self.clear_block_cache();
                self.emit_mark_osr_progress();
                None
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
        let rt = self.rt_val();
        let poll_ptr = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_POLL_WORD_PTR,
        );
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

        // Cold poll block: spill live heap roots (no-op on `use_home_slots`)
        // and invoke the poll trampoline with `UserStackMap`.
        self.fb.switch_to_block(cold_poll);
        let roots = self
            .poll_roots
            .get(&inst_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        self.spill_roots_before_safepoint(roots);

        // Pre-allocate this poll's `deopt_id` so we can tag the poll `call`
        // with `SourceLoc::new(poll_deopt_id)` and bind each `SafepointEntry`
        // 1-to-1 to its exact `DeoptDesc` (`R3`).
        let poll_deopt_id = frame.map(|_| self.alloc_deopt_id());

        let sp = self.fb.ins().get_stack_pointer(types::I64);
        let call_inst = self.fb.ins().call(self.poll_ref, &[rt, sp]);
        if let Some(id) = poll_deopt_id {
            self.fb.func.set_srcloc(call_inst, SourceLoc::new(id));
        }
        self.attach_safepoint_stack_map(call_inst, roots);

        // Reload roots (write-back safe across moving GC; on `use_home_slots`
        // clears the per-block cache so subsequent uses reload lazily).
        self.reload_roots_after_safepoint(roots);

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
            let rt_val = self.rt_val();
            emit_deopt_return(self.fb, rt_val, 0, DeoptReason::Fallback, &[]);
        }

        self.fb.switch_to_block(hot_cont);
        self.clear_block_cache();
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
                let kind = match op {
                    Op::Add1 => ArithGenericKind::Add1,
                    Op::Sub1 => ArithGenericKind::Sub1,
                    Op::Negate => ArithGenericKind::Negate,
                    _ => unreachable!(),
                };
                if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. })
                    || matches!(out, ir::Rep::RawInt | ir::Rep::TaggedFix)
                {
                    let a = self.require_fixnum_raw(args[0], frame)?;
                    let raw = match op {
                        Op::Add1 => self.fb.ins().iadd_imm(a, 1),
                        Op::Sub1 => self.fb.ins().iadd_imm(a, -1),
                        Op::Negate => self.fb.ins().ineg(a),
                        _ => unreachable!(),
                    };
                    self.emit_fixnum_range_guard(raw, frame)?;
                    self.emit_from_raw_int(raw, out)
                } else {
                    let a_val = self.emit_as_tagged(args[0])?;
                    let is_fix = self.emit_is_fixnum(a_val);
                    let fast_blk = self.fb.create_block();
                    let slow_blk = self.fb.create_block();
                    let merge_blk = self.fb.create_block();
                    self.fb.set_cold_block(slow_blk);
                    self.fb.append_block_param(merge_blk, types::I64);
                    self.fb.ins().brif(is_fix, fast_blk, &[], slow_blk, &[]);

                    let saved_cache = self.save_block_cache();
                    self.fb.switch_to_block(fast_blk);
                    let a_raw = self.fb.ins().sshr_imm(a_val, i64::from(FIXNUM_SHIFT));
                    let raw = match op {
                        Op::Add1 => self.fb.ins().iadd_imm(a_raw, 1),
                        Op::Sub1 => self.fb.ins().iadd_imm(a_raw, -1),
                        Op::Negate => self.fb.ins().ineg(a_raw),
                        _ => unreachable!(),
                    };
                    let too_hi = self.fb.ins().icmp_imm(
                        IntCC::SignedGreaterThan,
                        raw,
                        TaggedValue::MOST_POSITIVE_FIXNUM,
                    );
                    let too_lo = self.fb.ins().icmp_imm(
                        IntCC::SignedLessThan,
                        raw,
                        TaggedValue::MOST_NEGATIVE_FIXNUM,
                    );
                    let ovf = self.fb.ins().bor(too_hi, too_lo);
                    let tagged = emit_tag_fixnum(self.fb, raw);
                    self.fb
                        .ins()
                        .brif(ovf, slow_blk, &[], merge_blk, &[BlockArg::Value(tagged)]);
                    self.restore_block_cache(saved_cache);

                    self.fb.switch_to_block(slow_blk);
                    let rt = self.rt_val();
                    let h = self
                        .helpers
                        .arith_generic
                        .expect("arith_generic helper declared");
                    let k = self.fb.ins().iconst(types::I64, kind as i64);
                    let zero = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                    let call = self.fb.ins().call(h, &[rt, k, a_val, zero]);
                    let status = self.fb.inst_results(call)[0];
                    let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                    self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                    let slow_res = self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        rt,
                        OwnerRuntimeV2::OFF_HELPER_OUT,
                    );
                    self.fb.ins().jump(merge_blk, &[BlockArg::Value(slow_res)]);
                    self.restore_block_cache(saved_cache);

                    self.fb.switch_to_block(merge_blk);
                    let merged = self.fb.block_params(merge_blk)[0];
                    self.emit_tagged_for_rep(merged, out)
                }
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem | Op::Max | Op::Min => {
                let kind = match op {
                    Op::Add => ArithGenericKind::Add,
                    Op::Sub => ArithGenericKind::Sub,
                    Op::Mul => ArithGenericKind::Mul,
                    Op::Div => ArithGenericKind::Div,
                    Op::Rem => ArithGenericKind::Rem,
                    Op::Max => ArithGenericKind::Max,
                    Op::Min => ArithGenericKind::Min,
                    _ => unreachable!(),
                };
                if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. })
                    || matches!(out, ir::Rep::RawInt | ir::Rep::TaggedFix)
                {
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
                } else {
                    let a_val = self.emit_as_tagged(args[0])?;
                    let b_val = self.emit_as_tagged(args[1])?;
                    let a_xor = self.fb.ins().bxor_imm(a_val, FIXNUM_CHECK_VALUE as i64);
                    let b_xor = self.fb.ins().bxor_imm(b_val, FIXNUM_CHECK_VALUE as i64);
                    let any_bad = self.fb.ins().bor(a_xor, b_xor);
                    let masked = self.fb.ins().band_imm(any_bad, FIXNUM_CHECK_MASK as i64);
                    let both_fix = self.fb.ins().icmp_imm(IntCC::Equal, masked, 0);

                    let fast_blk = self.fb.create_block();
                    let slow_blk = self.fb.create_block();
                    let merge_blk = self.fb.create_block();
                    self.fb.set_cold_block(slow_blk);
                    self.fb.append_block_param(merge_blk, types::I64);
                    self.fb.ins().brif(both_fix, fast_blk, &[], slow_blk, &[]);

                    let saved_cache = self.save_block_cache();
                    self.fb.switch_to_block(fast_blk);
                    let a = self.fb.ins().sshr_imm(a_val, i64::from(FIXNUM_SHIFT));
                    let b = self.fb.ins().sshr_imm(b_val, i64::from(FIXNUM_SHIFT));
                    match op {
                        Op::Add | Op::Sub => {
                            let r = if *op == Op::Add {
                                self.fb.ins().iadd(a, b)
                            } else {
                                self.fb.ins().isub(a, b)
                            };
                            let too_hi = self.fb.ins().icmp_imm(
                                IntCC::SignedGreaterThan,
                                r,
                                TaggedValue::MOST_POSITIVE_FIXNUM,
                            );
                            let too_lo = self.fb.ins().icmp_imm(
                                IntCC::SignedLessThan,
                                r,
                                TaggedValue::MOST_NEGATIVE_FIXNUM,
                            );
                            let ovf = self.fb.ins().bor(too_hi, too_lo);
                            let tagged = emit_tag_fixnum(self.fb, r);
                            self.fb.ins().brif(
                                ovf,
                                slow_blk,
                                &[],
                                merge_blk,
                                &[BlockArg::Value(tagged)],
                            );
                        }
                        Op::Mul => {
                            let (lo, ovf1) = self.fb.ins().smul_overflow(a, b);
                            let too_hi = self.fb.ins().icmp_imm(
                                IntCC::SignedGreaterThan,
                                lo,
                                TaggedValue::MOST_POSITIVE_FIXNUM,
                            );
                            let too_lo = self.fb.ins().icmp_imm(
                                IntCC::SignedLessThan,
                                lo,
                                TaggedValue::MOST_NEGATIVE_FIXNUM,
                            );
                            let ovf2 = self.fb.ins().bor(too_hi, too_lo);
                            let ovf = self.fb.ins().bor(ovf1, ovf2);
                            let tagged = emit_tag_fixnum(self.fb, lo);
                            self.fb.ins().brif(
                                ovf,
                                slow_blk,
                                &[],
                                merge_blk,
                                &[BlockArg::Value(tagged)],
                            );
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
                            let div_blk = self.fb.create_block();
                            self.fb.ins().brif(bad, slow_blk, &[], div_blk, &[]);
                            self.fb.switch_to_block(div_blk);
                            let q = self.fb.ins().sdiv(a, b);
                            let tagged = emit_tag_fixnum(self.fb, q);
                            self.fb.ins().jump(merge_blk, &[BlockArg::Value(tagged)]);
                        }
                        Op::Rem => {
                            let is_zero = self.fb.ins().icmp_imm(IntCC::Equal, b, 0);
                            let rem_blk = self.fb.create_block();
                            self.fb.ins().brif(is_zero, slow_blk, &[], rem_blk, &[]);
                            self.fb.switch_to_block(rem_blk);
                            let r = self.fb.ins().srem(a, b);
                            let tagged = emit_tag_fixnum(self.fb, r);
                            self.fb.ins().jump(merge_blk, &[BlockArg::Value(tagged)]);
                        }
                        Op::Max => {
                            let gt = self.fb.ins().icmp(IntCC::SignedGreaterThan, a, b);
                            let res = self.fb.ins().select(gt, a_val, b_val);
                            self.fb.ins().jump(merge_blk, &[BlockArg::Value(res)]);
                        }
                        Op::Min => {
                            let lt = self.fb.ins().icmp(IntCC::SignedLessThan, a, b);
                            let res = self.fb.ins().select(lt, a_val, b_val);
                            self.fb.ins().jump(merge_blk, &[BlockArg::Value(res)]);
                        }
                        _ => unreachable!(),
                    }
                    self.restore_block_cache(saved_cache);

                    self.fb.switch_to_block(slow_blk);
                    let rt = self.rt_val();
                    let h = self
                        .helpers
                        .arith_generic
                        .expect("arith_generic helper declared");
                    let k = self.fb.ins().iconst(types::I64, kind as i64);
                    let call = self.fb.ins().call(h, &[rt, k, a_val, b_val]);
                    let status = self.fb.inst_results(call)[0];
                    let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                    self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                    let slow_res = self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        rt,
                        OwnerRuntimeV2::OFF_HELPER_OUT,
                    );
                    self.fb.ins().jump(merge_blk, &[BlockArg::Value(slow_res)]);
                    self.restore_block_cache(saved_cache);

                    self.fb.switch_to_block(merge_blk);
                    let merged = self.fb.block_params(merge_blk)[0];
                    self.emit_tagged_for_rep(merged, out)
                }
            }
            Op::Eqlsign | Op::Lss | Op::Gtr | Op::Leq | Op::Geq => {
                let (cc, kind) = match op {
                    Op::Eqlsign => (IntCC::Equal, ArithGenericKind::NumEq),
                    Op::Lss => (IntCC::SignedLessThan, ArithGenericKind::Lt),
                    Op::Gtr => (IntCC::SignedGreaterThan, ArithGenericKind::Gt),
                    Op::Leq => (IntCC::SignedLessThanOrEqual, ArithGenericKind::Le),
                    Op::Geq => (IntCC::SignedGreaterThanOrEqual, ArithGenericKind::Ge),
                    _ => unreachable!(),
                };
                if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. }) {
                    let a = self.require_fixnum_raw(args[0], frame)?;
                    let b = self.require_fixnum_raw(args[1], frame)?;
                    let flag = self.fb.ins().icmp(cc, a, b);
                    return Ok(Some(self.emit_bool_for_rep(flag, out)));
                }
                let a_val = self.emit_as_tagged(args[0])?;
                let b_val = self.emit_as_tagged(args[1])?;
                let a_xor = self.fb.ins().bxor_imm(a_val, FIXNUM_CHECK_VALUE as i64);
                let b_xor = self.fb.ins().bxor_imm(b_val, FIXNUM_CHECK_VALUE as i64);
                let any_bad = self.fb.ins().bor(a_xor, b_xor);
                let masked = self.fb.ins().band_imm(any_bad, FIXNUM_CHECK_MASK as i64);
                let both_fix = self.fb.ins().icmp_imm(IntCC::Equal, masked, 0);

                let fast_blk = self.fb.create_block();
                let slow_blk = self.fb.create_block();
                let merge_blk = self.fb.create_block();
                self.fb.set_cold_block(slow_blk);
                self.fb.append_block_param(merge_blk, types::I8);
                self.fb.ins().brif(both_fix, fast_blk, &[], slow_blk, &[]);

                let saved_cache = self.save_block_cache();
                self.fb.switch_to_block(fast_blk);
                // Signed comparison on tagged fixnums preserves exact numeric
                // order because fixnums share identical low tag bits (`0b10`)
                // and occupy the signed upper 62 bits.
                let fast_flag = self.fb.ins().icmp(cc, a_val, b_val);
                self.fb.ins().jump(merge_blk, &[BlockArg::Value(fast_flag)]);
                self.restore_block_cache(saved_cache);

                self.fb.switch_to_block(slow_blk);
                let rt = self.rt_val();
                let h = self
                    .helpers
                    .arith_generic
                    .expect("arith_generic helper declared");
                let k = self.fb.ins().iconst(types::I64, kind as i64);
                let call = self.fb.ins().call(h, &[rt, k, a_val, b_val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                let slow_res = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_HELPER_OUT,
                );
                let slow_flag =
                    self.fb
                        .ins()
                        .icmp_imm(IntCC::NotEqual, slow_res, Value::NIL.bits() as i64);
                self.fb.ins().jump(merge_blk, &[BlockArg::Value(slow_flag)]);
                self.restore_block_cache(saved_cache);

                self.fb.switch_to_block(merge_blk);
                let flag = self.fb.block_params(merge_blk)[0];
                self.emit_bool_for_rep(flag, out)
            }
            Op::Aref => {
                let offs = jit_layout::heap::plain_array_offsets()
                    .ok_or(ParallelCompileError::AbiLayout)?;
                let arr = self.emit_as_tagged(args[0])?;
                let idx_val = self.emit_as_tagged(args[1])?;
                let is_fix = self.emit_is_fixnum(idx_val);
                let is_vec = self.emit_veclike_tag_eq(arr, VecLikeType::Vector);
                let is_rec = self.emit_veclike_tag_eq(arr, VecLikeType::Record);
                let is_plain = self.fb.ins().bor(is_vec, is_rec);
                let fast_ok = self.fb.ins().band(is_fix, is_plain);

                let fast_blk = self.fb.create_block();
                let load_blk = self.fb.create_block();
                let slow_blk = self.fb.create_block();
                let merge_blk = self.fb.create_block();
                self.fb.set_cold_block(slow_blk);
                self.fb.append_block_param(merge_blk, types::I64);
                self.fb.ins().brif(fast_ok, fast_blk, &[], slow_blk, &[]);

                let saved_cache = self.save_block_cache();
                self.fb.switch_to_block(fast_blk);
                let idx = self.fb.ins().sshr_imm(idx_val, i64::from(FIXNUM_SHIFT));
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
                self.fb.ins().brif(bad, slow_blk, &[], load_blk, &[]);

                self.fb.switch_to_block(load_blk);
                let slots =
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), ptr, offs.slots);
                let byte_off = self.fb.ins().ishl_imm(idx, offs.element_shift);
                let elem_ptr = self.fb.ins().iadd(slots, byte_off);
                let elem = self
                    .fb
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), elem_ptr, 0);
                self.fb.ins().jump(merge_blk, &[BlockArg::Value(elem)]);
                self.restore_block_cache(saved_cache);

                self.fb.switch_to_block(slow_blk);
                let rt = self.rt_val();
                let h = self.helpers.aref_slow.expect("aref_slow helper declared");
                let call = self.fb.ins().call(h, &[rt, arr, idx_val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                let slow_elem = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_HELPER_OUT,
                );
                self.fb.ins().jump(merge_blk, &[BlockArg::Value(slow_elem)]);
                self.restore_block_cache(saved_cache);

                self.fb.switch_to_block(merge_blk);
                let res_val = self.fb.block_params(merge_blk)[0];
                self.emit_tagged_for_rep(res_val, out)
            }
            Op::Aset => {
                let vec = self.use_val(args[0]);
                let idx = self.require_fixnum_raw(args[1], frame)?;
                let item = self.emit_as_tagged(args[2])?;
                let rt = self.rt_val();
                let av_ref = self
                    .helpers
                    .aset_vector
                    .expect("Aset helper declared when needs_world_heap");
                let call = self.fb.ins().call(av_ref, &[rt, vec, idx, item]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                self.emit_tagged_for_rep(item, out)
            }
            Op::Cons => {
                let car = self.emit_as_tagged(args[0])?;
                let cdr = self.emit_as_tagged(args[1])?;
                let cons = self.emit_alloc_cons_words(car, cdr);
                self.emit_tagged_for_rep(cons, out)
            }
            Op::List(n) => {
                let count = usize::from(*n);
                let mut acc = self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                for &arg in args[..count].iter().rev() {
                    let car = self.emit_as_tagged(arg)?;
                    acc = self.emit_alloc_cons_words(car, acc);
                }
                self.emit_tagged_for_rep(acc, out)
            }
            Op::Setcar => {
                let newcar = self.emit_setcar_or_setcdr(args[0], args[1], false, frame)?;
                self.emit_tagged_for_rep(newcar, out)
            }
            Op::Setcdr => {
                let newcdr = self.emit_setcar_or_setcdr(args[0], args[1], true, frame)?;
                self.emit_tagged_for_rep(newcdr, out)
            }
            Op::Length => {
                let seq = self.emit_as_tagged(args[0])?;
                let h = self.helpers.length.expect("length helper declared");
                let v = self.emit_helper_call_1(h, seq, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Nth => {
                let n = self.emit_as_tagged(args[0])?;
                let list = self.emit_as_tagged(args[1])?;
                let h = self.helpers.nth.expect("nth helper declared");
                let v = self.emit_helper_call_2(h, n, list, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Nthcdr => {
                let n = self.emit_as_tagged(args[0])?;
                let list = self.emit_as_tagged(args[1])?;
                let h = self.helpers.nthcdr.expect("nthcdr helper declared");
                let v = self.emit_helper_call_2(h, n, list, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Memq => {
                let elt = self.emit_as_tagged(args[0])?;
                let list = self.emit_as_tagged(args[1])?;
                let h = self.helpers.memq.expect("memq helper declared");
                let v = self.emit_helper_call_2(h, elt, list, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Assq => {
                let key = self.emit_as_tagged(args[0])?;
                let alist = self.emit_as_tagged(args[1])?;
                let h = self.helpers.assq.expect("assq helper declared");
                let v = self.emit_helper_call_2(h, key, alist, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Equal => {
                let a = self.emit_as_tagged(args[0])?;
                let b = self.emit_as_tagged(args[1])?;
                let h = self.helpers.equal.expect("equal helper declared");
                let v = self.emit_helper_call_2(h, a, b, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::StringEqual => {
                let a = self.emit_as_tagged(args[0])?;
                let b = self.emit_as_tagged(args[1])?;
                let h = self
                    .helpers
                    .string_equal
                    .expect("string_equal helper declared");
                let v = self.emit_helper_call_2(h, a, b, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::StringLessp => {
                let a = self.emit_as_tagged(args[0])?;
                let b = self.emit_as_tagged(args[1])?;
                let h = self
                    .helpers
                    .string_lessp
                    .expect("string_lessp helper declared");
                let v = self.emit_helper_call_2(h, a, b, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Nconc => {
                let a = self.emit_as_tagged(args[0])?;
                let b = self.emit_as_tagged(args[1])?;
                let h = self.helpers.nconc.expect("nconc helper declared");
                let v = self.emit_helper_call_2(h, a, b, frame)?;
                self.emit_mark_osr_progress();
                self.emit_tagged_for_rep(v, out)
            }
            Op::Get => {
                let sym = self.emit_as_tagged(args[0])?;
                let prop = self.emit_as_tagged(args[1])?;
                let h = self.helpers.get.expect("get helper declared");
                let v = self.emit_helper_call_2(h, sym, prop, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::SymbolFunction => {
                let sym = self.emit_as_tagged(args[0])?;
                let h = self
                    .helpers
                    .symbol_function
                    .expect("symbol_function helper declared");
                let v = self.emit_helper_call_1(h, sym, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::SymbolValue => {
                let sym = self.emit_as_tagged(args[0])?;
                let h = self
                    .helpers
                    .symbol_value
                    .expect("symbol_value helper declared");
                let v = self.emit_helper_call_1(h, sym, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::VarRef(idx) => {
                let v = if let Some(&sym_id) = self.inline_varref_syms.get(idx) {
                    let sym_bits = self
                        .fb
                        .ins()
                        .iconst(types::I64, Value::from_sym_id(sym_id).bits() as i64);
                    self.emit_inline_varref(sym_id, sym_bits, frame)?
                } else {
                    let sym_bits = self.emit_load_const_slot(*idx);
                    let h = self.helpers.varref.expect("varref helper declared");
                    self.emit_helper_call_1(h, sym_bits, frame)?
                };
                self.emit_tagged_for_rep(v, out)
            }
            Op::VarSet(idx) => {
                let sym_bits = self.emit_load_const_slot(*idx);
                let val = self.emit_as_tagged(args[0])?;
                let h = self.helpers.varset.expect("varset helper declared");
                self.emit_varset_words(h, sym_bits, val, frame)?;
                return Ok(None);
            }
            Op::VarBind(idx) => {
                let sym_bits = self.emit_load_const_slot(*idx);
                let val = self.emit_as_tagged(args[0])?;
                let h = self.helpers.varbind.expect("varbind helper declared");
                self.emit_varset_words(h, sym_bits, val, frame)?;
                return Ok(None);
            }
            Op::SaveCurrentBuffer => {
                let rt = self.rt_val();
                let h = self
                    .helpers
                    .save_current_buffer
                    .expect("save_current_buffer helper declared");
                let call = self.fb.ins().call(h, &[rt]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::SaveExcursion => {
                let rt = self.rt_val();
                let h = self
                    .helpers
                    .save_excursion
                    .expect("save_excursion helper declared");
                let call = self.fb.ins().call(h, &[rt]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::SaveRestriction => {
                let rt = self.rt_val();
                let h = self
                    .helpers
                    .save_restriction
                    .expect("save_restriction helper declared");
                let call = self.fb.ins().call(h, &[rt]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::UnwindProtectPop => {
                let cleanup = self.emit_as_tagged(args[0])?;
                let rt = self.rt_val();
                let h = self
                    .helpers
                    .unwind_protect_pop
                    .expect("unwind_protect_pop helper declared");
                let call = self.fb.ins().call(h, &[rt, cleanup]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::PushCatch(target) => {
                let tag = self.emit_as_tagged(args[0])?;
                let stack_len = frame.map_or(0, |fid| {
                    self.func.frames[fid.index()].stack.len().saturating_sub(1)
                });
                let rt = self.rt_val();
                let target_val = self.fb.ins().iconst(types::I64, i64::from(*target));
                let sl_val = self.fb.ins().iconst(types::I64, stack_len as i64);
                let h = self.helpers.push_catch.expect("push_catch helper declared");
                let call = self.fb.ins().call(h, &[rt, tag, target_val, sl_val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::PushConditionCase(target) => {
                let conds = self
                    .fb
                    .ins()
                    .iconst(types::I64, Value::symbol("error").bits() as i64);
                let stack_len = frame.map_or(0, |fid| self.func.frames[fid.index()].stack.len());
                let rt = self.rt_val();
                let target_val = self.fb.ins().iconst(types::I64, i64::from(*target));
                let sl_val = self.fb.ins().iconst(types::I64, stack_len as i64);
                let h = self
                    .helpers
                    .push_condition_case
                    .expect("push_condition_case helper declared");
                let call = self.fb.ins().call(h, &[rt, conds, target_val, sl_val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::PushConditionCaseRaw(target) => {
                let conds = self.emit_as_tagged(args[0])?;
                let stack_len = frame.map_or(0, |fid| {
                    self.func.frames[fid.index()].stack.len().saturating_sub(1)
                });
                let rt = self.rt_val();
                let target_val = self.fb.ins().iconst(types::I64, i64::from(*target));
                let sl_val = self.fb.ins().iconst(types::I64, stack_len as i64);
                let h = self
                    .helpers
                    .push_condition_case
                    .expect("push_condition_case helper declared");
                let call = self.fb.ins().call(h, &[rt, conds, target_val, sl_val]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::PopHandler => {
                let rt = self.rt_val();
                let h = self
                    .helpers
                    .pop_handler
                    .expect("pop_handler helper declared");
                let call = self.fb.ins().call(h, &[rt]);
                let status = self.fb.inst_results(call)[0];
                let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
                self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
                self.emit_mark_osr_progress();
                return Ok(None);
            }
            Op::Throw => {
                let fid = frame.ok_or_else(|| {
                    ParallelCompileError::Define("Op::Throw missing deopt frame".into())
                })?;
                self.emit_deopt_here(fid, DeoptReason::NonLocalControl)?;
                let dead_blk = self.fb.create_block();
                self.fb.set_cold_block(dead_blk);
                self.fb.switch_to_block(dead_blk);
                return Ok(None);
            }
            Op::Elt => {
                let seq = self.emit_as_tagged(args[0])?;
                let idx = self.emit_as_tagged(args[1])?;
                let h = self.helpers.elt.expect("elt helper declared");
                let v = self.emit_helper_call_2(h, seq, idx, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Nreverse => {
                let x = self.emit_as_tagged(args[0])?;
                let h = self.helpers.nreverse.expect("nreverse helper declared");
                let v = self.emit_helper_call_1(h, x, frame)?;
                self.emit_mark_osr_progress();
                self.emit_tagged_for_rep(v, out)
            }
            Op::Member => {
                let elt = self.emit_as_tagged(args[0])?;
                let list = self.emit_as_tagged(args[1])?;
                let h = self.helpers.member.expect("member helper declared");
                let v = self.emit_helper_call_2(h, elt, list, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Substring => {
                let s = self.emit_as_tagged(args[0])?;
                let from = self.emit_as_tagged(args[1])?;
                let to = self.emit_as_tagged(args[2])?;
                let h = self.helpers.substring.expect("substring helper declared");
                let v = self.emit_helper_call_3(h, s, from, to, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            Op::Set => {
                let sym = self.emit_as_tagged(args[0])?;
                let val = self.emit_as_tagged(args[1])?;
                let h = self.helpers.varset.expect("varset helper declared");
                self.emit_varset_words(h, sym, val, frame)?;
                self.emit_tagged_for_rep(val, out)
            }
            Op::Put => {
                let sym = self.emit_as_tagged(args[0])?;
                let prop = self.emit_as_tagged(args[1])?;
                let val = self.emit_as_tagged(args[2])?;
                let h = self.helpers.put.expect("put helper declared");
                let v = self.emit_helper_call_3(h, sym, prop, val, frame)?;
                self.emit_mark_osr_progress();
                self.emit_tagged_for_rep(v, out)
            }
            Op::Concat(n) => {
                let nargs = *n as usize;
                let args_ptr = if nargs == 0 {
                    self.fb.ins().iconst(types::I64, 0)
                } else {
                    let slot = self.fb.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        (nargs * 8) as u32,
                        3,
                    ));
                    for (i, &arg) in args.iter().take(nargs).enumerate() {
                        let v = self.emit_as_tagged(arg)?;
                        self.fb
                            .ins()
                            .stack_store(types::I64, v, slot, (i * 8) as i32);
                    }
                    self.fb.ins().stack_addr(types::I64, slot, 0)
                };
                let n_val = self.fb.ins().iconst(types::I64, nargs as i64);
                let h = self.helpers.concat.expect("concat helper declared");
                let v = self.emit_helper_call_2(h, args_ptr, n_val, frame)?;
                self.emit_tagged_for_rep(v, out)
            }
            other => {
                return Err(ParallelCompileError::Define(format!(
                    "unsupported opaque op {other:?}"
                )));
            }
        };
        Ok(Some(val))
    }

    fn emit_mark_osr_progress(&mut self) {
        if matches!(self.entry_kind, CompiledEntryKind::OsrEntry { .. }) {
            let rt_ptr = self.rt_val();
            let one = self.fb.ins().iconst(types::I32, 1);
            self.fb.ins().store(
                MemFlagsData::trusted(),
                one,
                rt_ptr,
                OwnerRuntimeV2::OFF_OSR_PROGRESS,
            );
        }
    }

    fn emit_tagged_for_rep(&mut self, tagged: ClifValue, rep: ir::Rep) -> ClifValue {
        match rep {
            ir::Rep::Bool => {
                self.fb
                    .ins()
                    .icmp_imm(IntCC::NotEqual, tagged, Value::NIL.bits() as i64)
            }
            ir::Rep::Tagged | ir::Rep::TaggedFix => tagged,
            ir::Rep::RawInt => self.fb.ins().sshr_imm(tagged, i64::from(FIXNUM_SHIFT)),
            other => unreachable!("unexpected tagged output rep {other:?}"),
        }
    }

    fn emit_inlined_pure_subr(
        &mut self,
        subr: InlinedPureSubr,
        args: &[ir::Value],
        out_rep: Option<ir::Rep>,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let out = out_rep.unwrap_or(ir::Rep::Tagged);
        // When this function contains arbitrary calls or polls, re-verify the
        // pure-subr guard byte on `rt` (updated in `refresh_after_transition`)
        // so mid-activation `fset`/`advice-add` deopts cleanly before the subr.
        if self.has_transitions {
            let rt = self.rt_val();
            let ok = self.fb.ins().load(
                types::I8,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_PURE_SUBR_GUARD_OK,
            );
            self.guard_require(ok, frame, DeoptReason::TypeOrOverflow)?;
        }
        match subr {
            InlinedPureSubr::Recordp => {
                let x = self.emit_as_tagged(args[1])?;
                let flag = self.emit_veclike_tag_eq(x, VecLikeType::Record);
                Ok(self.emit_bool_for_rep(flag, out))
            }
            InlinedPureSubr::SymbolWithPosP => {
                let x = self.emit_as_tagged(args[1])?;
                let flag = self.emit_veclike_tag_eq(x, VecLikeType::SymbolWithPos);
                Ok(self.emit_bool_for_rep(flag, out))
            }
            InlinedPureSubr::Vectorp => {
                let x = self.emit_as_tagged(args[1])?;
                let flag = self.emit_veclike_tag_eq(x, VecLikeType::Vector);
                Ok(self.emit_bool_for_rep(flag, out))
            }
            InlinedPureSubr::ByteCodeFunctionP => {
                let x = self.emit_as_tagged(args[1])?;
                let flag = self.emit_veclike_tag_eq(x, VecLikeType::ByteCode);
                Ok(self.emit_bool_for_rep(flag, out))
            }
            InlinedPureSubr::TypeOf => {
                let x = self.emit_as_tagged(args[1])?;
                let h = self.helpers.type_of.expect("type_of helper declared");
                let v = self.emit_helper_call_1(h, x, frame)?;
                Ok(self.emit_tagged_for_rep(v, out))
            }
            InlinedPureSubr::ClTypeOf => {
                let x = self.emit_as_tagged(args[1])?;
                let h = self.helpers.cl_type_of.expect("cl_type_of helper declared");
                let v = self.emit_helper_call_1(h, x, frame)?;
                Ok(self.emit_tagged_for_rep(v, out))
            }
            InlinedPureSubr::Fboundp => {
                let x = self.emit_as_tagged(args[1])?;
                let h = self.helpers.fboundp.expect("fboundp helper declared");
                let v = self.emit_helper_call_1(h, x, frame)?;
                Ok(self.emit_tagged_for_rep(v, out))
            }
            InlinedPureSubr::PlistGet => {
                let plist = self.emit_as_tagged(args[1])?;
                let prop = self.emit_as_tagged(args[2])?;
                let h = self.helpers.plist_get.expect("plist_get helper declared");
                let v = self.emit_helper_call_2(h, plist, prop, frame)?;
                Ok(self.emit_tagged_for_rep(v, out))
            }
            InlinedPureSubr::Gethash => {
                let key = self.emit_as_tagged(args[1])?;
                let table = self.emit_as_tagged(args[2])?;
                let default = if args.len() >= 4 {
                    self.emit_as_tagged(args[3])?
                } else {
                    self.fb.ins().iconst(types::I64, Value::NIL.bits() as i64)
                };
                let h = self.helpers.gethash.expect("gethash helper declared");
                let v = self.emit_helper_call_3(h, key, table, default, frame)?;
                Ok(self.emit_tagged_for_rep(v, out))
            }
        }
    }

    fn emit_load_const_slot(&mut self, idx: u16) -> ClifValue {
        let consts_ptr = self.consts_ptr_val();
        self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            consts_ptr,
            i32::from(idx) * 8,
        )
    }

    fn emit_inline_varref(
        &mut self,
        sym_id: neovm_value::intern::SymId,
        sym_bits: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        use neovm_value::symbol::{
            LISP_SYMBOL_FLAGS_OFFSET, LISP_SYMBOL_SIZE, LISP_SYMBOL_VAL_OFFSET,
            OBARRAY_CHUNK_BITS, OBARRAY_CHUNK_SLOTS, OBARRAY_JIT_LEN_OFFSET,
            OBARRAY_JIT_SPINE_OFFSET, SYMBOL_FLAGS_REDIRECT_MASK,
        };
        let obarray_off = std::mem::offset_of!(crate::emacs_core::eval::Context, obarray) as i64;
        let sym_raw = sym_id.to_raw() as usize;
        let chunk_off = ((sym_raw >> OBARRAY_CHUNK_BITS) * 8) as i32;
        let cell_off = ((sym_raw & (OBARRAY_CHUNK_SLOTS - 1)) * LISP_SYMBOL_SIZE) as i32;
        let refuse_nil = neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(sym_id)
            .is_some()
            || neovm_value::intern::resolve_sym(sym_id) == "quit-flag";

        let rt = self.rt_val();
        let saved_cache = self.save_block_cache();
        let slow_blk = self.fb.create_block();
        self.fb.set_cold_block(slow_blk);
        let cont_blk = self.fb.create_block();
        self.fb.append_block_param(cont_blk, types::I64);

        let ctx_ptr = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_WORLD_CTX,
        );
        let has_ctx = self.fb.ins().icmp_imm(IntCC::NotEqual, ctx_ptr, 0);
        let check_len_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(has_ctx, check_len_blk, &[], slow_blk, &[]);

        self.fb.switch_to_block(check_len_blk);
        let obarray = self.fb.ins().iadd_imm(ctx_ptr, obarray_off);
        let len = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            obarray,
            OBARRAY_JIT_LEN_OFFSET as i32,
        );
        let in_range = self
            .fb
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, len, sym_raw as i64);
        let cell_blk = self.fb.create_block();
        self.fb
            .ins()
            .brif(in_range, cell_blk, &[], slow_blk, &[]);

        self.fb.switch_to_block(cell_blk);
        let spine = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            obarray,
            OBARRAY_JIT_SPINE_OFFSET as i32,
        );
        let chunk = self
            .fb
            .ins()
            .load(types::I64, MemFlagsData::trusted(), spine, chunk_off);
        let flags = self.fb.ins().uload8(
            types::I64,
            MemFlagsData::trusted(),
            chunk,
            cell_off + LISP_SYMBOL_FLAGS_OFFSET as i32,
        );
        let redirect = self
            .fb
            .ins()
            .band_imm(flags, SYMBOL_FLAGS_REDIRECT_MASK as i64);
        let is_plain = self.fb.ins().icmp_imm(IntCC::Equal, redirect, 0);
        let val_blk = self.fb.create_block();
        self.fb.ins().brif(is_plain, val_blk, &[], slow_blk, &[]);

        self.fb.switch_to_block(val_blk);
        let val = self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            chunk,
            cell_off + LISP_SYMBOL_VAL_OFFSET as i32,
        );
        let is_unbound = self
            .fb
            .ins()
            .icmp_imm(IntCC::Equal, val, Value::UNBOUND.bits() as i64);
        let refused = if refuse_nil {
            let is_nil = self
                .fb
                .ins()
                .icmp_imm(IntCC::Equal, val, Value::NIL.bits() as i64);
            self.fb.ins().bor(is_unbound, is_nil)
        } else {
            is_unbound
        };
        self.fb
            .ins()
            .brif(refused, slow_blk, &[], cont_blk, &[BlockArg::Value(val)]);

        self.fb.switch_to_block(slow_blk);
        self.restore_block_cache(saved_cache);
        let helper = self
            .helpers
            .varref
            .expect("varref helper declared for inline varref fallback");
        let slow_val = self.emit_helper_call_1(helper, sym_bits, frame)?;
        self.fb
            .ins()
            .jump(cont_blk, &[BlockArg::Value(slow_val)]);

        self.fb.switch_to_block(cont_blk);
        self.restore_block_cache(saved_cache);
        Ok(self.fb.block_params(cont_blk)[0])
    }

    fn emit_helper_call_1(
        &mut self,
        helper: cranelift_codegen::ir::FuncRef,
        arg0: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let rt = self.rt_val();
        let call = self.fb.ins().call(helper, &[rt, arg0]);
        let status = self.fb.inst_results(call)[0];
        let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
        self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
        Ok(self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_HELPER_OUT,
        ))
    }

    fn emit_helper_call_2(
        &mut self,
        helper: cranelift_codegen::ir::FuncRef,
        arg0: ClifValue,
        arg1: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let rt = self.rt_val();
        let call = self.fb.ins().call(helper, &[rt, arg0, arg1]);
        let status = self.fb.inst_results(call)[0];
        let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
        self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
        Ok(self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_HELPER_OUT,
        ))
    }

    fn emit_helper_call_3(
        &mut self,
        helper: cranelift_codegen::ir::FuncRef,
        arg0: ClifValue,
        arg1: ClifValue,
        arg2: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let rt = self.rt_val();
        let call = self.fb.ins().call(helper, &[rt, arg0, arg1, arg2]);
        let status = self.fb.inst_results(call)[0];
        let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
        self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
        Ok(self.fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            rt,
            OwnerRuntimeV2::OFF_HELPER_OUT,
        ))
    }

    fn emit_varset_words(
        &mut self,
        helper: cranelift_codegen::ir::FuncRef,
        sym_bits: ClifValue,
        val: ClifValue,
        frame: Option<ir::FrameId>,
    ) -> Result<(), ParallelCompileError> {
        let rt = self.rt_val();
        let call = self.fb.ins().call(helper, &[rt, sym_bits, val]);
        let status = self.fb.inst_results(call)[0];
        let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
        self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
        self.emit_mark_osr_progress();
        Ok(())
    }

    fn emit_alloc_cons_words(&mut self, car: ClifValue, cdr: ClifValue) -> ClifValue {
        let rt = self.rt_val();
        let ac_ref = self
            .helpers
            .alloc_cons
            .expect("alloc_cons helper declared when needs_world_heap");
        let call = self.fb.ins().call(ac_ref, &[rt, car, cdr]);
        self.fb.inst_results(call)[0]
    }

    fn emit_setcar_or_setcdr(
        &mut self,
        cell_arg: ir::Value,
        val_arg: ir::Value,
        is_cdr: bool,
        frame: Option<ir::FrameId>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let cell = self.emit_as_tagged(cell_arg)?;
        let val = self.emit_as_tagged(val_arg)?;
        let rt = self.rt_val();
        let helper = if is_cdr {
            self.helpers
                .setcdr
                .expect("setcdr helper declared when needs_world_heap")
        } else {
            self.helpers
                .setcar
                .expect("setcar helper declared when needs_world_heap")
        };
        let call = self.fb.ins().call(helper, &[rt, cell, val]);
        let status = self.fb.inst_results(call)[0];
        let failed = self.fb.ins().icmp_imm(IntCC::NotEqual, status, 0);
        self.guard_deopt_if(failed, frame, DeoptReason::TypeOrOverflow)?;
        self.emit_mark_osr_progress();
        Ok(val)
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
                let rt = self.rt_val();
                let af_ref = self
                    .helpers
                    .alloc_float
                    .expect("alloc_float helper declared when needs_world_heap");
                let call = self.fb.ins().call(af_ref, &[rt, cv]);
                Ok(self.fb.inst_results(call)[0])
            }
            other => Err(ParallelCompileError::Define(format!(
                "cannot box argument rep {other:?} for Op::Call"
            ))),
        }
    }

    /// Lower `Op::Call(nargs)` with:
    /// - Fast path (`DirectCall`): when `direct_call_by_pc` assigned a slot and
    ///   `rt.direct_calls_ptr[slot].entry != 0`, invokes the call-free,
    ///   non-polling compiled leaf directly via `call_indirect` with ZERO
    ///   `UserStackMap` spills and ZERO VM/backtrace transitions (~15 insns).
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
        call_kind: u8,
        override_callee: Option<ClifValue>,
    ) -> Result<ClifValue, ParallelCompileError> {
        let rt = self.rt_val();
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
        let (callee_tagged, arg_slice) = if let Some(callee) = override_callee {
            (callee, &args[..nargs])
        } else {
            (self.emit_as_tagged(args[0])?, &args[1..=nargs])
        };
        let mut staged_args = Vec::with_capacity(nargs);
        for &a in arg_slice {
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

        let signal_deopt = self.func.insts[inst_id.index()].frame.and_then(|fid| {
            (self.func.frames[fid.index()].handlers > 0).then(|| {
                let blk = self.fb.create_block();
                self.fb.set_cold_block(blk);
                (blk, fid)
            })
        });
        let sig_target_blk = signal_deopt.map_or(self.signal_blk, |(blk, _)| blk);

        // Clear per-block cache before entering the call dispatch diamond so
        // direct-call / IC / general-call sibling blocks never leak non-dominating
        // `block_val_cache` or `block_consts_ptr` defs into one another.
        self.clear_block_cache();
        let direct_slot = if call_kind != CALL_KIND_NORMAL {
            None
        } else {
            self.direct_call_by_pc.get(&call_pc).copied()
        };
        let ic_slot_entry =
            if call_kind == CALL_KIND_NORMAL || call_kind == CALL_KIND_DIRECT_BUILTIN {
                self.ic_slot_by_pc.get(&call_pc).copied()
            } else {
                None
            };
        let mut dc_miss_target: Option<ClifBlock> = None;
        if let (Some(slot_idx), Some(sig_ref), Some(callee_deopt_slot), Some(resume_ref)) = (
            direct_slot,
            self.direct_call_sig_ref,
            self.callee_deopt_slot,
            self.resume_callee_deopt_ref,
        ) {
            self.fb.set_cold_block(general_blk);
            let miss_target = if ic_slot_entry.is_some() {
                let blk = self.fb.create_block();
                dc_miss_target = Some(blk);
                blk
            } else {
                general_blk
            };
            let dc_ptr = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_DIRECT_CALLS_PTR,
            );
            let dc_len = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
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
                .brif(table_ok, check_entry_blk, &[], miss_target, &[]);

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
            self.fb
                .ins()
                .brif(has_entry, direct_blk, &[], miss_target, &[]);

            // Hot DirectCall path: invoke call-free, non-polling leaf directly!
            //
            // Async-`C-g` granularity note: because a `DirectCall` target is a
            // bounded straight-line leaf (no backward edges, no internal calls)
            // and `populate_direct_calls` clears all direct-call entries
            // whenever `!ctx.maybe_quit_hot_ok()`, an asynchronous `C-g`
            // arriving mid-leaf executes at most one straight-line leaf before
            // the caller's next back-edge poll or call transition checks quit.
            self.fb.switch_to_block(direct_blk);
            // `S3'(a)`: Record that a native `DirectCall` executed before
            // invoking the leaf so a subsequent frameless or unresumable deopt
            // in the caller never falls back to pc 0 and re-runs side effects.
            let one_i64 = self.fb.ins().iconst(types::I64, 1);
            self.fb.ins().store(
                MemFlagsData::trusted(),
                one_i64,
                rt,
                OwnerRuntimeV2::OFF_DIRECT_CALL_EXECUTED,
            );
            let callee_func_bits = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                entry_base,
                NmjitDirectCallEntry::OFF_FUNC_BITS,
            );
            let callee_consts_ptr = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                entry_base,
                NmjitDirectCallEntry::OFF_CONSTS_PTR,
            );
            let orig_callee = self.callee_val();
            let orig_consts = self.consts_ptr_val();
            let orig_deopt_out = self.fb.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_DEOPT_OUT,
            );
            let callee_deopt_ptr = self.fb.ins().stack_addr(types::I64, callee_deopt_slot, 0);
            // Reset `callee_deopt_slot.deopt_id = 0` and `.reason = Fallback (3)`.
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
            self.fb.ins().store(
                MemFlagsData::trusted(),
                callee_func_bits,
                rt,
                OwnerRuntimeV2::OFF_CALLEE_FUNC,
            );
            self.fb.ins().store(
                MemFlagsData::trusted(),
                callee_consts_ptr,
                rt,
                OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
            );
            self.fb.ins().store(
                MemFlagsData::trusted(),
                callee_deopt_ptr,
                rt,
                OwnerRuntimeV2::OFF_DEOPT_OUT,
            );
            let one_i8 = self.fb.ins().iconst(types::I8, 1);
            self.fb.ins().store(
                MemFlagsData::trusted(),
                one_i8,
                rt,
                OwnerRuntimeV2::OFF_IN_DIRECT_CALL_LEAF,
            );
            let call = self.fb.ins().call_indirect(
                sig_ref,
                callee_entry,
                &[rt, call_args_ptr, nargs_val, call_result_ptr],
            );
            let zero_i8 = self.fb.ins().iconst(types::I8, 0);
            self.fb.ins().store(
                MemFlagsData::trusted(),
                zero_i8,
                rt,
                OwnerRuntimeV2::OFF_IN_DIRECT_CALL_LEAF,
            );
            let exit_code = self.fb.inst_results(call)[0];
            // Immediately restore caller's `rt` callee/constants/deopt_out.
            self.fb.ins().store(
                MemFlagsData::trusted(),
                orig_callee,
                rt,
                OwnerRuntimeV2::OFF_CALLEE_FUNC,
            );
            self.fb.ins().store(
                MemFlagsData::trusted(),
                orig_consts,
                rt,
                OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
            );
            self.fb.ins().store(
                MemFlagsData::trusted(),
                orig_deopt_out,
                rt,
                OwnerRuntimeV2::OFF_DEOPT_OUT,
            );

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
            let direct_res = self
                .fb
                .ins()
                .stack_load(types::I64, types::I64, call_result_slot, 0);
            self.fb
                .ins()
                .jump(after_call, &[BlockArg::Value(direct_res)]);

            // Cold direct-call exit (`ReturnedF64` / `Deopt` / `Error`).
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
            let raw_f64 = self
                .fb
                .ins()
                .stack_load(types::I64, types::F64, call_result_slot, 0);
            let af_ref = self
                .helpers
                .alloc_float
                .expect("alloc_float helper declared when needs_world_heap");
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
            let is_deopt =
                self.fb
                    .ins()
                    .icmp_imm(IntCC::Equal, exit_code, NmjitLoopExit::Deopt as i64);
            let classify_deopt_blk = self.fb.create_block();
            self.fb.set_cold_block(classify_deopt_blk);
            self.fb
                .ins()
                .brif(is_deopt, classify_deopt_blk, &[], self.err_blk, &[]);

            self.fb.switch_to_block(classify_deopt_blk);
            let c_deopt_id = self
                .fb
                .ins()
                .stack_load(types::I64, types::I32, callee_deopt_slot, 0);
            let c_reason = self
                .fb
                .ins()
                .stack_load(types::I64, types::I32, callee_deopt_slot, 4);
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

            // Non-resumable callee exit (`Fallback`): tell `on_call` which
            // site's bound leaf fell back (`slot_idx + 1`), so it charges
            // exactly that leaf (#45 step 1), then take the general call.
            self.fb.switch_to_block(note_fallback_blk);
            let fallback_slot = self.fb.ins().iconst(types::I64, (slot_idx + 1) as i64);
            self.fb.ins().store(
                MemFlagsData::trusted(),
                fallback_slot,
                rt,
                OwnerRuntimeV2::OFF_DIRECT_FALLBACK_SLOT,
            );
            self.fb.ins().jump(general_blk, &[]);

            // Mid-body callee deopt (`deopt_id != 0 && reason != Fallback`):
            // spill caller roots + UserStackMap and resume callee from exact PC!
            self.fb.switch_to_block(resume_callee_blk);
            self.spill_roots_before_safepoint(&roots);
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
            self.attach_safepoint_stack_map(rc_inst, &roots);
            self.attach_call_args_to_stack_map(rc_inst, call_args_slot, nargs);
            let rc_status = self.fb.inst_results(rc_inst)[0];
            self.reload_roots_after_safepoint(&roots);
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
                .stack_load(types::I64, types::I64, call_result_slot, 0);
            self.fb.ins().jump(after_call, &[BlockArg::Value(rc_res)]);
            self.fb.switch_to_block(rc_non_ok_blk);
            let rc_sig =
                self.fb
                    .ins()
                    .icmp_imm(IntCC::Equal, rc_status, NmjitCallStatus::Signal as i64);
            self.fb
                .ins()
                .brif(rc_sig, sig_target_blk, &[], self.err_blk, &[]);
        }

        // If `direct_slot` ran and missed (e.g. Main with `direct_calls_ptr == NULL`),
        // continue from `dc_miss_target` into the Main IC fast path below.
        if let Some(miss_blk) = dc_miss_target {
            self.fb.switch_to_block(miss_blk);
            self.clear_block_cache();
        }
        let need_ic_or_jump = direct_slot.is_none() || dc_miss_target.is_some();
        if need_ic_or_jump {
            if let (
                Some((ic_ptr, ic_flags)),
                Some(sig_ref),
                Some(callee_deopt_slot),
                Some(resume_ref),
            ) = (
                ic_slot_entry.filter(|&(_, flags)| {
                    (flags & (IC_FLAG_DIRECT_BUILTIN | IC_FLAG_KNOWN_SUBR)) == 0
                        && self.normal_ic_site_count <= 8
                        && self.func.insts.len() <= 120
                }),
                self.direct_call_sig_ref,
                self.callee_deopt_slot,
                self.resume_callee_deopt_ref,
            ) {
                // Per-call-site epoch-guarded Main inline cache (`NmjitCallSiteSlot`):
                // - `IC_KIND_LEAF`: direct native `call_indirect` with zero trampoline /
                //   `on_call` / `Obarray` / `bc_buf` / backtrace overhead.
                // - `IC_KIND_NONLEAF_BC` / `IC_KIND_SUBR_FIXED` / `IC_KIND_SUBR` / miss:
                //   passes `slot_ptr` in `rt.call_site_slot_ptr` to Main's `on_call`.
                let ic_pass_slot_blk = self.fb.create_block();
                if self.is_speculative_direct_call_leaf {
                    // Never touch IC slots when entered speculatively without a
                    // backtrace frame; bail immediately via `DirectCallSpeculation`.
                    let in_dc = self.fb.ins().load(
                        types::I8,
                        MemFlagsData::trusted(),
                        rt,
                        OwnerRuntimeV2::OFF_IN_DIRECT_CALL_LEAF,
                    );
                    let ic_check_epoch_blk = self.fb.create_block();
                    self.fb
                        .ins()
                        .brif(in_dc, general_blk, &[], ic_check_epoch_blk, &[]);
                    self.fb.switch_to_block(ic_check_epoch_blk);
                }
                let slot_ptr_val = self.fb.ins().iconst(types::I64, ic_ptr as i64);
                let main_ic_epoch = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_MAIN_IC_EPOCH,
                );
                let slot_ic_epoch = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    NmjitCallSiteSlot::OFF_IC_EPOCH,
                );
                let wb_ptr = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_WORLD_BASES,
                );
                let fn_epoch_ptr = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    wb_ptr,
                    WorldBases::OFF_FUNCTION_EPOCH_PTR,
                );
                let cur_fn_epoch =
                    self.fb
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), fn_epoch_ptr, 0);
                let slot_fn_epoch = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    NmjitCallSiteSlot::OFF_FN_EPOCH,
                );
                let slot_kind = self.fb.ins().load(
                    types::I8,
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    NmjitCallSiteSlot::OFF_KIND,
                );
                let slot_kind_i64 = self.fb.ins().uextend(types::I64, slot_kind);
                let diff_ic = self.fb.ins().bxor(main_ic_epoch, slot_ic_epoch);
                let diff_fn = self.fb.ins().bxor(cur_fn_epoch, slot_fn_epoch);
                let diff_kind = self.fb.ins().bxor_imm(slot_kind_i64, IC_KIND_LEAF as i64);
                let mut miss_bits = self.fb.ins().bor(diff_ic, diff_fn);
                miss_bits = self.fb.ins().bor(miss_bits, diff_kind);
                if (ic_flags & IC_FLAG_DYNAMIC_CALLEE) != 0 {
                    let slot_callee_bits = self.fb.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        slot_ptr_val,
                        NmjitCallSiteSlot::OFF_CALLEE_BITS,
                    );
                    let diff_callee = self.fb.ins().bxor(callee_tagged, slot_callee_bits);
                    miss_bits = self.fb.ins().bor(miss_bits, diff_callee);
                }
                let is_leaf_hit = self.fb.ins().icmp_imm(IntCC::Equal, miss_bits, 0);
                let ic_direct_blk = self.fb.create_block();
                self.fb
                    .ins()
                    .brif(is_leaf_hit, ic_direct_blk, &[], ic_pass_slot_blk, &[]);

                // Hot IC leaf path: invoke pure or non-disqualified speculative leaf directly.
                self.fb.switch_to_block(ic_direct_blk);
                let one_i64 = self.fb.ins().iconst(types::I64, 1);
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    one_i64,
                    rt,
                    OwnerRuntimeV2::OFF_DIRECT_CALL_EXECUTED,
                );
                let callee_entry = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    NmjitCallSiteSlot::OFF_ENTRY,
                );
                let callee_func_bits = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    NmjitCallSiteSlot::OFF_CALLEE_BITS,
                );
                let callee_consts_ptr = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    NmjitCallSiteSlot::OFF_CONSTS_PTR,
                );
                let orig_callee = self.callee_val();
                let orig_consts = self.consts_ptr_val();
                let orig_deopt_out = self.fb.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_DEOPT_OUT,
                );
                let orig_pure_ok = self.fb.ins().load(
                    types::I8,
                    MemFlagsData::trusted(),
                    rt,
                    OwnerRuntimeV2::OFF_PURE_SUBR_GUARD_OK,
                );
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
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    callee_func_bits,
                    rt,
                    OwnerRuntimeV2::OFF_CALLEE_FUNC,
                );
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    callee_consts_ptr,
                    rt,
                    OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
                );
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    callee_deopt_ptr,
                    rt,
                    OwnerRuntimeV2::OFF_DEOPT_OUT,
                );
                let one_i8 = self.fb.ins().iconst(types::I8, 1);
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    one_i8,
                    rt,
                    OwnerRuntimeV2::OFF_PURE_SUBR_GUARD_OK,
                );
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    one_i8,
                    rt,
                    OwnerRuntimeV2::OFF_IN_DIRECT_CALL_LEAF,
                );
                let call = self.fb.ins().call_indirect(
                    sig_ref,
                    callee_entry,
                    &[rt, call_args_ptr, nargs_val, call_result_ptr],
                );
                let zero_i8 = self.fb.ins().iconst(types::I8, 0);
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    zero_i8,
                    rt,
                    OwnerRuntimeV2::OFF_IN_DIRECT_CALL_LEAF,
                );
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    orig_pure_ok,
                    rt,
                    OwnerRuntimeV2::OFF_PURE_SUBR_GUARD_OK,
                );
                let exit_code = self.fb.inst_results(call)[0];
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    orig_callee,
                    rt,
                    OwnerRuntimeV2::OFF_CALLEE_FUNC,
                );
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    orig_consts,
                    rt,
                    OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR,
                );
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    orig_deopt_out,
                    rt,
                    OwnerRuntimeV2::OFF_DEOPT_OUT,
                );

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
                let direct_res =
                    self.fb
                        .ins()
                        .stack_load(types::I64, types::I64, call_result_slot, 0);
                self.fb
                    .ins()
                    .jump(after_call, &[BlockArg::Value(direct_res)]);

                self.fb.switch_to_block(direct_cold_blk);
                let is_f64 = self.fb.ins().icmp_imm(
                    IntCC::Equal,
                    exit_code,
                    NmjitLoopExit::ReturnedF64 as i64,
                );
                let box_f64_blk = self.fb.create_block();
                self.fb.set_cold_block(box_f64_blk);
                let check_deopt_blk = self.fb.create_block();
                self.fb.set_cold_block(check_deopt_blk);
                self.fb
                    .ins()
                    .brif(is_f64, box_f64_blk, &[], check_deopt_blk, &[]);

                self.fb.switch_to_block(box_f64_blk);
                let raw_f64 = self
                    .fb
                    .ins()
                    .stack_load(types::I64, types::F64, call_result_slot, 0);
                let af_ref = self
                    .helpers
                    .alloc_float
                    .expect("alloc_float helper declared when needs_world_heap");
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
                let is_deopt =
                    self.fb
                        .ins()
                        .icmp_imm(IntCC::Equal, exit_code, NmjitLoopExit::Deopt as i64);
                let classify_deopt_blk = self.fb.create_block();
                self.fb.set_cold_block(classify_deopt_blk);
                self.fb
                    .ins()
                    .brif(is_deopt, classify_deopt_blk, &[], self.err_blk, &[]);

                self.fb.switch_to_block(classify_deopt_blk);
                let c_deopt_id =
                    self.fb
                        .ins()
                        .stack_load(types::I64, types::I32, callee_deopt_slot, 0);
                let c_reason =
                    self.fb
                        .ins()
                        .stack_load(types::I64, types::I32, callee_deopt_slot, 4);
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
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    rt,
                    OwnerRuntimeV2::OFF_DIRECT_FALLBACK_SLOT,
                );
                self.fb.ins().jump(general_blk, &[]);

                self.fb.switch_to_block(resume_callee_blk);
                self.spill_roots_before_safepoint(&roots);
                let sp = self.fb.ins().get_stack_pointer(types::I64);
                let rc_inst = self.fb.ins().call(
                    resume_ref,
                    &[
                        rt,
                        sp,
                        slot_ptr_val,
                        call_args_ptr,
                        nargs_val,
                        callee_deopt_ptr,
                        call_result_ptr,
                    ],
                );
                self.attach_safepoint_stack_map(rc_inst, &roots);
                self.attach_call_args_to_stack_map(rc_inst, call_args_slot, nargs);
                let rc_status = self.fb.inst_results(rc_inst)[0];
                self.reload_roots_after_safepoint(&roots);
                let rc_ok =
                    self.fb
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
                    .stack_load(types::I64, types::I64, call_result_slot, 0);
                self.fb.ins().jump(after_call, &[BlockArg::Value(rc_res)]);
                self.fb.switch_to_block(rc_non_ok_blk);
                let rc_sig =
                    self.fb
                        .ins()
                        .icmp_imm(IntCC::Equal, rc_status, NmjitCallStatus::Signal as i64);
                self.fb
                    .ins()
                    .brif(rc_sig, sig_target_blk, &[], self.err_blk, &[]);

                self.fb.switch_to_block(ic_pass_slot_blk);
                self.fb.ins().store(
                    MemFlagsData::trusted(),
                    slot_ptr_val,
                    rt,
                    OwnerRuntimeV2::OFF_CALL_SITE_SLOT_PTR,
                );
                self.fb.ins().jump(general_blk, &[]);
            } else if let Some((ic_ptr, _ic_flags)) = ic_slot_entry {
                // Large call-heavy function (`> 64` normal IC sites or `> 800`
                // insts) or `Op::CallBuiltin*` site: pass the per-site
                // `NmjitCallSiteSlot` pointer in 2 instructions without CFG bloat.
                if !self.is_speculative_direct_call_leaf {
                    let slot_ptr_val = self.fb.ins().iconst(types::I64, ic_ptr as i64);
                    self.fb.ins().store(
                        MemFlagsData::trusted(),
                        slot_ptr_val,
                        rt,
                        OwnerRuntimeV2::OFF_CALL_SITE_SLOT_PTR,
                    );
                }
                self.fb.ins().jump(general_blk, &[]);
            } else {
                self.fb.ins().jump(general_blk, &[]);
            }
        }

        // General `Op::Call(nargs)` / `Op::CallBuiltin*` transition (`UserStackMap` safepoint).
        self.fb.switch_to_block(general_blk);
        self.clear_block_cache();
        if self.is_speculative_direct_call_leaf
            && let Some(frame_id) = self.func.insts[inst_id.index()].frame
        {
            // When entered speculatively via `DirectCall` (`in_direct_call_leaf != 0`),
            // bail via mid-body deopt BEFORE executing any `CallGeneral` so the
            // caller's `on_resume_callee_deopt` pushes our backtrace frame,
            // bumps `ctx.depth`, and resumes at this exact call PC.
            let in_dc = self.fb.ins().load(
                types::I8,
                MemFlagsData::trusted(),
                rt,
                OwnerRuntimeV2::OFF_IN_DIRECT_CALL_LEAF,
            );
            let dc_bail = self.fb.create_block();
            let dc_cont = self.fb.create_block();
            self.fb.set_cold_block(dc_bail);
            self.fb.ins().brif(in_dc, dc_bail, &[], dc_cont, &[]);
            let saved_dc_cache = self.save_block_cache();
            self.fb.switch_to_block(dc_bail);
            self.emit_deopt_here(frame_id, DeoptReason::DirectCallSpeculation)?;
            self.fb.switch_to_block(dc_cont);
            self.restore_block_cache(saved_dc_cache);
        }
        self.emit_mark_osr_progress();
        if call_kind != CALL_KIND_NORMAL {
            let kind_i8 = self.fb.ins().iconst(types::I8, i64::from(call_kind));
            self.fb.ins().store(
                MemFlagsData::trusted(),
                kind_i8,
                rt,
                OwnerRuntimeV2::OFF_CALL_IS_DIRECT_BUILTIN,
            );
        }
        self.spill_roots_before_safepoint(&roots);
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
        self.attach_safepoint_stack_map(cg_inst, &roots);
        self.attach_call_args_to_stack_map(cg_inst, call_args_slot, nargs);
        let cg_status = self.fb.inst_results(cg_inst)[0];
        self.reload_roots_after_safepoint(&roots);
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
            .brif(cg_sig, sig_target_blk, &[], self.err_blk, &[]);

        if let Some((sig_deopt_blk, fid)) = signal_deopt {
            self.fb.switch_to_block(sig_deopt_blk);
            self.clear_block_cache();
            self.emit_deopt_here(fid, DeoptReason::NonLocalControl)?;
        }

        self.fb.switch_to_block(after_call);
        self.clear_block_cache();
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
