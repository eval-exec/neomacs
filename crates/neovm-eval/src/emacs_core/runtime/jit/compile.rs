//! Bytecode → native lowering.
//!
//! Real compilation of neovm-core bytecode to machine code. Coverage is now
//! broad rather than a narrow leaf subset: **87 of the 88 bytecode opcodes
//! lower**, `MakeClosure` being the sole exception — and that op is a legacy
//! NeoVM-compiler form no runtime path emits any more: every closure created
//! at run time is an ordinary `(make-closure PROTO ...)` `Call`, which lowers.
//! The closure story that DOES matter is on the callee side: `make-closure`
//! instances share one tiering state and one leaf per source, with the patched
//! constant prefix loaded through the executing callee (`dynamic_prefix`;
//! `jit::Runtime`). `&optional`/`&rest`,
//! `catch`/`throw`, `condition-case`, `unwind-protect`, dynamic binding
//! (`varbind`/`unbind`), `save-excursion`/`save-restriction`/
//! `save-current-buffer`, static `switch` tables, `eq`/`symbolp` and
//! `Div`/`Rem` are all supported — the pre-2026-07 header claiming otherwise
//! long outlived the code and kept re-seeding a false "JIT coverage is narrow"
//! backlog item.
//!
//! Non-fixnum arithmetic does **not** refuse compilation: floats and bignums
//! **deopt at runtime** through fixnum tag guards, precisely and mid-function
//! ([`NativeRun::DeoptAt`], resumed by `Vm::run_resumed_frame`).
//!
//! Whole-function bails ([`CompileError`]) are correspondingly narrow:
//! dynamically-bound parameters ([`CompileError::TakesArguments`]), malformed
//! or unbalanced bytecode, dynamic `switch` jump tables, and Cranelift backend
//! failures.
//!
//! The remaining refusal is deliberate and is the real constraint on JIT
//! reach: [`CompileError::NotProfitable`], decided by `body_is_jit_profitable`
//! (`calls <= arith`). The baseline tier removes per-op interpreter *dispatch*,
//! but a native call costs more than a VM call — it GC-roots its live operands
//! and trampolines through a runtime shim. Call-dominated bodies therefore
//! measured net-negative, so widening opcode coverage cannot reach them;
//! lowering per-call overhead is what would.
//!
//! Two tiers live here. The optimizing Tier-2 path builds MIR (`jit/mir.rs`)
//! for pure required-only bodies and lowers it via `lower_mir_pure`; anything
//! else falls back to the baseline single-pass lowering. Baseline control flow
//! builds a CLIF basic-block CFG (`analyze_cfg` + `lower_leaf`); the operand
//! stack flows across edges through per-slot SSA variables, so Cranelift
//! inserts the phi nodes and branches carry no explicit block arguments.
//!
//! ## Speculation + deopt
//!
//! The arithmetic ops are *speculative*: native code assumes the operands are
//! fixnums and the result stays in fixnum range — exactly the interpreter's
//! fast path (`vm.rs` `Op::Add`). Each assumption is a **guard**; if a guard
//! fails at run time the function **deoptimizes**: it returns a 0 flag and the
//! caller re-runs the body on the Tier-0 interpreter, which handles the slow
//! cases (non-numbers signal, out-of-range promotes to a bignum). Because every
//! op in the supported subset is pure (no heap writes, no calls, no side
//! effects), re-running from the start after a deopt is always correct.
//!
//! ABI: `extern "C" fn(args: *const i64, out: *mut i64) -> i64`. Reads the
//! function's fixed arguments from `args` (seeding the operand stack), returns 1
//! and writes the result's raw tagged bits through `out` on success; returns 0
//! (deopt) otherwise, leaving `out` untouched.
//!
//! Allocation (`cons`) calls a C-ABI runtime shim. Because that may trigger GC,
//! live `Value`s held across it are kept alive by pushing them onto the
//! GC-traced scratch-root stack (see the `neovm_jit_*` shims); the GC is
//! non-moving, so the JIT's SSA registers stay valid afterward without a reload.
//! No vmctx is needed yet (`cons` uses the thread-local heap directly); that
//! arrives with `Call`/`Apply`.
//!
//! The bytecode operand stack is modelled at *compile time* as a `Vec` of
//! Cranelift SSA values (abstract interpretation). A `Value` is opaque to native
//! code: it flows as its `usize` bit pattern (`i64` in CLIF), exactly as the
//! interpreter stores it.

use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::jit::RuntimeStateTieringExt;
pub(crate) mod body_analysis;
pub(crate) mod param_shape;

use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use body_analysis::{CompileBody, EntryPoint};

use crate::emacs_core::jit::compile::param_shape::JitParamShape;
use cranelift_codegen::ir::Value as ClifValue;
use cranelift_codegen::ir::condcodes::IntCC;
#[doc(hidden)]
pub use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, FuncRef, Function, InstBuilder, MemFlagsData, Signature, StackSlot,
    StackSlotData, StackSlotKind, Type, UserFuncName, types,
};
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_jit::JITModule;
use cranelift_module::{Linkage, Module};
use neovm_value::error::LispCondition;
use smallvec::SmallVec;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use super::backend::BackendError;
use super::inline;
use super::mir;
use crate::emacs_core::bytecode::ArithGenericKind;
use crate::emacs_core::bytecode::chunk::GnuByteOffsetMapEntry;
use crate::emacs_core::bytecode::opcode::Op;
use crate::emacs_core::bytecode::vm::condition_frame_resume;
use crate::emacs_core::bytecode::{ByteCodeFunction, Vm};
use crate::emacs_core::eval::lifecycle::dynamic_module_panic_message as panic_message;
use crate::emacs_core::eval::subr_abi::SubrFn;
use crate::emacs_core::eval::{
    ConditionFrame, Context, LispArgVec, ModuleBoundarySnapshot, ResumeTarget,
    lookup_global_subr_entry, push_scratch_gc_root, restore_scratch_gc_roots,
    save_scratch_gc_roots, subr_entry_from_value,
};
use neovm_value::error::{Flow, make_signal_binding_value, signal};
use neovm_value::intern::{SymId, intern, resolve_sym};
use neovm_value::symbol::Obarray;
use neovm_value::tagged::header::{ConsCell, SubrDispatchKind};
use neovm_value::tagged::value::{
    FIXNUM_CHECK_MASK, FIXNUM_CHECK_VALUE, FIXNUM_SHIFT, TAG_BITS, TAG_CONS, TAG_MASK, TAG_STRING,
    TAG_SYMBOL,
};
use neovm_value::value::{Value, ValueKind};

/// Purity classification of a bytecode [`Op`] for pure-leaf arity analysis
/// (`compile::leaf`) and pure-callee inline lowering
/// (`compile::lowering::pure_inline`).
///
/// Kept as a single exhaustive table with `#[deny(clippy::wildcard_enum_match_arm)]`
/// so adding a bytecode opcode forces one classification decision shared by
/// both consumers and prevents silent drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::emacs_core::jit::compile) enum OpPurity {
    PureInlineable,
    Impure,
}

impl OpPurity {
    #[inline]
    pub(in crate::emacs_core::jit::compile) const fn is_pure_inlineable(self) -> bool {
        matches!(self, Self::PureInlineable)
    }
}

#[deny(clippy::wildcard_enum_match_arm)]
pub(in crate::emacs_core::jit::compile) const fn classify_op_purity(op: &Op) -> OpPurity {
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
        | Op::CdrSafe => OpPurity::PureInlineable,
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
        | Op::TrapOutOfRangeConstant(..)
        | Op::Obsolete(..)
        | Op::InvalidOpcode { .. } => OpPurity::Impure,
    }
}

/// Coarse opcode category for [`CompileError::UnsupportedOp`] diagnostics.
fn op_category(op: &Op) -> &'static str {
    match op {
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem | Op::Add1 | Op::Sub1 | Op::Negate => {
            "arithmetic"
        }
        Op::Call(_) | Op::Apply(_) => "call",
        Op::VarRef(_) | Op::VarSet(_) | Op::VarBind(_) | Op::Unbind(_) => "variable",
        Op::Goto(_)
        | Op::GotoIfNil(_)
        | Op::GotoIfNotNil(_)
        | Op::GotoIfNilElsePop(_)
        | Op::GotoIfNotNilElsePop(_)
        | Op::Switch => "control-flow",
        Op::StackSet(_) | Op::DiscardN(_) => "stack-mutate",
        // GNU's obsolete opcodes and bytes with no opcode run interpreted.
        Op::Obsolete(_) => "obsolete",
        Op::InvalidOpcode { .. } => "invalid-opcode",
        _ => "other",
    }
}

/// Resolve the `SymId` a `VarRef`/`VarSet` operand names, at compile time —
/// mirrors the interpreter's `sym_id_at` (symbol or symbol-with-pos), except
/// that exotic constants bail to the interpreter instead of falling back to
/// `nil`.
fn const_sym_id(constants: &[Value], idx: u16) -> Result<u32, CompileError> {
    let v = constants
        .get(idx as usize)
        .ok_or(CompileError::BadOperand)?;
    v.as_bare_symbol_id()
        .or_else(|| {
            v.as_symbol_with_pos_sym()
                .and_then(|s| s.as_bare_symbol_id())
        })
        .map(|id| id.to_raw())
        .ok_or(CompileError::BadOperand)
}

/// True when `v` requires JIT GC rooting — either a heap object or a
/// potentially collectable uninterned symbol that is not kept alive by the
/// global obarray. Fixnums, `nil`, `t`, and bootstrap/canonical symbols return
/// `false` without touching TLS or the symbol registry (`may_be_collectable_id`).
#[inline(always)]
pub(crate) fn value_needs_jit_gc_root(v: Value) -> bool {
    if v.is_heap_object() {
        return true;
    }
    if let Some(id) = v.as_bare_symbol_id() {
        return neovm_value::intern::may_be_collectable_id(id);
    }
    false
}

/// If `op` carries a non-canonical symbol operand (`VarRef`, `VarSet`,
/// `VarBind`, `CallBuiltin`, `CallBuiltinSym`), record its `Value::symbol(id)`
/// in `reloc_vals`/`reloc_index` so `collect_jit_reloc_gc_roots` keeps it
/// marked for as long as the compiled leaf exists.
pub(crate) fn collect_op_non_canonical_sym_reloc(
    op: &Op,
    constants: &[Value],
    reloc_vals: &mut Vec<Value>,
    reloc_index: &mut std::collections::HashMap<usize, u32>,
) {
    let sym_id = match op {
        Op::CallBuiltinSym(sym, _) => Some(*sym),
        Op::VarRef(idx) | Op::VarSet(idx) | Op::VarBind(idx) | Op::CallBuiltin(idx, _) => {
            constants.get(*idx as usize).and_then(|v| {
                v.as_bare_symbol_id().or_else(|| {
                    v.as_symbol_with_pos_sym()
                        .and_then(|s| s.as_bare_symbol_id())
                })
            })
        }
        _ => None,
    };
    if let Some(id) = sym_id
        && !neovm_value::intern::is_canonical_id(id)
    {
        let sym_val = Value::from_sym_id(id);
        let bits = sym_val.bits();
        if !reloc_index.contains_key(&bits) {
            reloc_index.insert(bits, reloc_vals.len() as u32);
            reloc_vals.push(sym_val);
        }
    }
}

/// Materialize a session-specific op-operand SymId as a Cranelift `i64`.
///
/// The JIT bakes `iconst(sym)` (valid same-session). AOT must RELOC it BY NAME:
/// the normalized `Value::symbol(sym)` is collected into the per-leaf reloc
/// vector (`collect_baseline_aot_relocs`), so its tagged bits are loaded from
/// `reloc_base[idx]` and the SymId recovered via `bits >> TAG_BITS`
/// (TAG_SYMBOL == 0b000). Keyed on `reloc_index` PRESENCE: the JIT reloc set
/// never holds op-symbols, so JIT always bakes → byte-identical. Mirrors the
/// CallBuiltinSym callee site (audit CRITICAL #2: VarRef/VarSet/VarBind baked a
/// session SymId here).
fn materialize_op_sym_id(
    fb: &mut FunctionBuilder,
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
    sym: u32,
) -> ClifValue {
    let key = (sym as usize) << TAG_BITS | TAG_SYMBOL;
    match reloc_index.get(&key) {
        Some(&idx) => {
            let base = reloc_base.expect("reloc_base set when an op-symbol is reloc'd");
            let sym_bits =
                fb.ins()
                    .load(types::I64, MemFlagsData::trusted(), base, (idx * 8) as i32);
            lowering::ushr_imm_p(fb, sym_bits, TAG_BITS as i64)
        }
        None => fb.ins().iconst(types::I64, sym as i64),
    }
}

/// [`materialize_op_sym_id`] as the symbol's tagged `Value` bits: what a
/// backtrace frame records, so a shim that pushes one takes them as they are.
fn materialize_op_sym_value(
    fb: &mut FunctionBuilder,
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
    sym: u32,
) -> ClifValue {
    let key = (sym as usize) << TAG_BITS | TAG_SYMBOL;
    match reloc_index.get(&key) {
        Some(&idx) => {
            let base = reloc_base.expect("reloc_base set when an op-symbol is reloc'd");
            fb.ins()
                .load(types::I64, MemFlagsData::trusted(), base, (idx * 8) as i32)
        }
        None => fb.ins().iconst(types::I64, key as i64),
    }
}

/// Materialize an `Op::Call` spec site's `expected` (subr/bytecode VALUE bits) for
/// the shim call. JIT (`aot=false`) bakes it as an `iconst` (valid same-session);
/// AOT (`aot=true`) loads it from `spec_expected_base[slot_idx]` — the per-thread
/// array the loader (`from_aot`) fills from the LIVE cell (the bits are
/// session-specific, so they must never be baked). Keyed on `aot`, NOT presence, so
/// the JIT stays byte-identical to before B2.
fn materialize_spec_expected(
    fb: &mut FunctionBuilder,
    aot: bool,
    spec_expected_base: Option<ClifValue>,
    expected: u64,
    slot_idx: usize,
) -> ClifValue {
    if aot {
        let base =
            spec_expected_base.expect("AOT sets spec_expected_base at an Op::Call spec site");
        fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            base,
            (slot_idx * 8) as i32,
        )
    } else {
        fb.ins().iconst(types::I64, expected as i64)
    }
}

/// Materialize an `Op::Call` spec site's `SpecSlot` pointer for the shim call. JIT
/// (`aot=false`) bakes the slot address as an `iconst`; AOT (`aot=true`) computes
/// `spec_slot_base + slot_idx * size_of::<SpecSlot>()` off the per-thread base the
/// loader put in the sidecar (the address is session-specific). Byte-identical to
/// before B2 for the JIT.
fn materialize_spec_slot(
    fb: &mut FunctionBuilder,
    aot: bool,
    spec_slot_base: Option<ClifValue>,
    slot_ptr: i64,
    slot_idx: usize,
) -> ClifValue {
    if aot {
        let base = spec_slot_base.expect("AOT sets spec_slot_base at an Op::Call spec site");
        fb.ins()
            .iadd_imm_u(base, (slot_idx * core::mem::size_of::<SpecSlot>()) as i64)
    } else {
        fb.ins().iconst(types::I64, slot_ptr)
    }
}

/// True iff this function's parameters are pushed onto the operand stack at
/// entry (so the body's `StackRef` opcodes reach them) — mirrors the
/// interpreter's `params_on_stack` in `vm.rs` `run_frame`. Dynamic-binding
/// bytecode binds params via `varref` instead and is not supported here.
fn params_on_stack(f: &ByteCodeFunction) -> bool {
    f.lexical()
        || f.env().is_some()
        || matches!(f.arglist().kind(), neovm_value::value::ValueKind::Fixnum(_))
}

/// Compile a [`ByteCodeFunction`] whose parameters live on the operand stack
/// (lexical bytecode); otherwise bail.
///
/// `&optional` and `&rest` are supported: the native frame has one slot per
/// non-rest parameter plus one for the rest list, and [`CompiledLeaf::call`]
/// normalizes each incoming argument list to that frame (nil-padding, rest-list
/// construction) exactly as the interpreter's `run_frame` seeds it.
/// Dynamic-binding bytecode (params bound via `varbind`, not on the stack)
/// still bails.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn compile_bytecode_function(
    f: &ByteCodeFunction,
) -> Result<CompiledLeaf, CompileError> {
    compile_bytecode_function_with(f, None)
}

/// [`compile_bytecode_function`] with the compiling thread's obarray for
/// direct-call speculation.
/// Profiling chokepoint (env-gated, zero cost when off): record the op-mix of
/// every distinct bytecode function the JIT attempts to compile, so a real
/// workload can be characterized — is hot elisp arithmetic-heavy (unboxing
/// helps), call-heavy (inlining helps), or dispatch/alloc-bound (an MIR tier
/// helps little)? Set `NEOVM_JIT_PROFILE=<path>` to append one CSV row per
/// compile attempt: `ops,arith,calls,alloc,listops,varops,preds,backedges,
/// has_loop,compiled,inlinable,arity,reason,fingerprint,compile_us,call_heavy,
/// clif_insts,clif_blocks,compiled_id,tier,name` (`reason` = the
/// `CompileError` or `-`; `fingerprint` = the first symbol constants;
/// `compile_us` = wall time of the attempt; `clif_*` = the Cranelift IR the
/// body lowered to, 0 if it did not; `compiled_id` = the cache id, `-` if
/// none; `tier` = `baseline`/`mir` or `-`; `name` = the perf-map label's
/// function name, commas as `;`), each followed by a
/// `#mir,compiled_id,verdict` row (`stats::verdict`: why the MIR tier did or
/// did not take the body). At exit the report appends one
/// `#leaf,compiled_id,name,tier,osr_pc,entries,deopt_at,deopt_rerun,signals,
/// top_deopt_pc` row per leaf (`stats::report_at_exit`), joinable on
/// `compiled_id`. Used to justify (or
/// not) the optimizing Tier-2 investment, and by the 2026-09-05 census
/// (`tmp/rr/wf2/census/report.py`).
pub(crate) fn jit_profile_path() -> Option<&'static str> {
    use std::sync::OnceLock;
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| std::env::var("NEOVM_JIT_PROFILE").ok())
        .as_deref()
}

/// Verification harness (J0): when `NEOVM_JIT_FORCE_DEOPT=1`, EVERY speculation
/// guard (`emit_guard`) is forced to fail, so every guarded native fast path
/// takes its deopt path instead. Running the full suite with this on (ideally
/// with `NEOVM_JIT_THRESHOLD=1` so every function compiles) exercises every deopt
/// site and must produce results identical to the interpreter — the JIT analogue
/// of `NEOVM_GC_STRESS`/`gc_stress`. Catches deopt-frame-reconstruction bugs (the
/// riskiest part of speculation) before the optimizing Tier-2 adds more guards.
pub(crate) fn jit_force_deopt() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(on) = FORCE_DEOPT_TEST_OVERRIDE.with(|c| c.get()) {
        return on;
    }
    use std::sync::OnceLock;
    static FORCE: OnceLock<bool> = OnceLock::new();
    *FORCE.get_or_init(|| std::env::var("NEOVM_JIT_FORCE_DEOPT").as_deref() == Ok("1"))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCE_DEOPT_TEST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force the J0 every-guard-fails harness on/off for compiles on the current
/// thread (tests only) — without the process-global environment variable.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn force_deopt_for_test(on: bool) {
    FORCE_DEOPT_TEST_OVERRIDE.with(|c| c.set(Some(on)));
}

/// Verification harness (Gap 1): when `NEOVM_JIT_FORCE_SLOW_SPEC=1`, EVERY
/// speculated-call shim (the bytecode `neovm_jit_call_spec` + the three subr
/// spec shims) treats its per-site armed epoch as stale on every call, forcing
/// the epoch-mismatch/re-validate branch each time: the binding is re-read
/// from the obarray and compared against the baked expectation before any
/// direct dispatch. A suite run with this on (ideally with
/// `NEOVM_JIT_THRESHOLD=1`) stress-tests the slow/re-arm paths everywhere the
/// armed fast path would normally short-circuit — the spec-machinery analogue
/// of [`jit_force_deopt`].
///
/// The armed fast paths do not ask: the knob is a bit of each Context's
/// attention word (`AttentionBit::ForceSlowSpec`, set by `attention_of` from
/// this function), which the spec gates test together with the quit poll.
/// The re-validating slow halves and the compile-time switch still read it
/// here.
#[inline(always)]
pub(crate) fn jit_force_slow_spec() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(on) = FORCE_SLOW_SPEC_TEST_OVERRIDE.with(|c| c.get()) {
        return on;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    /// 0 = not read yet, 1 = off, 2 = on.
    static FORCE: AtomicU8 = AtomicU8::new(0);
    #[cold]
    #[inline(never)]
    fn read_knob() -> bool {
        let on = std::env::var("NEOVM_JIT_FORCE_SLOW_SPEC").as_deref() == Ok("1");
        FORCE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
        on
    }
    match FORCE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => read_knob(),
    }
}

/// Force the two spec-shim backtrace runs without exporting policy readers.
/// Restore the prior overrides, including environment-selected `None`, on unwind.
#[cfg(feature = "test-support")]
pub(crate) fn spec_shim_policy_scope_for_test(slow: bool) -> impl Drop {
    struct Restore {
        direct: Option<bool>,
        inline: Option<bool>,
        profit: ProfitGateTestPolicy,
        slow: Option<bool>,
        _thread: std::marker::PhantomData<std::rc::Rc<()>>,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            replace_direct_call_override_for_test(self.direct);
            crate::emacs_core::jit::inline::replace_inline_override_for_test(self.inline);
            replace_profit_gate_for_test(self.profit);
            FORCE_SLOW_SPEC_TEST_OVERRIDE.with(|slot| slot.set(self.slow));
        }
    }
    Restore {
        direct: replace_direct_call_override_for_test(Some(false)),
        inline: crate::emacs_core::jit::inline::replace_inline_override_for_test(Some(false)),
        profit: replace_profit_gate_for_test(ProfitGateTestPolicy::Bypass),
        slow: FORCE_SLOW_SPEC_TEST_OVERRIDE.with(|slot| slot.replace(Some(slow))),
        _thread: std::marker::PhantomData,
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCE_SLOW_SPEC_TEST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force the every-spec-call-re-validates harness on/off (or back to the
/// environment with `None`) for the current thread (tests only). A Context
/// built before the switch must `refresh_attention_for_test` to see it.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn force_slow_spec_for_test(on: Option<bool>) {
    FORCE_SLOW_SPEC_TEST_OVERRIDE.with(|c| c.set(on));
}

/// Verification harness (R2): when `NEOVM_JIT_FORCE_CBSYM_GENERIC=1`, EVERY
/// CallBuiltinSym intrinsic shim ([`neovm_jit_cbsym_spec`] +
/// `neovm_jit_cbsym_read`) bounces to [`STATUS_NEED_GENERIC`] on every call,
/// forcing the per-site generated fallback (the general CBSym lowering →
/// `Vm::callbuiltinsym_for_jit`). A differential run with this on
/// (`NEOVM_JIT_THRESHOLD=1`) proves the fallback path is byte-identical to the
/// fast path — the CBSym analogue of [`jit_force_slow_spec`] / `jit_force_deopt`.
fn force_cbsym_generic() -> bool {
    use std::sync::OnceLock;
    static FORCE: OnceLock<bool> = OnceLock::new();
    *FORCE.get_or_init(|| std::env::var("NEOVM_JIT_FORCE_CBSYM_GENERIC").as_deref() == Ok("1"))
}

fn jit_profile_emit(
    f: &ByteCodeFunction,
    obarray: Option<&Obarray>,
    result: Result<&CompiledLeaf, &CompileError>,
    elapsed: std::time::Duration,
    call_heavy: bool,
    mir_verdict: Option<&str>,
) {
    let Some(path) = jit_profile_path() else {
        return;
    };
    let error = result.err();
    let compiled = error.is_none();
    let (clif_insts, clif_blocks) = result.map_or((0, 0), |l| (l.clif_insts, l.clif_blocks));
    // The rejection kind (`-` when compiled) and a fingerprint — the first
    // symbol constants — so a census can name the body without a symbol name.
    let reason = error.map_or_else(|| "-".to_string(), |e| format!("{e:?}"));
    let reason = reason.replace(',', ";").replace('\n', " ");
    let fingerprint: Vec<String> = f
        .constants()
        .iter()
        .filter_map(|v| v.as_bare_symbol_id())
        .take(6)
        .map(|id| crate::emacs_core::print::diagnostic_symbol_string(id).replace(',', ";"))
        .collect();
    let fingerprint = fingerprint.join(" ");
    let ops = f.executable_ops();
    let mut arith = 0u32;
    let mut calls = 0u32;
    let mut alloc = 0u32;
    let mut listops = 0u32;
    let mut varops = 0u32;
    let mut preds = 0u32;
    let mut backedges = 0u32;
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Rem
            | Op::Add1
            | Op::Sub1
            | Op::Negate
            | Op::Max
            | Op::Min
            | Op::Eqlsign
            | Op::Lss
            | Op::Gtr
            | Op::Leq
            | Op::Geq => arith += 1,
            Op::Call(_) | Op::Apply(_) | Op::CallBuiltin(..) | Op::CallBuiltinSym(..) => calls += 1,
            Op::Cons | Op::List(_) | Op::Concat(_) | Op::Nconc => alloc += 1,
            Op::Car | Op::Cdr | Op::CarSafe | Op::CdrSafe => listops += 1,
            Op::VarRef(_) | Op::VarSet(_) | Op::VarBind(_) | Op::Unbind(_) => varops += 1,
            Op::Null
            | Op::Not
            | Op::Consp
            | Op::Stringp
            | Op::Listp
            | Op::Symbolp
            | Op::Integerp
            | Op::Numberp => preds += 1,
            Op::Goto(t)
            | Op::GotoIfNil(t)
            | Op::GotoIfNotNil(t)
            | Op::GotoIfNilElsePop(t)
            | Op::GotoIfNotNilElsePop(t)
                if (*t as usize) <= i =>
            {
                backedges += 1;
            }
            _ => {}
        }
    }
    // Inlinable call sites: those whose callee is a constant symbol currently
    // fbound to a BYTECODE object (the only directly-inlinable target) — the
    // Bytecode-kind subset of what `find_spec_sites` detects (Gap 1 added
    // subr-kind sites, which are NOT inlinable — keep this metric's meaning).
    // `calls - inlinable` are subr / dynamic / non-bytecode callees inlining
    // can't directly take. This sizes inlining's TRUE surface (vs the
    // call-bearing upper bound).
    let Ok(params) = JitParamShape::try_from(f) else {
        return;
    };
    let arity = params.entry_depth();
    let inlinable = match obarray {
        Some(ob) => analyze_cfg(
            ops,
            f.constants(),
            f.executable_gnu_byte_offset_map(),
            arity,
        )
        .map(|cfg| {
            find_spec_sites(ops, f.constants(), &cfg.leaders, ob, false)
                .values()
                .filter(|site| site.kind == SpecCalleeKind::Bytecode)
                .count()
        })
        .unwrap_or(0),
        None => 0,
    };
    let compiled_id = f
        .jit_runtime()
        .compiled_id()
        .map_or_else(|| "-".to_string(), |id| id.to_string());
    let tier = if jit_opt_mode() == OptMode::Opt {
        result.map_or("-", |l| l.selected_tier().name())
    } else {
        let tier = result.map_or("-", |l| l.tier().name());
        tier
    };
    let name = super::stats::perf_map::active_label_name()
        .map_or_else(|| "-".to_string(), |n| n.replace(',', ";"));
    let mut line = format!(
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
        ops.len(),
        arith,
        calls,
        alloc,
        listops,
        varops,
        preds,
        backedges,
        u8::from(backedges > 0),
        u8::from(compiled),
        inlinable,
        arity,
        reason,
        fingerprint,
        elapsed.as_micros(),
        u8::from(call_heavy),
        clif_insts,
        clif_blocks,
        compiled_id,
        tier,
        name,
    );
    line.push_str(&super::stats::verdict::profile_row(
        &compiled_id,
        mir_verdict,
    ));
    use std::io::Write;
    #[expect(
        clippy::disallowed_methods,
        reason = "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam."
    )]
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Which `ArithIntrinsic` ops Level-B lowers inline (everything but `ash`, whose
/// overflow/bignum path must stay on the shim).
fn arith_op_inlines(op: u8) -> bool {
    op != ARITH_KIND_ASH as u8
}

/// Every `Op::Call` site whose callee provably holds an intrinsifiable bit-op
/// SYMBOL constant (`logand`/`logior`/`logxor`/`ash`/`lognot` at its intrinsic
/// arity) — the sites `subr_spec_kind` classifies as
/// [`SpecCalleeKind::ArithIntrinsic`] — as `(op_index, callee_sym, arith_op)`.
/// The profitability gate uses the indices to NOT count an intrinsifiable bit-op
/// as a call (it lowers to a native op ≈ arith, not a call+dispatch, so a
/// bit-op-heavy loop is not vetoed as "call-dominated"); Level-B uses the callee
/// syms of the inlinable ops for the leaf's redefinition-eviction dep set.
///
/// A name-only, obarray-free mirror of [`find_spec_sites`]' abstract-tag scan
/// (the callee sits `nargs` below the top; only the stack-shuffling ops carry a
/// tag). It omits `find_spec_sites`' block-leader clearing (which needs the
/// CFG): the byte-compiler always emits a callee push and its `Op::Call` inside
/// one basic block with no jump target between, so the two agree on real
/// bytecode; on hand-crafted bytecode the gate may merely over-/under-count (a
/// heuristic mis-estimate, never a miscompile — `find_spec_sites` independently
/// decides, off the LIVE binding, what actually intrinsifies). Ascending order.
fn arith_intrinsic_call_sites(
    ops: &[Op],
    constants: &[Value],
) -> Vec<(usize, neovm_value::intern::SymId, u8)> {
    let mut out = Vec::new();
    let mut tags: Vec<Option<u16>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::Constant(cidx) => {
                let tag = constants
                    .get(*cidx as usize)
                    .and_then(|v| v.as_bare_symbol_id())
                    .map(|_| *cidx);
                tags.push(tag);
            }
            Op::Nil | Op::True => tags.push(None),
            Op::Dup => {
                let t = tags.last().copied().flatten();
                tags.push(t);
            }
            Op::StackRef(n) => {
                let n = *n as usize;
                let t = if tags.len() > n {
                    tags[tags.len() - 1 - n]
                } else {
                    None
                };
                tags.push(t);
            }
            Op::StackSet(n) => {
                let n = *n as usize;
                let t = tags.pop().flatten();
                if n > 0 && tags.len() >= n {
                    let d = tags.len() - n;
                    tags[d] = t;
                }
            }
            Op::DiscardN(raw) => {
                let preserve_tos = (raw & 0x80) != 0;
                let n = (raw & 0x7F) as usize;
                if preserve_tos && n > 0 {
                    let t = tags.pop().flatten();
                    for _ in 0..n.min(tags.len()) {
                        tags.pop();
                    }
                    tags.push(t);
                } else {
                    for _ in 0..n.min(tags.len()) {
                        tags.pop();
                    }
                }
            }
            Op::Call(n) => {
                let nargs = *n as usize;
                if tags.len() > nargs
                    && let Some(cidx) = tags[tags.len() - 1 - nargs]
                    && let Some(sym_id) = constants
                        .get(cidx as usize)
                        .and_then(|v| v.as_bare_symbol_id())
                    && let Some(arith_op) = arith_intrinsic_op_by_name(resolve_sym(sym_id), nargs)
                {
                    out.push((i, sym_id, arith_op));
                }
                for _ in 0..(nargs + 1).min(tags.len()) {
                    tags.pop();
                }
                tags.push(None);
            }
            Op::Apply(n) => {
                let nargs = *n as usize;
                for _ in 0..(nargs + 1).min(tags.len()) {
                    tags.pop();
                }
                tags.push(None);
            }
            other => match simple_effect(other) {
                Ok((needs, delta)) => {
                    let consumed = needs;
                    let produced = (needs as i64 + delta).max(0) as usize;
                    for _ in 0..consumed.min(tags.len()) {
                        tags.pop();
                    }
                    for _ in 0..produced {
                        tags.push(None);
                    }
                }
                Err(_) => tags.clear(),
            },
        }
    }
    out
}

/// The distinct callee symbols of the body's INLINABLE (`arith_op_inlines`) bit-op
/// sites — the redefinition-eviction dep set for a Level-B leaf (an inlined op
/// bakes the native instruction with no per-call arming, so `fset`ing the callee
/// must evict the leaf). `ash` is excluded (it stays on the self-arming shim).
fn inline_arith_callee_syms(ops: &[Op], constants: &[Value]) -> Vec<neovm_value::intern::SymId> {
    // A site a deopt barred from inlining keeps the shim (the LEVEL-B
    // lowering reads the same predicate), so it is not a dependency; nor is
    // a name the effect vocabulary does not classify call-free (the lowering
    // keeps its armed shim — one classification source for both).
    let mut syms: Vec<neovm_value::intern::SymId> = arith_intrinsic_call_sites(ops, constants)
        .into_iter()
        .filter(|&(pc, sym, op)| {
            arith_op_inlines(op)
                && call_site_inlinable_at(pc)
                && lowering::intrinsic_fast_path_is_call_free(resolve_sym(sym))
        })
        .map(|(_, sym, _)| sym)
        .collect();
    syms.sort_by_key(|s| s.to_raw());
    syms.dedup();
    syms
}

/// Whether the baseline leaf BAKED a redefinable definition it keeps
/// executing across release points — the green-guard emission scope
/// (`RtCtx::release_epoch`): an inlinable arith callee lowered to machine
/// ops, or a fused named-callee region's body. Deliberately NARROWER than
/// `inline_deps`: a fused mapping site is recorded as a dependency (eviction
/// on `fset mapc`) but arms NO epoch, because an in-flight map activation
/// has nothing stale in it — the cursor shims read the live list per step,
/// the callback object was resolved once at entry (exactly like GNU's own
/// `mapc`), and a callback is CALL-FREE by admission (`v2_depths` refuses
/// `Op::Call`, so the per-element body is machine ops over values in
/// registers). The frame's remaining calls (spec sites, make-closure,
/// helpers) resolve through the live cell and never USE a baked definition.
/// So a mapping-only leaf emits no release-point check anywhere, while a
/// leaf that also bakes an arith callee or a named region still arms — and
/// then the map site-exit check re-establishes those other dependencies
/// before the frame uses them again.
fn body_bakes_redefinable_definition(ops: &[Op], constants: &[Value]) -> bool {
    if !inline_arith_callee_syms(ops, constants).is_empty() {
        return true;
    }
    crate::emacs_core::jit::inline::active_fused().is_some_and(|fused| {
        fused.v2.as_ref().is_some_and(|side| {
            side.region_kind
                .iter()
                .any(|kind| matches!(kind, inline::RegionKind::Named { .. }))
        })
    })
}

/// Decide whether a bytecode body is worth compiling.
///
/// The baseline tier only removes per-op interpreter *dispatch*. A function call
/// costs MORE in native code than in the VM — each call GC-roots its live
/// operands and trampolines through a runtime shim (`neovm_jit_gc_push` +
/// `neovm_jit_call`). So a call-dominated body pays that overhead with nothing
/// to offset it: measured ~32% SLOWER on real workloads (byte-compilation,
/// font-lock), where ~36 of 48 tiered bodies had zero arithmetic and ~10 calls
/// each — pure call/control code the native frame can only shuffle, not speed
/// up. Compile only when arithmetic is not outnumbered by calls; the genuine win
/// shape (hot arithmetic/control loops — the 7x microbenchmark) clears this, and
/// call-free bodies always pass (`0 <= 0`).
fn body_is_jit_profitable(ops: &[Op], constants: &[Value]) -> bool {
    if !jit_profit_gate_on() || BYPASS_PROFIT_GATE.with(|b| b.get()) {
        return true;
    }
    !body_is_call_heavy(ops, constants)
}

/// Size-scaled amortization heat target for a profitability-deferred body.
/// Small call-heavy helpers (`<= 48` ops, e.g. `org-element-type` at 36 ops)
/// keep the base deferral while medium (`49..=96` ops) and large (`> 96` ops)
/// bodies wait for proportionally more heat before spending compilation CPU.
#[inline]
pub(crate) fn profit_defer_target_heat(ops_len: usize, current_heat: u32) -> u32 {
    let size_scale = if ops_len <= 48 {
        1
    } else if ops_len <= 96 {
        2
    } else {
        3
    };
    super::hot_threshold()
        .saturating_mul(super::profit_defer_factor())
        .saturating_mul(size_scale)
        .max(current_heat.saturating_add(1))
}

/// Whether `osr_lookup` should defer starting a new OSR compile for `func`:
/// returns true when `func` already has an active profitability deferral, OR
/// when it is a large (`> 96` op) call-heavy body whose heat crossed
/// `hot_threshold` via `note_loop_work()` before entry compilation ever ran
/// the profitability gate (e.g., `org-element-create`, 2014 CLIF ops for 7
/// entries). Small bodies (`<= 96` ops) and bodies whose deferral already
/// expired remain immediately eligible for OSR.
pub(crate) fn should_defer_osr_body(func: &ByteCodeFunction) -> bool {
    let rt = func.jit_runtime();
    if rt.is_profit_deferred() {
        return true;
    }
    if rt.profit_deferral_expired() {
        return false;
    }
    let ops = func.executable_ops();
    if ops.len() <= 96 {
        return false;
    }
    if !body_is_jit_profitable(ops, func.constants()) {
        if super::profit_defer_factor() != 0 {
            rt.defer_tier_up(profit_defer_target_heat(ops.len(), rt.heat()));
        }
        return true;
    }
    false
}

/// The profitability gate's shape test: more (non-intrinsified) calls than
/// arithmetic ops. Such a body's runtime is its shim calls, so it gains
/// little from register-allocation quality (`lowering::choose_regalloc`) and
/// its compile is deferred until it can amortize (`profit_defer_factor`).
pub(crate) fn body_is_call_heavy(ops: &[Op], constants: &[Value]) -> bool {
    let relax = jit_gate_relax_on();
    // The intrinsifiable bit-op `Op::Call` sites (logand/logior/logxor/ash/lognot),
    // which lower to native ops — counted as arith below, not calls. Ascending
    // op-index order (linear scan), so `binary_search` is valid.
    let intrinsic: Vec<usize> = arith_intrinsic_call_sites(ops, constants)
        .into_iter()
        .map(|(idx, _, _)| idx)
        .collect();
    let mut arith = 0u32;
    let mut calls = 0u32;
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Rem
            | Op::Add1
            | Op::Sub1
            | Op::Negate
            | Op::Max
            | Op::Min
            | Op::Eqlsign
            | Op::Lss
            | Op::Gtr
            | Op::Leq
            | Op::Geq => arith += 1,
            // Gate-relaxation: USER-function calls (`Op::Call`/`Op::Apply`) are
            // net-POSITIVE tiered (measured 2.31x native vs interp — V3
            // native-to-native + lever-1), so they must not veto compilation. A
            // body dominated by them (font-lock's re-search-forward calls aside —
            // those are subrs, but still Op::Call) tiers to a net win/neutral.
            // Builtin calls stay counted (real builtin-heavy = neutral, not a win).
            Op::Call(_) | Op::Apply(_) if relax => {}
            // A `logand`/`logior`/`logxor` bit-op `Op::Call` that WILL intrinsify
            // (`ArithIntrinsic` → `neovm_jit_arith_spec`) lowers to a GC-free
            // native op, not a call+dispatch — so, exactly like the CBSym
            // intrinsics below, it must NOT veto a bit-op-heavy loop (a pure
            // `(logand (logxor ...))` loop is `calls > arith` → NotProfitable →
            // the intrinsic could never engage). A generic call still vetoes.
            Op::Call(_) if intrinsic.binary_search(&i).is_ok() => {}
            Op::Call(2) if inline::hof_profit_credit_at(i) => arith += 1,
            Op::Call(_) | Op::Apply(_) | Op::CallBuiltin(..) => calls += 1,
            // R2: a CallBuiltinSym that WILL be intrinsified (Tier-A GC-free read
            // or Tier-B dispatch-skip) costs ~an arith op, not a full
            // call+dispatch — so it must NOT veto a buffer-op-heavy loop (point/
            // insert/goto-char/... loops were `calls > arith` -> NotProfitable ->
            // the intrinsic could never engage). Drop those from the call count
            // via the classifier's OWN predicate, so the gate agrees exactly with
            // what tiers. Non-intrinsifiable CBSym ops still count as calls, so a
            // genuinely call-dominated non-spec body stays protected.
            Op::CallBuiltinSym(sym, n) if cbsym_spec_kind(*sym, *n as usize).is_none() => {
                calls += 1;
            }
            _ => {}
        }
    }
    calls > arith
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn compile_bytecode_function_with(
    f: &ByteCodeFunction,
    obarray: Option<&Obarray>,
) -> Result<CompiledLeaf, CompileError> {
    compile_bytecode_function_tiered(f, obarray, lowering::RegallocPolicy::Auto)
}

/// [`compile_bytecode_function_with`] with the register allocator chosen by
/// `policy` and the body's shape (`lowering::choose_regalloc`).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn compile_bytecode_function_tiered(
    f: &ByteCodeFunction,
    obarray: Option<&Obarray>,
    policy: lowering::RegallocPolicy,
) -> Result<CompiledLeaf, CompileError> {
    compile_bytecode_function_requested(
        f,
        obarray,
        CompileRequest {
            regalloc: policy,
            bypass_profit_gate: false,
            origin: super::stats::CompileOrigin::Direct,
            tier: super::tier2::CompileTier::Plain,
        },
    )
}

/// What a compile is asked to do beyond the body itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompileRequest {
    /// The register allocator policy (`lowering::choose_regalloc`).
    pub(crate) regalloc: lowering::RegallocPolicy,
    /// Compile a body the profitability gate would refuse: the deferred
    /// re-attempt of a call-heavy body that has since proven hot enough to
    /// amortize its compile (`RuntimeState::profit_deferred_heat`).
    pub(crate) bypass_profit_gate: bool,
    /// Why the compile runs (the `[neovm-jit-*phases]` origin rows).
    pub(crate) origin: super::stats::CompileOrigin,
    /// What the compile is in the tier spine (`tier2`): a T1 entry compile
    /// builds a profiling leaf under `NEOVM_JIT_TIER2`, an upgrade a leaf
    /// without profiling code.
    pub(crate) tier: super::tier2::CompileTier,
}

thread_local! {
    /// The compile in progress bypasses `body_is_jit_profitable` (scoped by
    /// [`compile_bytecode_function_requested`]; `false` outside it).
    static BYPASS_PROFIT_GATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The compile in progress is of a call-heavy body (same scope).
    static ACTIVE_CALL_HEAVY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the compile in progress is of a call-heavy body.
pub(crate) fn call_heavy_now() -> bool {
    ACTIVE_CALL_HEAVY.with(|b| b.get())
}

thread_local! {
    /// (instructions, blocks) of the Cranelift function most recently handed
    /// to `define_function` on this thread; the leaf constructors that follow
    /// it read it (diagnostics only).
    static LAST_CLIF_SIZE: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Record the IR size of the function about to be defined.
pub(crate) fn note_clif_size(func: &cranelift_codegen::ir::Function) {
    LAST_CLIF_SIZE.with(|c| {
        c.set((
            func.dfg.num_insts() as u32,
            func.layout.blocks().count() as u32,
        ))
    });
}

/// The IR size recorded by the last [`note_clif_size`].
pub(crate) fn clif_size_now() -> (u32, u32) {
    LAST_CLIF_SIZE.with(|c| c.get())
}

/// Whether the compile in progress bypasses the profitability gate.
pub(crate) fn profit_gate_bypassed_now() -> bool {
    BYPASS_PROFIT_GATE.with(|b| b.get())
}

/// Whether a compile of `f` under `request` keeps its selected frontend only
/// with installed Opt OSR evidence (`opt_profit::ready_osr_front`): the same
/// frontend choice [`compile_bytecode_function_requested`] makes, without
/// compiling. Threading: immutable source and configuration reads.
pub(crate) fn front_requires_osr_evidence(f: &ByteCodeFunction, request: CompileRequest) -> bool {
    let front = opt_profit::front(
        request,
        f.executable_ops(),
        opt_profit::CallDensity::from(body_is_call_heavy(f.executable_ops(), f.constants())),
        f.jit_runtime(),
    );
    opt_profit::requires_osr_evidence(front)
}

/// [`compile_bytecode_function_tiered`] with the full [`CompileRequest`].
pub(crate) fn compile_bytecode_function_requested(
    f: &ByteCodeFunction,
    obarray: Option<&Obarray>,
    request: CompileRequest,
) -> Result<CompiledLeaf, CompileError> {
    super::stats::inline_census::note_compile(f, obarray);
    let gate_phase = super::stats::enter_phase(super::stats::CompilePhase::Gate);
    // Publish this body's per-site operand types and no-inline call sites
    // for the whole compile, before anything below reads them.
    let _numeric = if array_snapshot::selected() {
        snapshot::publish_numeric_feedback_with_arrays(f)
    } else {
        let _numeric = publish_numeric_feedback(f);
        snapshot::FrontFeedbackScope::Main { _scope: _numeric }
    };
    let call_heavy = body_is_call_heavy(f.executable_ops(), f.constants());
    let self_recursive = body_calls_itself(f, obarray);
    let _scope = lowering::RegallocScope::enter(regalloc_for_shape(
        request.regalloc,
        f.executable_ops(),
        call_heavy,
        self_recursive,
    ));
    // Direct call sites pay their compile back in a body whose calls run
    // often per entry, or in one that proved hot (`DirectSitesMode`).
    let _direct_sites = direct_call::UnboundedBodyScope::enter(
        has_back_edge(f.executable_ops())
            || self_recursive
            || request.regalloc == lowering::RegallocPolicy::Full,
    );
    // The self policy scopes only an immutable compiler-source token; its
    // selected site maps below provide the actual self-call proof.
    let _self_source = direct_call::SelfSourceScope::enter_for(f, self_recursive, call_heavy);
    let _profit_gate =
        neovm_value::tls_scope::TlsScope::new(&BYPASS_PROFIT_GATE, request.bypass_profit_gate);
    let _call_heavy = neovm_value::tls_scope::TlsScope::new(&ACTIVE_CALL_HEAVY, call_heavy);
    drop(gate_phase);
    let _t2 = super::tier2::BuildScope::enter_for(
        request.tier,
        f.jit_runtime(),
        f.executable_ops().len(),
        jit_tier2().on && (has_back_edge(f.executable_ops()) || self_recursive),
    );
    let started = std::time::Instant::now();
    super::stats::verdict::begin();
    let named_t2 = inline_planning::named_tier_eligible(f, request, self_recursive);
    let front = opt_profit::front(
        request,
        f.executable_ops(),
        opt_profit::CallDensity::from(call_heavy),
        f.jit_runtime(),
    );
    let front = opt_profit::ready_osr_front(front, f, obarray);
    let opt_request = (jit_opt_mode() == OptMode::Opt && front != opt_profit::FrontChoice::Legacy)
        .then_some(request);
    let mut selected_declined = false;
    let mut result = compile_bytecode_function_inner(
        f,
        obarray,
        named_t2,
        request.tier,
        opt_request,
        front,
        &mut selected_declined,
    );
    if selected_declined {
        // A refused SSA attempt returns to the original MIR frontend before
        // any baseline code generation. Existing compile-owned scopes remain
        // live; the failed inner attempt has already dropped its local scopes.
        result = compile_bytecode_function_inner(
            f,
            obarray,
            false,
            request.tier,
            None,
            opt_profit::FrontChoice::Legacy,
            &mut selected_declined,
        );
    }
    if jit_opt_mode() == OptMode::Opt {
        super::stats::inline_census::note_selected_compile_outcome(f, &result);
    } else {
        super::stats::inline_census::note_compile_outcome(f, &result);
    }
    let mir_verdict = super::stats::verdict::take();
    if let Ok(leaf) = &mut result {
        leaf.obs.mir_verdict = mir_verdict.clone();
        // The live function's declared depth, not the JIT operand-stack
        // depth. Re-arm of a redefined callee compiles a new leaf, so this
        // stamp is the size the next call charges.
        leaf.frame_bytes =
            crate::emacs_core::bytecode::vm::bytecode_frame_bytes(f.max_stack().get());
        leaf.pure_nargs_mask = leaf::PureNargsMask::compute(f, leaf);
    }
    if jit_profile_path().is_some() {
        let _phase = super::stats::enter_phase(super::stats::CompilePhase::Other);
        let elapsed = started.elapsed();
        jit_profile_emit(
            f,
            obarray,
            result.as_ref(),
            elapsed,
            call_heavy,
            mir_verdict.as_deref(),
        );
    }
    result
}

/// The register allocator for a compile of `ops` under `policy` (the forced
/// `NEOVM_JIT_REGALLOC` choice first; see `lowering::choose_regalloc`).
pub(crate) fn regalloc_for(
    policy: lowering::RegallocPolicy,
    ops: &[Op],
    constants: &[Value],
) -> lowering::RegallocChoice {
    regalloc_for_shape(policy, ops, body_is_call_heavy(ops, constants), false)
}

/// [`regalloc_for`] with the call-heavy and self-recursion verdicts already
/// known. A self-recursive body counts as unbounded work per entry, like a
/// loop: recursion runs as long as a loop does, and the full allocator's
/// smaller frame is what keeps a deep recursion in L2 (a 2-argument
/// self-recursive leaf: 480 -> 352 bytes of native stack per Lisp level;
/// listlen-tc -10.5% cycles, fibn -2.5%). Without this such a leaf stays on
/// the fast allocator for good: its self-calls run native-to-native, so the
/// interpreter's heat never reaches the full-allocator re-tier.
fn regalloc_for_shape(
    policy: lowering::RegallocPolicy,
    ops: &[Op],
    call_heavy: bool,
    self_recursive: bool,
) -> lowering::RegallocChoice {
    lowering::choose_regalloc(
        lowering::forced_regalloc(),
        policy,
        has_back_edge(ops) || self_recursive,
        call_heavy && !callheavy_uses_full_allocator(),
        ops.len(),
        jit_regalloc_small_max(),
    )
}

/// Whether `f` names itself as a callee: some symbol constant's function cell
/// is `f`'s own byte-code object and the body makes a call (a `defun` that
/// recurses by name). Conservative both ways: a self-reference that is not a
/// call only costs the full allocator's compile time.
fn body_calls_itself(f: &ByteCodeFunction, obarray: Option<&Obarray>) -> bool {
    let Some(obarray) = obarray else {
        return false;
    };
    if !f
        .executable_ops()
        .iter()
        .any(|op| matches!(op, Op::Call(_)))
    {
        return false;
    }
    f.constants().iter().any(|c| {
        c.as_bare_symbol_id()
            .and_then(|id| obarray.symbol_function_id(id))
            .is_some_and(|binding| binding.is_bytecode_object_of(f))
    })
}

/// `NEOVM_JIT_REGALLOC_CALLHEAVY=full`: give call-heavy bodies the full
/// allocator like any other loop body (the pre-2026-09-05 behavior; the A/B
/// knob for the call-heavy → fast rule).
fn callheavy_uses_full_allocator() -> bool {
    use std::sync::OnceLock;
    static FULL: OnceLock<bool> = OnceLock::new();
    *FULL.get_or_init(|| std::env::var("NEOVM_JIT_REGALLOC_CALLHEAVY").as_deref() == Ok("full"))
}

/// Max instruction budget (excluding `Arg`s) for an inlined callee body. Small
/// pure helpers (`sq`, `1+`-wrappers, accessors) are the target; larger callees
/// stay calls and the baseline handles them.
const MAX_INLINE_INSTS: usize = 8;

/// Resolve a constant call-target symbol to its callee MIR for inlining, or `None`
/// unless it is a required-only lexical bytecode function (so `build_mir`'s
/// argument seeding matches the arity).
fn resolve_inline_callee(ob: &Obarray, sym: Value) -> Option<mir::MirFunction> {
    if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() != 0 {
        return None;
    }
    let sym_id = sym.as_bare_symbol_id()?;
    // A callee that keeps being redefined is called, not inlined: each
    // redefinition would evict and recompile every caller that inlined it.
    if super::cache::inline_callee_is_unstable(sym_id) {
        return None;
    }
    let binding = ob.symbol_function_id(sym_id)?;
    if binding.bytecode_constants_mutated() {
        return None;
    }
    let bc = binding.get_bytecode_data()?;
    // GNU setup_frame charges the callee's declared depth before the body
    // (src/bytecode.c:510-515). A depth that cannot fit at position 0 stays
    // a real call. A depth that fits here is still spliced: the caller's
    // frame does not grow by the callee's max_stack, and the splice does
    // not repeat the positional compare.
    if !crate::emacs_core::bytecode::vm::declared_frame_fits(bc.max_stack().get()) {
        return None;
    }
    // Required-only lexical, and no captured lexenv: inlining drops the lexenv
    // install, which is only otherwise safe because lexenv-reading ops lower to
    // Opaque and `callee_inlinable` rejects them — keep the safety local here too.
    let arity = JitParamShape::try_from(bc).ok()?.fixed_arity()?;
    if !bc.lexical() || bc.env().is_some() {
        return None;
    }
    // A patched source's leading constants are per-instance; inlining would
    // bake this instance's captured values into the caller.
    if bc.jit_runtime().patched_prefix() > 0 {
        return None;
    }
    // Read the CALLEE's feedback before splicing: afterwards every copied
    // instruction carries the caller's call-site pc. MIR has only a fixnum
    // arithmetic path, so inlining a known float/generic helper would deopt
    // at each call even when the baseline already runs that helper natively.
    let ops = bc.executable_ops();
    if ops.iter().enumerate().any(|(pc, op)| {
        matches!(
            op,
            Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Rem
                | Op::Max
                | Op::Min
                | Op::Add1
                | Op::Sub1
                | Op::Negate
                | Op::Eqlsign
                | Op::Lss
                | Op::Gtr
                | Op::Leq
                | Op::Geq
        ) && bc.jit_runtime().numeric_feedback(pc)
            != crate::emacs_core::jit::NumericFeedback::FixnumOnly
    }) {
        return None;
    }
    mir::build_mir(
        bc.executable_ops(),
        bc.constants(),
        bc.executable_gnu_byte_offset_map(),
        arity,
    )
    .ok()
}

fn compile_bytecode_function_inner(
    f: &ByteCodeFunction,
    obarray: Option<&Obarray>,
    named_t2: bool,
    tier: super::tier2::CompileTier,
    opt_request: Option<CompileRequest>,
    front: opt_profit::FrontChoice,
    selected_declined: &mut bool,
) -> Result<CompiledLeaf, CompileError> {
    use super::stats::{CompilePhase, enter_phase};
    let gate_phase = enter_phase(CompilePhase::Gate);
    let function_view = body_analysis::FunctionView::new(f);
    let params = JitParamShape::try_from(f)?;
    let optional = params.optional();
    let required = params.required();
    let nonrest = params.nonrest();
    let has_rest = params.rest().is_present();
    let native_arity = params.entry_depth();
    if native_arity > 0 && !params_on_stack(f) {
        // Params are dynamically bound, not on the stack — `StackRef` would not
        // find them.
        return Err(CompileError::TakesArguments);
    }
    // A direct call's callee takes the register ABI (`LeafAbi::for_build`),
    // which depends on the lambda list the call meets.
    let _lambda_list =
        reg_abi::LambdaListScope::enter(reg_abi::LambdaList::of(required, nonrest, has_rest));
    // Typed-MIR Tier-2: for pure required-only functions, build the SSA MIR and
    // lower it with fixnum UNBOXING (raw arithmetic, retag only at boundaries) —
    // faster than the baseline's per-op untag/retag. Fall back to the baseline on
    // any bail (calls, cons, optional/&rest args, ...). Restricted to no
    // optional/&rest so the MIR's argument seeding matches `native_arity`.
    // A `make-closure`-patched source: leading constant slots are per-instance.
    // The MIR tier bakes every constant, so it is skipped; the baseline gets
    // the masked view for its analyses and loads the prefix through the callee.
    let source_body = CompileBody::for_function(function_view, params);
    let dynamic_prefix = source_body.as_prefix_slots();
    let constants = source_body.constants();
    // P2.3's opt-in front splices before the backend decision. Legacy MIR
    // cannot preserve the v2 annotations, so a fused-v2 body stays on the
    // baseline until the opt builder consumes its frame states. Off keeps
    // the original MIR-first, late-fuser path below.
    // The default profile leaves call-heavy bodies on Legacy, which would
    // drop their `mapc`/`mapcar` callback loops; the HOF-only front keeps
    // exactly those (and nothing else) on the v2 path.
    let hof_only = (front == opt_profit::FrontChoice::Legacy)
        .then(|| inline_planning::hof_only_fused(f, constants, native_arity))
        .flatten();
    let inline2 = if hof_only.is_some() {
        Inline2Mode::Hof
    } else if matches!(
        front,
        opt_profit::FrontChoice::Legacy | opt_profit::FrontChoice::SelectedAfterMir
    ) {
        Inline2Mode::Off
    } else {
        jit_inline2_mode()
    };
    let early_fused = hof_only.or_else(|| {
        (!matches!(
            front,
            opt_profit::FrontChoice::Legacy | opt_profit::FrontChoice::SelectedAfterMir
        ))
        .then(|| inline_planning::early_fused(f, constants, obarray, native_arity, named_t2))
        .flatten()
    });
    opt_backend::build_census(f, early_fused.as_deref());
    let fused_v2 = early_fused.as_ref().is_some_and(|body| body.is_v2());
    let early_body;
    let body = match &early_fused {
        Some(fused) => {
            early_body = CompileBody::for_early_fused(&source_body, fused);
            &early_body
        }
        None => &source_body,
    };
    let ops = body.ops();
    let _constants = body.constants();
    // MIR funnel instrumentation (`NEOVM_JIT_COMPILE_STATS=1`): the MIR tier is
    // the ONLY place inlining, cross-boundary unboxing and guard elision happen,
    // so a body that never reaches it gets none of them. Count each gate
    // independently — a body can trip more than one — so that widening a gate is
    // a decision about where bodies ACTUALLY pile up rather than a guess.
    if has_rest {
        super::stats::record_mir(super::stats::MirFunnel::GateRest);
    }
    if optional != 0 {
        super::stats::record_mir(super::stats::MirFunnel::GateOptional);
    }
    if dynamic_prefix > 0 {
        super::stats::record_mir(super::stats::MirFunnel::GatePrefix);
    }
    // Deopt reoptimization backed this source off the MIR tier: every guard
    // left is then a precise baseline deopt, attributable to a pc.
    let reopt_gate =
        f.jit_runtime().reopt_level() >= crate::emacs_core::jit::ReoptLevel::BaselineOnly;
    if reopt_gate {
        super::stats::record_mir(super::stats::MirFunnel::GateReopt);
    }
    if fused_v2 {
        super::stats::record_mir(super::stats::MirFunnel::TierRejected);
        super::stats::record_mir_bail("gate:fused-v2".to_string());
    }
    drop(gate_phase);
    let mir_phase = enter_phase(CompilePhase::MirBuild);
    let mir_built = ((jit_opt_mode() == OptMode::Legacy
        || matches!(
            front,
            opt_profit::FrontChoice::Legacy | opt_profit::FrontChoice::SelectedAfterMir
        ))
        && !has_rest
        && optional == 0
        && dynamic_prefix == 0
        && !reopt_gate
        && !fused_v2)
        .then(|| {
            let source = body.source_cfg()?;
            mir::build_mir_from_source(&source, jit_mir_reach(), &|pc| {
                active_numeric_feedback(usize::from(pc))
            })
        });
    if let Some(built) = mir_built
        && let Ok(mut mir) = built.inspect_err(|e| {
            super::stats::record_mir(super::stats::MirFunnel::BuildFailed);
            super::stats::record_mir_bail(format!("build:{e:?}"));
        })
    {
        if mir.dead_leaders > 0 {
            super::stats::record_mir(super::stats::MirFunnel::DeadLeadersSkipped(
                mir.dead_leaders as u64,
            ));
        }
        // Inline pure single-block callees (resolved through the obarray). When
        // a call is inlined the body can become pure (no Opaque), so
        // lower_mir_pure handles it and unboxing/guard-elision flow ACROSS the
        // former call boundary. Record the armed function_epoch so the dispatch
        // re-JITs if any inlined callee is later redefined (see CompiledLeaf
        // ::inline_epoch).
        // A `Float`-feedback arithmetic/comparison site has an f64 lowering in
        // the BASELINE only; the MIR tier guards fixnum and would deopt
        // (rerun-from-start) on every entry. Decide BEFORE the inline pass:
        // afterwards a spliced callee inst carries the CALL SITE's pc, so
        // `active_numeric_feedback(pc)` would index the wrong body.
        let has_float_site = mir.blocks.iter().flat_map(|b| b.insts.iter()).any(|i| {
            matches!(
                i.op,
                mir::MirOp::Bin(
                    mir::BinKind::Add | mir::BinKind::Sub | mir::BinKind::Mul | mir::BinKind::Div,
                    ..
                ) | mir::MirOp::Cmp(..)
            ) && active_numeric_feedback(i.pc) == crate::emacs_core::jit::NumericFeedback::Float
        });
        // A generic-fallback site: MIR guards it as a fixnum and would
        // rerun-from-start on every entry that misses; the baseline calls the
        // builtin. Read from THIS body's ops, before inlining.
        let has_generic_arith_site = ops
            .iter()
            .enumerate()
            .any(|(pc, o)| arith_site_takes_generic(o, pc));
        let mut inlined_syms: Vec<neovm_value::intern::SymId> = Vec::new();
        let inline_epoch = obarray.and_then(|ob| {
            let armed = ob.function_epoch();
            let n = mir::inline_pure_single_block_callees(
                &mut mir,
                &|pc, sym| {
                    call_site_inlinable_at(pc)
                        .then(|| resolve_inline_callee(ob, sym))
                        .flatten()
                },
                MAX_INLINE_INSTS,
                &mut inlined_syms,
            );
            if n > 0 {
                super::stats::record_mir(super::stats::MirFunnel::InlinedCallees(n as u64));
            }
            (n > 0).then_some(armed)
        });
        mir.inline_epoch = inline_epoch;
        // The tier gate reads the INLINED body's plan (what would be lowered)
        // and is decided BEFORE the lowering: a rejected body goes to the
        // baseline, so lowering it first would be a wasted compile (75 of
        // 233 bodies on the org editing row — a measurable share of a
        // compile-heavy run). One key per reason:
        //  * float-site: the baseline has the f64 path; MIR would deopt on
        //    every entry (see above).
        //  * loop-opaque: keep unqualified adapter families on the baseline.
        //    Named read fast paths share the baseline emitter; their generic
        //    fallbacks retain precise deopt and full rooting.
        // Inlined calls in loops or shim-bearing bodies validate their
        // dependency epoch and call-observability state at each original
        // call boundary. A mismatch resumes that call precisely.
        //  * generic-call: a call without a qualified shared specialization.
        //    Ordinary bytecode/subr calls now use the baseline's guarded shims
        //    and rooted fallback. Apply, unclassified calls and inline bitwise
        //    arithmetic retain baseline lowering. Call-dominated wrappers also
        //    keep their existing profitability deferral unless MIR inlined a
        //    callee. Sharing dispatch must not silently broaden tier-up policy.
        let plan = lowering::plan_mir_leaf_for_jit(&mir, ops, obarray);
        let reject = if has_float_site {
            Some("gate:float-site".to_string())
        } else if has_generic_arith_site {
            Some("gate:generic-arith-site".to_string())
        } else if plan.has_backedge && plan.has_unqualified_adapter {
            Some(format!(
                "gate:loop-opaque:{}",
                lowering::mir_loop_adapter_op(&mir)
            ))
        } else if plan.has_generic_call {
            Some(format!(
                "gate:generic-call:{}",
                lowering::mir_generic_call_kinds(&mir)
            ))
        } else {
            None
        };
        let lower_phase = reject.is_none().then(|| enter_phase(CompilePhase::Lower));
        if let Some(key) = reject {
            super::stats::record_mir_bail(key);
            super::stats::record_mir(super::stats::MirFunnel::TierRejected);
        } else if let Ok(mut leaf) = lowering::lower_mir_with_plan(&mir, plan).inspect_err(|e| {
            super::stats::record_mir(super::stats::MirFunnel::LowerFailed);
            super::stats::record_mir_bail(format!("lower:{e:?}"));
        }) {
            super::stats::record_mir(super::stats::MirFunnel::Taken);
            leaf.required = required;
            leaf.has_rest = has_rest;
            leaf.inline_epoch = inline_epoch;
            // The precise dependency set (registered into INLINE_DEPS at the
            // cache compile-miss site so a redefinition of any inlined callee
            // evicts exactly this leaf).
            leaf.inline_deps = inlined_syms.into();
            return Ok(leaf);
        }
        drop(lower_phase);
    }
    drop(mir_phase);
    // Splice constant-bytecode callees into the body before any of the
    // baseline's analyses run, so the CFG, the known-fixnum fixpoint, call
    // speculation and the per-slot variables all see one fused function
    // (`inline::fuse_calls`). The profitability gate below then judges the
    // fused shape: a body whose calls are gone is no longer call-dominated.
    let fuse_phase = enter_phase(CompilePhase::Fuse);
    let fused = if inline2.enabled() {
        early_fused.clone()
    } else {
        inline::jit_inline_on()
            .then(|| {
                let caller_feedback: Vec<_> = (0..ops.len()).map(active_numeric_feedback).collect();
                inline::fuse_calls_from_body(body, &caller_feedback)
            })
            .flatten()
            .map(std::rc::Rc::new)
    };
    let fused_body;
    let body = match &fused {
        Some(fused) => {
            fused_body = CompileBody::for_fused(body, fused);
            &fused_body
        }
        None => body,
    };
    let ops = body.ops();
    let constants = body.constants();
    drop(fuse_phase);
    // A selected source can grow during static fusion. Check the final slice
    // before SSA and emit the existing baseline once when it exceeds the bound;
    // returning Err here would repeat MIR and fusion in the outer retry.
    let selected_final_size = opt_profit::final_size_admitted(front, ops.len());
    let opt_request = opt_request.filter(|_| selected_final_size);
    // The MIR tier above already claimed any body its inlining/unboxing makes
    // worthwhile. What's left goes to the baseline, whose per-op call shims aren't
    // worth it for a call-dominated body — keep those on the interpreter.
    let gate_phase = enter_phase(CompilePhase::Gate);
    let _profit_fused = fused.clone().map(inline::FusedScope::enter);
    if !body_is_jit_profitable(ops, constants) {
        return Err(CompileError::NotProfitable);
    }
    drop(gate_phase);
    let _lower_phase = enter_phase(CompilePhase::Lower);
    let _fused_scope = fused.clone().map(inline::FusedScope::enter);
    let _hof_regalloc = inline_regalloc::for_admitted_hof(fused.as_deref(), ops, constants)
        .map(lowering::RegallocScope::enter);
    let _fused_feedback = fused
        .as_ref()
        .map(|fused| publish_numeric_feedback_vec(fused.feedback.clone()));
    let opt_params = (jit_opt_mode() == OptMode::Opt
        && front != opt_profit::FrontChoice::Legacy
        && selected_final_size
        && (matches!(
            front,
            opt_profit::FrontChoice::Selected | opt_profit::FrontChoice::SelectedAfterMir
        ) || matches!(
            tier,
            super::tier2::CompileTier::Upgrade(super::tier2::T2Upgrade::Feedback)
        ))
        && !reopt_gate)
        .then_some(super::opt::ir::ParamShape {
            required,
            optional: nonrest - required,
            has_rest,
        });
    let mut leaf = if matches!(
        front,
        opt_profit::FrontChoice::Selected | opt_profit::FrontChoice::SelectedAfterMir
    ) && !reopt_gate
        && selected_final_size
    {
        opt_backend::lower_selected_body(
            body,
            obarray,
            EntryPoint::Function,
            opt_params.expect("selected opt parameters"),
            opt_request.expect("selected compiler request"),
        )
        .inspect_err(|_| *selected_declined = true)?
    } else if let Some(request) = opt_request {
        opt_backend::lower_best_body(
            body,
            obarray,
            EntryPoint::Function,
            opt_params,
            Some(request),
        )?
    } else {
        opt_backend::lower_best_body(body, obarray, EntryPoint::Function, opt_params, None)?
    };
    leaf.required = required;
    leaf.has_rest = has_rest;
    inline_frames::retain_inline_dependencies(&mut leaf, fused.as_deref());
    // LEVEL-B redefinition guard: an inlined bit-op (logand/logior/logxor/lognot)
    // bakes the native op with NO per-call arming, so the leaf must be evicted if
    // its callee is ever redefined. Use PRECISE inline_deps only (NOT the coarse
    // inline_epoch backstop): `set_symbol_function_id` → `note_function_redefined`
    // → `evict_inline_dependents(sym)` fires on every fset/fmakunbound, so a leaf
    // registered under `logand` is evicted exactly when `logand` changes. The
    // coarse `inline_epoch` backstop is DELIBERATELY omitted — it evicts on ANY
    // function redefinition, which thrash-recompiles bit-op leaves during
    // byte-compile/loadup (measured +13.7%); a bare epoch bump without a cell write
    // means the bit-op is unchanged, so precise eviction loses no correctness.
    if jit_inline_arith_on() && obarray.is_some() {
        let mut inline_syms = inline_arith_callee_syms(ops, constants);
        if !inline_syms.is_empty() {
            for sym in leaf.inline_deps.iter() {
                if !inline_syms.contains(sym) {
                    inline_syms.push(*sym);
                }
            }
            leaf.inline_deps = inline_syms.into();
        }
    }
    Ok(leaf)
}

/// Minimum operand-stack depth a simple op requires, and its net depth change.
/// `Err` for anything outside the supported simple subset.
pub(crate) fn simple_effect(op: &Op) -> Result<(usize, i64), CompileError> {
    if let Some((arity, _)) = direct_builtin_spec(op) {
        // N operands -> one result.
        return Ok((arity as usize, 1 - arity as i64));
    }
    if let Some((nargs, _)) = slice_builtin_spec(op) {
        return Ok((nargs, 1 - nargs as i64));
    }
    Ok(match op {
        Op::List(n) => (*n as usize, 1 - *n as i64),
        Op::CallBuiltin(_, n) | Op::CallBuiltinSym(_, n) => (*n as usize, 1 - *n as i64),
        Op::Aset => (3, -2),
        Op::SaveWindowExcursion => (1, 0),
        Op::Constant(_) | Op::Nil | Op::True => (0, 1),
        Op::StackRef(n) => (*n as usize + 1, 1),
        Op::StackSet(n) => (*n as usize + 1, -1),
        Op::DiscardN(raw) => {
            let n = (*raw & 0x7F) as usize;
            let needs = if (*raw & 0x80) != 0 && n > 0 {
                n + 1
            } else {
                n
            };
            (needs, -(n as i64))
        }
        Op::Dup => (1, 1),
        Op::Pop => (1, -1),
        Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Rem
        | Op::Eq
        | Op::Eqlsign
        | Op::Lss
        | Op::Gtr
        | Op::Leq
        | Op::Geq => (2, -1),
        Op::Add1 | Op::Sub1 | Op::Negate => (1, 0),
        Op::Null | Op::Not | Op::Consp | Op::Stringp | Op::Listp | Op::Symbolp => (1, 0),
        Op::Integerp | Op::Numberp => (1, 0),
        Op::Car | Op::Cdr | Op::CarSafe | Op::CdrSafe => (1, 0),
        Op::Max | Op::Min => (2, -1),
        Op::Cons => (2, -1),
        // [func a1 .. aN] -> [result]
        Op::Call(n) | Op::Apply(n) => (*n as usize + 1, -(*n as i64)),
        Op::VarRef(_) => (0, 1),
        Op::VarSet(_) => (1, -1),
        Op::VarBind(_) => (1, -1),
        Op::Unbind(_) => (0, 0),
        Op::SaveCurrentBuffer | Op::SaveExcursion | Op::SaveRestriction => (0, 0),
        Op::UnwindProtectPop => (1, -1),
        other => return Err(CompileError::UnsupportedOp(op_category(other))),
    })
}

/// A statically tracked active handler: `(handler target instruction, operand
/// stack depth at the push)`. The list at any program point is the stack of
/// `PushConditionCase`/`PushCatch` frames not yet popped, outermost first.
type HandlerStatic = (usize, usize);

/// What kind of callee a speculation site validated at compile time — decides
/// which shim the armed site calls and how its lowering roots/falls back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpecCalleeKind {
    /// A BYTECODE object: `neovm_jit_call_spec` (epoch logic inside the shim,
    /// V3 native-to-native fast path, strict-symbol fallback inside the shim).
    Bytecode,
    /// A fixed-arity builtin SUBR: `neovm_jit_call_subr_spec` — armed direct
    /// dispatch with a FRESH per-call entry read; NOT-armed returns
    /// [`STATUS_NEED_GENERIC`] and the site's generated fallback block runs
    /// the plain generic call.
    SubrGeneral,
    /// `recordp` (1 arg): `neovm_jit_pred_spec`, pure tag test when armed.
    PredRecordp,
    /// `symbol-with-pos-p` (1 arg): `neovm_jit_pred_spec`, pure tag test.
    PredSymbolWithPos,
    /// `type-of` (1 arg): `neovm_jit_pred_spec` computes the builtin's answer
    /// GC-free (an existing symbol or a record's type slot; never signals).
    PredTypeOf,
    /// `cl-type-of` (1 arg): as [`Self::PredTypeOf`].
    PredClTypeOf,
    /// `fboundp` (1 arg): `neovm_jit_pred_spec` reads the symbol's function
    /// cell GC-free (`builtin_fboundp_1`'s answer); a non-symbol argument
    /// bounces to the generic call, which signals from a real frame. The
    /// macroexpander asks this of every form head it sees, so on a source
    /// load it is the hottest builtin that has no bytecode of its own.
    PredFboundp,
    /// `autoload-do-load` (1..3 args): `neovm_jit_pred_spec` answers FUNDEF
    /// itself when it is not an autoload object -- the builtin's first check
    /// (`plan_autoload_do_load_in_state`), a cons-car tag test -- and bounces
    /// an autoload object to the generic call, which loads. The
    /// macroexpander asks this of every form head right after `fboundp`.
    PredAutoloadDoLoad,
    /// `equal-including-properties` (2 args): `neovm_jit_eq_incl_props_spec`,
    /// bitwise-eq hit → `t`; anything else bounces to the generic block.
    EqInclProps,
    /// A bitwise arithmetic intrinsic — `logand`/`logior`/`logxor` (2 args):
    /// `neovm_jit_arith_spec`. When armed AND both args are fixnums, computes the
    /// native `&`/`|`/`^` in-register (bitwise ops on two fixnums always yield a
    /// fixnum — the interpreter's own 2-arg fast path, `builtin_logand_slice` et
    /// al.); anything else (marker/bignum/wrong-type/not-armed) bounces to the
    /// generic block. `op` is an `ARITH_KIND_*` discriminant, baked as an iconst
    /// into the shim call. Each op gets a DISTINCT [`to_spec_disc`] value so the
    /// AOT loader disarms a site whose baked op no longer matches the live callee.
    ArithIntrinsic { op: u8 },
    /// R2 CallBuiltinSym intrinsic, Tier-A (`which` = a `CBSYM_A_*`
    /// discriminant): a provably-trivial buffer/match-state read whose builtin
    /// body allocates no lisp — `neovm_jit_cbsym_read` calls the body GC-free,
    /// bouncing to [`STATUS_NEED_GENERIC`] when the static entry is no longer a
    /// plain builtin (or, for `current-buffer`, when the buffer value was never
    /// materialized). Classified BY NAME off `Op::CallBuiltinSym` (advice/fset
    /// immune — the op name-dispatches the static subr table).
    CbsymTierA { which: u8 },
    /// R2 CallBuiltinSym intrinsic, fast point motion: `forward-char`,
    /// `backward-char`, `goto-char` via `neovm_jit_cbsym_move`, which updates
    /// point GC-free when within `[BEGV, ZV]` with no motion properties, state
    /// markers, or pending quit, and bounces to [`STATUS_NEED_GENERIC`] before
    /// mutating on any edge case.
    CbsymFastMove { op: CbsymMoveOp },
    /// R2 CallBuiltinSym intrinsic, Tier-B (dispatch-skip): a plain builtin
    /// reached via `neovm_jit_cbsym_spec`, which reproduces the CBSym
    /// interpreter arm EXACTLY (fresh entry re-read, SUBR-value backtrace frame
    /// via `subr_from_sym_id`, arity vs the fresh entry, exact-slice args, NO
    /// `with_bytecode_call_depth`, quit-AFTER) — skipping only the
    /// `resolve_sym` → `builtin_name_id` → special-name string-switch round
    /// trip. Bounces to [`STATUS_NEED_GENERIC`] (→ the general CBSym lowering)
    /// when the fresh entry is not `Some` + `Builtin`.
    CbsymTierB,
    /// A closure SOURCE (P2.1 C5, `compile::source_slots`): the callee is
    /// not a constant, and its recorded target is one byte-code source;
    /// `expected_bits` is the source's identity word, which the site's guard
    /// compares. JIT-only (never an AOT site).
    Source,
    /// A CONSTANT byte-code callee (`NEOVM_JIT_DIRECT_SHAPES=constant`,
    /// `compile::source_slots::add_constant_sites`): a `cl-flet` local or a
    /// `lambda` literal the fuser left a call, called as laid out.
    /// `expected_bits` is the object itself; its slot is a source slot of
    /// the object's own source. JIT-only (never an AOT site).
    Constant,
}

/// Tier-A `which` discriminants (baked into generated code as an `iconst` and
/// read by [`neovm_jit_cbsym_read`]). Each maps 1:1 to a builtin whose body the
/// shim calls GC-free; a register-read reimplementation would diverge (e.g.
/// match-beginning does a byte→char conversion), so the shim always DELEGATES.
pub(crate) const CBSYM_A_POINT: u8 = 0;
pub(crate) const CBSYM_A_POINT_MIN: u8 = 1;
pub(crate) const CBSYM_A_POINT_MAX: u8 = 2;
pub(crate) const CBSYM_A_BOLP: u8 = 3;
pub(crate) const CBSYM_A_EOLP: u8 = 4;
pub(crate) const CBSYM_A_BOBP: u8 = 5;
pub(crate) const CBSYM_A_EOBP: u8 = 6;
pub(crate) const CBSYM_A_FOLLOWING_CHAR: u8 = 7;
pub(crate) const CBSYM_A_PRECEDING_CHAR: u8 = 8;
pub(crate) const CBSYM_A_CHAR_AFTER: u8 = 9;
pub(crate) const CBSYM_A_CURRENT_BUFFER: u8 = 10;
pub(crate) const CBSYM_A_MATCH_BEGINNING: u8 = 11;
pub(crate) const CBSYM_A_MATCH_END: u8 = 12;

/// Fast point-motion opcodes baked into generated code as a `u8` discriminant
/// and decoded exhaustively by [`neovm_jit_cbsym_move`].
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    num_enum::IntoPrimitive,
    num_enum::TryFromPrimitive,
    strum::VariantArray,
)]
#[repr(u8)]
#[doc(hidden)]
pub enum CbsymMoveOp {
    ForwardChar = 0,
    BackwardChar = 1,
    GotoChar = 2,
}

impl CbsymMoveOp {
    /// ABI discriminant baked into generated code and AOT ABI tags.
    #[inline]
    pub(crate) const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Arity accepted by the fast point-motion shim for this opcode.
    #[inline]
    pub(crate) const fn accepts_nargs(self, nargs: usize) -> bool {
        match self {
            Self::ForwardChar | Self::BackwardChar => nargs <= 1,
            Self::GotoChar => nargs == 1,
        }
    }
}

impl SpecCalleeKind {
    /// Kinds whose direct path passes its 1–2 args in REGISTERS with no
    /// call-args spill and no residual rooting (the shims are GC-free by
    /// contract); their generated fallback block spills + roots itself.
    #[doc(hidden)]
    pub fn is_reg_args(self) -> bool {
        matches!(
            self,
            SpecCalleeKind::PredRecordp
                | SpecCalleeKind::PredSymbolWithPos
                | SpecCalleeKind::PredTypeOf
                | SpecCalleeKind::PredClTypeOf
                | SpecCalleeKind::PredFboundp
                | SpecCalleeKind::PredAutoloadDoLoad
                | SpecCalleeKind::EqInclProps
                | SpecCalleeKind::ArithIntrinsic { .. }
        )
    }

    /// The three round-1 direct-SUBR speculation kinds that make
    /// the leaf's shim imports pull in the JIT-only `neovm_jit_{call_subr,pred,eq_incl_props}_spec`
    /// shims. CBSym kinds are deliberately excluded — they declare their own
    /// shims off a separate flag so a CBSym-only body never imports the
    /// `Op::Call` spec shims.
    #[doc(hidden)]
    pub fn is_round1_subr(self) -> bool {
        matches!(
            self,
            SpecCalleeKind::SubrGeneral
                | SpecCalleeKind::PredRecordp
                | SpecCalleeKind::PredSymbolWithPos
                | SpecCalleeKind::PredTypeOf
                | SpecCalleeKind::PredClTypeOf
                | SpecCalleeKind::PredFboundp
                | SpecCalleeKind::PredAutoloadDoLoad
                | SpecCalleeKind::EqInclProps
                | SpecCalleeKind::ArithIntrinsic { .. }
        )
    }

    /// The CallBuiltinSym intrinsic kinds (Tier-A read shims, fast point
    /// motion, or Tier-B dispatch-skip). Keyed by the op's own SymId, resolved
    /// BY NAME.
    #[doc(hidden)]
    pub fn is_cbsym(self) -> bool {
        matches!(
            self,
            SpecCalleeKind::CbsymTierA { .. }
                | SpecCalleeKind::CbsymFastMove { .. }
                | SpecCalleeKind::CbsymTierB
        )
    }

    /// R2 increment B2: the AOT descriptor discriminant for an `Op::Call` spec
    /// site's baked kind, or `None` for a CBSym kind (name-canonical, epochless —
    /// carries no per-site descriptor entry). The loader RE-CLASSIFIES the live
    /// binding and arms a site ONLY when the fresh `to_spec_disc()` matches the
    /// `kind_disc` baked here — so a re-aliased callee (e.g. `recordp` rebound to a
    /// non-`PredRecordp` subr) DISARMS instead of running the wrong baked op.
    ///
    /// EXHAUSTIVE match (no `_`): a new `SpecCalleeKind` variant is compile-forced
    /// to choose a discriminant (and bump [`DISC_COUNT`](Self::DISC_COUNT), salted
    /// into `ABI_TAG`) rather than silently defaulting.
    #[doc(hidden)]
    pub fn to_spec_disc(self) -> Option<u8> {
        match self {
            SpecCalleeKind::Bytecode => Some(0),
            SpecCalleeKind::SubrGeneral => Some(1),
            SpecCalleeKind::PredRecordp => Some(2),
            SpecCalleeKind::PredSymbolWithPos => Some(3),
            SpecCalleeKind::EqInclProps => Some(4),
            // A DISTINCT disc per bit-op (5=and, 6=ior, 7=xor). The op is baked as
            // an iconst into the shim call, so the AOT loader — which re-classifies
            // the LIVE callee and arms only on an exact disc match — must disarm a
            // site whose baked op differs from the live binding's op (e.g. a `logand`
            // site whose callee was re-aliased to `logior`). A shared disc would arm
            // it and run the wrong baked op; distinct discs make the mismatch disarm.
            SpecCalleeKind::ArithIntrinsic { op } => {
                debug_assert!(op <= 5, "ArithIntrinsic op discriminant out of range");
                Some(5 + op)
            }
            SpecCalleeKind::PredTypeOf => Some(11),
            SpecCalleeKind::PredClTypeOf => Some(12),
            SpecCalleeKind::PredFboundp => Some(13),
            SpecCalleeKind::PredAutoloadDoLoad => Some(14),
            SpecCalleeKind::CbsymTierA { .. }
            | SpecCalleeKind::CbsymFastMove { .. }
            | SpecCalleeKind::CbsymTierB => None,
            // JIT-only: never baked into an AOT object.
            SpecCalleeKind::Source | SpecCalleeKind::Constant => None,
        }
    }

    /// Number of distinct `Op::Call` spec discriminants [`to_spec_disc`](Self::to_spec_disc)
    /// assigns (0..DISC_COUNT). Salted into `ABI_TAG` so a renumber/count change
    /// re-tags stale `.so`s.
    #[doc(hidden)]
    pub const DISC_COUNT: u8 = 15;

    /// The inverse of [`to_spec_disc`](Self::to_spec_disc): the kind an AOT
    /// descriptor's baked discriminant names (`None` past `DISC_COUNT`).
    #[doc(hidden)]
    pub fn from_spec_disc(disc: u8) -> Option<Self> {
        Some(match disc {
            0 => SpecCalleeKind::Bytecode,
            1 => SpecCalleeKind::SubrGeneral,
            2 => SpecCalleeKind::PredRecordp,
            3 => SpecCalleeKind::PredSymbolWithPos,
            4 => SpecCalleeKind::EqInclProps,
            5..=10 => SpecCalleeKind::ArithIntrinsic { op: disc - 5 },
            11 => SpecCalleeKind::PredTypeOf,
            12 => SpecCalleeKind::PredClTypeOf,
            13 => SpecCalleeKind::PredFboundp,
            14 => SpecCalleeKind::PredAutoloadDoLoad,
            _ => return None,
        })
    }
}

/// A speculated direct-call site: an `Op::Call` whose callee slot provably
/// holds the constant symbol `sym`, fbound at compile time to the bytecode
/// object or fixed-arity builtin subr `expected_bits` (see `kind`). `slot`
/// indexes the leaf's armed-epoch slots.
#[derive(Clone, Copy)]
pub(crate) struct SpecSite {
    sym: u32,
    expected_bits: u64,
    slot: usize,
    kind: SpecCalleeKind,
}

/// Classify a compile-time function-cell binding for ordinary `Op::Call`
/// speculation, or return `None` for the generic path.
///
/// Only plain `Builtin` subrs qualify; special forms and context-callables
/// have different protocols. Both the site and resolved names exclude
/// `funcall`, `apply` and `eval` for reentry/depth/backtrace conservatism.
/// After dedicated intrinsics, all typed `A0..A8` entries use the fixed-value
/// arm, with `min_args <= nargs <= max_args`; wrong-arity calls stay generic.
/// `vectorp`, `keywordp` and `symbolp` stay General because their observable
/// answers require more than a tag test.
///
/// This expanded typed surface is specific to `Op::Call` and does not consult
/// `CBSYM_SPECIAL_NAMES`. Those exclusions apply to name-canonical
/// `Op::CallBuiltinSym` sites. Ordinary function-cell calls retain their epoch
/// and expected-value guards, which deopt on advice, defalias and fset.
fn subr_spec_kind(binding: Value, site_sym: SymId, nargs: usize) -> Option<SpecCalleeKind> {
    let (subr_sym, entry) = subr_entry_from_value(binding)?;
    if entry.dispatch_kind != SubrDispatchKind::Builtin {
        return None;
    }
    let site_name = resolve_sym(site_sym);
    let resolved_name = resolve_sym(subr_sym);
    if [site_name, resolved_name]
        .iter()
        .any(|name| matches!(*name, "funcall" | "apply" | "eval"))
    {
        return None;
    }
    // Bitwise-arith intrinsic (`logand`/`logior`/`logxor`, 2 args) — a GC-free
    // native `&`/`|`/`^` via `neovm_jit_arith_spec`. Classified HERE, before the
    // fixed-value branch, because these builtins are `ManySlice` variadics
    // that the typed branch rejects (they otherwise get full generic
    // dispatch — the biggest, easiest win). Match on `resolved_name` (the subr the
    // cell points to) so an alias `(fset 'myand (symbol-function 'logand))` still
    // intrinsifies; the per-site epoch/expected-bits guard deopts on redefinition.
    if let Some(op) = arith_intrinsic_op_by_name(resolved_name, nargs) {
        return Some(SpecCalleeKind::ArithIntrinsic { op });
    }
    // `cl-type-of` has a dedicated predicate intrinsic. Classify it by the
    // subr's own name before the general typed branch, as for the bit-ops.
    if resolved_name == "cl-type-of" && nargs == 1 {
        return Some(SpecCalleeKind::PredClTypeOf);
    }
    if Context::subr_entry_uses_fixed_value_call(entry) {
        if nargs < entry.min_args as usize {
            return None;
        }
        if entry.max_args.is_none_or(|max| nargs > max as usize) {
            return None;
        }
        Some(match (resolved_name, nargs) {
            ("recordp", 1) => SpecCalleeKind::PredRecordp,
            ("symbol-with-pos-p", 1) => SpecCalleeKind::PredSymbolWithPos,
            ("type-of", 1) => SpecCalleeKind::PredTypeOf,
            ("equal-including-properties", 2) => SpecCalleeKind::EqInclProps,
            ("fboundp", 1) => SpecCalleeKind::PredFboundp,
            ("autoload-do-load", 1..=3) => SpecCalleeKind::PredAutoloadDoLoad,
            _ => SpecCalleeKind::SubrGeneral,
        })
    } else {
        None
    }
}

/// `Op::CallBuiltinSym` specialization exclusions, independent of `Op::Call`.
/// The three `%%` operations have exact internal operands rather than native
/// declarations. The other names use registered native entries; their generic
/// named facade captures the function and arity for the fixed-slot dispatcher.
/// These name-canonical sites remain excluded even when a typed entry is
/// eligible for ordinary function-cell `Op::Call` speculation. This does not
/// enable callback/GC specialization on the CBSym path.
const CBSYM_SPECIAL_NAMES: &[&str] = &[
    "call-interactively",
    "start-kbd-macro",
    "end-kbd-macro",
    "call-last-kbd-macro",
    "execute-kbd-macro",
    "garbage-collect",
    "mapatoms",
    "maphash",
    "store-kbd-macro-event",
    "cancel-kbd-macro-events",
    "%%defvar",
    "%%defconst",
    "%%unimplemented-elc-bytecode",
];

/// Find direct-call speculation sites: the byte-compiler's standard call
/// shape `Constant(f) arg-push* Call(n)` where every op between the callee
/// push and its call only PUSHES new slots (Constant/Nil/True/Dup/StackRef —
/// the callee slot can't be rewritten), no jump target lands inside the
/// window, and `f` is currently fbound to either
///
/// * a BYTECODE object ([`SpecCalleeKind::Bytecode`]) — an epoch-equal check
///   on a bytecode binding proves it still names the same immutable bytecode
///   object; or
/// * a FIXED-ARITY builtin SUBR passing [`subr_spec_kind`]'s constraints
///   (Gap 1) — subr VALUE bits are stable (`Box::leak`'d, rewritten in place
///   by `update_static_subr_object_entry` keeping bits identical, and
///   `Context::install_subr` path bumps `function_epoch` on every rewrite), so the
///   same epoch/bits validation applies; the armed shims re-read the ENTRY
///   fresh per call precisely because of those in-place rewrites.
///
/// This full pass runs ONLY under `Some(obarray)` (see `lower_leaf_full`), so its
/// `Op::Call` SUBR speculation auto-excludes AOT — no AOT object bakes subr-spec
/// slot state or references the round-1/`Op::Call` spec shims (that is increment
/// B). The CBSym pass it ends with ([`append_cbsym_spec_sites`]) is obarray-FREE,
/// and the AOT baseline emit runs it separately ([`find_cbsym_spec_sites`]), so
/// AOT bodies DO reference the CBSym shims (increment A).
fn find_spec_sites(
    ops: &[Op],
    constants: &[Value],
    leaders: &[usize],
    obarray: &Obarray,
    cross_block: bool,
) -> HashMap<usize, SpecSite> {
    let mut sites = HashMap::new();
    let mut next_slot = 0usize;
    // Block-local abstract operand stack: a SUFFIX of the real stack where a
    // tracked slot is `Some(const-idx)` iff it provably holds that SYMBOL
    // constant (pushed by `Op::Constant`, copied only through the
    // stack-shuffling ops modeled in [`spec_tag_transfer`]). An `Op::Call(n)`
    // whose callee slot (n below the top) carries a tag becomes a speculation
    // site — this generalizes the old scan, which required every argument
    // between the callee push and the call to be a TRIVIAL push and therefore
    // rejected any call with a computed argument (e.g. a self-recursive
    // `(fib (- n 1))`, whose `Op::Sub` disqualified the site and pinned every
    // recursive call to the generic shim).
    //
    // Soundness split: this pass SELECTS sites; the `Op::Call` lowering only
    // emits the spec shim after independently PROVING (SSA inspection,
    // `callee_is_symbol_const`) that the callee slot's value is the site's
    // symbol constant, or — for a site whose callee crossed a block boundary
    // (`cross_block`, JIT only) — behind a run-time check of the callee's
    // bits. A divergence between this model and the lowering degrades to the
    // generic call, never a wrong-callee speculation.
    //
    // Suffix discipline: each leader starts from the tags every predecessor
    // agrees on (`cross_block`) or from nothing, and an unmodeled op forgets
    // everything; pops past the suffix bottom just empty it (the values below
    // were already unknown) and later pushes re-grow it, so top-relative
    // reads inside the suffix stay exact.
    let entry = if cross_block {
        spec_tag_entry_states(ops, constants, leaders)
    } else {
        HashMap::new()
    };
    let mut tags: Vec<Option<u16>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        if leaders.binary_search(&i).is_ok() {
            tags.clear();
            if let Some(agreed) = entry.get(&i) {
                tags.extend_from_slice(agreed);
            }
        }
        if let op @ (Op::Call(n) | Op::Apply(n)) = op {
            let nargs = *n as usize;
            // Site check BEFORE applying the call's stack effect: the
            // callee sits nargs below the top (Apply never speculates).
            if matches!(op, Op::Call(_))
                && tags.len() > nargs
                && let Some(cidx) = tags[tags.len() - 1 - nargs]
                && let Some(sym_val) = constants.get(cidx as usize)
                && let Some(sym_id) = sym_val.as_bare_symbol_id()
                && let Some(binding) = obarray.symbol_function_id(sym_id)
            {
                let kind = if binding.is_bytecode() {
                    Some(SpecCalleeKind::Bytecode)
                } else {
                    subr_spec_kind(binding, sym_id, nargs)
                };
                if let Some(kind) = kind {
                    sites.insert(
                        i,
                        SpecSite {
                            sym: sym_id.to_raw(),
                            expected_bits: binding.bits() as u64,
                            slot: next_slot,
                            kind,
                        },
                    );
                    next_slot += 1;
                }
            }
        }
        spec_tag_transfer(op, constants, &mut tags);
    }
    // R2: CallBuiltinSym intrinsic sites (self-contained per-op, classified by
    // NAME — obarray-free). Runs for BOTH JIT (here) and AOT baseline emit (via
    // `find_cbsym_spec_sites`, increment A); continues the slot numbering from the
    // `Op::Call` pass above so the JIT map is byte-identical.
    append_cbsym_spec_sites(ops, &mut sites, &mut next_slot);
    sites
}

/// The symbol-constant tags one op leaves on [`find_spec_sites`]' abstract
/// operand stack suffix (control-flow edges are [`spec_tag_entry_states`]').
pub(crate) fn spec_tag_transfer(op: &Op, constants: &[Value], tags: &mut Vec<Option<u16>>) {
    match op {
        Op::Constant(cidx) => {
            // A SYMBOL constant (a speculation callee) or a BYTECODE constant
            // (an inlining callee, `inline::fuse_calls`); every consumer
            // re-checks which it has.
            let tag = constants
                .get(*cidx as usize)
                .filter(|v| v.as_bare_symbol_id().is_some() || v.is_bytecode())
                .map(|_| *cidx);
            tags.push(tag);
        }
        Op::Nil | Op::True => tags.push(None),
        Op::Dup => {
            let t = tags.last().copied().flatten();
            tags.push(t);
        }
        Op::StackRef(n) => {
            let n = *n as usize;
            let t = if tags.len() > n {
                tags[tags.len() - 1 - n]
            } else {
                None
            };
            tags.push(t);
        }
        Op::StackSet(n) => {
            // Interpreter semantics: the top value moves into the slot `n`
            // below it, then the top is dropped (n == 0 is a plain pop).
            let n = *n as usize;
            let t = tags.pop().flatten();
            if n > 0 && tags.len() >= n {
                let d = tags.len() - n;
                tags[d] = t;
            }
        }
        Op::DiscardN(raw) => {
            let preserve_tos = (raw & 0x80) != 0;
            let n = (raw & 0x7F) as usize;
            if preserve_tos && n > 0 {
                // The top survives, landing n slots lower.
                let t = tags.pop().flatten();
                for _ in 0..n.min(tags.len()) {
                    tags.pop();
                }
                tags.push(t);
            } else {
                for _ in 0..n.min(tags.len()) {
                    tags.pop();
                }
            }
        }
        Op::Call(n) | Op::Apply(n) => {
            // [func a1 .. aN] -> [result]
            let nargs = *n as usize;
            for _ in 0..(nargs + 1).min(tags.len()) {
                tags.pop();
            }
            tags.push(None);
        }
        other => match simple_effect(other) {
            Ok((needs, delta)) => {
                // For every op reaching this arm, `needs` IS the consumed
                // operand count and `needs + delta` the produced count.
                // The ops where that identity does NOT hold — the
                // stack-shuffling Dup/StackRef/StackSet/DiscardN (reads
                // without consuming / writes in place) — are all handled
                // explicitly above, as are Constant/Nil/True/Call/Apply.
                let consumed = needs;
                let produced = (needs as i64 + delta).max(0) as usize;
                for _ in 0..consumed.min(tags.len()) {
                    tags.pop();
                }
                for _ in 0..produced {
                    tags.push(None);
                }
            }
            // Control flow / anything unmodeled: forget everything.
            Err(_) => tags.clear(),
        },
    }
}

/// The tags each block of a JIT body starts with: what every predecessor
/// that reaches it agrees on, as a forward must-analysis over the goto edges
/// (a slot two edges disagree on, or one only the longer suffix knows, is
/// unknown). eieio's generated code pushes a callee, then an inlined
/// `cl-defstruct` type check — `type-of`, `memq`, a conditional jump and a
/// join — then the arguments, so the block-local scan lost every such call
/// (gethash, alist-get, rassq, copy-sequence, `eieio--initarg-to-attribute`:
/// ~700 calls per `make-instance` repeat through the generic call path).
///
/// Only a selection heuristic: a switch target or handler entry this does not
/// model starts unknown or from its modeled predecessors, and the lowering
/// re-checks every cross-block callee at run time.
pub(crate) fn spec_tag_entry_states(
    ops: &[Op],
    constants: &[Value],
    leaders: &[usize],
) -> HashMap<usize, Vec<Option<u16>>> {
    let n = ops.len();
    let next_leader = |i: usize| {
        let at = leaders.partition_point(|&l| l <= i);
        leaders.get(at).copied().unwrap_or(n)
    };
    let mut entry: HashMap<usize, Vec<Option<u16>>> = HashMap::new();
    let mut work: Vec<usize> = Vec::new();
    let flow = |target: usize,
                incoming: &[Option<u16>],
                entry: &mut HashMap<usize, Vec<Option<u16>>>,
                work: &mut Vec<usize>| {
        if target >= n {
            return;
        }
        let meet = match entry.get(&target) {
            None => incoming.to_vec(),
            Some(current) => {
                let k = current.len().min(incoming.len());
                current[current.len() - k..]
                    .iter()
                    .zip(&incoming[incoming.len() - k..])
                    .map(|(&a, &b)| if a == b { a } else { None })
                    .collect()
            }
        };
        // Unknown slots at the bottom of a suffix carry nothing.
        let known_from = meet.iter().position(Option::is_some).unwrap_or(meet.len());
        let meet = meet[known_from..].to_vec();
        if entry.get(&target) != Some(&meet) {
            entry.insert(target, meet);
            work.push(target);
        }
    };
    flow(0, &[], &mut entry, &mut work);
    while let Some(block) = work.pop() {
        let mut tags = entry[&block].clone();
        let end = next_leader(block);
        let mut falls_through = true;
        for op in &ops[block..end] {
            match op {
                Op::Return | Op::Throw => {
                    falls_through = false;
                    break;
                }
                Op::Goto(t) => {
                    flow(*t as usize, &tags, &mut entry, &mut work);
                    falls_through = false;
                    break;
                }
                Op::GotoIfNil(t) | Op::GotoIfNotNil(t) => {
                    tags.pop();
                    flow(*t as usize, &tags, &mut entry, &mut work);
                }
                Op::GotoIfNilElsePop(t) | Op::GotoIfNotNilElsePop(t) => {
                    flow(*t as usize, &tags, &mut entry, &mut work);
                    tags.pop();
                }
                Op::PushConditionCase(t) | Op::PushConditionCaseRaw(t) | Op::PushCatch(t) => {
                    flow(*t as usize, &[], &mut entry, &mut work);
                    spec_tag_transfer(op, constants, &mut tags);
                }
                _ => spec_tag_transfer(op, constants, &mut tags),
            }
        }
        if falls_through {
            flow(end, &tags, &mut entry, &mut work);
        }
    }
    entry
}

/// The CallBuiltinSym intrinsic classification pass of [`find_spec_sites`], split
/// out so the AOT baseline emit (`obarray=None`) can run it WITHOUT the `Op::Call`
/// subr pass (increment B). A `CallBuiltinSym` op is self-contained (it carries
/// its callee SymId + the EXACT nargs), so there is no callee-slot-rewrite window
/// to validate and no jump-target hazard — classify in place by NAME.
/// [`cbsym_spec_kind`] consults ONLY the static subr table + name resolution (NO
/// obarray), so it classifies identically at JIT emit (`Some(obarray)`) and AOT
/// emit (`None`). Sites are keyed at the op's own index (disjoint from the
/// `Op::Call` indices: an index is one op) and numbered from `*next_slot`.
///
/// CBSym is SLOTLESS/EPOCHLESS: a site carries a `slot` index for uniformity with
/// the `Op::Call` sites, but its lowering (`Op::CallBuiltinSym` arm) reads ONLY
/// the site's `kind` (Tier-A `which` / Tier-B) — it never bakes the slot pointer
/// or `expected_bits`. So an AOT body needs no per-site descriptor entry.
fn append_cbsym_spec_sites(
    ops: &[Op],
    sites: &mut HashMap<usize, SpecSite>,
    next_slot: &mut usize,
) {
    for (i, op) in ops.iter().enumerate() {
        let Op::CallBuiltinSym(sym, n) = op else {
            continue;
        };
        let Some(kind) = cbsym_spec_kind(*sym, *n as usize) else {
            continue;
        };
        sites.insert(
            i,
            SpecSite {
                sym: sym.to_raw(),
                // Unused for CBSym: the target is name-canonical (no epoch
                // guard); the shim recomputes `subr_from_sym_id(sym)` itself.
                expected_bits: 0,
                slot: *next_slot,
                kind,
            },
        );
        *next_slot += 1;
    }
}

/// R2 increment A: the CBSym-only speculation-site map for the AOT baseline emit
/// (`obarray=None`). The `Op::Call` subr speculation stays JIT-only (needs a live
/// obarray binding — increment B), but CBSym is name-canonical + obarray-free, so
/// AOT bodies get the Tier-A/B fast shims too. Slots number from 0; the sites'
/// slot pointers are never baked (CBSym is slotless — see [`append_cbsym_spec_sites`]).
fn find_cbsym_spec_sites(ops: &[Op]) -> HashMap<usize, SpecSite> {
    let mut sites = HashMap::new();
    let mut next_slot = 0usize;
    append_cbsym_spec_sites(ops, &mut sites, &mut next_slot);
    sites
}

/// R2 increment B2 tier-pivot: does this body have ≥1 `Op::Call` subr/bytecode
/// speculation site against the LIVE `obarray`? Used by the AOT EMIT path
/// (`compile_leaf_to_object` / `build_preload_object`) to force a spec-bearing body
/// to the BASELINE tier (only it bakes the `Op::Call` spec fast paths) AND by the
/// LOAD path (`live_reloc_for_emit_tier`) to pick the matching baseline reloc
/// collector — so both agree and the leaf actually serves. Obarray-classified, so a
/// callee redefined away from a spec kind between dump + load simply yields `false`
/// (the recipe-compare / re-classify then keep it sound — bail-to-JIT or DISARM).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn has_op_call_spec_sites(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    obarray: &Obarray,
) -> bool {
    // No offset map on the AOT paths: they turn Switch bodies away first.
    debug_assert!(!super::aot::aot_body_has_switch(ops));
    let Ok(cfg) = analyze_cfg(ops, constants, None, arity) else {
        return false;
    };
    find_spec_sites(ops, constants, &cfg.leaders, obarray, false)
        .values()
        .any(|s| s.kind.to_spec_disc().is_some())
}

/// R2 increment B2: finalize a baseline leaf's speculation-site map for AOT emit —
/// DROP any `Op::Call` spec site whose callee symbol isn't in the reloc vector
/// (`materialize_op_sym_id` would otherwise bake a session SymId; the site then
/// falls to the generic `None` arm — the leaf still emits, never bails), RENUMBER
/// the surviving slots densely (`Op::Call` spec sites 0..K, then the slotless CBSym
/// sites K..N) so the loader's descriptor position IS the codegen slot index, and
/// return the surviving `Op::Call` sites as [`AotSpecSite`]s in slot order.
///
/// (In practice a callee push is always the `Op::Constant` that
/// `collect_baseline_aot_relocs` collected, so the drop path is defence-in-depth.)
fn finalize_baseline_spec_sites(
    spec_sites: &mut HashMap<usize, SpecSite>,
    ops: &[Op],
    reloc_index: &std::collections::HashMap<usize, u32>,
) -> Vec<super::aot::AotSpecSite> {
    // Snapshot (op_idx, site) in the original slot order (find_spec_sites numbers
    // Op::Call sites first, then CBSym), then rebuild the map with dense slots.
    let mut ordered: Vec<(usize, SpecSite)> = spec_sites.iter().map(|(&op, s)| (op, *s)).collect();
    ordered.sort_by_key(|(_, s)| s.slot);
    spec_sites.clear();
    let mut aot_sites: Vec<super::aot::AotSpecSite> = Vec::new();
    let mut next_slot = 0usize;
    // Pass 1: the Op::Call subr/bytecode spec sites (own the descriptor entries).
    for (op_idx, mut site) in ordered
        .iter()
        .copied()
        .filter(|(_, s)| s.kind.to_spec_disc().is_some())
    {
        let key = (site.sym as usize) << TAG_BITS | TAG_SYMBOL;
        let Some(&callee_reloc_idx) = reloc_index.get(&key) else {
            continue; // DROP — un-reloc'd callee → generic None arm; do NOT bail.
        };
        let nargs = match ops.get(op_idx) {
            Some(Op::Call(n)) => *n,
            _ => continue, // spec sites are keyed at an Op::Call; be defensive.
        };
        let kind_disc = site
            .kind
            .to_spec_disc()
            .expect("filtered to an Op::Call spec disc");
        site.slot = next_slot;
        next_slot += 1;
        spec_sites.insert(op_idx, site);
        aot_sites.push(super::aot::AotSpecSite {
            kind_disc,
            which: 0,
            nargs,
            callee_reloc_idx,
        });
    }
    // Pass 2: the slotless CBSym sites (no descriptor entry), renumbered after.
    for (op_idx, mut site) in ordered
        .iter()
        .copied()
        .filter(|(_, s)| s.kind.to_spec_disc().is_none())
    {
        site.slot = next_slot;
        next_slot += 1;
        spec_sites.insert(op_idx, site);
    }
    aot_sites
}

/// Resolve the static target set of the `Op::Switch` at `i`: the byte
/// compiler always pushes the jump table as a constant immediately before the
/// switch, so require `ops[i-1]` to be that `Constant`, the constant to be a
/// hash table, and every table value to be a fixnum address
/// resolving (through the GNU byte-offset map when present) to an in-range
/// instruction index. Returns deduplicated `(raw address, instruction index)`
/// pairs; anything else bails to the interpreter.
///
/// The resolver itself is the bytecode module's
/// [`switch_static_targets`](crate::emacs_core::bytecode::decode::switch_static_targets):
/// the stack verifier admits `Switch` from the same set, so the interpreter's
/// verified driver and compiled code agree on what a jump table may hold.
fn switch_static_targets(
    ops: &[Op],
    constants: &[Value],
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    i: usize,
) -> Result<Vec<(i64, usize)>, CompileError> {
    use crate::emacs_core::bytecode::decode::SwitchTargetError as E;
    crate::emacs_core::bytecode::decode::switch_static_targets(ops, constants, offset_map, i)
        .map_err(|error| match error {
            E::NoConstantTable | E::NotHashTable | E::NonFixnumTarget => {
                CompileError::UnsupportedOp("switch-dynamic")
            }
            E::TargetOutOfRange => CompileError::BadOperand,
        })
}

/// Basic-block analysis: sorted block leaders, the operand-stack depth at each
/// block's entry, its outstanding binding count and active-handler stack, the
/// resolved static target sets of every `Op::Switch`, and the max depth seen at
/// any block boundary.
pub(crate) struct Cfg {
    pub(crate) leaders: Vec<usize>,
    pub(crate) entry_depth: HashMap<usize, usize>,
    pub(crate) entry_binds: HashMap<usize, usize>,
    pub(crate) entry_handlers: HashMap<usize, Vec<HandlerStatic>>,
    pub(crate) switch_targets: HashMap<usize, Vec<(i64, usize)>>,
    pub(crate) max_depth: usize,
}

/// Record that `target` is entered with stack depth `d`, outstanding dynamic
/// bind count `binds`, and active handler stack `handlers`, scheduling it for
/// analysis on first sight. Depth, bind count, and handler stack must be
/// non-negative and consistent across all paths (the byte-compiler guarantees
/// a single static value per program point), so each block is analyzed once.
#[allow(clippy::too_many_arguments)] // dataflow successor state remains split for in-place updates
fn push_succ(
    entry_depth: &mut HashMap<usize, usize>,
    entry_binds: &mut HashMap<usize, usize>,
    entry_handlers: &mut HashMap<usize, Vec<HandlerStatic>>,
    work: &mut Vec<usize>,
    target: usize,
    d: i64,
    binds: usize,
    handlers: &[HandlerStatic],
) -> Result<(), CompileError> {
    if d < 0 {
        return Err(CompileError::StackUnderflow);
    }
    let d = d as usize;
    match entry_depth.get(&target) {
        Some(&existing) if existing != d => {
            Err(CompileError::UnsupportedOp("inconsistent stack depth"))
        }
        Some(_) => {
            if entry_binds.get(&target).copied().unwrap_or(0) != binds {
                return Err(CompileError::UnsupportedOp("inconsistent bind depth"));
            }
            if entry_handlers
                .get(&target)
                .is_none_or(|existing| existing != handlers)
            {
                return Err(CompileError::UnsupportedOp("inconsistent handler stack"));
            }
            Ok(())
        }
        None => {
            entry_depth.insert(target, d);
            entry_binds.insert(target, binds);
            entry_handlers.insert(target, handlers.to_vec());
            work.push(target);
            Ok(())
        }
    }
}

/// Partition `ops` into basic blocks and compute the operand-stack depth at each
/// block boundary, validating that every op is supported, jump targets are in
/// range, depth never underflows, and every path ends in `Return`.
pub(crate) fn analyze_cfg(
    ops: &[Op],
    constants: &[Value],
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    arity: usize,
) -> Result<Cfg, CompileError> {
    let n = ops.len();
    if n == 0 {
        return Err(CompileError::NoReturn);
    }

    // 1. Block leaders: index 0, every jump target, and every index following a
    //    branch/goto/return.
    let mut leader_set: BTreeSet<usize> = BTreeSet::new();
    let mut switch_targets: HashMap<usize, Vec<(i64, usize)>> = HashMap::new();
    leader_set.insert(0);
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::Switch => {
                // Resolve the static target set now (bails for non-constant
                // tables); every target is a leader, plus the miss
                // fall-through.
                let targets = switch_static_targets(ops, constants, offset_map, i)?;
                for &(_, t) in &targets {
                    leader_set.insert(t);
                }
                if i + 1 < n {
                    leader_set.insert(i + 1);
                }
                switch_targets.insert(i, targets);
            }
            Op::Goto(t)
            | Op::GotoIfNil(t)
            | Op::GotoIfNotNil(t)
            | Op::GotoIfNilElsePop(t)
            | Op::GotoIfNotNilElsePop(t) => {
                let t = *t as usize;
                if t >= n {
                    return Err(CompileError::BadOperand);
                }
                leader_set.insert(t);
                if i + 1 < n {
                    leader_set.insert(i + 1);
                }
            }
            // Handler pushes end their block (the lowering emits an anchor
            // edge to the handler target) and make the target a leader.
            Op::PushConditionCase(t) | Op::PushConditionCaseRaw(t) | Op::PushCatch(t) => {
                let t = *t as usize;
                if t >= n {
                    return Err(CompileError::BadOperand);
                }
                leader_set.insert(t);
                if i + 1 < n {
                    leader_set.insert(i + 1);
                }
            }
            Op::Return | Op::Throw if i + 1 < n => {
                leader_set.insert(i + 1);
            }
            _ => {}
        }
    }
    let leaders: Vec<usize> = leader_set.into_iter().collect();
    let next_leader = |idx: usize| {
        let next = leaders.partition_point(|&leader| leader <= idx);
        leaders.get(next).copied().unwrap_or(n)
    };

    // 2. Propagate entry depths over the CFG (worklist). Guards deopt at a
    // PRECISE pc (the interpreter resumes mid-function with the live state),
    // so side effects before a guard are fine — no poisoning dimension.
    let mut entry_depth: HashMap<usize, usize> = HashMap::new();
    let mut entry_binds: HashMap<usize, usize> = HashMap::new();
    let mut entry_handlers: HashMap<usize, Vec<HandlerStatic>> = HashMap::new();
    entry_depth.insert(0, arity);
    entry_binds.insert(0, 0);
    entry_handlers.insert(0, Vec::new());
    let mut work = vec![0usize];
    let mut max_depth = arity;

    while let Some(l) = work.pop() {
        let mut cur = entry_depth[&l] as i64;
        let mut binds = entry_binds.get(&l).copied().unwrap_or(0);
        let mut handlers = entry_handlers.get(&l).cloned().unwrap_or_default();
        let end = next_leader(l);
        let mut terminated = false;
        for op in &ops[l..end] {
            // The terminator (if any) is always the last op of the block.
            match op {
                Op::Return => {
                    if cur < 1 {
                        return Err(CompileError::StackUnderflow);
                    }
                    // Returning with outstanding binds is fine: the frame
                    // unwind in CompiledLeaf::call unbinds to the entry base,
                    // exactly like cleanup_bytecode_frame.
                    terminated = true;
                    break;
                }
                Op::Throw => {
                    // [tag value] -> non-local exit; a terminator for compiled
                    // code (no local handlers exist — handler opcodes bail).
                    if cur < 2 {
                        return Err(CompileError::StackUnderflow);
                    }
                    terminated = true;
                    break;
                }
                Op::Goto(t) => {
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        *t as usize,
                        cur,
                        binds,
                        &handlers,
                    )?;
                    terminated = true;
                    break;
                }
                Op::GotoIfNil(t) | Op::GotoIfNotNil(t) => {
                    if cur < 1 {
                        return Err(CompileError::StackUnderflow);
                    }
                    cur -= 1; // pop the condition
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        *t as usize,
                        cur,
                        binds,
                        &handlers,
                    )?;
                    // fall-through
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        end,
                        cur,
                        binds,
                        &handlers,
                    )?;
                    terminated = true;
                    break;
                }
                Op::GotoIfNilElsePop(t) | Op::GotoIfNotNilElsePop(t) => {
                    if cur < 1 {
                        return Err(CompileError::StackUnderflow);
                    }
                    // The jump preserves TOS (depth cur); the fall-through pops it.
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        *t as usize,
                        cur,
                        binds,
                        &handlers,
                    )?;
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        end,
                        cur - 1,
                        binds,
                        &handlers,
                    )?;
                    terminated = true;
                    break;
                }
                Op::Switch => {
                    // [dispatch table] -> jump to a static target or fall
                    // through on a miss. The target set was resolved in the
                    // leader pass.
                    if end >= n {
                        return Err(CompileError::NoReturn);
                    }
                    if cur < 2 {
                        return Err(CompileError::StackUnderflow);
                    }
                    cur -= 2;
                    // The Switch is the last op of its block (pass 1 made the
                    // following index a leader), so `end` is the fall-through.
                    let i = end - 1;
                    for &(_, t) in switch_targets.get(&i).expect("resolved in pass 1") {
                        push_succ(
                            &mut entry_depth,
                            &mut entry_binds,
                            &mut entry_handlers,
                            &mut work,
                            t,
                            cur,
                            binds,
                            &handlers,
                        )?;
                    }
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        end,
                        cur,
                        binds,
                        &handlers,
                    )?;
                    terminated = true;
                    break;
                }
                Op::PushConditionCase(t) | Op::PushConditionCaseRaw(t) | Op::PushCatch(t) => {
                    if end >= n {
                        // A push as the final op would fall off the end.
                        return Err(CompileError::NoReturn);
                    }
                    // Raw/Catch consume the conditions/tag operand first.
                    if !matches!(op, Op::PushConditionCase(_)) {
                        if cur < 1 {
                            return Err(CompileError::StackUnderflow);
                        }
                        cur -= 1;
                    }
                    // Handler edge: entered with the push-time stack plus the
                    // error value, the handler stack as of BEFORE this push
                    // (the matched frame and everything above it were popped
                    // by the unwind), and the push-time bind count (the catch
                    // restored the specpdl/bind state).
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        *t as usize,
                        cur + 1,
                        binds,
                        &handlers,
                    )?;
                    if cur as usize + 1 > max_depth {
                        max_depth = cur as usize + 1;
                    }
                    handlers.push((*t as usize, cur as usize));
                    // Fall-through edge: same stack, handler now active.
                    push_succ(
                        &mut entry_depth,
                        &mut entry_binds,
                        &mut entry_handlers,
                        &mut work,
                        end,
                        cur,
                        binds,
                        &handlers,
                    )?;
                    terminated = true;
                    break;
                }
                Op::PopHandler => {
                    // Normal exit from a protected extent: drop the innermost
                    // static handler. No stack effect; non-poisoning (the pop
                    // is a silent registration change — a deopt-rerun re-pushes
                    // and re-pops it after the frame unwind truncated ours).
                    if handlers.pop().is_none() {
                        return Err(CompileError::UnsupportedOp("unbalanced-pophandler"));
                    }
                }
                other => {
                    let (needs, delta) = simple_effect(other)?;
                    if cur < needs as i64 {
                        return Err(CompileError::StackUnderflow);
                    }
                    cur += delta;
                    if cur as usize > max_depth {
                        max_depth = cur as usize;
                    }
                    match other {
                        Op::VarBind(_)
                        | Op::SaveCurrentBuffer
                        | Op::SaveExcursion
                        | Op::SaveRestriction
                        | Op::UnwindProtectPop => binds += 1,
                        Op::Unbind(un) => {
                            let un = *un as usize;
                            if un > binds {
                                // Unbinding more than this function bound —
                                // bail to the interpreter, which reports
                                // invalid byte-code without unwinding callers.
                                return Err(CompileError::UnsupportedOp("unbalanced-unbind"));
                            }
                            binds -= un;
                        }
                        _ => {}
                    }
                }
            }
        }
        if !terminated {
            // Block falls through into the next leader (guaranteed to exist and
            // be < n; a block running off the end with no Return is invalid).
            if end >= n {
                return Err(CompileError::NoReturn);
            }
            push_succ(
                &mut entry_depth,
                &mut entry_binds,
                &mut entry_handlers,
                &mut work,
                end,
                cur,
                binds,
                &handlers,
            )?;
        }
    }

    for &d in entry_depth.values() {
        max_depth = max_depth.max(d);
    }
    Ok(Cfg {
        leaders,
        entry_depth,
        entry_binds,
        entry_handlers,
        switch_targets,
        max_depth,
    })
}

/// Apply one non-terminator op's effect to the known-fixnum operand-stack model
/// `k` (parallel to the real operand stack: `k[i]` is `true` iff position `i` is
/// PROVABLY a fixnum). Returns `Err(())` for any op this analysis does not model
/// precisely, so the caller bails the whole function (conservative — no guard is
/// elided). Fixnum constants and fixnum arithmetic results are `true`;
/// StackRef/Dup/StackSet/DiscardN move bits; everything else is `false`.
fn apply_known_fixnum_op(
    pc: usize,
    op: &Op,
    constants: &[Value],
    k: &mut Vec<bool>,
) -> Result<(), ()> {
    match op {
        Op::Constant(idx) => {
            let is_fix = constants
                .get(*idx as usize)
                .map(|v| (v.bits() & FIXNUM_CHECK_MASK) == FIXNUM_CHECK_VALUE)
                .unwrap_or(false);
            k.push(is_fix);
        }
        Op::Nil | Op::True => k.push(false),
        Op::StackRef(j) => {
            let n = *j as usize;
            let v = *k.get(k.len().checked_sub(1 + n).ok_or(())?).ok_or(())?;
            k.push(v);
        }
        Op::Dup => {
            let v = *k.last().ok_or(())?;
            k.push(v);
        }
        Op::StackSet(j) => {
            let n = *j as usize;
            let v = k.pop().ok_or(())?;
            if n >= 1 {
                let idx = k.len().checked_sub(n).ok_or(())?;
                k[idx] = v;
            }
        }
        Op::Pop => {
            k.pop().ok_or(())?;
        }
        Op::DiscardN(raw) => {
            let n = (*raw & 0x7F) as usize;
            let preserve = (*raw & 0x80) != 0 && n > 0;
            if preserve {
                let tos = k.pop().ok_or(())?;
                let keep = k.len().checked_sub(n).ok_or(())?;
                k.truncate(keep);
                k.push(tos);
            } else {
                let keep = k.len().checked_sub(n).ok_or(())?;
                k.truncate(keep);
            }
        }
        // `+ - * /` have a FLOAT lowering (lowering.rs `Op::Add | Op::Sub |
        // Op::Mul | Op::Div`): at a site whose `NumericFeedback` is `Float`
        // the result is a BOXED FLOAT, not a fixnum. This analysis was
        // feedback-blind and labelled every arithmetic result a known fixnum,
        // so a float that crossed a block edge into a `1+` reached
        // `stack_as_raw` with its `guard_fixnum` ELIDED and was `sshr`'d as a
        // pointer — a silent wrong value (`(1+ 203.0)` -> 35184269711586),
        // live since the float lowering landed. Read the same snapshot the
        // lowering reads: only a non-Float site yields a fixnum here.
        // A `FixnumOnly` site guards both operands and range-checks, so its
        // result IS a fixnum (or deopts). An `Other` site's generic fallback
        // (`arith_site_takes_generic`) returns whatever the builtin does — a
        // bignum from an overflow — so it is not.
        Op::Add | Op::Sub | Op::Mul | Op::Div => {
            k.pop().ok_or(())?;
            k.pop().ok_or(())?;
            k.push(
                active_numeric_feedback(pc) != crate::emacs_core::jit::NumericFeedback::Float
                    && !arith_site_takes_generic(op, pc),
            );
        }
        // No float lowering: `guard_fixnum` on both operands, range-checked,
        // retagged -> fixnum — unless the site takes the generic fallback.
        Op::Rem | Op::Max | Op::Min => {
            k.pop().ok_or(())?;
            k.pop().ok_or(())?;
            k.push(!arith_site_takes_generic(op, pc));
        }
        Op::Add1 | Op::Sub1 | Op::Negate => {
            k.pop().ok_or(())?;
            k.push(!arith_site_takes_generic(op, pc));
        }
        // Operand-consuming ops whose result is NOT a known fixnum: pop `needs`
        // (== the operands consumed for these) and push the results as unknown.
        // `simple_effect` is authoritative for the depth change.
        Op::Eq
        | Op::Eqlsign
        | Op::Lss
        | Op::Gtr
        | Op::Leq
        | Op::Geq
        | Op::Null
        | Op::Not
        | Op::Consp
        | Op::Stringp
        | Op::Listp
        | Op::Symbolp
        | Op::Integerp
        | Op::Numberp
        | Op::Car
        | Op::Cdr
        | Op::CarSafe
        | Op::CdrSafe
        | Op::Cons
        | Op::Aset
        | Op::List(_)
        | Op::Call(_)
        | Op::Apply(_)
        | Op::CallBuiltin(..)
        | Op::CallBuiltinSym(..)
        | Op::VarRef(_)
        | Op::VarSet(_)
        | Op::VarBind(_)
        | Op::Unbind(_)
        | Op::UnwindProtectPop
        | Op::SaveCurrentBuffer
        | Op::SaveExcursion
        | Op::SaveRestriction => {
            let (needs, delta) = simple_effect(op).map_err(|_| ())?;
            // These ops (unlike StackRef/Dup/StackSet/DiscardN) consume exactly
            // their top `needs` operands, so popping `needs` keeps `k` aligned.
            for _ in 0..needs {
                k.pop().ok_or(())?;
            }
            let pushes = needs as i64 + delta;
            for _ in 0..pushes.max(0) {
                k.push(false);
            }
        }
        // Direct/slice builtin dispatch (e.g. `1+`-as-subr): pop nargs, push one
        // unknown result. Detected the same way `simple_effect` does.
        other if direct_builtin_spec(other).is_some() || slice_builtin_spec(other).is_some() => {
            let (needs, delta) = simple_effect(other).map_err(|_| ())?;
            for _ in 0..needs {
                k.pop().ok_or(())?;
            }
            let pushes = needs as i64 + delta;
            for _ in 0..pushes.max(0) {
                k.push(false);
            }
        }
        // Anything else (Switch/handler ops/unmodeled) -> bail.
        _ => return Err(()),
    }
    Ok(())
}

/// **Cross-block redundant-guard elimination — the analysis.** Wired into
/// `lower_leaf_full`; an OSR entry guards the header's proven slots before
/// adding its new predecessor edge to the same fixed point.
///
/// Forward dataflow fixpoint over the CFG: for each block leader, the operand-
/// stack SLOTS provably fixnum at block entry. A slot is known-fixnum at entry
/// iff it is known-fixnum on EVERY predecessor edge (meet = AND); loops need the
/// fixpoint (the back-edge induction value depends on the slot's own bit). It is
/// a MUST analysis, so non-entry blocks start at TOP (all-`true`) and are
/// narrowed by predecessors; the entry block starts all-`false` (args untyped).
///
/// Conservative: returns an EMPTY map (no elision anywhere) for any function
/// containing an op this analysis does not model precisely (catch/
/// condition-case handlers, ...). `cfg` must come from [`analyze_cfg`] on the
/// same `ops`. Numeric feedback and the masked dynamic constant prefix must
/// match the view used by instruction lowering.
fn compute_known_fixnum_slots(
    ops: &[Op],
    constants: &[Value],
    cfg: &Cfg,
) -> HashMap<usize, Vec<bool>> {
    let n = ops.len();
    let empty = HashMap::new();

    // in[leader] = known-fixnum bits at block entry. Entry (0) is all-false;
    // every other block starts at TOP for the AND fixpoint.
    let mut in_sets: HashMap<usize, Vec<bool>> = HashMap::new();
    for &l in &cfg.leaders {
        let d = cfg.entry_depth.get(&l).copied().unwrap_or(0);
        in_sets.insert(l, vec![l != 0; d]);
    }

    // AND a predecessor contribution into a successor's in-set; report narrowing.
    fn meet(into: &mut [bool], contrib: &[bool]) -> bool {
        let mut changed = false;
        for (slot, &c) in into.iter_mut().zip(contrib.iter()) {
            if *slot && !c {
                *slot = false;
                changed = true;
            }
        }
        changed
    }

    let mut iterate = true;
    while iterate {
        iterate = false;
        for (leader_index, &l) in cfg.leaders.iter().enumerate() {
            let mut k = in_sets[&l].clone();
            let end = cfg.leaders.get(leader_index + 1).copied().unwrap_or(n);
            let mut edges: Vec<(usize, Vec<bool>)> = Vec::new();
            let mut terminated = false;
            for (off, op) in ops[l..end].iter().enumerate() {
                match op {
                    Op::Return | Op::Throw => {
                        terminated = true;
                        break;
                    }
                    Op::Goto(t) => {
                        edges.push((*t as usize, k.clone()));
                        terminated = true;
                        break;
                    }
                    Op::GotoIfNil(t) | Op::GotoIfNotNil(t) => {
                        if k.pop().is_none() {
                            return empty;
                        }
                        edges.push((*t as usize, k.clone()));
                        edges.push((end, k.clone()));
                        terminated = true;
                        break;
                    }
                    Op::GotoIfNilElsePop(t) | Op::GotoIfNotNilElsePop(t) => {
                        // The jump preserves TOS; the fall-through pops it.
                        edges.push((*t as usize, k.clone()));
                        let mut ft = k.clone();
                        if ft.pop().is_none() {
                            return empty;
                        }
                        edges.push((end, ft));
                        terminated = true;
                        break;
                    }
                    Op::Switch => {
                        // `[value table]` -> a static target, or the
                        // fall-through on a miss. Both operands are popped and
                        // every edge sees the same set. Unmodelled, this op
                        // used to bail the whole function, so a `pcase` body
                        // elided no guard anywhere.
                        let Some(targets) = cfg.switch_targets.get(&(l + off)) else {
                            return empty;
                        };
                        if k.len() < 2 {
                            return empty;
                        }
                        k.truncate(k.len() - 2);
                        for &(_, t) in targets {
                            edges.push((t, k.clone()));
                        }
                        edges.push((end, k.clone()));
                        terminated = true;
                        break;
                    }
                    other => {
                        if apply_known_fixnum_op(l + off, other, constants, &mut k).is_err() {
                            // Unmodeled op (a handler op, ...): bail entirely.
                            return empty;
                        }
                    }
                }
            }
            if !terminated {
                if end >= n {
                    return empty;
                }
                edges.push((end, k.clone()));
            }
            for (t, contrib) in &edges {
                if let Some(into) = in_sets.get_mut(t)
                    && meet(into, contrib)
                {
                    iterate = true;
                }
            }
        }
    }
    in_sets
}

fn uniform_raw_osr_slots(
    cfg: &Cfg,
    facts: &HashMap<usize, Vec<bool>>,
    osr_pc: Option<usize>,
) -> Vec<bool> {
    let mut raw = vec![false; cfg.max_depth];
    let Some(header) = osr_pc else { return raw };
    if !facts.contains_key(&header) {
        return raw;
    }
    // This candidate uses the existing normal-entry must-analysis. Every
    // statically reachable leader needs a fact vector; missing means unknown.
    let mut seen = vec![false; cfg.max_depth];
    for &leader in &cfg.leaders {
        let Some(&depth) = cfg.entry_depth.get(&leader) else {
            continue; // statically unreachable normal-entry leader
        };
        let Some(bits) = facts.get(&leader) else {
            return vec![false; cfg.max_depth];
        };
        if bits.len() != depth || depth > raw.len() {
            return vec![false; cfg.max_depth];
        }
        for (slot, &known) in bits.iter().enumerate() {
            raw[slot] = if seen[slot] {
                raw[slot] && known
            } else {
                known
            };
            seen[slot] = true;
        }
    }
    raw
}

// Each raw destination has a must-analysis proof at every live successor.
// Keep the caller's raw fixnums intact for signal/deopt snapshots. A flonum
// never crosses an edge: it is boxed here first (alias-shared, on the model
// stack, so a later snapshot in this block sees the box too).
fn write_edge_stack_to_vars(
    fb: &mut FunctionBuilder,
    rt: Option<&RtCtx>,
    vars: &[Variable],
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
    variable_raw: &[bool],
) {
    debug_assert_eq!(stack.len(), reps.len());
    box_all_flonums(fb, rt, stack, reps);
    for (slot, (&value, &rep)) in stack.iter().zip(reps.iter()).enumerate() {
        let value = match (rep == SlotRep::RawFixnum, variable_raw[slot]) {
            (true, false) => retag_fixnum(fb, value),
            (false, true) => lowering::sshr_imm_p(fb, value, FIXNUM_SHIFT as i64),
            _ => value,
        };
        fb.def_var(vars[slot], value);
    }
}

/// The back-edge poll's shared precise-deopt queue users. The release-point
/// revalidation (a stale epoch resumes the interpreter at the LOOP HEAD —
/// the completed iteration's effects stay done, exactly the state the jump
/// itself would have produced) and the physical inline entry re-admission
/// both append to the caller's one deopt vec, so they share a single borrow.
/// `pc` is the loop-head block entry for both emitters.
struct BackedgeExtras<'a> {
    pc: usize,
    /// Physical inline frames to re-admit after the poll (baseline only).
    frames: Option<&'a inline_frames::Frames>,
    deopts: &'a mut Vec<lowering::PendingDeopt>,
}

/// Release-point revalidation after the back-edge service poll: the poll is
/// a Baton release (GC safepoint + `maybe_quit` may run this-thread Lisp
/// through quit/error hooks), so the leaf's baked definitions must be
/// re-established before the physical frame uses them again. Emission scope
/// is `RtCtx::release_epoch` — leaves that baked nothing redefinable emit
/// nothing. `handlers` is the count active at the back-edge, which equals the
/// loop head's by the interpreter's own push/pop balance along one iteration.
fn emit_backedge_release_check(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    extras: &mut Option<BackedgeExtras<'_>>,
    handlers_len: usize,
    vals: &[ClifValue],
) {
    let Some(extras) = extras else { return };
    let Some(epoch) = rt.release_epoch else {
        return;
    };
    let reps = vec![SlotRep::Tagged; vals.len()];
    let dsite = lowering::deopt_site(fb, extras.pc, handlers_len, vals, &reps, extras.deopts);
    lowering::emit_release_revalidation(fb, rt, epoch, dsite);
}

/// Emit a backward jump with the interpreter's `branch_to!` parity: bump the
/// u8 quit counter; on every wrap (each 255th backward jump — counter resets to
/// 1, exactly like the interpreter) root the live operand stack and call the
/// back-edge service poll (GC safepoint + `maybe_quit`), propagating a signaled
/// `Flow` via the shared signal-exit block. The caller has already written the
/// operand stack to `vars` (the target's entry state).
#[allow(clippy::too_many_arguments)]
fn emit_backedge_jump(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    counter_slot: StackSlot,
    signal_exit: &mut Option<Block>,
    vars: &[Variable],
    variable_raw: &[bool],
    target_depth: usize,
    target_block: Block,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    extras: Option<BackedgeExtras<'_>>,
) {
    let vals: Vec<ClifValue> = (0..target_depth).map(|k| fb.use_var(vars[k])).collect();
    emit_backedge_jump_with_args(
        fb,
        rt,
        counter_slot,
        signal_exit,
        &vals,
        Some(&variable_raw[..target_depth]),
        target_block,
        &[],
        handlers,
        pending,
        extras,
    );
}

/// Shared poll for the baseline's slot variables and MIR's explicit edge
/// arguments. Baseline `vals` follow `raw_slots`; MIR passes tagged values
/// with no mask. `target_args` carries MIR values into block parameters.
#[allow(clippy::too_many_arguments)]
fn emit_backedge_jump_with_args(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    counter_slot: StackSlot,
    signal_exit: &mut Option<Block>,
    vals: &[ClifValue],
    raw_slots: Option<&[bool]>,
    target_block: Block,
    target_args: &[BlockArg],
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    mut extras: Option<BackedgeExtras<'_>>,
) {
    let c = fb.ins().stack_load(rt.ptr_ty, types::I64, counter_slot, 0);
    let c1 = lowering::iadd_imm_p(fb, c, 1);
    let c1m = lowering::band_imm_p(fb, c1, 0xFF);
    fb.ins().stack_store(rt.ptr_ty, c1m, counter_slot, 0);
    let wrapped = lowering::icmp_imm_p(fb, IntCC::Equal, c1m, 0);
    let cold = cold_exits::ColdSpan::begin(fb);
    let poll = fb.create_block();
    fb.ins().brif(wrapped, poll, &[], target_block, target_args);

    fb.switch_to_block(poll);
    fb.seal_block(poll);
    // A poll block is a store history of its own: a Switch compare chain
    // emits one per backward target, as SIBLING paths that the compile-time
    // record would otherwise thread through one another (rule 3 on
    // `lowering::RootWinCarry`). It runs once per 255 backward jumps, so storing
    // afresh costs nothing measurable.
    lowering::rootwin_carry_reset();
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().stack_store(rt.ptr_ty, one, counter_slot, 0);
    // The tick counter and the tier spine's loop credit, when asked for at
    // compile time; the poll below runs either way.
    t2_profile::emit_poll_extras(fb, rt);
    // Materialize tagged roots only after entering the rare poll path.
    // The successor variables and MIR edge arguments keep their representations.
    let tagged_vals;
    let vals = if let Some(raw) = raw_slots {
        debug_assert_eq!(raw.len(), vals.len());
        tagged_vals = vals
            .iter()
            .zip(raw)
            .map(
                |(&value, &raw)| {
                    if raw { retag_fixnum(fb, value) } else { value }
                },
            )
            .collect::<Vec<_>>();
        &tagged_vals[..]
    } else {
        vals
    };
    // Root the target stack across the poll, including a handler-entry
    // snapshot when a baseline loop is inside a protected extent.
    let saved = if vals.is_empty() {
        CondRoots::NONE
    } else {
        emit_cond_residual_roots_pre(fb, rt, vals)
    };
    let vmctx = fb.use_var(rt.vmctx_var);
    let backedge = rt.refs.get(fb.func, Shim::Backedge);
    let call = fb.ins().call(backedge, &[vmctx]);
    let status = fb.inst_results(call)[0];
    emit_cond_residual_roots_post(fb, rt, saved);
    let tagged_reps = vec![SlotRep::Tagged; vals.len()];
    let se = signal_target_for_site(fb, signal_exit, handlers, pending, vals, &tagged_reps);
    let ok = lowering::icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
    if let Some(cache) = &rt.inline_entry_cache {
        let refreshed = fb.create_block();
        fb.ins().brif(ok, refreshed, &[], se, &[]);
        fb.switch_to_block(refreshed);
        fb.seal_block(refreshed);
        // Release-point revalidation FIRST: a stale dependency deopts before
        // the cache/physical re-admission below touches any state (the deopt
        // resume owns none of it).
        emit_backedge_release_check(fb, rt, &mut extras, handlers.len(), vals);
        cache.invalidate(fb);
        if let Some(extras) = &mut extras
            && let Some(frames) = extras.frames
            && cache.physical_protocol_admitted()
        {
            inline_physical::emit(fb, rt, frames, extras.pc, vals, extras.deopts);
        }
        fb.ins().jump(target_block, target_args);
    } else if rt.release_epoch.is_some() && extras.is_some() {
        // The serviced edge revalidates its release epoch through one check
        // block before rejoining the loop (a leaf that baked nothing
        // redefinable — `release_epoch` None — keeps the direct jump: zero
        // cost).
        let checked = fb.create_block();
        fb.ins().brif(ok, checked, &[], se, &[]);
        fb.switch_to_block(checked);
        fb.seal_block(checked);
        emit_backedge_release_check(fb, rt, &mut extras, handlers.len(), vals);
        fb.ins().jump(target_block, target_args);
    } else {
        fb.ins().brif(ok, target_block, target_args, se, &[]);
    }
    cold.end(fb, Some(cold_exits::ColdExit::Poll));
}

/// Opt-only Boolean poll views; original counter/protocol path is unchanged.
#[allow(clippy::too_many_arguments)]
fn emit_backedge_jump_with_representations(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    counter_slot: StackSlot,
    signal_exit: &mut Option<Block>,
    vals: &[ClifValue],
    raw_slots: Option<&[bool]>,
    bool_slots: Option<&[bool]>,
    target_block: Block,
    target_args: &[BlockArg],
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    mut extras: Option<BackedgeExtras<'_>>,
    serviced: Option<Block>,
) {
    if bool_slots.is_none() && serviced.is_none() {
        emit_backedge_jump_with_args(
            fb,
            rt,
            counter_slot,
            signal_exit,
            vals,
            raw_slots,
            target_block,
            target_args,
            handlers,
            pending,
            extras,
        );
        return;
    }
    let c = fb.ins().stack_load(rt.ptr_ty, types::I64, counter_slot, 0);
    let c1 = lowering::iadd_imm_p(fb, c, 1);
    let c1m = lowering::band_imm_p(fb, c1, 0xFF);
    fb.ins().stack_store(rt.ptr_ty, c1m, counter_slot, 0);
    let wrapped = lowering::icmp_imm_p(fb, IntCC::Equal, c1m, 0);
    let cold = cold_exits::ColdSpan::begin(fb);
    let poll = fb.create_block();
    fb.ins().brif(wrapped, poll, &[], target_block, target_args);

    fb.switch_to_block(poll);
    fb.seal_block(poll);
    // A poll block is a store history of its own: a Switch compare chain
    // emits one per backward target, as SIBLING paths that the compile-time
    // record would otherwise thread through one another (rule 3 on
    // `lowering::RootWinCarry`). It runs once per 255 backward jumps, so storing
    // afresh costs nothing measurable.
    lowering::rootwin_carry_reset();
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().stack_store(rt.ptr_ty, one, counter_slot, 0);
    // The tick counter and the tier spine's loop credit, when asked for at
    // compile time; the poll below runs either way.
    t2_profile::emit_poll_extras(fb, rt);
    // Materialize tagged roots only after entering the rare poll path.
    // The successor variables and MIR edge arguments keep their representations.
    let tagged_vals;
    let vals = if raw_slots.is_some() || bool_slots.is_some() {
        if let Some(raw) = raw_slots {
            debug_assert_eq!(raw.len(), vals.len());
        }
        if let Some(bools) = bool_slots {
            debug_assert_eq!(bools.len(), vals.len());
        }
        tagged_vals = vals
            .iter()
            .enumerate()
            .map(|(i, &value)| {
                if bool_slots.is_some_and(|bools| bools[i]) {
                    boolean::tagged_bool_view(fb, value)
                } else if raw_slots.is_some_and(|raw| raw[i]) {
                    retag_fixnum(fb, value)
                } else {
                    value
                }
            })
            .collect::<Vec<_>>();
        &tagged_vals[..]
    } else {
        vals
    };
    // Root the target stack across the poll, including a handler-entry
    // snapshot when a baseline loop is inside a protected extent.
    let saved = if vals.is_empty() {
        CondRoots::NONE
    } else {
        emit_cond_residual_roots_pre(fb, rt, vals)
    };
    let vmctx = fb.use_var(rt.vmctx_var);
    let backedge = rt.refs.get(fb.func, Shim::Backedge);
    let call = fb.ins().call(backedge, &[vmctx]);
    let status = fb.inst_results(call)[0];
    emit_cond_residual_roots_post(fb, rt, saved);
    let tagged_reps = vec![SlotRep::Tagged; vals.len()];
    let se = signal_target_for_site(fb, signal_exit, handlers, pending, vals, &tagged_reps);
    let ok = lowering::icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
    // Opt IR guards live only on the successful serviced successor. The
    // common unserviced edge above still jumps straight to the loop.
    let serviced_target = serviced.unwrap_or(target_block);
    let serviced_args = if serviced.is_some() {
        &[][..]
    } else {
        target_args
    };
    if let Some(cache) = &rt.inline_entry_cache {
        let refreshed = fb.create_block();
        fb.ins().brif(ok, refreshed, &[], se, &[]);
        fb.switch_to_block(refreshed);
        fb.seal_block(refreshed);
        // Release-point revalidation FIRST (see emit_backedge_jump_with_args).
        emit_backedge_release_check(fb, rt, &mut extras, handlers.len(), vals);
        cache.invalidate(fb);
        if let Some(extras) = &mut extras
            && let Some(frames) = extras.frames
            && cache.physical_protocol_admitted()
        {
            inline_physical::emit(fb, rt, frames, extras.pc, vals, extras.deopts);
        }
        fb.ins().jump(serviced_target, serviced_args);
    } else if rt.release_epoch.is_some() && extras.is_some() {
        let checked = fb.create_block();
        fb.ins().brif(ok, checked, &[], se, &[]);
        fb.switch_to_block(checked);
        fb.seal_block(checked);
        emit_backedge_release_check(fb, rt, &mut extras, handlers.len(), vals);
        fb.ins().jump(serviced_target, serviced_args);
    } else {
        fb.ins().brif(ok, serviced_target, serviced_args, se, &[]);
    }
    cold.end(fb, Some(cold_exits::ColdExit::Poll));
}

/// Lower a leaf bytecode body taking `arity` fixed arguments to native code.
///
/// Whether the body re-enters the runtime (needs vmctx + the `neovm_jit_*` shim
/// scaffolding): a back-edge polls through vmctx; Eq/Symbolp use the
/// symbols-with-pos slow path; VarRef/VarSet/VarBind/Unbind hit the variable
/// machinery; Call/Apply/named-builtins/handlers re-enter elisp. Single source of
/// truth for both the JIT and the baseline-AOT emit (R2-E).
/// How many residual-rooting sites the body has: ops whose lowering stores
/// live operands into the Context root window before a shim call (calls,
/// dynamic-variable ops, unbind, window excursion, aset, list, builtin
/// calls). Every such op dereferences the vmctx, so a body with one is
/// entered with a real Context — which is what lets the root-window base and
/// capacity check be hoisted to the entry (`lowering::HoistedRootWin`). A
/// body without one (a pure loop, run with a null vmctx in tests) keeps the
/// per-site sequence it never executes. (Inline heap sites — stores and
/// allocation, `heap_inline` — also read the vmctx, but root nothing; a
/// body with one is flagged `CompiledLeaf::needs_vmctx`.)
///
/// The hoisted root-window prologue costs about what one site's inline
/// sequence does, so it pays from two sites up, or from one site inside a
/// loop (measured: hoisting single-site straight-line bodies cost the
/// 200-function compile fixture +0.34%; not hoisting the 3M-call benchmark's
/// one-site loop body forfeited its −2.4%).
pub(crate) fn count_rooting_sites(ops: &[Op]) -> usize {
    ops.iter().filter(|o| is_rooting_site_op(o)).count()
}

pub(crate) fn is_rooting_site_op(o: &Op) -> bool {
    {
        direct_builtin_spec(o).is_some()
            || slice_builtin_spec(o).is_some()
            || matches!(
                o,
                Op::Call(_)
                    | Op::Apply(_)
                    | Op::CallBuiltin(..)
                    | Op::CallBuiltinSym(..)
                    | Op::VarRef(_)
                    | Op::VarSet(_)
                    | Op::VarBind(_)
                    | Op::Unbind(_)
                    | Op::SaveWindowExcursion
                    | Op::Aset
                    | Op::List(_)
            )
    }
}

pub(crate) fn baseline_needs_rt(ops: &[Op], has_backedge: bool) -> bool {
    has_backedge
        // A `Float`-feedback arithmetic site boxes its result through the
        // `neovm_jit_make_float` shim, so it needs the runtime refs. Without
        // this clause a shim-free body such as `(lambda (a b) (+ a b))` got
        // `rt = None`, the f64 arm (`if let Some(rt) = rt && feedback == Float`)
        // was skipped, and the site fell back to the fixnum guard — deopting
        // on every float call. nbody never showed it: its bodies call `sqrt`.
        // AOT publishes no feedback (-> FixnumOnly), so its output is unchanged.
        || ops.iter().enumerate().any(|(pc, o)| {
            (matches!(o, Op::Add | Op::Sub | Op::Mul | Op::Div)
                && active_numeric_feedback(pc) == crate::emacs_core::jit::NumericFeedback::Float)
                // The generic fallback calls `neovm_jit_arith_generic`.
                || arith_site_takes_generic(o, pc)
        })
        || ops.iter().any(|o| {
            direct_builtin_spec(o).is_some()
                || slice_builtin_spec(o).is_some()
                || matches!(
                    o,
                    Op::List(_)
                        | Op::CallBuiltin(..)
                        | Op::CallBuiltinSym(..)
                        | Op::Aset
                        | Op::SaveWindowExcursion
                )
                || matches!(
                    o,
                    Op::Cons
                        | Op::Call(_)
                        | Op::Apply(_)
                        | Op::Eq
                        | Op::Symbolp
                        | Op::VarRef(_)
                        | Op::VarSet(_)
                        | Op::VarBind(_)
                        | Op::Unbind(_)
                        | Op::SaveCurrentBuffer
                        | Op::SaveExcursion
                        | Op::SaveRestriction
                        | Op::UnwindProtectPop
                        | Op::Throw
                        | Op::Integerp
                        | Op::Numberp
                        | Op::PushConditionCase(_)
                        | Op::PushConditionCaseRaw(_)
                        | Op::PushCatch(_)
                        | Op::PopHandler
                        | Op::Switch
                )
        })
}

/// Handles arbitrary intra-function control flow (`Goto`/`GotoIf*`) by building a
/// CLIF basic-block CFG: each bytecode basic block becomes a CLIF block, and the
/// operand stack flows across edges through per-slot SSA variables (Cranelift
/// inserts the phis). The `arity` arguments are loaded and seed the bottom of the
/// stack (arg0 deepest), exactly as the interpreter's `run_frame` pushes them.
/// Heap-store leaves must be lowered with their intended executing heap
/// installed; they are not portable across heaps or generational modes.
/// Heapless lowering retains the legacy generation-disabled shape.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lower_leaf(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf_with_map(ops, constants, arity, None)
}

/// [`lower_leaf`] with the function's GNU byte-offset map, needed to resolve
/// `Op::Switch` jump-table addresses to instruction indices (GNU bytecode
/// stores byte offsets; natively compiled chunks store indices directly).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lower_leaf_with_map(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf_full(ops, constants, arity, offset_map, None, 0)
}

/// [`lower_leaf_with_map`] plus the compiling thread's obarray, enabling
/// direct-call speculation (constant-symbol callees bound to bytecode get
/// epoch-validated direct calls; see [`find_spec_sites`]).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lower_leaf_full(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    obarray: Option<&Obarray>,
    dynamic_prefix: usize,
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf_full_osr(
        ops,
        constants,
        arity,
        offset_map,
        obarray,
        None,
        dynamic_prefix,
    )
}

/// The compile-time view of a source with a `make-closure` patched prefix: the
/// per-instance slots read as `nil` so that NO analysis (symbol tags, spec
/// sites, known-fixnum elision, reloc collection, arith intrinsics) treats the
/// triggering instance's captured value — or the prototype's `V0..Vn`
/// placeholder — as a property of the SOURCE. The emitter never consults the
/// masked value for those slots: it loads them through the executing callee.
fn mask_dynamic_prefix(constants: &[Value], dynamic_prefix: usize) -> Vec<Value> {
    constants
        .iter()
        .enumerate()
        .map(|(i, v)| if i < dynamic_prefix { Value::NIL } else { *v })
        .collect()
}

/// [`lower_leaf_full`] plus an optional OSR entry pc (on-stack replacement,
/// JIT-only): when `Some(osr_pc)`, the compiled function's entry seeds the live
/// operand stack (from the `args` pointer) and jumps to the loop-header block at
/// `osr_pc`, letting the interpreter transfer a hot loop into native code
/// mid-execution. The OSR entry checks the header's known-fixnum facts against
/// the original tagged snapshot before reusing those facts or untagging slot
/// variables. A failed entry guard resumes at the header without bytecode effects.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn lower_leaf_full_osr(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    obarray: Option<&Obarray>,
    osr_pc: Option<usize>,
    dynamic_prefix: usize,
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf_full_osr_with_opt(
        ops,
        constants,
        arity,
        offset_map,
        obarray,
        osr_pc,
        dynamic_prefix,
        None,
    )
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn lower_leaf_full_osr_with_opt(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    obarray: Option<&Obarray>,
    osr_pc: Option<usize>,
    dynamic_prefix: usize,
    opt_params: Option<super::opt::ir::ParamShape>,
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf_full_osr_with_plan_impl(
        ops,
        constants,
        arity,
        offset_map,
        obarray,
        osr_pc,
        dynamic_prefix,
        opt_params,
        None,
        None,
    )
}

/// Direct IR harness: only test-owned verified plans, with source-derived
/// guard facts disabled so mutations cannot reuse an obsolete source proof.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn lower_opt_ir_for_test(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    plan: &super::opt::ir::Func,
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf_full_osr_with_plan_impl(
        ops,
        constants,
        arity,
        offset_map,
        None,
        plan.osr.as_ref().map(|osr| osr.entry_pc as usize),
        plan.dynamic_prefix,
        Some(plan.arity),
        Some(plan),
        None,
    )
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
fn lower_leaf_full_osr_with_plan_impl(
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    offset_map: Option<&[GnuByteOffsetMapEntry]>,
    obarray: Option<&Obarray>,
    osr_pc: Option<usize>,
    dynamic_prefix: usize,
    opt_params: Option<super::opt::ir::ParamShape>,
    opt_override: Option<&super::opt::ir::Func>,
    opt_request: Option<CompileRequest>,
) -> Result<CompiledLeaf, CompileError> {
    let body = CompileBody::from_legacy_parts(ops, constants, arity, offset_map, dynamic_prefix);
    lower_leaf_body_with_plan(
        &body,
        EntryPoint::from(osr_pc),
        obarray,
        opt_params,
        opt_override,
        opt_request,
    )
}

fn lower_leaf_body_with_plan(
    body: &CompileBody<'_>,
    entry: EntryPoint,
    obarray: Option<&Obarray>,
    opt_params: Option<super::opt::ir::ParamShape>,
    opt_override: Option<&super::opt::ir::Func>,
    opt_request: Option<CompileRequest>,
) -> Result<CompiledLeaf, CompileError> {
    let ops = body.ops();
    let osr_pc = Option::<usize>::from(entry);
    // Count actual opt construction at this single normal/OSR seam. This
    // cold report never enables runtime observation, naming or source heat.
    let construction_site = if opt_params.is_some() || opt_override.is_some() {
        match osr_pc {
            None => opt_report::ConstructionSite::Normal,
            Some(pc) => opt_report::ConstructionSite::Osr { pc },
        }
    } else {
        opt_report::ConstructionSite::Unselected
    };
    let opt_attempt = opt_report::Attempt::begin(construction_site, opt_request, ops.len());
    let exit_attempt = super::stats::exit_snapshot::Attempt::begin(construction_site);
    // Every analysis and the reloc collection below see the MASKED view; only
    // the emitter's `Op::Constant` arm knows the prefix (it loads those slots
    // through the callee at run time).
    let lower_body = body.for_lowering();
    let body = lower_body.as_ref();
    let source = body.source_cfg()?;
    let ops = source.ops();
    let constants = source.constants();
    let arity = usize::from(source.entry_depth());
    let dynamic_prefix = body.as_prefix_slots();
    let cfg = source.as_ref();
    let sqrt_witnesses = if (opt_params.is_some() || opt_override.is_some())
        && jit_opt_passes().sink
        && jit_opt_mode() == OptMode::Opt
    {
        obarray.map_or_else(HashMap::new, |ob| {
            let sites = find_spec_sites(ops, constants, &cfg.leaders, ob, true);
            sqrt_snapshot::capture(ops, &sites, ob)
        })
    } else {
        HashMap::new()
    };
    let sqrt_sites = sqrt_witnesses.keys().map(|&pc| pc as u32).collect();
    let opt = match opt_override {
        Some(plan) => {
            plan.verify()
                .map_err(|_| CompileError::UnsupportedOp("opt-build:verify"))?;
            Some(plan.clone())
        }
        None => opt_params
            .map(|params| {
                opt_backend::build_plan_with_sqrt_sites(
                    ops,
                    constants,
                    &cfg,
                    params,
                    dynamic_prefix,
                    osr_pc,
                    &sqrt_sites,
                )
            })
            .transpose()?,
    };

    // Cross-block redundant-guard elimination: per-block-entry known-fixnum slots
    // (empty if the function has an op the analysis doesn't model -> no elision).
    // OSR adds an entry predecessor that guards the header's proven slots.
    // Once those checks pass, the same must-analysis facts remain valid on
    // every reachable edge; untyped slots still retain their per-op guards.
    let known_fixnum_slots = if opt_override.is_some() {
        HashMap::new()
    } else {
        compute_known_fixnum_slots(ops, constants, &cfg)
    };
    let n = ops.len();
    // What the lowering bakes addresses inside goes into the leaf (see
    // `call_feedback::FeedbackHolds`).
    let holds = call_feedback::FeedbackHolds::enter();
    // Direct-call speculation sites + their armed-epoch slots. The Box's heap
    // storage is address-stable: slot pointers are baked into the generated
    // code as immediates and the Box moves into the CompiledLeaf at the end.
    let (spec_sites, spec_slots): (HashMap<usize, SpecSite>, Box<[SpecSlot]>) = match obarray {
        Some(ob) => {
            let sites = find_spec_sites(ops, constants, &cfg.leaders, ob, true);
            // Arm every slot with the epoch the bindings were observed at; any
            // bump before first execution self-heals via shim re-validation.
            let epoch = ob.function_epoch();
            let mut slots: Vec<Option<SpecSlot>> = (0..sites.len()).map(|_| None).collect();
            for site in sites.values() {
                slots[site.slot] = Some(SpecSlot::for_site(
                    site.kind,
                    epoch,
                    site.sym,
                    site.expected_bits,
                ));
            }
            let mut slots: Vec<SpecSlot> = slots
                .into_iter()
                .map(|slot| slot.expect("spec slots are numbered densely"))
                .collect();
            let mut sites = sites;
            // `NEOVM_JIT_SPEC_SOURCES`: closure source sites after them.
            if jit_spec_sources_on() {
                source_slots::add_source_sites(ops, &mut sites, &mut slots);
            }
            // `NEOVM_JIT_DIRECT_SHAPES=constant`: constant callees too.
            source_slots::add_constant_sites(ops, constants, &cfg.leaders, &mut sites, &mut slots);
            (sites, slots.into_boxed_slice())
        }
        None => (HashMap::new(), Box::from([])),
    };
    let spec_slot_kinds = spec_slot_kinds_of(&spec_sites, spec_slots.len());
    // Precise-deopt buffers: live operand-stack spill (max depth) + the
    // pc/depth/handler-count cells. Address-stable Boxes owned by the leaf;
    // generated code writes through baked raw addresses.
    let spill_depth = if inline::active_fused().is_some_and(|f| f.is_v2()) {
        cfg.max_depth.saturating_mul(2).saturating_add(80)
    } else {
        cfg.max_depth
    };
    let deopt_spill: Box<[core::cell::Cell<i64>]> =
        (0..spill_depth).map(|_| core::cell::Cell::new(0)).collect();
    let deopt_meta: Box<DeoptCells> = Box::new(DeoptCells::new());

    // R1a: per-leaf heap-constant reloc vector (see lower_mir_pure). The baseline's
    // Op::Constant loads from reloc_data[idx] instead of baking a heap pointer, so
    // the code is GC-pointer-free + AOT-portable. Uninterned (non-canonical) symbols
    // also enter reloc_data so `collect_jit_reloc_gc_roots` keeps them marked while
    // this leaf (live, pending, OSR, or retired) exists. Allocated here (before the
    // FunctionBuilder) so reloc_data.as_ptr() is stable when the load bakes its base.
    let mut reloc_vals: Vec<Value> = Vec::new();
    let mut reloc_index: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    for op in ops {
        if let Op::Constant(idx) = op
            && let Some(v) = constants.get(*idx as usize)
            && value_needs_jit_gc_root(*v)
            && !reloc_index.contains_key(&v.bits())
        {
            reloc_index.insert(v.bits(), reloc_vals.len() as u32);
            reloc_vals.push(*v);
        } else {
            collect_op_non_canonical_sym_reloc(op, constants, &mut reloc_vals, &mut reloc_index);
        }
    }
    if let Some(fused) = inline::active_fused().filter(|f| f.is_v2()) {
        for region in &fused.regions {
            let v = unsafe {
                /* SAFETY: JIT constant-pool word */
                Value::from_bits(region.callee_bits as usize)
            };
            if !reloc_index.contains_key(&v.bits()) {
                reloc_index.insert(v.bits(), reloc_vals.len() as u32);
                reloc_vals.push(v);
            }
        }
    }
    if let Some(fused) = inline::active_fused().filter(|f| f.is_v2()) {
        for site in fused.v2.as_ref().expect("v2").hof_at.values() {
            let code = site
                .callback
                .get_bytecode_data()
                .expect("admitted callback");
            for v in code
                .constants()
                .iter()
                .skip(site.prefix)
                .copied()
                .chain(std::iter::once(site.callback))
            {
                if value_needs_jit_gc_root(v) && !reloc_index.contains_key(&v.bits()) {
                    reloc_index.insert(v.bits(), reloc_vals.len() as u32);
                    reloc_vals.push(v);
                }
            }
            for op in code.ops() {
                collect_op_non_canonical_sym_reloc(
                    op,
                    code.constants(),
                    &mut reloc_vals,
                    &mut reloc_index,
                );
            }
        }
    }
    // Root every speculated bytecode callee eligible for `pure_inline` in
    // `reloc_data` so its heap object stays marked for the lifetime of this
    // leaf and `slot.epoch` re-arming is ABA-proof across GC cycles.
    for (&pc, site) in &spec_sites {
        if site.kind == SpecCalleeKind::Bytecode
            && let Some(Op::Call(n)) = ops.get(pc)
            // SAFETY: `site.expected_bits` was captured from the live obarray binding.
            && unsafe {
                lowering::pure_inline::PureBytecodeInlinePlan::try_build(
                    site.expected_bits,
                    *n as usize,
                )
            }
            .is_some()
        {
            let v = unsafe {
                /* SAFETY: JIT constant-pool word */
                Value::from_bits(site.expected_bits as usize)
            };
            if !reloc_index.contains_key(&v.bits()) {
                reloc_index.insert(v.bits(), reloc_vals.len() as u32);
                reloc_vals.push(v);
            }
        }
    }
    let reloc_data: Box<[Value]> = reloc_vals.into_boxed_slice();

    // has_backedge + needs_rt via the shared single-source helpers (R2-E) — same
    // logic as before, just factored so the baseline-AOT emit can reuse it.
    let has_backedge = baseline_has_backedge(ops, &cfg);
    let needs_rt =
        baseline_needs_rt(ops, has_backedge) || inline::active_fused().is_some_and(|f| f.is_v2());

    // The entry's declared name: `lisp:<fn>#<id>:<tier>` when a naming
    // compile is in progress (perf map, dumps), else the legacy static name.
    // A declaration-table string only; the code is the same either way.
    let label = super::stats::perf_map::active_label(match osr_pc {
        Some(pc) => super::stats::perf_map::LabelTier::Osr(pc),
        None if opt.is_some() => super::stats::perf_map::LabelTier::Opt,
        None => super::stats::perf_map::LabelTier::Baseline,
    });
    let entry_name = label.as_deref().unwrap_or("__neovm_jit_leaf");
    #[cfg(test)]
    super::stats::perf_map::record_entry_name_for_test(entry_name);
    // Allocated before the build: with entry counting on, the prologue bakes
    // the address of `obs.entries`, and a profiling leaf's code the address
    // of its countdown (`tier2`; an OSR leaf never profiles).
    let mut obs = LeafObs::new(super::stats::entry_counting_enabled());
    if let Some(func) = opt.as_ref() {
        opt_census::attach(&obs, &func.census);
        #[cfg(test)]
        {
            obs.store_receipts = Some(Default::default());
        }
    }
    if osr_pc.is_none() {
        obs.t2 = super::tier2::cells_for_build();
    }
    if array_snapshot::selected() && obs.t2.profiling() && ops.iter().any(|op| *op == Op::Aref) {
        super::tier2::array_stability::attach(&obs);
    }

    // Baseline tier runs Cranelift at the default opt_level="none": its job is
    // FAST compilation (low tier-up latency; the soak compiles every function).
    // Measured opt_level="speed" (2026-06-13): no runtime win on fib (call-
    // bound) or the arithmetic loop, because Cranelift sees our tagged Values
    // as opaque i64 — it can't unbox, drop fixnum guards, or reason about lisp
    // effects. The real headroom is semantic (unboxing/inlining), which needs
    // an MIR-level optimizing Tier-2; opt_level="speed" belongs there, not at
    // this tier where it would only cost compile time.
    // Build + define the leaf via the module-generic seam (`build_leaf_fn`)
    // into the thread's persistent module (or a module of its own; see
    // `shared::define_jit_leaf`), then finalize it. Buffers
    // (`spec_slots`/`deopt_*`/`reloc_data`) are owned here, threaded in by
    // reference so their baked addresses stay stable, and moved into the
    // returned `CompiledLeaf` below.
    // A v2 producer can materialize an eager mapping activation even without
    // binding ops. Own its entry floor and choose a framed memory ABI now.
    let has_binds =
        leaf::body_has_binds(ops) || inline::active_fused().is_some_and(|body| body.is_v2());
    let has_handlers = leaf::body_has_handlers(ops);
    let abi = LeafAbi::for_build(
        /*aot=*/ false,
        osr_pc.is_some(),
        arity,
        /*frameless=*/ !has_binds && !has_handlers,
        dynamic_prefix,
        direct_call::has_exact_self_site(ops, &spec_sites, arity),
    );
    let mut chains = Vec::new();
    let _opt_quality = opt
        .as_ref()
        .zip(opt_request)
        .and_then(|(plan, request)| opt_backend::quality_scope(plan, osr_pc, request));
    // Green-guard emission scope: only a leaf that BAKED a redefinable
    // definition (machine-op intrinsics, fused named regions) bakes the
    // canonical epoch its release-point revalidations compare against.
    // `None` (nothing baked, HOF-only leaves, or AOT's `LeafEmit::NONE`)
    // emits no check anywhere.
    let emit = obs.emit().with_release_epoch(match obarray {
        Some(ob) if body_bakes_redefinable_definition(ops, constants) => Some(ob.function_epoch()),
        _ => None,
    });
    // BEGIN T35 SELECTED CALLER
    let selection = leaf_builder_selected::requirements(false, emit.t2, ops, opt.as_ref());
    let defined = if selection.is_selected() {
        shared::define_jit_leaf_selected(
            /*per_leaf_shims=*/ true,
            selection.array_profile,
            selection.sink_versions,
            |sink| {
                leaf_builder_selected::build_selected_leaf_fn(
                    sink,
                    ops,
                    constants,
                    arity,
                    &cfg,
                    &known_fixnum_slots,
                    &spec_sites,
                    &spec_slots,
                    n,
                    &deopt_spill,
                    &deopt_meta,
                    &reloc_data,
                    &reloc_index,
                    has_backedge,
                    needs_rt,
                    /*aot=*/ false,
                    entry_name,
                    Linkage::Local,
                    osr_pc,
                    dynamic_prefix,
                    emit,
                    abi,
                    opt.as_ref(),
                    &sqrt_witnesses,
                    &mut chains,
                )
            },
        )?
    } else {
        let defined = shared::define_jit_leaf(/*per_leaf_shims=*/ true, |sink| {
            build_leaf_fn(
                sink,
                ops,
                constants,
                arity,
                &cfg,
                &known_fixnum_slots,
                &spec_sites,
                &spec_slots,
                n,
                &deopt_spill,
                &deopt_meta,
                &reloc_data,
                &reloc_index,
                has_backedge,
                needs_rt,
                /*aot=*/ false,
                entry_name,
                Linkage::Local,
                osr_pc,
                dynamic_prefix,
                emit,
                abi,
                opt.as_ref(),
                &mut chains,
            )
        })?;
        defined
    };
    // END T35 SELECTED CALLER
    let entry = defined.entry;
    if entry.is_null() {
        // A deferred backend (`jit::bg`): its install may re-stamp a slot
        // whose binding held while the epoch moved.
        super::bg::note_spec_bindings(spec_sites.values().filter(|s| !s.kind.is_cbsym()).map(
            |s| {
                (
                    s.slot,
                    // SAFETY: round-trip of an interned id stored in the spec-site descriptor (peer seal N8).
                    unsafe { neovm_value::intern::SymId::from_raw(s.sym) },
                    s.expected_bits,
                )
            },
        ));
    }
    super::stats::asm_dump::flush(&super::stats::asm_dump::AsmLeafInfo {
        tier: match osr_pc {
            Some(pc) => super::stats::perf_map::LabelTier::Osr(pc),
            None if opt.is_some() => super::stats::perf_map::LabelTier::Opt,
            None => super::stats::perf_map::LabelTier::Baseline,
        },
        entry_name,
        entry,
        regalloc: lowering::active_regalloc_choice().name(),
        clif_insts: clif_size_now().0,
    });
    obs.label = label.map(String::into_boxed_str);
    let constructed_state = if entry.is_null() {
        opt_report::ConstructedState::Deferred
    } else {
        opt_report::ConstructedState::Ready
    };
    if let Some(attempt) = opt_attempt {
        attempt.constructed(constructed_state);
    }
    if let Some(attempt) = exit_attempt {
        attempt.constructed(constructed_state);
    }
    Ok(CompiledLeaf {
        tier: LeafTier::Baseline,
        regalloc: lowering::active_regalloc_choice(),
        profit_gate_bypassed: profit_gate_bypassed_now(),
        call_heavy: call_heavy_now(),
        clif_insts: clif_size_now().0,
        clif_blocks: clif_size_now().1,
        arity,
        frame_bytes: 0,
        // Plain fixed-arity defaults; compile_bytecode_function overrides for
        // &optional/&rest lambda lists.
        required: arity,
        has_rest: false,
        pure_nargs_mask: leaf::PureNargsMask::EMPTY,
        // The baseline never inlines; only the MIR tier sets this.
        inline_epoch: None,
        // The baseline is all-precise (every guard is STATUS_DEOPT_AT, never a
        // rerun-from-start after a call), so it never needs the refuse-to-rerun.
        has_side_effects: false,
        // The baseline never inlines.
        inline_deps: Box::from([]),
        has_binds,
        has_handlers,
        needs_vmctx: heap_inline::inline_heap_sites() > 0
            || inline::active_fused().is_some_and(|body| body.is_v2()),
        spec_slots,
        // JIT bakes each site's `expected` as an iconst; no sidecar array needed.
        spec_expected: Box::from([]),
        deopt_spill,
        deopt_meta,
        chains: chains.into_boxed_slice(),
        reloc_data,
        // JIT bakes its bases as iconst; the 4th entry arg is the executing
        // callee's constant base, read only when `dynamic_prefix > 0`.
        sidecar: None,
        dynamic_prefix: u32::try_from(dynamic_prefix).expect("patched prefix fits u32"),
        obs,
        compiled_level: crate::emacs_core::jit::ReoptLevel::Speculative,
        retired: core::cell::Cell::new(false),
        tier1_fallback: std::cell::RefCell::new(None),
        spec_slot_kinds,
        feedback_holds: holds.finish(),
        abi,
        entry_shape: EntryShape::of(abi, has_binds, has_handlers, /*has_sidecar=*/ false),
        register_thunk: reg_abi::register_thunk_for(abi),
        entry,
        _backing: defined.backing,
    })
}

/// R2-E: the BASELINE-tier metadata an AOT leaf's descriptor needs (the loader
/// sizes the per-thread deopt buffers + records the frame shape from this).
pub(crate) struct BaselineAotMeta {
    pub arity: usize,
    /// `cfg.max_depth` — the deopt operand-stack spill size.
    pub max_depth: usize,
    /// VarBind/Unbind/save-* present (the loader's `has_binds`).
    pub has_binds: bool,
    /// condition-case/catch handlers present.
    pub(crate) has_handlers: bool,
    /// R2 increment B2: the `Op::Call` subr/bytecode spec sites baked into this
    /// leaf (in slot order — descriptor position == codegen slot index). Empty when
    /// emitted without a live obarray (CBSym-only, increment A). The descriptor
    /// carries these so the loader can re-classify + arm each runtime `SpecSlot`.
    pub(crate) spec_sites: Vec<super::aot::AotSpecSite>,
}

/// R2-E (baseline-tier AOT emit): lower a bytecode body through the BASELINE tier
/// into `module` as an AOT object entry (`build_leaf_fn::<M>(aot=true)`), for
/// bodies the MIR tier rejects (Switch/Throw/handlers/CallBuiltin(Sym)/VarRef...).
///
/// Replicates [`lower_leaf_full`]'s analysis prologue but: (1) `obarray=None`, so
/// the `Op::Call` subr speculation is skipped (increment B), but the CBSym
/// intrinsic sites ARE classified (name-canonical + obarray-free — increment A);
/// CBSym is slotless, so there is still no per-spec-slot baked state and the deopt
/// fits the sidecar's existing bases; (2) the reloc set is the
/// caller's (covering const-relocs + the named-builtin op-symbols, #16/#17), with
/// the index keyed by tagged bits; (3) `aot=true` so reloc/deopt bases load from
/// the sidecar; (4) the entry is `Linkage::Export` under `entry_name` for the
/// loader to `dlsym`. The deopt buffers are sized-but-unbaked (AOT reads bases
/// from the sidecar, not these addresses) — throwaway here.
///
/// Returns the [`BaselineAotMeta`] for the descriptor.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_baseline_leaf_object<S: LeafSink>(
    sink: &mut S,
    ops: &[Op],
    constants: &[Value],
    arity: usize,
    reloc_data: &[Value],
    reloc_index: &std::collections::HashMap<usize, u32>,
    entry_name: &str,
    // R2 increment B2: the compiling thread's obarray. `Some` → the `Op::Call`
    // subr/bytecode speculation pass runs (spec fast paths baked, descriptor
    // entries emitted); `None` → CBSym-only (increment A, obarray-free).
    obarray: Option<&Obarray>,
) -> Result<BaselineAotMeta, CompileError> {
    // No offset map: `baseline_is_aot_runnable` admits no Switch body.
    debug_assert!(!super::aot::aot_body_has_switch(ops));
    let cfg = analyze_cfg(ops, constants, None, arity)?;
    let known_fixnum_slots = compute_known_fixnum_slots(ops, constants, &cfg);
    let n = ops.len();
    // Classify speculation sites. With a LIVE obarray (increment B2) the full
    // `Op::Call` subr/bytecode pass runs alongside the obarray-free CBSym pass;
    // without one, only CBSym (increment A). CBSym is SLOTLESS/EPOCHLESS (its
    // lowering reads only the `kind`, never the slot/expected), so it needs no
    // descriptor entry; the `Op::Call` spec sites DO (the loader re-classifies +
    // arms each). `finalize_baseline_spec_sites` DROPs an un-reloc'd callee, dense-
    // renumbers the surviving slots, and returns the descriptor sites in slot order.
    let mut spec_sites: HashMap<usize, SpecSite> = match obarray {
        Some(ob) => find_spec_sites(ops, constants, &cfg.leaders, ob, false),
        None => find_cbsym_spec_sites(ops),
    };
    let aot_spec_sites = finalize_baseline_spec_sites(&mut spec_sites, ops, reloc_index);
    let spec_slots: Box<[SpecSlot]> = (0..spec_sites.len())
        .map(|_| SpecSlot::at_epoch(0))
        .collect();
    let has_backedge = baseline_has_backedge(ops, &cfg);
    let needs_rt = baseline_needs_rt(ops, has_backedge);
    // Sized-but-unbaked deopt buffers: in AOT mode build_leaf_fn loads the spill +
    // meta bases from the SIDECAR (not these addresses), so these are throwaway
    // (the per-thread real buffers are allocated by the loader from the descriptor).
    let deopt_spill: Box<[core::cell::Cell<i64>]> = (0..cfg.max_depth)
        .map(|_| core::cell::Cell::new(0))
        .collect();
    let deopt_meta: Box<DeoptCells> = Box::new(DeoptCells::new());
    let max_depth = cfg.max_depth;
    build_leaf_fn(
        sink,
        ops,
        constants,
        arity,
        &cfg,
        &known_fixnum_slots,
        &spec_sites,
        &spec_slots,
        n,
        &deopt_spill,
        &deopt_meta,
        reloc_data,
        reloc_index,
        has_backedge,
        needs_rt,
        /*aot=*/ true,
        entry_name,
        Linkage::Export,
        /*osr_pc=*/ None, // OSR is JIT-only
        /*dynamic_prefix=*/ 0,               // AOT never targets a patched source
        LeafEmit::NONE,  // AOT code never counts or profiles
        LeafAbi::Memory, // AOT keeps the memory ABI
        None,            // AOT retains the original backend
        &mut Vec::new(),
    )?;
    Ok(BaselineAotMeta {
        arity,
        max_depth,
        has_binds: leaf::body_has_binds(ops),
        has_handlers: leaf::body_has_handlers(ops),
        spec_sites: aot_spec_sites,
    })
}

mod boolean;
mod leaf_builder;
mod loop_walk;
pub(crate) use loop_walk::{baseline_has_backedge, has_back_edge};
mod leaf_builder_selected;
mod numeric_carrier;
pub(crate) mod opt_backend;
pub(crate) mod opt_census;
mod opt_emission;
mod opt_profile;
pub(crate) mod opt_profit;
pub(crate) mod opt_report;
mod sink_cold_snapshot;
mod sqrt_binding;
mod sqrt_snapshot;
use leaf_builder::build_leaf_fn;

mod knobs;
pub(crate) use knobs::*;

#[cfg(any(test, feature = "test-support"))]
pub(crate) use opt_profile::enter_lists48_osr_profile_for_test;

pub(crate) mod call_census;
pub(crate) mod call_feedback;
pub(crate) mod calls;
use calls::{cbsym_spec_kind, named_builtin_call};

pub(crate) mod intrinsics;
pub(crate) mod leaf_abi;

// The cold Opt ownership reader uses feedback_holds. Keep main's leaf model
// and its field attributes exact; its sole dead-code expectation predates
// this legitimate reader and no longer applies.
#[cfg_attr(not(test), allow(unfulfilled_lint_expectations))]
mod leaf;
pub use leaf::*;

pub(crate) mod lowering;
#[cfg(all(debug_assertions, any(test, feature = "test-support")))]
pub use lowering::inline_cbsym_read_emitted_for_test;
#[cfg(feature = "test-support")]
pub use lowering::*;
#[cfg(not(feature = "test-support"))]
pub(crate) use lowering::*;

mod shims;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use shims::var_shim_calls;
#[cfg(feature = "test-support")]
pub use shims::*;
#[cfg(not(feature = "test-support"))]
pub(crate) use shims::*;

pub(crate) mod sink;
pub(crate) use sink::{LeafEntry, LeafSink};

pub(crate) mod shim_refs;
pub(crate) use shim_refs::{RtRefs, Shim, ShimGroups, ShimIds};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod code_arena;
pub(crate) mod code_placement;
pub(crate) mod shared;

mod dispatch;
pub use dispatch::*;

pub(crate) mod direct_call;
pub(crate) mod jit_layout;
pub(crate) mod reg_abi;
pub(crate) use reg_abi::LeafAbi;
pub(crate) mod array_profile;
pub(crate) mod array_snapshot;
pub(crate) mod chain_framestate;
pub(crate) mod hof_runtime;
pub(crate) mod inline_entry_cache;
mod inline_frames;
mod inline_hof;
mod inline_physical;
mod inline_planning;
pub(crate) use inline_planning::hof_caller_selectable;
pub(crate) mod inline_regalloc;
mod named_frames;
pub(crate) mod resumed_chain;
pub(crate) mod snapshot;
pub(crate) mod source_slots;
pub(crate) mod t2_profile;
/// Widening-hub: the numeric-feedback TLS scope type held by the authority
/// handle; the scope itself never crosses the fence.
#[cfg(any(test, feature = "test-support"))]
pub(crate) use snapshot::NumericFeedbackScope;
pub(crate) use snapshot::{
    active_numeric_feedback, arith_site_takes_generic, call_site_inlinable_at,
    publish_numeric_feedback, publish_numeric_feedback_vec,
};
pub(crate) mod spec_slot;
pub(crate) use spec_slot::{
    FAST_PATH_MAX_ARITY, SpecSlot, SpecSlotKind, arm_direct_entry_if_eligible, spec_slot_kinds_of,
};
pub(crate) mod stack_guard;

pub(crate) mod cold_exits;

#[cfg(test)]
#[path = "tests/arith_generic_integer_test.rs"]
mod arith_generic_integer_tests;
#[cfg(test)]
#[path = "tests/array_shims_test.rs"]
mod array_shim_tests;
#[cfg(test)]
#[path = "tests/call_feedback_test.rs"]
mod call_feedback_tests;
#[cfg(test)]
#[path = "tests/car_cdr_split_test.rs"]
mod car_cdr_split_tests;
mod collection_journal;
#[cfg(test)]
#[path = "tests/compile_pipeline_test.rs"]
pub(crate) mod compile_pipeline_tests;
#[cfg(test)]
#[path = "tests/declared_string_guards.rs"]
mod declared_string_guard_tests;
#[cfg(test)]
#[path = "tests/green_inline_site_test.rs"]
mod green_inline_site_tests;
pub(crate) mod heap_inline;
#[cfg(test)]
#[path = "tests/hof_default_front_test.rs"]
mod hof_default_front_tests;
#[cfg(test)]
#[path = "tests/inline_heap_ops_test.rs"]
mod inline_heap_ops_tests;

mod atomic_forward;
pub(crate) use atomic_forward::ForwardAtomics;
#[cfg(test)]
#[path = "tests/gen0_tracked_collection_revision_test.rs"]
mod gen0_tracked_collection_revision_tests;
#[cfg(test)]
#[path = "tests/inline_heap_generational_test.rs"]
mod inline_heap_generational_tests;
#[cfg(test)]
#[path = "tests/inline_test.rs"]
mod inline_tests;
pub(crate) mod inline_vars;
#[cfg(test)]
#[path = "tests/leaf_calls_test.rs"]
mod leaf_call_tests;
#[cfg(test)]
#[path = "tests/mir_calls_test.rs"]
mod mir_calls;
#[cfg(test)]
#[path = "tests/mir_cons_deopt_test.rs"]
mod mir_cons_deopt_tests;
#[cfg(test)]
#[path = "tests/mir_inline_guards_test.rs"]
mod mir_inline_guards;
#[cfg(test)]
#[path = "tests/mir_named_calls_test.rs"]
mod mir_named_calls_tests;
#[cfg(test)]
#[path = "tests/observability_test.rs"]
mod observability_tests;
#[cfg(test)]
#[path = "tests/osr_bindings_test.rs"]
mod osr_binding_tests;
#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
#[path = "tests/shared_module_test.rs"]
mod shared_module_tests;
pub(crate) mod switch_dispatch;

/// Test-support re-exports for the re-homed value switch tests
/// (K1 fence-ask item 10).
#[cfg(feature = "test-support")]
pub use knobs::jit_inline_switch_on;
#[cfg(feature = "test-support")]
pub use switch_dispatch::inline_switch_sites_for_test;

#[cfg(test)]
#[path = "tests/eq_swp_prefilter_test.rs"]
mod eq_swp_prefilter_tests;
#[cfg(test)]
#[path = "tests/fixnum_comparisons_test.rs"]
mod fixnum_comparison_tests;
#[cfg(test)]
#[path = "tests/fixnum_ranges_test.rs"]
mod fixnum_range_tests;
#[cfg(test)]
#[path = "tests/flonum_slots_test.rs"]
mod flonum_slot_tests;
#[cfg(test)]
#[path = "tests/osr_entry_guards_test.rs"]
mod osr_entry_guard_tests;
#[cfg(test)]
#[path = "tests/osr_raw_test.rs"]
mod osr_raw_tests;

#[cfg(test)]
#[path = "tests/generic_call_shim_test.rs"]
mod generic_call_shim_tests;

#[cfg(test)]
#[path = "tests/native_frame_detach_test.rs"]
mod native_frame_detach_tests;
#[cfg(test)]
#[path = "tests/osr_poll_test.rs"]
mod osr_poll_tests;
#[cfg(test)]
#[path = "tests/predicate_branches_test.rs"]
mod predicate_branch_tests;
#[cfg(test)]
#[path = "compile/tests/regalloc_small_test.rs"]
mod regalloc_small_tests;
#[cfg(test)]
#[path = "tests/source_slots_test.rs"]
mod source_slot_tests;
#[cfg(test)]
#[path = "tests/spec_gate_test.rs"]
mod spec_gate_tests;
#[cfg(test)]
#[path = "tests/switch_inline_test.rs"]
mod switch_inline_tests;
#[cfg(test)]
#[path = "tests/compile_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/fixed_slot_speculation_test.rs"]
mod fixed_slot_speculation_tests;
#[cfg(test)]
#[path = "tests/thread_projection_test.rs"]
mod thread_projection_tests;
#[cfg(test)]
#[path = "tests/varref_inline_test.rs"]
mod varref_inline_tests;

#[cfg(test)]
#[path = "tests/opt_lower_test.rs"]
mod opt_lower_tests;

#[cfg(test)]
#[path = "compile/tests/opt_admission_test.rs"]
mod opt_admission_tests;

#[cfg(test)]
#[path = "compile/tests/opt_ir_lower_test.rs"]
mod opt_ir_lower_tests;

#[cfg(test)]
#[path = "compile/tests/opt_fold_select_test.rs"]
mod opt_fold_select_tests;

#[cfg(test)]
#[path = "compile/tests/opt_passes_test.rs"]
mod opt_passes_tests;

#[cfg(test)]
#[path = "compile/tests/opt_regalloc_test.rs"]
mod opt_regalloc_tests;

#[cfg(test)]
#[path = "compile/tests/opt_bool_test.rs"]
mod opt_bool_tests;

#[cfg(test)]
#[path = "compile/tests/opt_bool_numeric_test.rs"]
mod opt_bool_numeric_tests;

#[cfg(test)]
#[path = "compile/tests/opt_reps_test.rs"]
mod opt_reps_tests;

#[cfg(test)]
#[path = "compile/tests/opt_gvn_test.rs"]
mod opt_gvn_tests;

#[cfg(test)]
#[path = "compile/tests/opt_array_profile_test.rs"]
mod opt_array_profile_tests;

#[cfg(test)]
#[path = "compile/tests/opt_arrays_test.rs"]
mod opt_array_tests;

#[cfg(test)]
#[path = "compile/tests/opt_sink_alloc_probe_test.rs"]
mod opt_sink_alloc_probe_tests;

#[cfg(test)]
#[path = "compile/tests/opt_sink_identity_test.rs"]
mod opt_sink_identity_tests;

#[cfg(test)]
#[path = "compile/tests/opt_sink_sqrt_test.rs"]
mod opt_sink_sqrt;

#[cfg(test)]
#[path = "compile/tests/opt_sink_numeric_ready_test.rs"]
mod opt_sink_numeric_ready;

#[cfg(test)]
#[path = "compile/tests/opt_sink_numeric_sqrt_contagion_test.rs"]
mod opt_sink_numeric_sqrt_contagion;

#[cfg(test)]
#[path = "compile/tests/opt_sink_numeric_static_contagion_test.rs"]
mod opt_sink_numeric_static_contagion;

#[cfg(test)]
#[path = "compile/tests/opt_sink_numeric_cold_test.rs"]
mod opt_sink_numeric_cold;

#[cfg(test)]
#[path = "compile/tests/opt_sink_numeric_infallible_test.rs"]
mod opt_sink_numeric_infallible;

#[cfg(test)]
#[path = "compile/tests/opt_sink_cold_demand_test.rs"]
mod opt_sink_cold_demand;

#[cfg(test)]
#[path = "compile/tests/opt_sqrt_binding_test.rs"]
mod opt_sqrt_binding;

#[cfg(test)]
#[path = "compile/tests/opt_sqrt_snapshot_test.rs"]
mod opt_sqrt_snapshot;

#[cfg(test)]
#[path = "compile/tests/opt_sink_numeric_resolved_test.rs"]
mod opt_sink_numeric_resolved;

#[cfg(test)]
#[path = "compile/tests/opt_sink_native_verification_test.rs"]
mod opt_sink_native_verification;

#[cfg(test)]
#[path = "compile/tests/opt_rootwin_counts_test.rs"]
mod opt_rootwin_count_tests;

#[cfg(test)]
#[path = "tests/branch_targets.rs"]
mod branch_target_tests;

#[cfg(test)]
#[path = "compile/tests/function_params.rs"]
mod function_param_tests;

#[cfg(test)]
#[path = "tests/gdl_integer_width_test.rs"]
mod gdl_integer_width_tests;

/// Carrier park: clear per-compile flags and the last CLIF size.
pub(crate) fn reset_carrier_tls() {
    BYPASS_PROFIT_GATE.with(|slot| slot.set(false));
    ACTIVE_CALL_HEAVY.with(|slot| slot.set(false));
    LAST_CLIF_SIZE.with(|slot| slot.set((0, 0)));
    array_snapshot::reset_carrier_tls();
    call_feedback::reset_carrier_tls();
    code_placement::reset_carrier_tls();
    cold_exits::reset_carrier_tls();
    direct_call::reset_carrier_tls();
    heap_inline::reset_carrier_tls();
    inline_vars::reset_carrier_tls();
    lowering::reset_carrier_tls();
    reg_abi::reset_carrier_tls();
    shared::reset_carrier_tls();
    shims::reset_carrier_tls();
    snapshot::reset_carrier_tls();
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    array_snapshot::carrier_tls_fingerprint(h);
    call_feedback::carrier_tls_fingerprint(h);
    code_placement::carrier_tls_fingerprint(h);
    cold_exits::carrier_tls_fingerprint(h);
    direct_call::carrier_tls_fingerprint(h);
    heap_inline::carrier_tls_fingerprint(h);
    inline_vars::carrier_tls_fingerprint(h);
    lowering::carrier_tls_fingerprint(h);
    reg_abi::carrier_tls_fingerprint(h);
    shared::carrier_tls_fingerprint(h);
    shims::carrier_tls_fingerprint(h);
    snapshot::carrier_tls_fingerprint(h);
    neovm_value::tls_fingerprint::mix(h, ACTIVE_CALL_HEAVY.with(|slot| slot.get() as u64));
    neovm_value::tls_fingerprint::mix(h, BYPASS_PROFIT_GATE.with(|slot| slot.get() as u64));
    neovm_value::tls_fingerprint::mix_debug(h, LAST_CLIF_SIZE.with(|slot| slot.get()));
}
