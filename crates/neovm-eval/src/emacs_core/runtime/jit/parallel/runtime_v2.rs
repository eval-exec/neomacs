//! Slice 3.1 `nmjit` runtime spine (`JIT-MODERN-r1` D1, D2, D5, Q1, Q3, Q4).
//!
//! Owns the non-TLS per-owner runtime struct ([`OwnerRuntimeV2`]), the two
//! non-TLS world clock pointers ([`WorldBases`]), the interleaved native/VM
//! frame anchor ([`NativeFrameAnchor`]), Cranelift `UserStackMap` + `DeoptDesc`
//! safepoint metadata, exact stop-time native stack walking
//! (`count_native_roots` / `push_native_roots` + liveness recording), unified
//! deopt materialization into `bc_buf`/`bc_frames` (caller-first contiguous
//! order with `ctx.depth` re-derivation), and the `Leaf` vs `Transition`
//! checked-leaf debug detector (`#17866`).

use std::mem::offset_of;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::registry::{NmjitCodeRegistry, NmjitLeafId};
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_exec::frames::RootGroup;
use neovm_value::tagged::gc::RendezvousError;
use neovm_value::value::Value;

/// Canonical `ITU_INVALIDATION_SEQ` clock (`JIT-MODERN-r1` Q4 / `peer #17985`).
///
/// Bumped with `Release` whenever a watched AST cons mutation, `defvar`/special
/// variable change, or function redefinition invalidates an ITU region.
/// `nmjit` reads this only through [`WorldBases::itu_invalidation_seq_ptr`],
/// decoupling storage location from codegen.
static ITU_INVALIDATION_SEQ: AtomicU64 = AtomicU64::new(0);

/// Borrow the canonical `ITU_INVALIDATION_SEQ` atomic for [`WorldBases`].
#[inline(always)]
pub(crate) fn itu_invalidation_seq() -> &'static AtomicU64 {
    &ITU_INVALIDATION_SEQ
}

/// Bump `ITU_INVALIDATION_SEQ` with `Release` ordering and return the new epoch.
#[inline]
pub(crate) fn bump_itu_invalidation_seq() -> u64 {
    ITU_INVALIDATION_SEQ.fetch_add(1, Ordering::Release) + 1
}

/// Runtime call classification (`JIT-MODERN-r1` D5 / `#17866`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitCallKind {
    /// No lock, no GC allocation, no GC safepoint, no ticket, no block, no Lisp
    /// re-entry. Emits no `UserStackMap`; debug builds guard via [`LeafCallGuard`].
    Leaf,
    /// May allocate, collect, signal, or enter interpreted Lisp (never crosses a
    /// `PARK`). Publishes a [`NativeFrameAnchor`] and Cranelift `UserStackMap`.
    Transition,
}

#[cfg(any(test, debug_assertions))]
thread_local! {
    /// Debug/test-only checked-leaf nesting counter (`#17866`). Holds no Lisp
    /// Values (`TlsClass::SourceOnly`); compiled out of release builds.
    static IN_NMJIT_LEAF_CALL: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// RAII guard for [`NmjitCallKind::Leaf`] runtime calls (`#17866`).
///
/// While active in debug/test builds, [`assert_not_in_nmjit_leaf_call`] panics
/// immediately if any GC collection, heap allocation, serial ticket request,
/// safepoint poll, or park executes inside a `Leaf` helper.
pub(crate) struct LeafCallGuard<'a> {
    #[cfg_attr(not(any(test, debug_assertions)), allow(dead_code))]
    depth: Option<&'a AtomicU32>,
}

impl<'a> LeafCallGuard<'a> {
    /// Enter a checked `Leaf` scope, optionally linked to an [`OwnerRuntimeV2`].
    #[inline]
    pub(crate) fn enter(rt: Option<&'a OwnerRuntimeV2>) -> Self {
        let depth = rt.map(|r| &r.leaf_depth);
        #[cfg(any(test, debug_assertions))]
        {
            if let Some(d) = depth {
                d.fetch_add(1, Ordering::Relaxed);
            }
            IN_NMJIT_LEAF_CALL.with(|cell| cell.set(cell.get() + 1));
        }
        Self { depth }
    }
}

impl Drop for LeafCallGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        #[cfg(any(test, debug_assertions))]
        {
            if let Some(d) = self.depth {
                let prev = d.fetch_sub(1, Ordering::Relaxed);
                debug_assert!(prev > 0, "nmjit leaf_depth underflow");
            }
            IN_NMJIT_LEAF_CALL.with(|cell| {
                let cur = cell.get();
                debug_assert!(cur > 0, "IN_NMJIT_LEAF_CALL underflow");
                cell.set(cur.saturating_sub(1));
            });
        }
    }
}

/// Debug detector (`#17866`): panics in debug/test builds if called while
/// inside an [`NmjitCallKind::Leaf`] helper. No-op in release builds.
#[inline(always)]
pub(crate) fn assert_not_in_nmjit_leaf_call(forbidden_op: &str) {
    #[cfg(any(test, debug_assertions))]
    {
        IN_NMJIT_LEAF_CALL.with(|cell| {
            assert!(
                cell.get() == 0,
                "nmjit checked-leaf violation: `{forbidden_op}` executed inside a Leaf runtime call"
            );
        });
    }
    #[cfg(not(any(test, debug_assertions)))]
    let _ = forbidden_op;
}

/// Non-TLS world clock pointers reachable from pinned `rt` (`RDI`/`X0`) in
/// [`OwnerRuntimeV2`] (`JIT-MODERN-r1` Q4 / `peer #17985 §9.2a`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorldBases {
    /// Offset 0: canonical `Obarray::function_epoch` (`CanonicalDispatchCells`).
    /// Bumped ONLY on `fset`/`defalias`/`defun`/epoch retire. Keys call ICs.
    pub(crate) function_epoch_ptr: *const u64,
    /// Offset 8: canonical `ITU_INVALIDATION_SEQ`. Bumped on watched AST cons
    /// mutation, `defvar`/special-var change, or function redefinition. Keys
    /// `Op::ItuGuard`.
    pub(crate) itu_invalidation_seq_ptr: *const u64,
}

impl WorldBases {
    pub(crate) const OFF_FUNCTION_EPOCH_PTR: i32 = offset_of!(Self, function_epoch_ptr) as i32;
    pub(crate) const OFF_ITU_INVALIDATION_SEQ_PTR: i32 =
        offset_of!(Self, itu_invalidation_seq_ptr) as i32;

    /// Construct read-only world clock pointers (`T7`: read-only `*const u64`).
    ///
    /// Caller must ensure `function_epoch_ptr` stays valid for the lifetime of
    /// any `OwnerRuntimeV2` referencing this [`WorldBases`].
    #[inline]
    pub(crate) fn new(function_epoch_ptr: *const u64, itu_invalidation_seq: &AtomicU64) -> Self {
        Self {
            function_epoch_ptr,
            itu_invalidation_seq_ptr: std::ptr::from_ref(itu_invalidation_seq).cast::<u64>(),
        }
    }
}

/// Stack-allocated anchor linking interleaved native `nmjit` frames across
/// `Vm::run_loop` / `Transition` / safepoint boundaries (`JIT-MODERN-r1` Q1(b)).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeFrameAnchor {
    /// Previous anchor in this owner's non-TLS chain (`null` at root).
    pub(crate) prev: *const NativeFrameAnchor,
    /// Saved frame pointer (`RBP` on x86_64, `X29` on aarch64) of the anchored
    /// compiled frame.
    pub(crate) fp: usize,
    /// Exact return PC inside the compiled `nmjit` function (key into
    /// [`NmjitCodeRegistry::lookup_safepoint`]).
    pub(crate) ret_pc: usize,
    /// Exact stack pointer (`RSP`/`SP`) of the compiled frame at the safepoint
    /// call instruction, indexing Cranelift `UserStackMap` SP-relative offsets.
    pub(crate) sp: usize,
}

impl NativeFrameAnchor {
    pub(crate) const OFF_PREV: i32 = offset_of!(Self, prev) as i32;
    pub(crate) const OFF_FP: i32 = offset_of!(Self, fp) as i32;
    pub(crate) const OFF_RET_PC: i32 = offset_of!(Self, ret_pc) as i32;
    pub(crate) const OFF_SP: i32 = offset_of!(Self, sp) as i32;
}

/// Execution witness proving why a thread is authorized to run `nmjit` code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitExecutionWitness {
    /// Main / Baton thread holding an exclusive World turn inside an open era.
    BatonWorldTurn,
    /// Admitted parallel owner executing turn-free between serial tickets.
    ParallelRun,
}

/// Status returned from the cold `PreserveAll` safepoint trampoline into native
/// code (`JIT-MODERN-r1` Q3).
#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitPollStatus {
    /// Safepoint completed (or spurious wakeup); continue natively in registers.
    Continue = 0,
    /// Signal, quit, closing, or invalidation requires clean deopt to interpreter.
    Deopt = 1,
    /// Fatal protocol/rendezvous error; exit native frame immediately and propagate.
    Error = -1,
}

impl NmjitPollStatus {
    #[inline]
    pub(crate) fn from_i64(v: i64) -> Self {
        match v {
            0 => Self::Continue,
            1 => Self::Deopt,
            _ => Self::Error,
        }
    }
}

/// Status returned by a compiled `nmjit` kernel to its Rust caller.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitLoopExit {
    /// Completed normally; result tagged `Value` bits written to `out_result`.
    Returned = 0,
    /// Clean deopt requested (overflow, non-fixnum, `Op::ItuGuard`, interrupt,
    /// or closing). `deopt_out` identifies the safepoint/deopt site and live
    /// slot values for materialization into `bc_buf`/`bc_frames`.
    Deopt = 1,
    /// Fatal rendezvous/protocol error captured inside `NmjitPollContext`.
    Error = 2,
    /// Completed normally with an unboxed IEEE-754 `f64` payload (`f64::to_bits()`
    /// written to `out_result`), boxed by the Rust caller without allocating in
    /// native code (`Slice 3.2a`).
    ReturnedF64 = 3,
    /// A Lisp signal or throw escaped from a `CallGeneral` / `ResumeCalleeDeopt`
    /// transition inside native code; the pending `Flow` is stored in the
    /// caller's transition state (`Slice 3.2c`).
    Signal = 4,
}

impl NmjitLoopExit {
    #[inline]
    pub(crate) fn checked(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Returned),
            1 => Some(Self::Deopt),
            2 => Some(Self::Error),
            3 => Some(Self::ReturnedF64),
            4 => Some(Self::Signal),
            _ => None,
        }
    }
}

/// Typed outcome returned by [`NmjitCodeRegistry::run_loop_dispatch_outcome`],
/// preventing raw unboxed `f64` bits from ever being stored in a tagged [`Value`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NmjitRunOutcome {
    Returned(Value),
    ReturnedF64(f64),
    Deopt,
    Error,
    Signal,
}

/// Maximum number of per-function direct-call cache slots (`Slice 3.2c`).
pub(crate) const MAX_DIRECT_CALL_SLOTS: usize = 8;

/// Maximum argument count supported by `nmjit` `Op::Call(n)` lowering (`Slice 3.2c`).
pub(crate) const MAX_NMJIT_CALL_ARGS: usize = 8;

/// Pointer-free compile-time descriptor of a constant-symbol `Op::Call(n)` site
/// eligible for direct native `nmjit -> nmjit` dispatch (`Slice 3.2c`).
///
/// Stores ONLY `(sym_id, nargs)` — zero GC heap pointers and zero raw code
/// addresses are baked into compiled code or metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirectCallSpec {
    pub(crate) sym_id: neovm_value::intern::SymId,
    pub(crate) nargs: u16,
}

/// Per-activation resolved direct-call table entry passed on the stack via
/// [`OwnerRuntimeV2::direct_calls_ptr`] (`Slice 3.2c`).
///
/// Populated at entry to `run_nmjit_dispatch_on_main` and refreshed after every
/// safepoint transition (`on_poll`, `on_call`, `on_resume_callee_deopt`).
/// `entry == 0` forces the site onto the general `CallGeneral` slow path.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NmjitDirectCallEntry {
    /// Offset 0: finalized `NmjitLoopEntry` address (`0` = unresolved).
    pub(crate) entry: usize,
    /// Offset 8: live callee `ByteCodeFunction` tagged `Value` bits (GC-rooted in `bc_buf`).
    pub(crate) func_bits: u64,
    /// Offset 16: live callee constants slice pointer.
    pub(crate) consts_ptr: *const u64,
    /// Offset 24: active `NmjitLeafId::get()` for mid-body callee deopt lookup.
    pub(crate) leaf_id: u64,
}

impl NmjitDirectCallEntry {
    pub(crate) const EMPTY: Self = Self {
        entry: 0,
        func_bits: 0,
        consts_ptr: std::ptr::null(),
        leaf_id: 0,
    };
    pub(crate) const SIZE: usize = std::mem::size_of::<Self>();
    pub(crate) const OFF_ENTRY: i32 = offset_of!(Self, entry) as i32;
    pub(crate) const OFF_FUNC_BITS: i32 = offset_of!(Self, func_bits) as i32;
    pub(crate) const OFF_CONSTS_PTR: i32 = offset_of!(Self, consts_ptr) as i32;
    pub(crate) const OFF_LEAF_ID: i32 = offset_of!(Self, leaf_id) as i32;
}

/// The only direct-call row [`OwnerRuntimeV2::set_direct_calls`] accepts.
///
/// Transparent over [`NmjitDirectCallEntry`] so the leaf machine code keeps
/// the same loads. A non-leaf entry is a different type, so the owner fill
/// path cannot name it (12a Rule 1).
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeafDirectCallEntry(pub(crate) NmjitDirectCallEntry);

impl LeafDirectCallEntry {
    pub(crate) const EMPTY: Self = Self(NmjitDirectCallEntry::EMPTY);
}

/// Main-only direct call to an entry-compiled function that itself calls.
///
/// The first 32 bytes match [`NmjitDirectCallEntry`] so the shared direct-call
/// body can load `entry` / `func_bits` / `consts_ptr` / `leaf_id` from either
/// table. The tail is the fill-time function epoch and the callee's own
/// direct-call tables (one level; a self-recursive slot points back at these
/// arrays). Owners never store this type. `entry == 0` misses to `CallGeneral`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct MainNonLeafDirectCallEntry {
    /// Offset 0: finalized `NmjitLoopEntry` address (`0` = unresolved).
    pub(crate) entry: usize,
    /// Offset 8: live callee `ByteCodeFunction` tagged bits.
    pub(crate) func_bits: u64,
    /// Offset 16: live callee constants slice pointer.
    pub(crate) consts_ptr: *const u64,
    /// Offset 24: active `NmjitLeafId::get()`.
    pub(crate) leaf_id: u64,
    /// Offset 32: `function_epoch` observed when this slot was filled.
    pub(crate) fill_epoch: u64,
    /// Offset 40: callee's leaf direct-call table (null if it has none).
    pub(crate) nested_leaf_ptr: *const NmjitDirectCallEntry,
    /// Offset 48: length of `nested_leaf_ptr`.
    pub(crate) nested_leaf_len: usize,
    /// Offset 56: callee's Main-only non-leaf table.
    pub(crate) nested_nonleaf_ptr: *const MainNonLeafDirectCallEntry,
    /// Offset 64: length of `nested_nonleaf_ptr`.
    pub(crate) nested_nonleaf_len: usize,
}

impl MainNonLeafDirectCallEntry {
    pub(crate) const EMPTY: Self = Self {
        entry: 0,
        func_bits: 0,
        consts_ptr: std::ptr::null(),
        leaf_id: 0,
        fill_epoch: 0,
        nested_leaf_ptr: std::ptr::null(),
        nested_leaf_len: 0,
        nested_nonleaf_ptr: std::ptr::null(),
        nested_nonleaf_len: 0,
    };
    pub(crate) const SIZE: usize = std::mem::size_of::<Self>();
    pub(crate) const OFF_ENTRY: i32 = offset_of!(Self, entry) as i32;
    pub(crate) const OFF_FUNC_BITS: i32 = offset_of!(Self, func_bits) as i32;
    pub(crate) const OFF_CONSTS_PTR: i32 = offset_of!(Self, consts_ptr) as i32;
    pub(crate) const OFF_LEAF_ID: i32 = offset_of!(Self, leaf_id) as i32;
    pub(crate) const OFF_FILL_EPOCH: i32 = offset_of!(Self, fill_epoch) as i32;
    pub(crate) const OFF_NESTED_LEAF_PTR: i32 = offset_of!(Self, nested_leaf_ptr) as i32;
    pub(crate) const OFF_NESTED_LEAF_LEN: i32 = offset_of!(Self, nested_leaf_len) as i32;
    pub(crate) const OFF_NESTED_NONLEAF_PTR: i32 = offset_of!(Self, nested_nonleaf_ptr) as i32;
    pub(crate) const OFF_NESTED_NONLEAF_LEN: i32 = offset_of!(Self, nested_nonleaf_len) as i32;
}

/// Non-empty Main non-leaf slots installed by [`OwnerRuntimeV2::set_main_nonleaf_calls`].
#[cfg(test)]
pub(crate) static MAIN_NONLEAF_DIRECT_FILLS: AtomicU32 = AtomicU32::new(0);

/// Cranelift instruction count of one non-leaf direct-call hot path
/// (poll, epoch, depth, nested-table swap, the shared call, and the
/// immediate depth/table restore). `0` until a non-leaf site is lowered.
#[cfg(test)]
pub(crate) static NONLEAF_HOT_CLIF_INSTS: AtomicU32 = AtomicU32::new(0);

/// Status returned from `nmjit_call_general_trampoline` and
/// `nmjit_resume_callee_deopt_trampoline` into native code (`Slice 3.2c`).
#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitCallStatus {
    /// Call completed normally; result tagged `Value` written to `out_result`.
    Ok = 0,
    /// Lisp signal or throw escaped; pending `Flow` stashed in caller state.
    Signal = 1,
    /// Protocol error or unavailable transition context (e.g. parallel owner).
    Error = -1,
}

/// Why a compiled frame requested deoptimization.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeoptReason {
    /// Non-fixnum operand or fixnum arithmetic overflow.
    TypeOrOverflow = 0,
    /// `Op::ItuGuard(site_id)` observed `ITU_INVALIDATION_SEQ != entry_epoch`.
    /// Resumes AT the guard's own bytecode `pc` (`peer #17985`).
    ItuGuardInvalidated = 1,
    /// Safepoint observed `POLL_SIGNAL_PENDING` or `POLL_CLOSING` (or quit).
    InterruptOrClosing = 2,
    /// Call-depth or unsupported dynamic edge.
    Fallback = 3,
    /// OSR entry-time prologue rejection (e.g. `nargs != osr.depth` or
    /// `world_heap == null`) BEFORE any loop iteration ran; caller resumes
    /// interpreting cleanly at `target_pc` without replaying from `pc = 0`.
    OsrEntryRejected = 4,
}

/// Where a bytecode operand or local value lives at a deopt point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeoptValueLoc {
    /// Value sits in the compiled native frame at `caller_sp + byte_offset` (8-byte tagged `Value`).
    NativeSpOffset(u32),
    /// Value sits in `NmjitDeoptOut::spill_words[index]` as a tagged `Value` word.
    SpillSlot(u16),
    /// Value sits in `NmjitDeoptOut::spill_words[index]` as raw IEEE-754 `f64::to_bits()`,
    /// boxed into a heap `FloatObj` back in Rust when resolving the deopt frame (`Slice 3.2a`).
    UnboxedF64SpillSlot(u16),
    /// Promoted `RawF64` loop phi with an optional pre-reassignment tagged
    /// identity: if `spill_words[tagged_slot]` is non-`nil`, use that exact
    /// original `FloatObj` (preserving GNU `eq` identity on zero-trip / iter-0
    /// deopt); otherwise box `spill_words[f64_slot]` once (deduplicated per
    /// `f64_slot`).
    TaggedOrF64SpillSlot { tagged_slot: u16, f64_slot: u16 },
    /// Constant tagged `Value` bits (e.g., immediate or rooted function constant).
    ConstantBits(usize),
}

/// How a [`DeoptFrameDesc`] identifies the bytecode function for its frame.
///
/// Compiled `nmjit` templates are shared across all `make-closure` instances
/// and bake ZERO heap pointers, so production loop templates use
/// [`DeoptFuncSource::CalleeFunc`] (resolved from `OwnerRuntimeV2::callee_func`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeoptFuncSource {
    /// Resolve from the active invocation's `callee_func` (zero baked heap
    /// pointers in compiled code or metadata).
    CalleeFunc,
    /// Explicit tagged `Value` bits (used by unit tests synthesizing multi-frame
    /// inlined `DeoptDesc` chains).
    FixedBits(usize),
}

/// One logical bytecode frame inside a [`DeoptDesc`] inline chain.
///
/// Multi-frame inlined chains are stored in **caller-first order** so deopt
/// materialization pushes `BcFrame`s and contiguous `bc_buf` operand spans in a
/// single forward pass and re-derives `ctx.depth` from the pushed frame count
/// (`peer #17985 #8`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeoptFrameDesc {
    /// Function value source (live callee or explicit test bits).
    pub(crate) func_source: DeoptFuncSource,
    /// Bytecode instruction index to resume AT. For [`DeoptReason::ItuGuardInvalidated`],
    /// this MUST be the `pc` of the `Op::ItuGuard` instruction itself, never after it.
    pub(crate) bytecode_pc: usize,
    /// Operand/local stack slots for this frame, bottom-to-top.
    pub(crate) operands: Vec<DeoptValueLoc>,
    /// Number of dynamic bindings (`specpdl`) active in this frame.
    pub(crate) bind_depth: u32,
    /// Number of condition-case/catch handlers active in this frame.
    pub(crate) handler_depth: u32,
}

/// Companion deoptimization metadata for a safepoint or deopt exit (`ScopeDesc`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeoptDesc {
    pub(crate) id: u32,
    pub(crate) reason: DeoptReason,
    /// True ONLY when this descriptor was built from a verified mid-body
    /// bytecode `FrameState` and may safely resume via
    /// `Vm::run_resumed_frame_latched`. Frameless / prologue fallback deopts
    /// keep `resumable == false` and must re-run from pc 0.
    pub(crate) resumable: bool,
    /// Logical frames in **caller-first order** (outermost caller at index 0,
    /// innermost inlined frame last).
    pub(crate) frames: Vec<DeoptFrameDesc>,
}

/// One compiled safepoint recorded in [`NmjitCodeRegistry`].
///
/// Sorted by `pc` per code object so stop-time stack walks map any return PC in
/// `O(log S)` to its exact Cranelift `UserStackMap` SP-relative offsets and
/// optional [`DeoptDesc`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SafepointEntry {
    /// Exact finalized return address (`code_start + code_offset`).
    pub(crate) pc: usize,
    /// Exact SP-relative byte offsets of live tagged `Value` GC roots at this
    /// safepoint, extracted verbatim from Cranelift `0.134.3`
    /// `CompiledCode::buffer.user_stack_maps()`.
    pub(crate) sp_root_offsets: Vec<u32>,
    /// Optional companion deopt descriptor (`ScopeDesc`).
    pub(crate) deopt: Option<DeoptDesc>,
}

/// Maximum number of spilled operand words in [`NmjitDeoptOut`].
pub(crate) const MAX_DEOPT_SPILL_WORDS: usize = 64;

/// Fixed-size deopt transfer buffer populated by a cold deopt exit before
/// returning [`NmjitLoopExit::Deopt`] to the Rust caller.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NmjitDeoptOut {
    pub(crate) deopt_id: u32,
    pub(crate) reason: u32,
    pub(crate) spill_len: u32,
    pub(crate) _pad: u32,
    /// Up to [`MAX_DEOPT_SPILL_WORDS`] spilled tagged `Value` or raw `f64::to_bits()`
    /// words from the deopting frame.
    pub(crate) spill_words: [usize; MAX_DEOPT_SPILL_WORDS],
}

impl NmjitDeoptOut {
    pub(crate) const OFF_DEOPT_ID: i32 = offset_of!(Self, deopt_id) as i32;
    pub(crate) const OFF_REASON: i32 = offset_of!(Self, reason) as i32;
    pub(crate) const OFF_SPILL_LEN: i32 = offset_of!(Self, spill_len) as i32;
    pub(crate) const OFF_SPILL_WORDS: i32 = offset_of!(Self, spill_words) as i32;

    pub(crate) const fn empty() -> Self {
        Self {
            deopt_id: 0,
            reason: DeoptReason::Fallback as u32,
            spill_len: 0,
            _pad: 0,
            spill_words: [0; MAX_DEOPT_SPILL_WORDS],
        }
    }
}

/// Type-erased callback context invoked by `nmjit_poll_slow_rust` and
/// Slice 3.2c call/callee-deopt trampolines.
///
/// Each callback receives `&mut OwnerRuntimeV2` and `caller_ret_pc` after the
/// [`NativeFrameAnchor`] for the current compiled frame has ALREADY been linked
/// into `rt.last_native_frame`.
pub(crate) struct NmjitPollContext<'a> {
    pub(crate) on_poll: &'a mut dyn FnMut(&mut OwnerRuntimeV2, usize) -> NmjitPollStatus,
    pub(crate) on_call: Option<
        &'a mut dyn FnMut(
            &mut OwnerRuntimeV2,
            usize,
            Value,
            &[Value],
            &mut Value,
        ) -> NmjitCallStatus,
    >,
    pub(crate) on_resume_callee_deopt: Option<
        &'a mut dyn FnMut(
            &mut OwnerRuntimeV2,
            usize,
            usize,
            &[Value],
            &NmjitDeoptOut,
            &mut Value,
        ) -> NmjitCallStatus,
    >,
    pub(crate) last_error: Option<RendezvousError>,
}

/// Per-owner non-TLS runtime header passed in pinned `rt` (`RDI`/`X0`) to every
/// Slice 3.1 `nmjit` compiled function (`JIT-MODERN-r1` D5 / Q1 / Q4).
///
/// Zero Context TLS: exposed directly from `OwnerLocalSection` (parallel owner)
/// or Main's `BatonWorldTurn` bridge.
#[repr(C)]
pub(crate) struct OwnerRuntimeV2 {
    /// Offset 0: read-only pointer to per-owner `AtomicU64` poll word
    /// (`STOP_REQUESTED | SIGNAL_PENDING | CLOSING | QUIT_PENDING`, or Main's
    /// `RingWaiter` word). Loaded once in the function prologue so every loop
    /// back-edge is a single `mov (%r_poll), %r11; test %r11, %r11; jnz cold_poll`.
    pub(crate) poll_word_ptr: *const u64,
    /// Offset 8: non-TLS head of this owner's [`NativeFrameAnchor`] chain.
    /// Published via `Release` before any safepoint poll or `Transition` call;
    /// walked at stop time via `Acquire`.
    pub(crate) last_native_frame: AtomicUsize,
    /// Offset 16: pointer to non-TLS [`WorldBases`] (`function_epoch` +
    /// `itu_invalidation_seq`).
    pub(crate) world_bases: *const WorldBases,
    /// Offset 24: active native call depth (added to `ctx.depth` at every
    /// native -> interpreter transition for `max-lisp-eval-depth`).
    pub(crate) native_depth: u32,
    /// Offset 28: remaining call-depth budget (`max_lisp_eval_depth - ctx.depth`).
    pub(crate) depth_limit: u32,
    /// Offset 32: pointer to the active [`NmjitPollContext`] (opaque to native code).
    pub(crate) poll_ctx: *mut (),
    /// Offset 40: pointer to the era's [`NmjitCodeRegistry`] for stop-time stack
    /// walking and deopt lookup.
    pub(crate) registry: *const NmjitCodeRegistry,
    /// Offset 48: pointer to the caller-owned [`NmjitDeoptOut`] buffer.
    pub(crate) deopt_out: *mut NmjitDeoptOut,
    /// Offset 56: checked-leaf nesting counter (`#17866`).
    pub(crate) leaf_depth: AtomicU32,
    /// Offset 60: set to `1` by OSR-entry native code once it completes at
    /// least one loop back-edge (`Opcode::Poll`) or observable post-guard
    /// vector store (`Opcode::StoreVecElem`). Read on Main exit so entry-block
    /// or iteration-0 header-guard deopts never count as an OSR transfer.
    pub(crate) osr_progress: u32,
    /// Offset 64: status written by `nmjit_poll_slow_rust` because
    /// `CallConv::PreserveAll` preserves every register including `RAX`/`X0`
    /// and therefore takes void return (`JIT-MODERN-r1` Q3).
    pub(crate) last_poll_status: i64,
    /// Offset 72: tagged `Value` bits of the active callee `ByteCodeFunction`
    /// for the current invocation (passed per call so compiled templates bake
    /// zero closure-specific heap pointers).
    pub(crate) callee_func: u64,
    /// Offset 80: raw pointer to the active callee's constants vector
    /// (`bc.constants().as_ptr().cast::<u64>()`), loaded once in the kernel
    /// prologue so `make-closure` instances share one compiled template and
    /// read per-closure captured constants without baking heap pointers.
    pub(crate) callee_constants_ptr: *const u64,
    /// Offset 88: raw pointer to Main's `TaggedHeap` while Main exclusively
    /// holds `BatonWorldTurn` (null on turn-free parallel owner threads so
    /// heap-allocating or vector-mutating kernels cleanly deopt in prologue).
    pub(crate) world_heap: *mut neovm_value::tagged::gc::TaggedHeap,
    /// Offset 96: pointer to the per-activation resolved [`NmjitDirectCallEntry`]
    /// table (`Slice 3.2c`; null when this function has no direct-call slots or
    /// runs on a parallel owner).
    pub(crate) direct_calls_ptr: *const NmjitDirectCallEntry,
    /// Offset 104: number of entries in `direct_calls_ptr`.
    pub(crate) direct_calls_len: usize,
    /// Offset 112: set to `1` by native code before every `DirectCall`
    /// indirect call (`S3'`). Read on exit so a caller whose only calls were
    /// native `DirectCall`s never silently falls back to pc 0 after a
    /// non-resumable or frameless deopt.
    pub(crate) direct_call_executed: u64,
    /// Offset 120: `slot_idx + 1` of the `DirectCall` site whose bound leaf
    /// just exited with a non-resumable `Fallback`, written by native code on
    /// the fallback edge right before the site's general `CallGeneral`, and
    /// read and cleared by `on_call` (#45 step 1). `0` = the general call is
    /// not a fallback. Lets `on_call` charge exactly that site's leaf instead
    /// of inferring it from the callee's identity.
    pub(crate) direct_fallback_slot: u64,
    /// Offset 128: Main-only non-leaf direct-call table. Null on owners and
    /// on any activation that did not call [`Self::set_main_nonleaf_calls`].
    pub(crate) main_nonleaf_calls_ptr: *const MainNonLeafDirectCallEntry,
    /// Offset 136: number of entries in `main_nonleaf_calls_ptr`.
    pub(crate) main_nonleaf_calls_len: usize,
}

impl OwnerRuntimeV2 {
    pub(crate) const OFF_POLL_WORD_PTR: i32 = offset_of!(Self, poll_word_ptr) as i32;
    pub(crate) const OFF_LAST_NATIVE_FRAME: i32 = offset_of!(Self, last_native_frame) as i32;
    pub(crate) const OFF_WORLD_BASES: i32 = offset_of!(Self, world_bases) as i32;
    pub(crate) const OFF_NATIVE_DEPTH: i32 = offset_of!(Self, native_depth) as i32;
    pub(crate) const OFF_DEPTH_LIMIT: i32 = offset_of!(Self, depth_limit) as i32;
    pub(crate) const OFF_DEOPT_OUT: i32 = offset_of!(Self, deopt_out) as i32;
    pub(crate) const OFF_OSR_PROGRESS: i32 = offset_of!(Self, osr_progress) as i32;
    pub(crate) const OFF_LAST_POLL_STATUS: i32 = offset_of!(Self, last_poll_status) as i32;
    pub(crate) const OFF_CALLEE_FUNC: i32 = offset_of!(Self, callee_func) as i32;
    pub(crate) const OFF_CALLEE_CONSTANTS_PTR: i32 = offset_of!(Self, callee_constants_ptr) as i32;
    pub(crate) const OFF_WORLD_HEAP: i32 = offset_of!(Self, world_heap) as i32;
    pub(crate) const OFF_DIRECT_CALLS_PTR: i32 = offset_of!(Self, direct_calls_ptr) as i32;
    pub(crate) const OFF_DIRECT_CALLS_LEN: i32 = offset_of!(Self, direct_calls_len) as i32;
    pub(crate) const OFF_DIRECT_CALL_EXECUTED: i32 = offset_of!(Self, direct_call_executed) as i32;
    pub(crate) const OFF_DIRECT_FALLBACK_SLOT: i32 = offset_of!(Self, direct_fallback_slot) as i32;
    pub(crate) const OFF_MAIN_NONLEAF_CALLS_PTR: i32 =
        offset_of!(Self, main_nonleaf_calls_ptr) as i32;
    pub(crate) const OFF_MAIN_NONLEAF_CALLS_LEN: i32 =
        offset_of!(Self, main_nonleaf_calls_len) as i32;

    /// Construct a pinned runtime header for one `nmjit` activation.
    ///
    /// Lifetime invariant (enforced by callers of `unsafe fn run_loop_*`):
    /// `poll_word_ptr`, `world_bases`, `registry`, `deopt_out`, and any
    /// installed `poll_ctx` must remain live and properly aligned for the entire
    /// native call.
    pub(crate) fn new(
        poll_word_ptr: *const u64,
        world_bases: &WorldBases,
        registry: &NmjitCodeRegistry,
        deopt_out: &mut NmjitDeoptOut,
        depth_limit: u32,
    ) -> Self {
        Self {
            poll_word_ptr,
            last_native_frame: AtomicUsize::new(0),
            world_bases: std::ptr::from_ref(world_bases),
            native_depth: 0,
            depth_limit,
            poll_ctx: std::ptr::null_mut(),
            registry: std::ptr::from_ref(registry),
            deopt_out: std::ptr::from_mut(deopt_out),
            leaf_depth: AtomicU32::new(0),
            osr_progress: 0,
            last_poll_status: NmjitPollStatus::Continue as i64,
            callee_func: Value::NIL.bits() as u64,
            callee_constants_ptr: std::ptr::null(),
            world_heap: std::ptr::null_mut(),
            direct_calls_ptr: std::ptr::null(),
            direct_calls_len: 0,
            direct_call_executed: 0,
            direct_fallback_slot: 0,
            main_nonleaf_calls_ptr: std::ptr::null(),
            main_nonleaf_calls_len: 0,
        }
    }

    /// Install the per-activation leaf direct-call table (`Slice 3.2c`).
    ///
    /// The parameter type is [`LeafDirectCallEntry`]. A non-leaf row does not
    /// coerce to it, so an owner fill cannot install one.
    ///
    /// # Safety
    /// `entries` must stay valid and pinned for the duration of the native call.
    #[inline(always)]
    pub(crate) unsafe fn set_direct_calls(&mut self, entries: &[LeafDirectCallEntry]) {
        self.direct_calls_ptr = entries.as_ptr().cast::<NmjitDirectCallEntry>();
        self.direct_calls_len = entries.len();
    }

    /// Install the Main-only non-leaf direct-call table (12a).
    ///
    /// `entries` must outlive every native read of this activation, including
    /// a self-recursive callee that keeps the same pointer as its nested
    /// table. The store is an ordinary pointer write. Owners do not call this.
    #[inline(always)]
    pub(crate) fn set_main_nonleaf_calls(&mut self, entries: &[MainNonLeafDirectCallEntry]) {
        self.main_nonleaf_calls_ptr = entries.as_ptr();
        self.main_nonleaf_calls_len = entries.len();
        #[cfg(test)]
        {
            let n =
                u32::try_from(entries.iter().filter(|e| e.entry != 0).count()).unwrap_or(u32::MAX);
            if n != 0 {
                MAIN_NONLEAF_DIRECT_FILLS.fetch_add(n, Ordering::Relaxed);
            }
        }
    }

    /// Populate per-call callee metadata before invoking a shared template
    /// kernel (`callee_func` + `callee_constants_ptr`).
    #[inline(always)]
    pub(crate) fn set_callee(&mut self, func_value: Value, constants: &[Value]) {
        self.callee_func = func_value.bits() as u64;
        self.callee_constants_ptr = constants.as_ptr().cast::<u64>();
    }

    /// Grant this activation access to Main's `TaggedHeap` while Main holds
    /// `BatonWorldTurn` (enabling `nmjit_alloc_float` and `nmjit_aset_vector`).
    ///
    /// # Safety
    /// Caller must hold exclusive `BatonWorldTurn` on Main and clear the
    /// pointer via [`Self::clear_world_heap`] before releasing or mutating
    /// `Context` directly.
    #[inline(always)]
    pub(crate) unsafe fn set_world_heap(&mut self, heap: *mut neovm_value::tagged::gc::TaggedHeap) {
        self.world_heap = heap;
    }

    /// Revoke heap access at the end of a native activation.
    #[inline(always)]
    pub(crate) fn clear_world_heap(&mut self) {
        self.world_heap = std::ptr::null_mut();
    }

    /// Current head of the non-TLS [`NativeFrameAnchor`] chain.
    #[inline]
    pub(crate) fn last_anchor(&self) -> *const NativeFrameAnchor {
        self.last_native_frame.load(Ordering::Acquire) as *const NativeFrameAnchor
    }
}

const _: () = {
    assert!(OwnerRuntimeV2::OFF_POLL_WORD_PTR == 0);
    assert!(OwnerRuntimeV2::OFF_LAST_NATIVE_FRAME == 8);
    assert!(OwnerRuntimeV2::OFF_WORLD_BASES == 16);
    assert!(OwnerRuntimeV2::OFF_LAST_POLL_STATUS == 64);
    assert!(OwnerRuntimeV2::OFF_CALLEE_FUNC == 72);
    assert!(OwnerRuntimeV2::OFF_CALLEE_CONSTANTS_PTR == 80);
    assert!(OwnerRuntimeV2::OFF_WORLD_HEAP == 88);
    assert!(OwnerRuntimeV2::OFF_DIRECT_CALLS_PTR == 96);
    assert!(OwnerRuntimeV2::OFF_DIRECT_CALLS_LEN == 104);
    assert!(OwnerRuntimeV2::OFF_DIRECT_CALL_EXECUTED == 112);
    assert!(OwnerRuntimeV2::OFF_DIRECT_FALLBACK_SLOT == 120);
    assert!(OwnerRuntimeV2::OFF_MAIN_NONLEAF_CALLS_PTR == 128);
    assert!(OwnerRuntimeV2::OFF_MAIN_NONLEAF_CALLS_LEN == 136);
    assert!(NmjitDirectCallEntry::SIZE == 32);
    assert!(MainNonLeafDirectCallEntry::SIZE == 72);
    assert!(MainNonLeafDirectCallEntry::OFF_FILL_EPOCH == 32);
    assert!(MainNonLeafDirectCallEntry::OFF_NESTED_NONLEAF_LEN == 64);
    assert!(NmjitDirectCallEntry::OFF_ENTRY == 0);
    assert!(NmjitDirectCallEntry::OFF_FUNC_BITS == 8);
    assert!(NmjitDirectCallEntry::OFF_CONSTS_PTR == 16);
    assert!(NmjitDirectCallEntry::OFF_LEAF_ID == 24);
    assert!(WorldBases::OFF_FUNCTION_EPOCH_PTR == 0);
    assert!(WorldBases::OFF_ITU_INVALIDATION_SEQ_PTR == 8);
};

/// Fast non-GC-triggering float allocation helper for `nmjit` SSA kernels
/// (`Opcode::AllocFloat`).
///
/// Allocates directly from `(*rt).world_heap`'s open float arena region with
/// zero TLS reads and zero GC safepoints. Returns `0` (`NIL`) if `world_heap`
/// is null (caller guards `world_heap != null` in the function prologue).
///
/// Fast-path inline float allocation for `nmjit` SSA kernels (`Opcode::AllocFloat`),
/// routed through `rt.world_heap` with zero TLS reads.
///
/// Returns `0` if `rt.world_heap` is null (e.g. on parallel owners), otherwise
/// the tagged `Float` `Value` bits allocated on the Main thread's `TaggedHeap`.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] for this call.
pub(crate) unsafe extern "C" fn nmjit_alloc_float(rt: *mut OwnerRuntimeV2, value: f64) -> u64 {
    // SAFETY: `rt` is pinned for the duration of the native activation.
    let heap = unsafe { (*rt).world_heap };
    if heap.is_null() {
        return 0;
    }
    // SAFETY: `world_heap` is exclusively owned by Main under `BatonWorldTurn`.
    unsafe { (*heap).alloc_float_inline(value).bits() as u64 }
}

/// Vector `aset` helper for `nmjit` SSA kernels (`Opcode::StoreVecElem` /
/// `Opcode::Opaque(Op::Aset)`), firing the exact GC write barrier and
/// collection revision bump via [`Value::set_vector_slot`] (which accesses
/// `TAGGED_HEAP` TLS on the canonical store path).
///
/// Subtype (`VecLikeType::Vector`) and bounds (`index < len`) are verified
/// BEFORE calling [`Value::set_vector_slot`] so a rejected `aset` on a record,
/// char-table, non-vector, or out-of-range index never records a spurious
/// journal write before deopting to the interpreter.
///
/// Returns `0` on success (in which case the Lisp result of `aset` is
/// `item_bits`), or `1` if `world_heap` is null, `vec_bits` is not a plain
/// vector, or `index` is out of range (caller deopts cleanly at `Op::Aset` PC).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] for this call, and
/// `vec_bits`/`item_bits` must be valid tagged Lisp `Value` bit patterns.
pub(crate) unsafe extern "C" fn nmjit_aset_vector(
    rt: *mut OwnerRuntimeV2,
    vec_bits: u64,
    index: i64,
    item_bits: u64,
) -> i32 {
    if index < 0 || unsafe { (*rt).world_heap.is_null() } {
        return 1;
    }
    // SAFETY: caller passes valid tagged Lisp value words under `BatonWorldTurn`.
    let vec = unsafe { Value::from_bits(vec_bits as usize) };
    let idx = index as usize;
    if vec.as_vector_data().is_none_or(|data| idx >= data.len()) {
        return 1;
    }
    let item = unsafe { Value::from_bits(item_bits as usize) };
    if vec.set_vector_slot(idx, item) { 0 } else { 1 }
}

/// RAII scope pushing a [`NativeFrameAnchor`] onto `last_native_frame` and
/// popping it unconditionally on drop (`Q1(b)`).
pub(crate) struct NativeAnchorScope {
    slot: *const AtomicUsize,
    prev: usize,
}

impl NativeAnchorScope {
    /// Link `anchor` at the head of `rt.last_native_frame`.
    ///
    /// # Safety
    ///
    /// Both `rt` and `anchor` must remain pinned and valid for the entire
    /// lifetime of the returned [`NativeAnchorScope`], and `anchor.prev` must
    /// match the previous `rt.last_native_frame`.
    #[inline]
    pub(crate) unsafe fn push(rt: &OwnerRuntimeV2, anchor: &NativeFrameAnchor) -> Self {
        let slot = std::ptr::from_ref(&rt.last_native_frame);
        let prev = anchor.prev as usize;
        rt.last_native_frame
            .store(std::ptr::from_ref(anchor) as usize, Ordering::Release);
        Self { slot, prev }
    }
}

impl Drop for NativeAnchorScope {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: caller upheld that `rt.last_native_frame` outlives this scope.
        unsafe { (*self.slot).store(self.prev, Ordering::Release) };
    }
}

/// Return the **exact** number of live GC roots across every anchored native
/// frame in `last_anchor -> prev` (`peer #17985 #3`: exact count, never an
/// upper bound, for `ArenaScan::try_reserve_counts`).
///
/// # Safety
///
/// Every non-null [`NativeFrameAnchor`] reachable from `last_anchor` must point
/// to a live, pinned anchor on the owning thread's suspended stack, and its
/// `ret_pc` must identify a finalized code object still retained in `registry`.
pub(crate) unsafe fn count_native_roots(
    mut anchor: *const NativeFrameAnchor,
    registry: &NmjitCodeRegistry,
) -> Result<usize, RendezvousError> {
    let mut total = 0usize;
    while !anchor.is_null() {
        // SAFETY: caller guarantees every reachable anchor is live on stack.
        let frame = unsafe { &*anchor };
        let count = registry.safepoint_root_count_for_pc(frame.ret_pc)?;
        total = total.checked_add(count).ok_or(RendezvousError::Capacity)?;
        anchor = frame.prev;
    }
    Ok(total)
}

/// Enumerate every live GC root across `last_anchor -> prev` into `visit` as
/// [`RootGroup::JitWindow`] and record every active [`NmjitLeafId`] in
/// `live_code_ids` for stop-time stack-scan code liveness (`JIT-MODERN-r1` D2).
///
/// # Safety
///
/// Same preconditions as [`count_native_roots`], plus every SP-relative byte
/// offset recorded in the matching `UserStackMap` must point to an initialized
/// 8-byte tagged [`Value`] slot on the suspended stack.
pub(crate) unsafe fn push_native_roots(
    mut anchor: *const NativeFrameAnchor,
    registry: &NmjitCodeRegistry,
    live_code_ids: &mut Vec<NmjitLeafId>,
    visit: &mut dyn FnMut(RootGroup, Value),
) -> Result<(), RendezvousError> {
    while !anchor.is_null() {
        // SAFETY: caller guarantees every reachable anchor is live on stack.
        let frame = unsafe { &*anchor };
        let (code_id, offsets) = registry.safepoint_offsets_for_pc(frame.ret_pc)?;
        if !live_code_ids.contains(&code_id) {
            live_code_ids
                .try_reserve(1)
                .map_err(|_| RendezvousError::Capacity)?;
            live_code_ids.push(code_id);
        }
        for offset in offsets {
            let slot_ptr = (frame.sp + offset as usize) as *const usize;
            // SAFETY: Cranelift `UserStackMap` offset points to an 8-byte
            // `ExplicitSlot` initialized by cold-edge `stack_store` before the
            // safepoint call.
            let bits = unsafe { std::ptr::read(slot_ptr) };
            // SAFETY: every slot registered in `UserStackMap` stores a valid
            // tagged `Value` word.
            let val = unsafe { Value::from_bits(bits) };
            visit(RootGroup::JitWindow, val);
        }
        anchor = frame.prev;
    }
    Ok(())
}

/// Write-back capable variant of [`push_native_roots`] (`JIT-MODERN-r1` D1):
/// visits mutable `*mut Value` slot pointers for every `UserStackMap` entry on
/// the suspended stack so a moving/compacting collector or write-back test can
/// update slots in place.
///
/// # Safety
///
/// Exclusive access to the suspended stack slots (e.g., inside the safepoint
/// stop on the owning thread or under `AllStopped`).
pub(crate) unsafe fn visit_native_root_slots_mut(
    mut anchor: *const NativeFrameAnchor,
    registry: &NmjitCodeRegistry,
    visit: &mut dyn FnMut(NmjitLeafId, *mut Value),
) -> Result<(), RendezvousError> {
    while !anchor.is_null() {
        // SAFETY: caller guarantees every reachable anchor is live on stack.
        let frame = unsafe { &*anchor };
        let (code_id, offsets) = registry.safepoint_offsets_for_pc(frame.ret_pc)?;
        for offset in offsets {
            let slot_ptr = (frame.sp + offset as usize) as *mut Value;
            visit(code_id, slot_ptr);
        }
        anchor = frame.prev;
    }
    Ok(())
}

/// Snapshot of one materialized frame ready for pushing into `Context::bc_buf`
/// and `Context::bc_frames`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MaterializedDeoptFrame {
    pub(crate) fun: Value,
    pub(crate) bytecode_pc: usize,
    pub(crate) operands: Vec<Value>,
    pub(crate) bind_depth: u32,
    pub(crate) handler_depth: u32,
}

/// Resolve all operand values of a [`DeoptDesc`] in **caller-first order**
/// (`peer #17985 #8`), failing closed if an [`DeoptValueLoc::UnboxedF64SpillSlot`]
/// is encountered without a float boxer.
///
/// # Safety
///
/// Same preconditions as [`resolve_deopt_frames_with_float_box`].
pub(crate) unsafe fn resolve_deopt_frames(
    desc: &DeoptDesc,
    sp: usize,
    deopt_out: &NmjitDeoptOut,
    callee_func: Value,
) -> Result<Vec<MaterializedDeoptFrame>, RendezvousError> {
    // SAFETY: forwarded from caller.
    unsafe {
        resolve_deopt_frames_with_float_box(desc, sp, deopt_out, callee_func, |_| {
            Err(RendezvousError::Publication)
        })
    }
}

/// Resolve all operand values of a [`DeoptDesc`] in **caller-first order**
/// (`peer #17985 #8`), boxing any [`DeoptValueLoc::UnboxedF64SpillSlot`] via
/// `box_float` (typically `|f| Ok(Value::make_float(f))` under Main's turn).
///
/// # Safety
///
/// Any [`DeoptValueLoc::NativeSpOffset`] must point to an initialized 8-byte
/// tagged `Value` slot relative to `sp`, and all `SpillSlot` / `ConstantBits`
/// / `FixedBits` words must hold valid tagged `Value` bit patterns.
pub(crate) unsafe fn resolve_deopt_frames_with_float_box<F>(
    desc: &DeoptDesc,
    sp: usize,
    deopt_out: &NmjitDeoptOut,
    callee_func: Value,
    mut box_float: F,
) -> Result<Vec<MaterializedDeoptFrame>, RendezvousError>
where
    F: FnMut(f64) -> Result<Value, RendezvousError>,
{
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(desc.frames.len())
        .map_err(|_| RendezvousError::Capacity)?;
    // Deduplicate boxed floats per `UnboxedF64SpillSlot(idx)` so multiple stack
    // slots carrying the same canonical SSA `RawF64` value materialize ONE
    // `FloatObj` and preserve GNU `(eq y z)` identity across deopt.
    let mut boxed_f64_slots: [Option<Value>; MAX_DEOPT_SPILL_WORDS] = [None; MAX_DEOPT_SPILL_WORDS];
    for f in &desc.frames {
        let mut operands = Vec::new();
        operands
            .try_reserve_exact(f.operands.len())
            .map_err(|_| RendezvousError::Capacity)?;
        for loc in &f.operands {
            let val = match *loc {
                DeoptValueLoc::NativeSpOffset(off) => {
                    let ptr = (sp + off as usize) as *const usize;
                    // SAFETY: caller guarantees valid initialized stack slot.
                    let bits = unsafe { std::ptr::read(ptr) };
                    // SAFETY: caller guarantees valid tagged Value word.
                    unsafe { Value::from_bits(bits) }
                }
                DeoptValueLoc::SpillSlot(idx) => {
                    let i = idx as usize;
                    if i >= deopt_out.spill_len as usize || i >= deopt_out.spill_words.len() {
                        return Err(RendezvousError::Publication);
                    }
                    // SAFETY: caller guarantees valid tagged Value word.
                    unsafe { Value::from_bits(deopt_out.spill_words[i]) }
                }
                DeoptValueLoc::UnboxedF64SpillSlot(idx) => {
                    let i = idx as usize;
                    if i >= deopt_out.spill_len as usize || i >= deopt_out.spill_words.len() {
                        return Err(RendezvousError::Publication);
                    }
                    if let Some(existing) = boxed_f64_slots[i] {
                        existing
                    } else {
                        let f = f64::from_bits(deopt_out.spill_words[i] as u64);
                        let boxed = box_float(f)?;
                        boxed_f64_slots[i] = Some(boxed);
                        boxed
                    }
                }
                DeoptValueLoc::TaggedOrF64SpillSlot {
                    tagged_slot,
                    f64_slot,
                } => {
                    let ti = tagged_slot as usize;
                    let fi = f64_slot as usize;
                    if ti >= deopt_out.spill_len as usize
                        || ti >= deopt_out.spill_words.len()
                        || fi >= deopt_out.spill_len as usize
                        || fi >= deopt_out.spill_words.len()
                    {
                        return Err(RendezvousError::Publication);
                    }
                    // SAFETY: caller guarantees valid tagged Value word in `tagged_slot`.
                    let orig = unsafe { Value::from_bits(deopt_out.spill_words[ti]) };
                    if !orig.is_nil() {
                        orig
                    } else if let Some(existing) = boxed_f64_slots[fi] {
                        existing
                    } else {
                        let f = f64::from_bits(deopt_out.spill_words[fi] as u64);
                        let boxed = box_float(f)?;
                        boxed_f64_slots[fi] = Some(boxed);
                        boxed
                    }
                }
                DeoptValueLoc::ConstantBits(b) => {
                    // SAFETY: caller guarantees valid tagged Value word.
                    unsafe { Value::from_bits(b) }
                }
            };
            operands.push(val);
        }
        let fun = match f.func_source {
            DeoptFuncSource::CalleeFunc => callee_func,
            // SAFETY: caller guarantees explicit test `FixedBits` is a valid Value word.
            DeoptFuncSource::FixedBits(bits) => unsafe { Value::from_bits(bits) },
        };
        frames.push(MaterializedDeoptFrame {
            fun,
            bytecode_pc: f.bytecode_pc,
            operands,
            bind_depth: f.bind_depth,
            handler_depth: f.handler_depth,
        });
    }
    Ok(frames)
}

/// Per-frame resume metadata preserved alongside `bc_buf`/`bc_frames`
/// materialization (`T2`: `BcFrame` only roots `(base, fun)`, so resume PC and
/// binding/handler depths are returned explicitly for resumable interpreter
/// re-entry in Slice 3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeoptResumeTarget {
    pub(crate) bytecode_pc: usize,
    pub(crate) bind_depth: u32,
    pub(crate) handler_depth: u32,
}

/// Result of pushing materialized deopt frames onto `Context::bc_buf` and
/// `Context::bc_frames`, preserving both restore watermarks and per-frame
/// resume metadata (`bytecode_pc`, `bind_depth`, `handler_depth`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PushedDeoptFrames {
    pub(crate) saved_buf: usize,
    pub(crate) saved_frames: usize,
    pub(crate) saved_depth: usize,
    pub(crate) resume_targets: Vec<DeoptResumeTarget>,
}

/// Push materialized multi-frame deopt records into `Context`'s contiguous
/// `bc_buf` + `bc_frames` in **caller-first order**, re-derive `ctx.depth` from
/// the pushed frame count (`peer #17985 #8`), and preserve every frame's
/// `(bytecode_pc, bind_depth, handler_depth)` resume target (`T2`).
pub(crate) fn push_deopt_frames_to_context(
    ctx: &mut Context,
    frames: &[MaterializedDeoptFrame],
) -> PushedDeoptFrames {
    let saved_buf = ctx.bc_buf.len();
    let saved_frames = ctx.bc_frames.len();
    let saved_depth = ctx.depth;
    let mut resume_targets = Vec::with_capacity(frames.len());
    for frame in frames {
        let base = ctx.bc_buf.len();
        ctx.bc_buf.extend_from_slice(&frame.operands);
        ctx.bc_frames.push(crate::emacs_core::eval::BcFrame {
            base,
            fun: frame.fun,
        });
        resume_targets.push(DeoptResumeTarget {
            bytecode_pc: frame.bytecode_pc,
            bind_depth: frame.bind_depth,
            handler_depth: frame.handler_depth,
        });
    }
    ctx.depth = saved_depth.saturating_add(frames.len());
    PushedDeoptFrames {
        saved_buf,
        saved_frames,
        saved_depth,
        resume_targets,
    }
}

/// Interleaved native -> interpreter depth scope (`JIT-MODERN-r1` Q1(b)).
///
/// Adds `native_depth` to `ctx.depth` (enforcing GNU `eval.c:3196-3202`
/// `max-lisp-eval-depth`) on entry and restores `ctx.depth` on drop.
pub(crate) struct InterleavedDepthGuard<'a> {
    ctx: &'a mut Context,
    saved_depth: usize,
}

impl<'a> InterleavedDepthGuard<'a> {
    pub(crate) fn enter(ctx: &'a mut Context, native_depth: u32) -> Result<Self, usize> {
        let saved_depth = ctx.depth;
        let room = ctx.lisp_eval_depth_room();
        if (native_depth as usize) > room {
            return Err(saved_depth.saturating_add(room));
        }
        ctx.depth = saved_depth.saturating_add(native_depth as usize);
        Ok(Self { ctx, saved_depth })
    }

    #[inline]
    pub(crate) fn ctx_mut(&mut self) -> &mut Context {
        self.ctx
    }
}

impl Drop for InterleavedDepthGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.ctx.depth = self.saved_depth;
    }
}
