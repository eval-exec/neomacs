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

/// Maximum argument count supported by `nmjit` `Op::Call(n)` / `Op::Apply(n)` lowering (`Slice 3.2c`).
pub(crate) const MAX_NMJIT_CALL_ARGS: usize = 16;

/// Call dispatch kind encoded in `OwnerRuntimeV2::call_is_direct_builtin`.
pub(crate) const CALL_KIND_NORMAL: u8 = 0;
pub(crate) const CALL_KIND_DIRECT_BUILTIN: u8 = 1;
pub(crate) const CALL_KIND_APPLY: u8 = 2;
pub(crate) const CALL_KIND_UNBIND: u8 = 3;
pub(crate) const CALL_KIND_VARBIND: u8 = 4;
pub(crate) const CALL_KIND_VARSET: u8 = 5;

/// Zero-safepoint Tier-A `Op::CallBuiltinSym` selectors for `nmjit_cbsym_a0` / `nmjit_cbsym_a1`.
pub(crate) const NMJIT_CBSYM_A_POINT: u64 = 0;
pub(crate) const NMJIT_CBSYM_A_POINT_MIN: u64 = 1;
pub(crate) const NMJIT_CBSYM_A_POINT_MAX: u64 = 2;
pub(crate) const NMJIT_CBSYM_A_BOLP: u64 = 3;
pub(crate) const NMJIT_CBSYM_A_EOLP: u64 = 4;
pub(crate) const NMJIT_CBSYM_A_BOBP: u64 = 5;
pub(crate) const NMJIT_CBSYM_A_EOBP: u64 = 6;
pub(crate) const NMJIT_CBSYM_A_FOLLOWING_CHAR: u64 = 7;
pub(crate) const NMJIT_CBSYM_A_PRECEDING_CHAR: u64 = 8;
pub(crate) const NMJIT_CBSYM_A_CHAR_AFTER_0: u64 = 9;
pub(crate) const NMJIT_CBSYM_A_CHAR_BEFORE_0: u64 = 10;
pub(crate) const NMJIT_CBSYM_A_CURRENT_BUFFER: u64 = 11;
pub(crate) const NMJIT_CBSYM_A_MATCH_BEGINNING: u64 = 12;
pub(crate) const NMJIT_CBSYM_A_MATCH_END: u64 = 13;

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
    /// Speculative `DirectCall` leaf reached a cold `Op::Call*` while invoked
    /// with `OwnerRuntimeV2::in_direct_call_leaf != 0`: caller's
    /// `on_resume_callee_deopt` pushes the callee's backtrace frame and resumes
    /// at the exact call PC without retiring the leaf for normal calls.
    DirectCallSpeculation = 5,
    /// Nonlocal control transfer (`Op::Throw`, `Op::Unbind` with non-pure
    /// `unwind-protect`/watcher cleanup, or `Signal`/`Throw` inside an active
    /// `PushCatch`/`PushConditionCase` handler): resumes cleanly via the VM
    /// without counting toward deopt retirement.
    NonLocalControl = 6,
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

    /// Initialize ONLY the 16-byte header (`deopt_id`, `reason`, `spill_len`,
    /// `_pad`) of a stack `MaybeUninit<NmjitDeoptOut>`, avoiding a 512-byte
    /// zero-memset of `spill_words` on every hot native call.
    ///
    /// Native code always writes `spill_words[0..spill_len]` before updating
    /// `spill_len`, and `resolve_deopt_frames*` bounds-checks every read
    /// against `spill_len`.
    #[inline(always)]
    pub(crate) fn init_header(slot: &mut std::mem::MaybeUninit<Self>) -> *mut Self {
        let ptr = slot.as_mut_ptr();
        // SAFETY: `ptr` points to a valid uninitialized `NmjitDeoptOut`; writing
        // the 4 header fields leaves `spill_words` uninitialized until native
        // code populates `spill_words[..spill_len]`.
        unsafe {
            std::ptr::addr_of_mut!((*ptr).deopt_id).write(0);
            std::ptr::addr_of_mut!((*ptr).reason).write(DeoptReason::Fallback as u32);
            std::ptr::addr_of_mut!((*ptr).spill_len).write(0);
            std::ptr::addr_of_mut!((*ptr)._pad).write(0);
        }
        ptr
    }

    /// Read `(deopt_id, reason)` from a header-initialized `MaybeUninit<Self>`.
    ///
    /// # Safety
    /// `Self::init_header` must have been called on `slot`.
    #[inline(always)]
    pub(crate) unsafe fn read_header(slot: &std::mem::MaybeUninit<Self>) -> (u32, u32) {
        let ptr = slot.as_ptr();
        unsafe {
            (
                std::ptr::addr_of!((*ptr).deopt_id).read(),
                std::ptr::addr_of!((*ptr).reason).read(),
            )
        }
    }

    /// Materialize a safe `NmjitDeoptOut` snapshot on the cold `Deopt` exit path
    /// by zeroing only `spill_words[spill_len..]` before creating `&Self`.
    ///
    /// # Safety
    /// `Self::init_header` must have been called on `slot`, and native code
    /// must have initialized `spill_words[0..spill_len]`.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn assume_init_after_deopt(slot: &mut std::mem::MaybeUninit<Self>) -> &Self {
        let ptr = slot.as_mut_ptr();
        unsafe {
            let len =
                (std::ptr::addr_of!((*ptr).spill_len).read() as usize).min(MAX_DEOPT_SPILL_WORDS);
            let words_ptr = std::ptr::addr_of_mut!((*ptr).spill_words).cast::<usize>();
            for i in len..MAX_DEOPT_SPILL_WORDS {
                words_ptr.add(i).write(0);
            }
            slot.assume_init_ref()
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

/// Persistent Main-thread fast-dispatch state paired with [`MainNmjitRuntimeBox`]
/// so Main calls to compiled `nmjit` functions without `DirectCall` tables avoid
/// per-call `OwnerRuntimeV2`, `WorldBases`, `NmjitPollContext`, and closure setup.
#[cfg(feature = "jit")]
pub(crate) struct MainNmjitFastState {
    /// Active `Context::bc_buf` slot holding the active frame's GC-rooted
    /// `ByteCode` `Value` (used to refresh `callee_constants_ptr` after GC).
    pub(crate) func_root_slot: usize,
    /// Active frame's `inlined_pure_subrs` bitmask.
    pub(crate) pure_mask: u16,
    /// Monotonic counter bumped on every `on_call` / `on_poll` transition so a
    /// deopting frame knows in O(1) whether any transition occurred.
    pub(crate) transition_seq: u64,
    /// Monotonic counter bumped on every `on_poll` hit.
    pub(crate) poll_hits: u64,
    /// Active `Flow` raised during `on_call` / `on_poll`, consumed by the frame
    /// that observes `Signal` / `Interrupt`.
    pub(crate) pending_flow: Option<neovm_value::error::Flow>,
    /// Pointer to the owning `NmjitMainEraCache` (`*const ()` to avoid module
    /// cycles) kept alive by the outermost `run_nmjit_fast_on_main` `Arc` pin.
    pub(crate) era_cache_ptr: *const (),
}

/// Era-scoped persistent Main-thread [`OwnerRuntimeV2`] + [`WorldBases`] +
/// [`MainNmjitFastState`] allocated ONCE inside `NmjitMainEraCache`.
///
/// # Safety
/// Accessed exclusively on Main while holding `&mut Context` (`BatonWorldTurn`).
#[cfg(feature = "jit")]
pub(crate) struct MainNmjitRuntimeBox {
    rt: std::cell::UnsafeCell<Box<OwnerRuntimeV2>>,
    bases: std::cell::UnsafeCell<Box<WorldBases>>,
    state: std::cell::UnsafeCell<Box<MainNmjitFastState>>,
}

#[cfg(feature = "jit")]
// SAFETY: Owned by `NmjitMainEraCache` and accessed exclusively from Main under
// `&mut Context` (`BatonWorldTurn`). Never shared concurrently across threads.
unsafe impl Send for MainNmjitRuntimeBox {}
#[cfg(feature = "jit")]
unsafe impl Sync for MainNmjitRuntimeBox {}

#[cfg(feature = "jit")]
impl MainNmjitRuntimeBox {
    pub(crate) fn new(registry: &NmjitCodeRegistry) -> Self {
        let bases = Box::new(WorldBases::new(std::ptr::null(), itu_invalidation_seq()));
        let mut state = Box::new(MainNmjitFastState {
            func_root_slot: 0,
            pure_mask: 0,
            transition_seq: 0,
            poll_hits: 0,
            pending_flow: None,
            era_cache_ptr: std::ptr::null(),
        });
        let mut rt = Box::new(OwnerRuntimeV2::new_with_deopt_ptr(
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr(),
            &bases,
            registry,
            std::ptr::null_mut(),
            u32::MAX,
        ));
        rt.poll_ctx = std::ptr::from_mut(&mut *state).cast::<()>();
        rt.poll_ctx_is_main_fast = 1;
        rt.native_depth = 1;
        Self {
            rt: std::cell::UnsafeCell::new(rt),
            bases: std::cell::UnsafeCell::new(bases),
            state: std::cell::UnsafeCell::new(state),
        }
    }

    /// Borrow mutable raw pointers to the persistent `(rt, bases, state)`.
    ///
    /// # Safety
    /// Caller must hold exclusive Main-thread `&mut Context` (`BatonWorldTurn`).
    #[inline(always)]
    pub(crate) unsafe fn parts_ptr(
        &self,
    ) -> (
        *mut OwnerRuntimeV2,
        *mut WorldBases,
        *mut MainNmjitFastState,
    ) {
        // SAFETY: `Box` heap addresses are stable; exclusive Main access upheld by caller.
        unsafe {
            (
                std::ptr::from_mut(&mut **self.rt.get()),
                std::ptr::from_mut(&mut **self.bases.get()),
                std::ptr::from_mut(&mut **self.state.get()),
            )
        }
    }
}

/// Bitmask of pure primitive subrs inlined by an `nmjit` compiled leaf
/// (`NmjitLoopDispatch::inlined_pure_subrs`). Every set bit must remain bound
/// to its canonical primitive subr (with no compiler overrides or
/// `debug-on-next-call` armed) before entering or resuming the leaf.
pub(crate) const PURE_SUBR_BIT_SQRT: u16 = 1 << 0;
pub(crate) const PURE_SUBR_BIT_RECORDP: u16 = 1 << 1;
pub(crate) const PURE_SUBR_BIT_TYPE_OF: u16 = 1 << 2;
pub(crate) const PURE_SUBR_BIT_SYMBOL_WITH_POS_P: u16 = 1 << 3;
pub(crate) const PURE_SUBR_BIT_FBOUNDP: u16 = 1 << 4;
pub(crate) const PURE_SUBR_BIT_PLIST_GET: u16 = 1 << 5;
pub(crate) const PURE_SUBR_BIT_VECTORP: u16 = 1 << 6;
pub(crate) const PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P: u16 = 1 << 7;
pub(crate) const PURE_SUBR_BIT_GETHASH: u16 = 1 << 8;
pub(crate) const PURE_SUBR_BIT_CL_TYPE_OF: u16 = 1 << 9;

/// Sentinel `ic_epoch` for an unpopulated [`NmjitCallSiteSlot`].
///
/// Valid `OwnerRuntimeV2::main_ic_epoch` values are either `0` (IC disabled) or
/// `>= (1 << 32)` (`(((gc_collections & 0x7FFF_FFFF) + 1) << 32) | dispatch_epoch`),
/// so `1` never matches either disabled (`0`) or any active epoch.
pub(crate) const IC_EPOCH_EMPTY: u64 = 1;

pub(crate) const IC_KIND_EMPTY: u8 = 0;
pub(crate) const IC_KIND_NONLEAF_BC: u8 = 1;
pub(crate) const IC_KIND_SUBR: u8 = 2;
/// Pure or non-disqualified speculative `DirectCall` leaf (`in_direct_call_leaf == 0`).
pub(crate) const IC_KIND_LEAF: u8 = 3;
/// Screened builtin (`SubrFn::A0..A8`, `ManySlice`, `ManyNoContext`, `Many`) called via `Op::Call(n)`.
pub(crate) const IC_KIND_SUBR_FIXED: u8 = 4;
/// Screened builtin (`SubrFn::A0..A8`, `ManySlice`, `ManyNoContext`, `Many`) called via `Op::CallBuiltinSym` / `Op::CallBuiltin`.
pub(crate) const IC_KIND_DIRECT_BUILTIN_FIXED: u8 = 5;

/// Flag on [`NmjitCallSiteSlot::flags`]: callee is dynamic or a constant
/// `ByteCodeFunction` / `Subr` (not a static canonical symbol), so IC hits must
/// additionally verify `slot.callee_bits == callee.bits()`.
pub(crate) const IC_FLAG_DYNAMIC_CALLEE: u8 = 1 << 0;
/// Flag on [`NmjitCallSiteSlot::flags`]: direct builtin opcode
/// (`Op::CallBuiltinSym` / `Op::CallBuiltin`, `CALL_KIND_DIRECT_BUILTIN`).
pub(crate) const IC_FLAG_DIRECT_BUILTIN: u8 = 1 << 1;
/// Flag on [`NmjitCallSiteSlot::flags`]: static symbol callee is a known
/// built-in Subr (`lookup_global_subr_entry(sym).is_some()` at snapshot time),
/// so native code skips emitting the inline `IC_KIND_LEAF` diamond and passes
/// the IC slot straight to `nmjit_main_fast_on_call` (`IC_KIND_SUBR_FIXED`).
pub(crate) const IC_FLAG_KNOWN_SUBR: u8 = 1 << 2;

/// Per-call-site epoch-guarded Main-thread inline cache owned in a pinned
/// `Box<[NmjitCallSiteSlot]>` on `CompiledLoopCode`.
///
/// Accessed exclusively by Main while holding `BatonWorldTurn` (`rt.main_ic_epoch != 0`).
/// Parallel owners keep `rt.main_ic_epoch == 0` and never read or write these slots.
///
/// GC safety: `ic_epoch` encodes `(gc_collections, dispatch_epoch)`, and `fn_epoch`
/// snapshots `*wb.function_epoch_ptr`. Any GC collection, `fset`, or registry epoch
/// bump immediately invalidates the slot before any cached `callee_bits`, `consts_ptr`,
/// or `entry` can be read.
#[repr(C)]
pub(crate) struct NmjitCallSiteSlot {
    /// Offset 0: `OwnerRuntimeV2::main_ic_epoch` when populated (`IC_EPOCH_EMPTY = 1` when empty).
    pub(crate) ic_epoch: u64,
    /// Offset 8: `*wb.function_epoch_ptr` when populated.
    pub(crate) fn_epoch: u64,
    /// Offset 16: compiled native entry address (`IC_KIND_LEAF` / `IC_KIND_NONLEAF_BC`), or `0`.
    pub(crate) entry: usize,
    /// Offset 24: cached `Value::bits()` of resolved `ByteCodeFunction` or `Subr`.
    pub(crate) callee_bits: u64,
    /// Offset 32: `bc.constants().as_ptr().cast::<u64>()` for compiled bytecode targets.
    pub(crate) consts_ptr: *const u64,
    /// Offset 40: `NmjitLeafId::get()` for compiled bytecode targets.
    pub(crate) leaf_id: u64,
    /// Offset 48: canonical `SymId` of the static callee symbol (immutable after compile).
    pub(crate) sym_id: neovm_value::intern::SymId,
    /// Offset 52: `bc.max_stack().get()` for `IC_KIND_NONLEAF_BC`.
    pub(crate) max_stack: u16,
    /// Offset 54: `cd.inlined_pure_subrs()` bitmask for compiled targets.
    pub(crate) pure_mask: u16,
    /// Offset 56: `IC_KIND_*`.
    pub(crate) kind: u8,
    /// Offset 57: `u8::from(cd.supports_mid_body_deopt())`.
    pub(crate) supports_mid_body_deopt: u8,
    /// Offset 58: `u8::from(cd.is_speculative_direct_call_leaf())`.
    pub(crate) is_speculative_leaf: u8,
    /// Offset 59: static `nargs` of the call site (immutable after compile).
    pub(crate) call_nargs: u8,
    /// Offset 60: immutable `IC_FLAG_*` bitmask describing the call site shape.
    pub(crate) flags: u8,
    /// Offset 61: padding to 64 bytes (1 cache line).
    pub(crate) _pad: [u8; 3],
}

// SAFETY: `NmjitCallSiteSlot` is exclusively read/written on Main under
// `BatonWorldTurn` when `rt.main_ic_epoch != 0`; parallel owners never access it.
unsafe impl Send for NmjitCallSiteSlot {}

const _: () = assert!(std::mem::size_of::<NmjitCallSiteSlot>() == 64);

impl NmjitCallSiteSlot {
    pub(crate) const OFF_IC_EPOCH: i32 = offset_of!(Self, ic_epoch) as i32;
    pub(crate) const OFF_FN_EPOCH: i32 = offset_of!(Self, fn_epoch) as i32;
    pub(crate) const OFF_ENTRY: i32 = offset_of!(Self, entry) as i32;
    pub(crate) const OFF_CALLEE_BITS: i32 = offset_of!(Self, callee_bits) as i32;
    pub(crate) const OFF_CONSTS_PTR: i32 = offset_of!(Self, consts_ptr) as i32;
    pub(crate) const OFF_KIND: i32 = offset_of!(Self, kind) as i32;

    #[inline]
    pub(crate) const fn new(sym_id: neovm_value::intern::SymId, call_nargs: u8, flags: u8) -> Self {
        Self {
            ic_epoch: IC_EPOCH_EMPTY,
            fn_epoch: 0,
            entry: 0,
            callee_bits: 0,
            consts_ptr: std::ptr::null(),
            leaf_id: 0,
            sym_id,
            max_stack: 0,
            pure_mask: 0,
            kind: IC_KIND_EMPTY,
            supports_mid_body_deopt: 0,
            is_speculative_leaf: 0,
            call_nargs,
            flags,
            _pad: [0; 3],
        }
    }

    /// Invoke this slot's cached compiled native entry directly on Main.
    ///
    /// # Safety
    /// Caller must hold `BatonWorldTurn` on Main and have verified
    /// `self.ic_epoch == rt.main_ic_epoch && self.fn_epoch == canonical_function_epoch`
    /// and `self.entry != 0`.
    #[inline(always)]
    #[cfg(feature = "jit")]
    pub(crate) unsafe fn invoke_entry_raw(
        &self,
        rt: &mut OwnerRuntimeV2,
        args_ptr: *const usize,
        nargs: usize,
        out_bits: &mut usize,
    ) -> i32 {
        #[repr(C)]
        union EntryCast {
            addr: usize,
            call: super::loop_compiler::NmjitLoopEntry,
        }
        unsafe {
            (EntryCast { addr: self.entry }.call)(
                rt as *mut OwnerRuntimeV2,
                args_ptr,
                nargs,
                out_bits as *mut usize,
            )
        }
    }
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
    /// Offset 128: `1` when `Context::itu.has_compiled()` is true on Main,
    /// forcing `nmjit_setcar`/`nmjit_setcdr` to deopt cleanly at `Op::Setcar`/
    /// `Op::Setcdr` PC so `Context::itu_on_cons_mutated` fires.
    pub(crate) itu_has_compiled: u8,
    /// Offset 129: `1` when `Context::symbols_with_pos_enabled` is true on Main.
    pub(crate) symbols_with_pos_enabled: u8,
    /// Offset 130: set to `1` by native code right before `CallGeneral` when
    /// dispatching `Op::CallBuiltin` / `Op::CallBuiltinSym` so `on_call` runs
    /// direct primitive dispatch bypassing advice / function cells.
    pub(crate) call_is_direct_builtin: u8,
    /// Offset 131: `1` while every bit in this leaf's `inlined_pure_subrs`
    /// bitmask still maps to its canonical primitive subr (no advice/fset, no
    /// `debug-on-next-call`, within `max-lisp-eval-depth`). Refreshed on entry
    /// and after every `on_call`/`on_poll` transition so mid-activation `fset`
    /// deopts cleanly before the next inlined pure subr.
    pub(crate) pure_subr_guard_ok: u8,
    /// Offset 132 (in existing alignment pad before `world_ctx`): `1` when
    /// `poll_ctx` points to Main's persistent [`MainNmjitFastState`] instead of
    /// a per-call closure-backed [`NmjitPollContext`].
    pub(crate) poll_ctx_is_main_fast: u8,
    /// Offset 133 (in existing alignment pad before `world_ctx`): `1` while
    /// inside a `DirectCall` (or speculative leaf) invocation with no pushed
    /// callee backtrace frame; speculative leaves bail via
    /// [`DeoptReason::DirectCallSpeculation`] before any `CallGeneral`.
    pub(crate) in_direct_call_leaf: u8,
    /// Offset 136: raw pointer to Main's [`Context`] while Main exclusively
    /// holds `BatonWorldTurn` (null on turn-free parallel owner threads and
    /// cleared across every native -> Rust transition).
    pub(crate) world_ctx: *mut Context,
    /// Offset 144: single-word result slot populated by zero-safepoint runtime
    /// helpers (`nmjit_length`, `nmjit_nth`, `nmjit_varref`, `nmjit_switch_lookup`,
    /// etc.) right before returning `0` (or `1` for switch hit). Loaded
    /// immediately into an SSA register before any safepoint.
    pub(crate) helper_out: u64,
    /// Offset 152: pointer to the active bytecode frame's `BindStack` on Main
    /// (`*mut BindStack`, null on parallel owners / call-free leaves).
    pub(crate) bind_stack_ptr: *mut (),
    /// Offset 160: Main-thread inline-cache epoch (`(((gc_collections & 0x7FFF_FFFF) + 1) << 32)
    /// | dispatch_epoch`, or `0` when IC is disabled on parallel owners / debug /
    /// overrides / quit / near stack or depth limit).
    pub(crate) main_ic_epoch: u64,
    /// Offset 168: per-call-site [`NmjitCallSiteSlot`] passed from native code to
    /// Main's `on_call` on IC miss or non-leaf/subr hit (null otherwise; always
    /// cleared on entry to `on_call`).
    pub(crate) call_site_slot_ptr: *mut NmjitCallSiteSlot,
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
    pub(crate) const OFF_ITU_HAS_COMPILED: i32 = offset_of!(Self, itu_has_compiled) as i32;
    pub(crate) const OFF_SYMBOLS_WITH_POS_ENABLED: i32 =
        offset_of!(Self, symbols_with_pos_enabled) as i32;
    pub(crate) const OFF_CALL_IS_DIRECT_BUILTIN: i32 =
        offset_of!(Self, call_is_direct_builtin) as i32;
    pub(crate) const OFF_PURE_SUBR_GUARD_OK: i32 = offset_of!(Self, pure_subr_guard_ok) as i32;
    pub(crate) const OFF_IN_DIRECT_CALL_LEAF: i32 = offset_of!(Self, in_direct_call_leaf) as i32;
    pub(crate) const OFF_WORLD_CTX: i32 = offset_of!(Self, world_ctx) as i32;
    pub(crate) const OFF_HELPER_OUT: i32 = offset_of!(Self, helper_out) as i32;
    pub(crate) const OFF_BIND_STACK_PTR: i32 = offset_of!(Self, bind_stack_ptr) as i32;
    pub(crate) const OFF_MAIN_IC_EPOCH: i32 = offset_of!(Self, main_ic_epoch) as i32;
    pub(crate) const OFF_CALL_SITE_SLOT_PTR: i32 = offset_of!(Self, call_site_slot_ptr) as i32;

    /// Construct a pinned runtime header for one `nmjit` activation.
    ///
    /// Lifetime invariant (enforced by callers of `unsafe fn run_loop_*`):
    /// `poll_word_ptr`, `world_bases`, `registry`, `deopt_out`, and any
    /// installed `poll_ctx` must remain live and properly aligned for the entire
    /// native call.
    #[inline(always)]
    pub(crate) fn new(
        poll_word_ptr: *const u64,
        world_bases: &WorldBases,
        registry: &NmjitCodeRegistry,
        deopt_out: &mut NmjitDeoptOut,
        depth_limit: u32,
    ) -> Self {
        Self::new_with_deopt_ptr(
            poll_word_ptr,
            world_bases,
            registry,
            std::ptr::from_mut(deopt_out),
            depth_limit,
        )
    }

    /// Variant of [`Self::new`] taking a header-initialized raw `*mut NmjitDeoptOut`
    /// from [`NmjitDeoptOut::init_header`] so hot calls avoid zeroing 512 bytes.
    #[inline(always)]
    pub(crate) fn new_with_deopt_ptr(
        poll_word_ptr: *const u64,
        world_bases: &WorldBases,
        registry: &NmjitCodeRegistry,
        deopt_out: *mut NmjitDeoptOut,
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
            deopt_out,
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
            itu_has_compiled: 0,
            symbols_with_pos_enabled: 0,
            call_is_direct_builtin: 0,
            pure_subr_guard_ok: 0,
            poll_ctx_is_main_fast: 0,
            in_direct_call_leaf: 0,
            world_ctx: std::ptr::null_mut(),
            helper_out: Value::NIL.bits() as u64,
            bind_stack_ptr: std::ptr::null_mut(),
            main_ic_epoch: 0,
            call_site_slot_ptr: std::ptr::null_mut(),
        }
    }

    /// Install the active frame's `BindStack` pointer for `nmjit_varbind` /
    /// `nmjit_unbind` / `nmjit_save_*`.
    ///
    /// # Safety
    /// `bind_stack` must remain live and exclusively owned for the activation.
    #[inline(always)]
    pub(crate) unsafe fn set_bind_stack(
        &mut self,
        bind_stack: *mut crate::emacs_core::bytecode::vm::BindStack,
    ) {
        self.bind_stack_ptr = bind_stack.cast::<()>();
    }

    /// Record whether Main's ITU registry has any compiled code watching cons
    /// mutations (`setcar`/`setcdr`).
    #[inline(always)]
    pub(crate) fn set_itu_has_compiled(&mut self, active: bool) {
        self.itu_has_compiled = u8::from(active);
    }

    /// Record Main's current `symbols-with-pos-enabled` flag.
    #[inline(always)]
    pub(crate) fn set_symbols_with_pos_enabled(&mut self, enabled: bool) {
        self.symbols_with_pos_enabled = u8::from(enabled);
    }

    /// Record whether every bit in the active leaf's `inlined_pure_subrs`
    /// mask still maps to its canonical primitive subr.
    #[inline(always)]
    pub(crate) fn set_pure_subr_guard_ok(&mut self, ok: bool) {
        self.pure_subr_guard_ok = u8::from(ok);
    }

    /// Grant this activation access to Main's `Context` while Main holds
    /// `BatonWorldTurn` (for zero-safepoint helpers like `nmjit_varref`,
    /// `nmjit_varset`, `nmjit_get`). Cleared by [`Self::clear_world_heap`].
    ///
    /// # Safety
    /// Caller must hold exclusive `BatonWorldTurn` on Main and clear the
    /// pointer via [`Self::clear_world_heap`] before mutating `Context` directly.
    #[inline(always)]
    pub(crate) unsafe fn set_world_ctx(&mut self, ctx: *mut Context) {
        self.world_ctx = ctx;
    }

    /// Install the per-activation resolved direct-call table (`Slice 3.2c`).
    ///
    /// # Safety
    /// `entries` must stay valid and pinned for the duration of the native call.
    #[inline(always)]
    pub(crate) unsafe fn set_direct_calls(&mut self, entries: &[NmjitDirectCallEntry]) {
        self.direct_calls_ptr = entries.as_ptr();
        self.direct_calls_len = entries.len();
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

    /// Revoke heap and context access at the end of a native activation or
    /// before re-entering Rust transitions.
    #[inline(always)]
    pub(crate) fn clear_world_heap(&mut self) {
        self.world_heap = std::ptr::null_mut();
        self.world_ctx = std::ptr::null_mut();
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
    assert!(OwnerRuntimeV2::OFF_ITU_HAS_COMPILED == 128);
    assert!(OwnerRuntimeV2::OFF_SYMBOLS_WITH_POS_ENABLED == 129);
    assert!(OwnerRuntimeV2::OFF_CALL_IS_DIRECT_BUILTIN == 130);
    assert!(OwnerRuntimeV2::OFF_PURE_SUBR_GUARD_OK == 131);
    assert!(OwnerRuntimeV2::OFF_WORLD_CTX == 136);
    assert!(OwnerRuntimeV2::OFF_HELPER_OUT == 144);
    assert!(OwnerRuntimeV2::OFF_BIND_STACK_PTR == 152);
    assert!(NmjitDirectCallEntry::SIZE == 32);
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
    let item = unsafe { Value::from_bits(item_bits as usize) };
    let idx = index as usize;
    if vec.as_vector_data().is_some_and(|data| idx < data.len()) {
        return if vec.set_vector_slot(idx, item) { 0 } else { 1 };
    }
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    // SAFETY: Main holds exclusive `BatonWorldTurn` and `builtin_aset_args_in_context`
    // takes `&Context` (pure Rust array/record/string/char-table/bool-vector store,
    // zero GC, zero Lisp re-entry).
    let ctx = unsafe { &*ctx_ptr };
    if crate::emacs_core::builtins::collections::builtin_aset_args_in_context(
        ctx,
        &[vec, Value::fixnum(index), item],
    )
    .is_ok()
    {
        0
    } else {
        1
    }
}

/// Fast non-GC-triggering cons allocation helper for `nmjit` SSA kernels
/// (`Opcode::AllocCons` / `Op::Cons` / `Op::List`).
///
/// Allocates directly from `(*rt).world_heap`'s open cons region with zero TLS
/// reads and zero GC safepoints (just like GNU `Fcons` / `TaggedHeap::alloc_cons`).
/// Returns `Value::NIL.bits()` if `world_heap` is null (caller guards
/// `world_heap != null` in the function prologue).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] for this call, and
/// `car_bits`/`cdr_bits` must be valid tagged Lisp `Value` bit patterns.
pub(crate) unsafe extern "C" fn nmjit_alloc_cons(
    rt: *mut OwnerRuntimeV2,
    car_bits: u64,
    cdr_bits: u64,
) -> u64 {
    // SAFETY: `rt` is pinned for the duration of the native activation.
    let heap = unsafe { (*rt).world_heap };
    if heap.is_null() {
        return Value::NIL.bits() as u64;
    }
    // SAFETY: caller passes valid tagged Lisp value words under `BatonWorldTurn`.
    let car = unsafe { Value::from_bits(car_bits as usize) };
    let cdr = unsafe { Value::from_bits(cdr_bits as usize) };
    // SAFETY: `world_heap` is exclusively owned by Main under `BatonWorldTurn`.
    unsafe { (*heap).alloc_cons(car, cdr).bits() as u64 }
}

/// Cons `setcar` helper for `nmjit` SSA kernels (`Opcode::StoreCar` /
/// `Opcode::Opaque(Op::Setcar)`), firing the exact GC write barrier and
/// collection revision bump via [`neovm_value::tagged::mutate::set_cons_car`].
///
/// Returns `0` on success (Lisp result is `newcar_bits`), or `1` if
/// `world_heap` is null, ITU has compiled watched conses (`itu_has_compiled != 0`),
/// or `cell_bits` is not a cons (caller deopts cleanly at `Op::Setcar` PC).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] for this call, and
/// `cell_bits`/`newcar_bits` must be valid tagged Lisp `Value` bit patterns.
pub(crate) unsafe extern "C" fn nmjit_setcar(
    rt: *mut OwnerRuntimeV2,
    cell_bits: u64,
    newcar_bits: u64,
) -> i32 {
    if unsafe { (*rt).world_heap.is_null() || (*rt).itu_has_compiled != 0 } {
        return 1;
    }
    // SAFETY: caller passes valid tagged Lisp value words under `BatonWorldTurn`.
    let cell = unsafe { Value::from_bits(cell_bits as usize) };
    if !cell.is_cons() {
        return 1;
    }
    let newcar = unsafe { Value::from_bits(newcar_bits as usize) };
    if neovm_value::tagged::mutate::set_cons_car(cell, newcar) {
        0
    } else {
        1
    }
}

/// Cons `setcdr` helper for `nmjit` SSA kernels (`Opcode::StoreCdr` /
/// `Opcode::Opaque(Op::Setcdr)`), firing the exact GC write barrier and
/// collection revision bump via [`neovm_value::tagged::mutate::set_cons_cdr`].
///
/// Returns `0` on success (Lisp result is `newcdr_bits`), or `1` if
/// `world_heap` is null, ITU has compiled watched conses (`itu_has_compiled != 0`),
/// or `cell_bits` is not a cons (caller deopts cleanly at `Op::Setcdr` PC).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] for this call, and
/// `cell_bits`/`newcdr_bits` must be valid tagged Lisp `Value` bit patterns.
pub(crate) unsafe extern "C" fn nmjit_setcdr(
    rt: *mut OwnerRuntimeV2,
    cell_bits: u64,
    newcdr_bits: u64,
) -> i32 {
    if unsafe { (*rt).world_heap.is_null() || (*rt).itu_has_compiled != 0 } {
        return 1;
    }
    // SAFETY: caller passes valid tagged Lisp value words under `BatonWorldTurn`.
    let cell = unsafe { Value::from_bits(cell_bits as usize) };
    if !cell.is_cons() {
        return 1;
    }
    let newcdr = unsafe { Value::from_bits(newcdr_bits as usize) };
    if neovm_value::tagged::mutate::set_cons_cdr(cell, newcdr) {
        0
    } else {
        1
    }
}

/// Extract a bare [`SymId`] from a tagged symbol or symbol-with-pos word.
///
/// # Safety
/// `bits` must be the raw bit pattern of a live tagged Lisp [`Value`].
#[inline(always)]
unsafe fn extract_sym_id_for_nmjit(bits: u64) -> Option<neovm_value::intern::SymId> {
    // SAFETY: caller upholds that `bits` is a live tagged Lisp `Value` word.
    let v = unsafe { Value::from_bits(bits as usize) };
    v.as_bare_symbol_id().or_else(|| {
        v.as_symbol_with_pos_sym()
            .and_then(|sym| sym.as_bare_symbol_id())
    })
}

/// Zero-safepoint `Op::Length` helper (`0` = ok with result in `rt.helper_out`,
/// `1` = error -> clean deopt at `Op::Length` PC).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`], and `seq_bits` must
/// be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_length(rt: *mut OwnerRuntimeV2, seq_bits: u64) -> i32 {
    let seq = unsafe { Value::from_bits(seq_bits as usize) };
    match crate::emacs_core::builtins::builtin_length_value(seq) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Nth` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_nth(
    rt: *mut OwnerRuntimeV2,
    n_bits: u64,
    list_bits: u64,
) -> i32 {
    let n = unsafe { Value::from_bits(n_bits as usize) };
    let list = unsafe { Value::from_bits(list_bits as usize) };
    match crate::emacs_core::builtins::builtin_nth_values(n, list) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Nthcdr` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_nthcdr(
    rt: *mut OwnerRuntimeV2,
    n_bits: u64,
    list_bits: u64,
) -> i32 {
    let n = unsafe { Value::from_bits(n_bits as usize) };
    let list = unsafe { Value::from_bits(list_bits as usize) };
    match crate::emacs_core::builtins::builtin_nthcdr_values(n, list) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Memq` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_memq(
    rt: *mut OwnerRuntimeV2,
    elt_bits: u64,
    list_bits: u64,
) -> i32 {
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    let elt = unsafe { Value::from_bits(elt_bits as usize) };
    let list = unsafe { Value::from_bits(list_bits as usize) };
    match neovm_value::list_scan::builtin_memq_values(elt, list, swp) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Assq` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_assq(
    rt: *mut OwnerRuntimeV2,
    key_bits: u64,
    alist_bits: u64,
) -> i32 {
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    let key = unsafe { Value::from_bits(key_bits as usize) };
    let alist = unsafe { Value::from_bits(alist_bits as usize) };
    match neovm_value::list_scan::builtin_assq_values(key, alist, swp) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Equal` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_equal(
    rt: *mut OwnerRuntimeV2,
    a_bits: u64,
    b_bits: u64,
) -> i32 {
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    let a = unsafe { Value::from_bits(a_bits as usize) };
    let b = unsafe { Value::from_bits(b_bits as usize) };
    match neovm_value::value::try_equal_value_swp(&a, &b, 0, swp) {
        Ok(eq) => {
            unsafe { (*rt).helper_out = Value::bool_val(eq).bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::StringEqual` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_string_equal(
    rt: *mut OwnerRuntimeV2,
    a_bits: u64,
    b_bits: u64,
) -> i32 {
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    let a = unsafe { Value::from_bits(a_bits as usize) };
    let b = unsafe { Value::from_bits(b_bits as usize) };
    match crate::emacs_core::builtins::strings::string_equal_values(a, b, swp) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::StringLessp` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_string_lessp(
    rt: *mut OwnerRuntimeV2,
    a_bits: u64,
    b_bits: u64,
) -> i32 {
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    let a = unsafe { Value::from_bits(a_bits as usize) };
    let b = unsafe { Value::from_bits(b_bits as usize) };
    match crate::emacs_core::builtins::strings::string_lessp_values(a, b, swp) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint 2-arg `Op::Nconc` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// Deopts when `world_heap` is null or ITU has compiled watched conses so
/// cons mutations never bypass ITU or parallel turn ownership.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_nconc(
    rt: *mut OwnerRuntimeV2,
    a_bits: u64,
    b_bits: u64,
) -> i32 {
    if unsafe { (*rt).world_heap.is_null() || (*rt).itu_has_compiled != 0 } {
        return 1;
    }
    let a = unsafe { Value::from_bits(a_bits as usize) };
    let b = unsafe { Value::from_bits(b_bits as usize) };
    match crate::emacs_core::builtins::builtin_nconc_slice_values(&[a, b]) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Term::Switch` (`Op::Switch`) lookup helper:
/// - `0`: miss (branch to `default` fallthrough)
/// - `1`: hit (raw fixnum target address written to `rt.helper_out`)
/// - `2`: non-hash-table or non-fixnum target value (deopt cleanly at `Op::Switch` PC)
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_switch_lookup(
    rt: *mut OwnerRuntimeV2,
    table_bits: u64,
    dispatch_bits: u64,
) -> i32 {
    let table = unsafe { Value::from_bits(table_bits as usize) };
    let Some(ht) = table.as_hash_table() else {
        return 2;
    };
    let dispatch = unsafe { Value::from_bits(dispatch_bits as usize) };
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    match ht.switch_target(dispatch, swp) {
        None => 0,
        Some(target_val) => match target_val.as_fixnum() {
            Some(addr) => {
                unsafe { (*rt).helper_out = addr as u64 };
                1
            }
            None => 2,
        },
    }
}

/// Zero-safepoint `Op::VarRef` / `Opcode::LoadSymValue` helper on Main.
///
/// Reads plain, buffer-local, or forwarded variables via `Vm::varref_for_jit`
/// without collecting or re-entering Lisp. Returns `0` with result in
/// `rt.helper_out`, or `1` to deopt cleanly (e.g. `void-variable`).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `sym_bits` must be a valid tagged `Value`.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn nmjit_varref(rt: *mut OwnerRuntimeV2, sym_bits: u64) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let Some(sym_id) = (unsafe { extract_sym_id_for_nmjit(sym_bits) }) else {
        return 1;
    };
    // SAFETY: Main holds exclusive `BatonWorldTurn` and `world_ctx` is cleared across transitions.
    let ctx = unsafe { &mut *ctx_ptr };
    let mut vm = crate::emacs_core::bytecode::Vm::from_context(ctx);
    match vm.varref_for_jit(sym_id) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::VarSet` / `Opcode::StoreSymValue` fast-path helper on Main.
///
/// Handles plain untrapped variables and cached buffer-local/forwarded stores
/// (`try_set_plain_variable || try_set_var_cached`) with zero GC and zero Lisp
/// re-entry. Watched, constant, aliased, or projected variables return `1` so
/// native code deopts cleanly at `Op::VarSet` PC and runs `assign_var_id`.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_varset(
    rt: *mut OwnerRuntimeV2,
    sym_bits: u64,
    val_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let Some(sym_id) = (unsafe { extract_sym_id_for_nmjit(sym_bits) }) else {
        return 1;
    };
    let val = unsafe { Value::from_bits(val_bits as usize) };
    // SAFETY: Main holds exclusive `BatonWorldTurn` and `world_ctx` is cleared across transitions.
    let ctx = unsafe { &mut *ctx_ptr };
    if ctx.try_set_plain_variable(sym_id, val) || ctx.try_set_var_cached(sym_id, val) {
        0
    } else {
        1
    }
}

/// Zero-safepoint `Op::Get` helper on Main (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_get(
    rt: *mut OwnerRuntimeV2,
    sym_bits: u64,
    prop_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let sym = unsafe { Value::from_bits(sym_bits as usize) };
    let prop = unsafe { Value::from_bits(prop_bits as usize) };
    let ctx = unsafe { &mut *ctx_ptr };
    match crate::emacs_core::builtins::builtin_get_2(ctx, sym, prop) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::SymbolFunction` helper on Main (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `sym_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_symbol_function(
    rt: *mut OwnerRuntimeV2,
    sym_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let sym = unsafe { Value::from_bits(sym_bits as usize) };
    let ctx = unsafe { &mut *ctx_ptr };
    match crate::emacs_core::builtins::builtin_symbol_function_1(ctx, sym) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::SymbolValue` helper on Main (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `sym_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_symbol_value(rt: *mut OwnerRuntimeV2, sym_bits: u64) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let sym = unsafe { Value::from_bits(sym_bits as usize) };
    let ctx = unsafe { &mut *ctx_ptr };
    match crate::emacs_core::builtins::builtin_symbol_value_1(ctx, sym) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `type-of` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `obj_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_type_of(rt: *mut OwnerRuntimeV2, obj_bits: u64) -> i32 {
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    let mode = neovm_value::tagged::SymbolMode::from(swp);
    let obj = unsafe { Value::from_bits(obj_bits as usize) };
    let args = [obj];
    match crate::emacs_core::builtins::types::builtin_type_of(&args, mode) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `fboundp` helper on Main (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `sym_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_fboundp(rt: *mut OwnerRuntimeV2, sym_bits: u64) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let sym = unsafe { Value::from_bits(sym_bits as usize) };
    let ctx = unsafe { &mut *ctx_ptr };
    match crate::emacs_core::builtins::symbols::builtin_fboundp_1(ctx, sym) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint 2-arg `plist-get` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_plist_get(
    rt: *mut OwnerRuntimeV2,
    plist_bits: u64,
    prop_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let plist = unsafe { Value::from_bits(plist_bits as usize) };
    let prop = unsafe { Value::from_bits(prop_bits as usize) };
    let ctx = unsafe { &mut *ctx_ptr };
    match crate::emacs_core::builtins::collections::builtin_plist_get_3(
        ctx,
        plist,
        prop,
        Value::NIL,
    ) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `cl-type-of` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `obj_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_cl_type_of(rt: *mut OwnerRuntimeV2, obj_bits: u64) -> i32 {
    let obj = unsafe { Value::from_bits(obj_bits as usize) };
    let args = [obj];
    match crate::emacs_core::builtins::types::builtin_cl_type_of(&args) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint 2-arg / 3-arg `gethash` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// Deopts cleanly (returns `1`) if `table` is not a hash table or uses a
/// user-defined Lisp test (`define-hash-table-test`), or on any lookup error.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_gethash(
    rt: *mut OwnerRuntimeV2,
    key_bits: u64,
    table_bits: u64,
    default_bits: u64,
) -> i32 {
    if unsafe { (*rt).world_heap.is_null() } {
        return 1;
    }
    let table = unsafe { Value::from_bits(table_bits as usize) };
    if !table.is_hash_table()
        || crate::emacs_core::builtins::collections::hash_table_has_user_test(table)
    {
        return 1;
    }
    let key = unsafe { Value::from_bits(key_bits as usize) };
    let default = unsafe { Value::from_bits(default_bits as usize) };
    let swp = unsafe { (*rt).symbols_with_pos_enabled != 0 };
    match crate::emacs_core::builtins::collections::builtin_gethash_values(key, table, default, swp)
    {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::VarBind` helper (`0` = ok, `1` = deopt before mutating).
///
/// Handles untrapped plain and cached buffer-local/forwarded dynamic bindings;
/// deopts cleanly on watched, constant, aliased, projected, or uncached symbols.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with live `world_ctx`
/// and `bind_stack_ptr`; `sym_bits` and `val_bits` must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_varbind(
    rt: *mut OwnerRuntimeV2,
    sym_bits: u64,
    val_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let sym = unsafe { Value::from_bits(sym_bits as usize) };
    let Some(sym_id) = sym.as_bare_symbol_id() else {
        return 1;
    };
    let val = unsafe { Value::from_bits(val_bits as usize) };
    let ctx = unsafe { &mut *ctx_ptr };
    let bind_depth = ctx.specpdl.len();
    if ctx.specbind_plain_untrapped_fast(sym_id, val) || ctx.specbind_cached(sym_id, val) {
        let bs = unsafe { &mut *bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
        bs.push(bind_depth);
        0
    } else {
        1
    }
}

/// Zero-safepoint `Op::Unbind` helper (`0` = ok, `1` = deopt before mutating).
///
/// Pre-checks that every binding to unwind is pure storage (no watchers,
/// `unwind-protect`, or Lisp cleanup); deopts cleanly before popping anything
/// if any binding requires Lisp cleanup.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with live `world_ctx`
/// and `bind_stack_ptr`.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn nmjit_unbind(rt: *mut OwnerRuntimeV2, count: u64) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let n = count as usize;
    if n == 0 {
        return 0;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &mut *bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    let Some((keep, target)) = bs.peek_target(n, ctx.specpdl.len()) else {
        return 1;
    };
    if ctx.try_unbind_pure_storage_to(target) {
        bs.truncate(keep);
        0
    } else {
        1
    }
}

/// Zero-safepoint `Op::SaveCurrentBuffer` helper (`0` = ok, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`].
pub(crate) unsafe extern "C" fn nmjit_save_current_buffer(rt: *mut OwnerRuntimeV2) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &mut *bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    if let Some(buffer_id) = ctx.edit.buffers.current_buffer().map(|b| b.id()) {
        bs.push(ctx.specpdl.len());
        ctx.specpdl
            .push(crate::emacs_core::eval::SpecBinding::SaveCurrentBuffer { buffer_id });
    }
    0
}

/// Zero-safepoint `Op::SaveExcursion` helper (`0` = ok, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`].
pub(crate) unsafe extern "C" fn nmjit_save_excursion(rt: *mut OwnerRuntimeV2) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &mut *bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    if let Some(count) = ctx.record_save_excursion() {
        bs.push(count);
    }
    0
}

/// Zero-safepoint `Op::SaveRestriction` helper (`0` = ok, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`].
pub(crate) unsafe extern "C" fn nmjit_save_restriction(rt: *mut OwnerRuntimeV2) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &mut *bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    if let Some(saved) = ctx.edit.buffers.save_current_restriction_state() {
        bs.push(ctx.specpdl.len());
        ctx.specpdl
            .push(crate::emacs_core::eval::SpecBinding::save_restriction(
                saved,
            ));
    }
    0
}

/// Zero-safepoint `Op::Concat(n)` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `args_ptr` must
/// address `nargs` valid tagged `Value` words.
pub(crate) unsafe extern "C" fn nmjit_concat(
    rt: *mut OwnerRuntimeV2,
    args_ptr: *const u64,
    nargs: u64,
) -> i32 {
    if unsafe { (*rt).world_heap }.is_null() {
        return 1;
    }
    let n = nargs as usize;
    let slice: &[Value] = if n == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr.cast::<Value>(), n) }
    };
    match crate::emacs_core::builtins::builtin_concat_slice(slice) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `&rest` parameter consing helper for `nmjit` prologues.
///
/// Conses `args_ptr[start_idx..nargs]` onto `(*rt).world_heap` in reverse order
/// (returns `Value::NIL.bits()` when `start_idx >= nargs`).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with non-null
/// `world_heap` under `BatonWorldTurn`; `args_ptr` must be valid for `nargs` words.
pub(crate) unsafe extern "C" fn nmjit_cons_rest_args(
    rt: *mut OwnerRuntimeV2,
    args_ptr: *const usize,
    start_idx: usize,
    nargs: usize,
) -> u64 {
    if start_idx >= nargs {
        return Value::NIL.bits() as u64;
    }
    let heap = unsafe { (*rt).world_heap };
    if heap.is_null() {
        return Value::NIL.bits() as u64;
    }
    let mut list = Value::NIL;
    let mut i = nargs;
    while i > start_idx {
        i -= 1;
        let elem = unsafe { Value::from_bits(*args_ptr.add(i)) };
        list = unsafe { (*heap).alloc_cons(elem, list) };
    }
    list.bits() as u64
}

/// Zero-safepoint `Op::UnwindProtectPop` helper (`0` = ok, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with live `world_ctx`
/// and `bind_stack_ptr`; `cleanup_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_unwind_protect_pop(
    rt: *mut OwnerRuntimeV2,
    cleanup_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &mut *bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    let forms = unsafe { Value::from_bits(cleanup_bits as usize) };
    bs.push(ctx.specpdl.len());
    let lexenv = ctx.lexenv;
    ctx.push_specpdl_with(|| crate::emacs_core::eval::SpecBinding::UnwindProtect { forms, lexenv });
    0
}

/// Zero-safepoint `Op::PushCatch` helper (`0` = ok, `1` = deopt).
///
/// Pushes a frame-relative `ConditionFrame::Catch` onto `ctx.condition_stack`
/// (rebased to `frame_base` if this frame ever deopts or resumes nonlocal control).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with live `world_ctx`
/// and `bind_stack_ptr`; `tag_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_push_catch(
    rt: *mut OwnerRuntimeV2,
    tag_bits: u64,
    target_pc: u64,
    stack_len: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &*bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    let tag = unsafe { Value::from_bits(tag_bits as usize) };
    let resume_id = ctx.allocate_resume_id();
    let spec_depth = ctx.specpdl.len();
    let bind_stack_len = bs.len();
    ctx.push_condition_frame(crate::emacs_core::eval::ConditionFrame::Catch {
        tag,
        resume: crate::emacs_core::eval::ResumeTarget::VmCatch {
            resume_id,
            target: target_pc as u32,
            stack_len: stack_len as usize,
            spec_depth,
            bind_stack_len,
        },
    });
    0
}

/// Zero-safepoint `Op::PushConditionCase` / `Op::PushConditionCaseRaw` helper (`0` = ok, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with live `world_ctx`
/// and `bind_stack_ptr`; `conds_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_push_condition_case(
    rt: *mut OwnerRuntimeV2,
    conds_bits: u64,
    target_pc: u64,
    stack_len: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    let bs_ptr = unsafe { (*rt).bind_stack_ptr };
    if ctx_ptr.is_null() || bs_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let bs = unsafe { &*bs_ptr.cast::<crate::emacs_core::bytecode::vm::BindStack>() };
    let conditions = unsafe { Value::from_bits(conds_bits as usize) };
    let resume_id = ctx.allocate_resume_id();
    let spec_depth = ctx.specpdl.len();
    let bind_stack_len = bs.len();
    ctx.push_condition_frame(crate::emacs_core::eval::ConditionFrame::ConditionCase {
        conditions,
        resume: crate::emacs_core::eval::ResumeTarget::VmConditionCase {
            resume_id,
            target: target_pc as u32,
            stack_len: stack_len as usize,
            spec_depth,
            bind_stack_len,
        },
    });
    0
}

/// Zero-safepoint `Op::PopHandler` helper (`0` = ok, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] with live `world_ctx`.
pub(crate) unsafe extern "C" fn nmjit_pop_handler(rt: *mut OwnerRuntimeV2) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    ctx.pop_condition_frame();
    0
}

/// Zero-safepoint `Op::Elt` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_elt(
    rt: *mut OwnerRuntimeV2,
    seq_bits: u64,
    idx_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let seq = unsafe { Value::from_bits(seq_bits as usize) };
    let idx = unsafe { Value::from_bits(idx_bits as usize) };
    match crate::emacs_core::builtins::builtin_elt_2(ctx, seq, idx) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Nreverse` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `val_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_nreverse(rt: *mut OwnerRuntimeV2, val_bits: u64) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() || unsafe { (*rt).itu_has_compiled != 0 } {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let val = unsafe { Value::from_bits(val_bits as usize) };
    match crate::emacs_core::builtins::builtin_nreverse_1(ctx, val) {
        Ok(res) => {
            unsafe { (*rt).helper_out = res.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Member` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_member(
    rt: *mut OwnerRuntimeV2,
    elt_bits: u64,
    list_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let elt = unsafe { Value::from_bits(elt_bits as usize) };
    let list = unsafe { Value::from_bits(list_bits as usize) };
    match crate::emacs_core::builtins::builtin_member_2(ctx, elt, list) {
        Ok(res) => {
            unsafe { (*rt).helper_out = res.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Substring` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_substring(
    rt: *mut OwnerRuntimeV2,
    str_bits: u64,
    from_bits: u64,
    to_bits: u64,
) -> i32 {
    if unsafe { (*rt).world_heap }.is_null() {
        return 1;
    }
    let args = [
        unsafe { Value::from_bits(str_bits as usize) },
        unsafe { Value::from_bits(from_bits as usize) },
        unsafe { Value::from_bits(to_bits as usize) },
    ];
    match crate::emacs_core::builtins::builtin_substring_slice(&args) {
        Ok(res) => {
            unsafe { (*rt).helper_out = res.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint `Op::Put` helper (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; operands must be valid tagged `Value`s.
pub(crate) unsafe extern "C" fn nmjit_put(
    rt: *mut OwnerRuntimeV2,
    sym_bits: u64,
    prop_bits: u64,
    val_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let sym = unsafe { Value::from_bits(sym_bits as usize) };
    let prop = unsafe { Value::from_bits(prop_bits as usize) };
    let val = unsafe { Value::from_bits(val_bits as usize) };
    match crate::emacs_core::builtins::builtin_put_3(ctx, sym, prop, val) {
        Ok(res) => {
            unsafe { (*rt).helper_out = res.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint 0-arg Tier-A `Op::CallBuiltinSym` buffer-query helper
/// (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// Mirrors GNU's inline buffer opcodes (`Bpoint`, `Bpoint_min`, `Bbolp`,
/// `Beobp`, `Bfollowing_char`, `Bcurrent_buffer`, etc.): allocates nothing,
/// never runs Lisp, and deopts cleanly on unmaterialized buffer objects or
/// missing current buffer.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] on Main with live
/// `world_ctx` and `world_heap`.
pub(crate) unsafe extern "C" fn nmjit_cbsym_a0(rt: *mut OwnerRuntimeV2, which: u64) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    use neovm_edit::emacs_core::{buffer, editfns, navigation};
    let val = match which {
        NMJIT_CBSYM_A_POINT | NMJIT_CBSYM_A_POINT_MIN | NMJIT_CBSYM_A_POINT_MAX => {
            let Some(buf) = ctx.edit.buffers.current_buffer() else {
                return 1;
            };
            let pos = match which {
                NMJIT_CBSYM_A_POINT => buf.point_lisp_char_pos(),
                NMJIT_CBSYM_A_POINT_MIN => buf.point_min_lisp_char_pos(),
                _ => buf.point_max_lisp_char_pos(),
            };
            Value::fixnum(pos.as_i64())
        }
        NMJIT_CBSYM_A_BOLP => match navigation::builtin_bolp_0(&ctx.edit.buffers) {
            Ok(v) => v,
            Err(_) => return 1,
        },
        NMJIT_CBSYM_A_EOLP => match navigation::builtin_eolp_0(&ctx.edit.buffers) {
            Ok(v) => v,
            Err(_) => return 1,
        },
        NMJIT_CBSYM_A_BOBP => match navigation::builtin_bobp_0(&ctx.edit.buffers) {
            Ok(v) => v,
            Err(_) => return 1,
        },
        NMJIT_CBSYM_A_EOBP => match navigation::builtin_eobp_0(&ctx.edit.buffers) {
            Ok(v) => v,
            Err(_) => return 1,
        },
        NMJIT_CBSYM_A_FOLLOWING_CHAR => match editfns::builtin_following_char_0(ctx) {
            Ok(v) => v,
            Err(_) => return 1,
        },
        NMJIT_CBSYM_A_PRECEDING_CHAR => match editfns::builtin_preceding_char(ctx, Vec::new()) {
            Ok(v) => v,
            Err(_) => return 1,
        },
        NMJIT_CBSYM_A_CHAR_AFTER_0 => {
            match buffer::builtin_char_after_1(&mut ctx.edit.buffers, Value::NIL) {
                Ok(v) => v,
                Err(_) => return 1,
            }
        }
        NMJIT_CBSYM_A_CHAR_BEFORE_0 => {
            match buffer::builtin_char_before_1(&mut ctx.edit.buffers, Value::NIL) {
                Ok(v) => v,
                Err(_) => return 1,
            }
        }
        NMJIT_CBSYM_A_CURRENT_BUFFER => {
            let heap_ptr = unsafe { (*rt).world_heap };
            if heap_ptr.is_null() {
                return 1;
            }
            let Some(buf_id) = ctx.edit.buffers.current_buffer().map(|b| b.id()) else {
                return 1;
            };
            // NEVER allocate a new `BufferObj`; deopt to materialize if absent.
            let Some(v) = (unsafe { (*heap_ptr).buffer_value(buf_id) }) else {
                return 1;
            };
            v
        }
        _ => return 1,
    };
    unsafe { (*rt).helper_out = val.bits() as u64 };
    0
}

/// Zero-safepoint 1-arg Tier-A `Op::CallBuiltinSym` match-data query helper
/// (`0` = ok in `rt.helper_out`, `1` = deopt).
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`] on Main with live
/// `world_ctx`; `arg0_bits` must be a valid tagged `Value`.
pub(crate) unsafe extern "C" fn nmjit_cbsym_a1(
    rt: *mut OwnerRuntimeV2,
    which: u64,
    arg0_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &*ctx_ptr };
    let arg0 = unsafe { Value::from_bits(arg0_bits as usize) };
    let val = match which {
        NMJIT_CBSYM_A_MATCH_BEGINNING | NMJIT_CBSYM_A_MATCH_END => {
            let Some(index) = arg0.as_fixnum().filter(|&g| g >= 0) else {
                return 1;
            };
            match ctx
                .match_data
                .as_ref()
                .and_then(|md| md.group(index as usize))
            {
                Some(group) if which == NMJIT_CBSYM_A_MATCH_BEGINNING => {
                    Value::fixnum(group.start() as i64)
                }
                Some(group) => Value::fixnum(group.end() as i64),
                None => Value::NIL,
            }
        }
        _ => return 1,
    };
    unsafe { (*rt).helper_out = val.bits() as u64 };
    0
}

/// Zero-safepoint `Op::Aref` slow-path helper (`0` = ok in `rt.helper_out`,
/// `1` = error -> clean deopt at `Op::Aref` PC).
///
/// Handles `String`, `CharTable`, `BoolVector`, `Vector`, and `Record` without
/// deopting or triggering `NMJIT_MAX_DEOPTS` bans on non-vector arrays.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `arr_bits` and
/// `idx_bits` must be valid tagged Lisp `Value` words.
pub(crate) unsafe extern "C" fn nmjit_aref_slow(
    rt: *mut OwnerRuntimeV2,
    arr_bits: u64,
    idx_bits: u64,
) -> i32 {
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &*ctx_ptr };
    let arr = unsafe { Value::from_bits(arr_bits as usize) };
    let idx = unsafe { Value::from_bits(idx_bits as usize) };
    match crate::emacs_core::builtins::collections::builtin_aref_values_in_state(ctx, arr, idx) {
        Ok(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        Err(_) => 1,
    }
}

/// Zero-safepoint generic arithmetic/comparison slow-path helper (`0` = ok in
/// `rt.helper_out`, `1` = error -> clean deopt at the op's PC).
///
/// Handles markers, floats, bignums, and fixnum overflow natively without
/// deopting or triggering `NMJIT_MAX_DEOPTS` bans. Signals (type error,
/// division by zero) return `1` without running debugger hooks so native code
/// deopts cleanly to `Vm::run_loop`.
///
/// # Safety
/// `rt` must point to the active pinned [`OwnerRuntimeV2`]; `a_bits` (and
/// `b_bits` for binary ops) must be valid tagged Lisp `Value` words.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn nmjit_arith_generic(
    rt: *mut OwnerRuntimeV2,
    kind_raw: i64,
    a_bits: u64,
    b_bits: u64,
) -> i32 {
    use crate::emacs_core::bytecode::{ArithGenericKind, Vm};

    let Some(kind) = ArithGenericKind::from_raw(kind_raw) else {
        return 1;
    };
    let nargs = kind.arity();
    let operands = [unsafe { Value::from_bits(a_bits as usize) }, unsafe {
        Value::from_bits(b_bits as usize)
    }];
    if let Some(val) = Vm::arith_integer_fast(kind, &operands[..nargs]) {
        unsafe { (*rt).helper_out = val.bits() as u64 };
        return 0;
    }
    let ctx_ptr = unsafe { (*rt).world_ctx };
    if ctx_ptr.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *ctx_ptr };
    let args_start = ctx.bc_buf.len();
    ctx.bc_buf.push(operands[0]);
    if nargs == 2 {
        ctx.bc_buf.push(operands[1]);
    }
    // SAFETY: `ctx.bc_buf[args_start..args_start + nargs]` holds the staged
    // operands for this built-in arithmetic/comparison subr, which never
    // invokes Lisp or triggers GC. Any error returns `None` -> `1` for clean PC deopt.
    let res =
        unsafe { Vm::call_arith_builtin_slow_no_signal_on_context(ctx, kind, args_start, nargs) };
    ctx.bc_buf.truncate(args_start);
    match res {
        Some(val) => {
            unsafe { (*rt).helper_out = val.bits() as u64 };
            0
        }
        None => 1,
    }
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
