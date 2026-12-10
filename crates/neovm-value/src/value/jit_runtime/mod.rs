//! Per-function JIT runtime data, placed in the value layer (T1-pre).
//!
//! These are the layout-identical data types the bytecode storage carries: the
//! per-source [`Runtime`] handle, its [`RuntimeState`] counters and feedback
//! cells, and the feedback/retreat tables they own. All JIT implementation,
//! compilation, cache and dispatch policy stays upper. This module names no
//! Cranelift type and no evaluator `Context`, and stores no Lisp `Value`; the
//! only value-layer references are the G0 `intern`/`value` vocabulary.
//!
//! T1-pre moved the definitions and the layout-identical data methods; the
//! JIT policy impls (dispatch, cache, compile, recording) stay in
//! `emacs_core::jit`, so the generated code of the gated functions is
//! unchanged. Fields are crate-visible because those upper impl blocks still
//! touch them; the extraction API is the peer-reviewed privacy ledger, not
//! these interim in-crate visibilities.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64};

use crate::intern::SymId;

#[doc(hidden)]
pub mod feedback;
#[doc(hidden)]
pub mod retreat;

mod sync {
    #[cfg_attr(not(feature = "jit"), allow(unused_imports))]
    pub(super) use std::sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    };
}

#[cfg_attr(not(feature = "jit"), allow(dead_code))]
mod nmjit_slot_protocol;

#[cfg(feature = "jit")]
#[doc(hidden)]
pub use nmjit_slot_protocol::NmjitLoopSlotProbe;

/// Type/target feedback observed at one CALL site (the JIT's most important
/// speculation input — it enables direct-call inlining).
///
/// Holds a [`SymId`], NOT a function `Value`: a `SymId` is a stable runtime
/// index, never a heap pointer, so feedback is **GC-safe** — the collector never
/// has to trace it, and it never dangles. The optimizing tier turns
/// `Monomorphic(sym)` into a direct/inlined call guarded by a dependency on that
/// symbol's function cell (Phase 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallFeedback {
    /// This site has not executed yet.
    Uninit,
    /// Every observed call so far went to the same named function.
    Monomorphic(SymId),
    /// Conflicting / non-symbol callees seen — no useful speculation.
    Megamorphic,
}

/// Operand types observed at one ARITHMETIC site — the input the lowering
/// needs to stop emitting a fixnum guard for code that is never fixnum.
///
/// `lowering::stack_as_raw` guards fixnum and branches to a deopt block
/// otherwise, so a float or bignum operand bails the whole compiled body.
/// `nbody` gets **3.6%** from the JIT and `pidigits` gets **-6.5%** — the
/// compiler needs to know which sites are worth lowering that way.
///
/// The default (`FixnumOnly`) is the zero slot, and it means exactly what the
/// lowering already assumes, so a site that never runs or only ever sees
/// fixnums needs no recording at all: the arithmetic opcodes record on their
/// SLOW arm only, which they already branch to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericFeedback {
    /// Never seen a non-fixnum operand pair (or never executed).
    FixnumOnly,
    /// Every non-fixnum pair so far was floats (fixnums alongside are fine —
    /// they promote). Lowerable as `f64`.
    Float,
    /// A bignum, marker or non-number operand: nothing an unboxed lowering
    /// can take. (A fixnum overflow or zero divisor records nothing.)
    Other,
}

/// A per-function feedback vector — one slot per bytecode instruction, lazily
/// allocated on first use (when the instruction count is known). Slots for
/// non-call instructions stay [`CallFeedback::Uninit`]. Lock-free
/// (`AtomicU64`), `Send + Sync` — sound to hold inline on a GC-managed function
/// alongside the concurrent collector (the mutator is the only writer).
#[derive(Debug, Default)]
pub struct FeedbackVec {
    pub(crate) slots: OnceLock<Box<[AtomicU64]>>,
}

/// Per-SOURCE runtime tiering + profiling state, shared by every
/// `ByteCodeFunction` instance that `make-closure` derives from one prototype
/// (see [`Runtime`], the handle). NOT part of the dumped representation
/// (`DumpByteCodeFunction`) — pure runtime state, started cold each session.
/// Relaxed atomics: the mutator is the only writer today, and being `Sync`
/// keeps the heap object sound alongside the concurrent collector.
#[derive(Debug)]
pub struct RuntimeState {
    /// Coarse invocation hotness (saturating at `u32::MAX`). The feedback that
    /// later phases use to decide when to tier a function up.
    pub(crate) heat: AtomicU32,
    /// The `cache::rejection_epoch()` at which the JIT rejected this body as
    /// `NotCompilable` (0 = never). While it equals the live epoch the
    /// dispatcher answers `Interpret` outright: the cache would answer
    /// `NotCompilable` and fall back to the interpreter anyway, so the seam
    /// trip it saves (argument copy, root save/restore, probe) is pure waste.
    /// `cache::clear` bumps the epoch (the cache would retry, so does this);
    /// a grown `make-closure` prefix resets it with its eviction. Without the
    /// `jit` feature there is no cache to reject anything, so it is only ever
    /// written.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) native_rejected_epoch: AtomicU64,
    /// Heat at which a DEFERRED body is compiled (0 = not deferred): one the
    /// profitability gate refused (`NotProfitable`), or one whose leaf a
    /// deopt invalidated (`jit::reopt`: the end of its re-profile window).
    /// Either way the body already proved hot, so once the deferral expires
    /// `dispatch_sized` answers `Compiled` at once. For the profit gate: a
    /// call-heavy body RUNS faster native but its compile is dear (org editing probe, 2026-09-05: ~38M
    /// instructions per admitted body vs ~830 saved per native entry), so it
    /// pays off only past ~18k calls: the gate was +6.4% on a 5-pass session
    /// and −8.8% on a 50-pass one. Deferring to `profit_defer_factor() ×
    /// hot_threshold()` lets long sessions win without taxing short ones.
    /// The dispatcher answers `Interpret` without a cache probe until then.
    pub(crate) profit_deferred_heat: AtomicU32,
    /// Everything the interpreter observed about this source
    /// ([`feedback::SourceFeedback`]); compiles read it through their
    /// snapshot.
    pub(crate) feedback: feedback::SourceFeedback,
    /// Process-unique identity assigned on first JIT compilation attempt (0 =
    /// unassigned). Keys this function's entry in the per-thread compiled-code
    /// cache (`cache`). Monotonic and never reused, so a freed function's
    /// stale cache entry can never be mis-looked-up after the (non-moving) GC
    /// reuses its address — a new function gets a new id. Reset to 0 on clone.
    ///
    /// Authority MINT (T1 privacy ledger A2): the dispatcher selects executable
    /// code by this id without a stored source-identity check in the cache
    /// entry, so this layer stores an OPAQUE word and never mints or validates
    /// it. The only writer is [`set_compiled_id_word`] (unsafe; the upper layer
    /// vouches that the word is its fresh mint for this source, attached to
    /// exactly one function source).
    compiled_id: AtomicU64,
    /// Set by the AOT preload prepopulate (R2-C3) when this function's leaf was
    /// inserted into the compiled cache at startup: `dispatch` then serves the
    /// prewarmed native leaf FROM CALL 1 instead of interpreting until the heat
    /// threshold — the piece that lets the AOT preload cover ONE-SHOT startup
    /// elisp, which never gets hot. One relaxed load on the dispatch path,
    /// never set in the default (AOT-off) configuration.
    pub(crate) aot_prewarmed: std::sync::atomic::AtomicBool,
    /// Set once this body has been compiled and its numeric feedback read.
    ///
    /// Feedback is an input to COMPILATION; once it has been consumed every
    /// further record is dead weight. That is not a micro-optimization on a
    /// body whose arithmetic is all non-fixnum: there the opcodes' "slow" arm
    /// is the ONLY arm, so `pidigits` was paying the recording on every
    /// arithmetic operation it performs — 1.4% of the row. Gating on `heat`
    /// instead does NOT work: a body entered through the armed or speculated
    /// paths barely bumps it (`pidigits` sat at heat 1332 after 333 calls).
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) numeric_feedback_consumed: std::sync::atomic::AtomicBool,
    /// Slice C1 of the JIT call seam: the compiled leaf the interpreter's
    /// `Bcall` arm enters directly, as a raw `*const CompiledLeaf`. Zero = empty.
    /// Dereferencing requires the arming mutator's TLS cache to remain live,
    /// and `leaf_slot_epoch` to equal `cache::leaf_slot_epoch()`.
    ///
    /// P7.11's shared-source/local-activation split must replace this slot
    /// before several mutators enter the same source concurrently: the epoch
    /// supplies neither cache ownership nor an atomic pointer/epoch pair.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    leaf_slot: AtomicU64,
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    leaf_slot_epoch: AtomicU64,
    /// Slice 3.1 `nmjit` lock-free per-template loop dispatch seqlock (`+16 B`),
    /// shared across `make-closure` instances of one prototype.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    nmjit_loop_slot: nmjit_slot_protocol::NmjitLoopSlot,
    /// The `DirectCall`-target slot (`+16 B`, same seqlock protocol): a
    /// compiled leaf that only a native caller may call (#45 step 1). A tiny
    /// straight-line body stays `Ineligible` in [`Self::nmjit_loop_slot`], so
    /// the interpreter keeps running it (native entry would cost more than
    /// the body), while a compiled caller binds it here through
    /// `populate_direct_calls`. `Ineligible` here records "not a
    /// `DirectCall` target" for this template, so it is not retried.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    nmjit_direct_call_slot: nmjit_slot_protocol::NmjitLoopSlot,
    /// Widest `make-closure` patch seen for this source: the number of leading
    /// constant slots that hold PER-INSTANCE captured values (the prototype
    /// carries placeholder symbols `V0..Vn` there — `byte-compile-make-closure`).
    /// A shared native leaf must never bake, speculate on, or symbol-tag those
    /// slots; it loads them through the executing callee's constant vector at
    /// run time (`compile.rs` "dynamic prefix"). Monotone; recorded by
    /// `builtin_make_closure`, which also evicts any leaf compiled under a
    /// narrower prefix. GNU keeps no such record because GNU byte-code objects
    /// carry no JIT state at all (native-comp attaches to the subr); this port
    /// hung tiering state on the object `make-closure` copies, so the patch
    /// width must be visible to the code that shares that state.
    pub(crate) patched_prefix: AtomicU32,
    /// Monotone counter incremented when `fset`/`defalias`/`fmakunbound`
    /// overwrites a symbol function cell holding this `ByteCodeFunction`.
    /// Lets `nmjit`'s background worker discard a superseded compile without
    /// discarding unrelated functions on global `Obarray::function_epoch` bumps.
    pub(crate) redefined_count: AtomicU32,
    /// Deopt-driven invalidations of this source (saturating): the backoff
    /// input of `jit::reopt`.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) reopt_count: std::sync::atomic::AtomicU8,
    /// Counted T2 invalidations, saturating and independent of P0.4's ladder.
    /// Sources may be shared by mutators; Relaxed RMWs preserve this monotone
    /// observational ban without publishing leaf pointers or Lisp state.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) t2_reopts: std::sync::atomic::AtomicU8,
    /// Permanent AOT exclusion after this source requested a JIT re-tier.
    /// Shared by mutators: monotone Relaxed stores/loads publish no code
    /// pointer or Lisp state; each mutator owns its upgrade/cache.
    /// Independent of heat, whose observational updates can race.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) aot_retiered: std::sync::atomic::AtomicBool,
    /// `ReoptLevel` as `u8`: the ceiling every later compile of this source
    /// respects. Monotone.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) reopt_level: std::sync::atomic::AtomicU8,
    /// What deopts taught this source about each pc, allocated on the first
    /// mark: among others, the `Op::Call` pcs that must not be spliced,
    /// MIR-inlined or intrinsified ([`retreat::RetreatBit::NoInline`]).
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) site_retreat: retreat::SiteRetreatTable,
    /// `HofCallerBit` as `u8`, computed once on the first callback credit:
    /// whether this source has a `mapc`/`mapcar` site the default front's
    /// HOF-only path would select, so callback work may count as its heat.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub(crate) hof_caller: std::sync::atomic::AtomicU8,
    /// Test-only: pin this function to the Tier-0 interpreter regardless of
    /// hotness (the benchmark harness measures native vs interpreter in ONE
    /// process — a hot copy and a forced-cold copy — to cancel the
    /// cross-process CPU-frequency variance that wrecks a two-process A/B).
    /// Absent from the production library (only the test binary carries it).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) force_interpret: std::sync::atomic::AtomicBool,
}

/// The per-function handle to [`RuntimeState`], living inline on
/// `ByteCodeFunction` (only when the `jit` feature is on). One pointer; derefs
/// to the shared state.
///
/// SHARED ACROSS `make-closure` INSTANCES (cite-and-overturn of the earlier
/// "a cloned function starts cold — profiling is per-instance" rule, which
/// `ByteCodeFunction::clone` enforced by resetting this to `Runtime::new()`):
/// `make-closure` clones the prototype for EVERY closure instantiation, so
/// per-instance heat meant closure-shaped code — font-lock keyword lambdas,
/// jit-lock, hooks, i.e. interactive editing — never accumulated heat and never
/// tiered, while a threshold-1 soak compiled 11.6K distinct instances of ~500
/// sources. The clone IS faithful to GNU (`Fmake_closure` memcpys the whole
/// prototype vector too); the divergence was hanging mutable tiering state on
/// the object being copied. Sharing the state by SOURCE (the same identity
/// `source_id` already preserves through `make-closure`) is the GNU-shaped
/// fix: heat, feedback, compiled id AND the patched-prefix record all ride the
/// same handle, so heat and compiled artifact are shared TOGETHER — sharing
/// heat alone would make every instance tier at once and compile its own copy
/// (the `NEOVM_JIT_GATE_RELAX` 21%-slower byte-compile precedent).
#[derive(Debug)]
pub struct Runtime {
    pub(crate) shared: std::sync::Arc<RuntimeState>,
}

impl RuntimeState {
    #[doc(hidden)]
    #[inline]
    pub fn feedback(&self) -> &feedback::SourceFeedback {
        &self.feedback
    }

    /// This source's persistent per-site retreat observations.
    #[doc(hidden)]
    #[inline]
    pub fn site_retreat(&self) -> &retreat::SiteRetreatTable {
        &self.site_retreat
    }

    /// A fresh source state: every counter cold, no feedback, no retreat, no
    /// armed leaf. Constructing the owned cells directly keeps this a `const
    /// fn` and keeps the lower layer free of upper constructor calls.
    #[inline]
    pub const fn new() -> Self {
        Self {
            heat: AtomicU32::new(0),
            native_rejected_epoch: AtomicU64::new(0),
            profit_deferred_heat: AtomicU32::new(0),
            feedback: feedback::SourceFeedback {
                ops: FeedbackVec {
                    slots: OnceLock::new(),
                },
                calls: OnceLock::new(),
            },
            compiled_id: AtomicU64::new(0),
            aot_prewarmed: std::sync::atomic::AtomicBool::new(false),
            numeric_feedback_consumed: std::sync::atomic::AtomicBool::new(false),
            leaf_slot: AtomicU64::new(0),
            leaf_slot_epoch: AtomicU64::new(0),
            nmjit_loop_slot: nmjit_slot_protocol::NmjitLoopSlot::from_raw(
                AtomicU64::new(0),
                AtomicU64::new(nmjit_slot_protocol::NmjitLoopSlot::META_UNCLASSIFIED),
            ),
            nmjit_direct_call_slot: nmjit_slot_protocol::NmjitLoopSlot::from_raw(
                AtomicU64::new(0),
                AtomicU64::new(nmjit_slot_protocol::NmjitLoopSlot::META_UNCLASSIFIED),
            ),
            patched_prefix: AtomicU32::new(0),
            redefined_count: AtomicU32::new(0),
            reopt_count: std::sync::atomic::AtomicU8::new(0),
            t2_reopts: std::sync::atomic::AtomicU8::new(0),
            aot_retiered: std::sync::atomic::AtomicBool::new(false),
            reopt_level: std::sync::atomic::AtomicU8::new(0),
            site_retreat: retreat::SiteRetreatTable(OnceLock::new()),
            // HofCallerBit::Unknown (0): the cached HOF classification has
            // not been computed yet.
            hof_caller: std::sync::atomic::AtomicU8::new(0),
            #[cfg(any(test, feature = "test-support"))]
            force_interpret: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// This state's compiled-cache id word (0 = unassigned). The word is
    /// opaque here: the upper layer minted it and owns its meaning; this layer
    /// only stores and returns it.
    #[inline(always)]
    #[doc(hidden)]
    pub fn compiled_id_word(&self) -> u64 {
        self.compiled_id.load(std::sync::atomic::Ordering::Acquire)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn redefined_count(&self) -> u32 {
        self.redefined_count
            .load(std::sync::atomic::Ordering::Acquire)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn note_redefined_by_fset(&self) {
        self.redefined_count
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// The armed leaf word when `epoch` is the arm epoch. The word is opaque
    /// here: an upper source encoded a live `CompiledLeaf` address; this layer
    /// never dereferences it and never names the compiler type.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn armed_leaf_word(&self, epoch: u64) -> Option<std::num::NonZeroU64> {
        let word = self.leaf_slot.load(std::sync::atomic::Ordering::Relaxed);
        if word == 0
            || self
                .leaf_slot_epoch
                .load(std::sync::atomic::Ordering::Relaxed)
                != epoch
        {
            return None;
        }
        std::num::NonZeroU64::new(word)
    }

    /// Empty the direct-entry slot. Safe: clearing removes an executable
    /// target and can never install one; the reader also requires the epoch.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[doc(hidden)]
    pub fn disarm_leaf_slot(&self) {
        self.leaf_slot
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Lock-free check whether this template is permanently ineligible for
    /// `nmjit` SSA dispatch (`meta == META_INELIGIBLE`), valid even before any
    /// compilation has bumped `dispatch_epoch`.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_nmjit_loop_ineligible_relaxed(&self) -> bool {
        self.nmjit_loop_slot.is_ineligible_relaxed()
    }

    /// Lock-free probe of the Slice 3.1 `nmjit` loop dispatch slot for
    /// `expected_epoch` (a non-zero `u32` registry generation).
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn probe_nmjit_loop_slot(&self, expected_epoch: u32) -> NmjitLoopSlotProbe {
        self.nmjit_loop_slot.probe(expected_epoch)
    }

    /// Record that this bytecode template is permanently ineligible for Slice
    /// 3.1 `nmjit` looping kernels.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn mark_nmjit_loop_ineligible(&self) {
        self.nmjit_loop_slot
            .mark_ineligible_with_lock(&NMJIT_SLOT_PUBLISH_LOCK);
    }

    /// Permanently mark a retired/chronically-deopting template ineligible (`R6`).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn force_mark_nmjit_loop_ineligible(&self) {
        self.nmjit_loop_slot
            .force_mark_ineligible_with_lock(&NMJIT_SLOT_PUBLISH_LOCK);
    }

    /// Clear a retired publication back to `Unclassified` when the slot still
    /// points at `expected_ptr` (e.g. on `fset`/`defalias` or LRU eviction).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn clear_nmjit_loop_slot_for_retire(&self, expected_ptr: u64) -> bool {
        self.nmjit_loop_slot
            .clear_for_retire_with_lock(&NMJIT_SLOT_PUBLISH_LOCK, expected_ptr)
    }

    /// Unconditionally invalidate any cached `nmjit` loop slot (e.g. when
    /// `note_patched_prefix` widens the per-closure dynamic constant prefix).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn invalidate_nmjit_loop_slot(&self) -> bool {
        self.nmjit_loop_slot
            .invalidate_any_with_lock(&NMJIT_SLOT_PUBLISH_LOCK)
    }

    /// Lock-free probe of the `DirectCall`-target slot for `expected_epoch`
    /// (see [`Self::nmjit_direct_call_slot`]).
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn probe_nmjit_direct_call_slot(&self, expected_epoch: u32) -> NmjitLoopSlotProbe {
        self.nmjit_direct_call_slot.probe(expected_epoch)
    }

    /// Record that this template is not a `DirectCall` target (its compile
    /// failed or the result was not a call-free, poll-free leaf).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn mark_nmjit_direct_call_ineligible(&self) {
        self.nmjit_direct_call_slot
            .mark_ineligible_with_lock(&NMJIT_SLOT_PUBLISH_LOCK);
    }

    /// Permanently mark this template not a `DirectCall` target from any state
    /// (absorbing): a chronically deopting `DirectCall` leaf (`R6`).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn force_mark_nmjit_direct_call_ineligible(&self) {
        self.nmjit_direct_call_slot
            .force_mark_ineligible_with_lock(&NMJIT_SLOT_PUBLISH_LOCK);
    }

    /// Unconditionally drop a published `DirectCall`-target leaf (an
    /// `Ineligible` verdict stays): `note_patched_prefix` widened the
    /// per-closure dynamic constant prefix, so a leaf compiled under the
    /// narrower one bakes constants that are now per-instance (`R7`).
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn invalidate_nmjit_direct_call_slot(&self) -> bool {
        self.nmjit_direct_call_slot
            .invalidate_any_with_lock(&NMJIT_SLOT_PUBLISH_LOCK)
    }

    /// Clear a retired `DirectCall`-target publication back to `Unclassified`
    /// when the slot still points at `expected_ptr`.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn clear_nmjit_direct_call_slot_for_retire(&self, expected_ptr: u64) -> bool {
        self.nmjit_direct_call_slot
            .clear_for_retire_with_lock(&NMJIT_SLOT_PUBLISH_LOCK, expected_ptr)
    }
}

/// Process-wide cold writer lock serializing all publications and negative-cache
/// transitions on `RuntimeState::nmjit_loop_slot` and
/// `RuntimeState::nmjit_direct_call_slot`. Taken after the registry's state
/// lock when both are held (state -> publish).
#[cfg(feature = "jit")]
static NMJIT_SLOT_PUBLISH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Publish a compiled `nmjit` loop entry word for `epoch` on `rt` under the
/// process-wide seqlock writer lock.
///
/// # Safety
/// - `word` must be `>= 2` and the stable address of an immutable heap-allocated
///   `NmjitLoopDispatch` owned by the registry whose live `dispatch_epoch` is
///   `epoch`, remaining allocated until that registry is dropped.
/// - `epoch` must be non-zero and globally unique across registries and
///   `retire()` generations.
#[cfg(feature = "jit")]
#[inline]
#[doc(hidden)]
pub unsafe fn set_nmjit_loop_slot_word(rt: &RuntimeState, word: u64, epoch: u32) -> bool {
    debug_assert!(word >= 2 && epoch != 0);
    rt.nmjit_loop_slot
        .publish_with_lock(&NMJIT_SLOT_PUBLISH_LOCK, word, epoch)
}

/// [`set_nmjit_loop_slot_word`] for a leaf compiled under `patched_prefix`
/// width `compiled_prefix`: refuses (returns `false`) when the template's
/// prefix has widened past it. The check runs under the publish lock, and
/// `note_patched_prefix` widens the prefix before it invalidates under the
/// same lock, so either this publication sees the wider prefix or the
/// invalidation clears it (`R7`).
///
/// # Safety
/// Same contract as [`set_nmjit_loop_slot_word`].
#[cfg(feature = "jit")]
#[inline]
#[doc(hidden)]
pub unsafe fn set_nmjit_loop_slot_word_for_prefix(
    rt: &RuntimeState,
    word: u64,
    epoch: u32,
    compiled_prefix: usize,
) -> bool {
    debug_assert!(word >= 2 && epoch != 0);
    rt.nmjit_loop_slot
        .publish_with_lock_if(&NMJIT_SLOT_PUBLISH_LOCK, word, epoch, || {
            rt.patched_prefix.load(std::sync::atomic::Ordering::Relaxed) as usize <= compiled_prefix
        })
}

/// Publish a compiled `DirectCall`-target leaf word for `epoch` on `rt`
/// (`RuntimeState::nmjit_direct_call_slot`), compiled under `patched_prefix`
/// width `compiled_prefix`, with the same prefix rule as
/// [`set_nmjit_loop_slot_word_for_prefix`].
///
/// # Safety
/// Same contract as [`set_nmjit_loop_slot_word`].
#[cfg(feature = "jit")]
#[inline]
#[doc(hidden)]
pub unsafe fn set_nmjit_direct_call_slot_word(
    rt: &RuntimeState,
    word: u64,
    epoch: u32,
    compiled_prefix: usize,
) -> bool {
    debug_assert!(word >= 2 && epoch != 0);
    rt.nmjit_direct_call_slot
        .publish_with_lock_if(&NMJIT_SLOT_PUBLISH_LOCK, word, epoch, || {
            rt.patched_prefix.load(std::sync::atomic::Ordering::Relaxed) as usize <= compiled_prefix
        })
}

/// Arm the direct-entry slot with an opaque executable-target word.
///
/// # Safety
/// `word` must be the address of a live upper `CompiledLeaf` that stays
/// allocated as long as this arm can be probed (the cache retires leaves
/// without freeing them), armed and probed on the SAME mutator (P7.11
/// confinement: the cache owner and its Cell-based deopt storage are
/// thread-confined), and `epoch` must be the live `cache::leaf_slot_epoch()`
/// at the arm. The epoch is stored before the word, both `Relaxed`; the
/// reader accepts the word only under the same epoch.
#[cfg(feature = "jit")]
#[inline(always)]
pub unsafe fn set_leaf_slot_word(rt: &RuntimeState, word: u64, epoch: u64) {
    rt.leaf_slot_epoch
        .store(epoch, std::sync::atomic::Ordering::Relaxed);
    rt.leaf_slot
        .store(word, std::sync::atomic::Ordering::Relaxed);
}

/// Install a fresh compiled-cache identity word, returning the id that won.
///
/// # Safety
/// `fresh` must be the upper layer's fresh mint for this source
/// (`NEXT_COMPILED_ID::fetch_add(1, Relaxed) + 1`; never 0, never
/// caller-supplied, never reused), and `rt` must be attached to exactly ONE
/// function source (the A2/A3 attach seal: `ByteCodeFunction::runtime` is
/// crate-private and is only constructed for its own source, then shared by
/// that source's clones). This layer neither mints nor validates the word:
/// storing a caller-chosen word would let one function's cache entry select
/// another source's executable code. The orderings are part of the contract
/// (`compare_exchange` is `AcqRel`/`Acquire`, as the identity publication has
/// always been); a 0 word stays reserved for "unassigned".
#[inline(always)]
pub unsafe fn set_compiled_id_word(rt: &RuntimeState, fresh: u64) -> u64 {
    match rt.compiled_id.compare_exchange(
        0,
        fresh,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
    ) {
        Ok(_) => fresh,
        // Another thread won the race; adopt its id, discard ours.
        Err(actual) => actual,
    }
}

impl FeedbackVec {
    #[inline]
    pub const fn new() -> Self {
        Self {
            slots: OnceLock::new(),
        }
    }
}

impl Clone for FeedbackVec {
    /// A clone starts with no feedback (per-instance, like the heat counter).
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    #[doc(hidden)]
    #[inline]
    pub fn shared(&self) -> &std::sync::Arc<RuntimeState> {
        &self.shared
    }

    pub const HOT_THRESHOLD: u32 = RuntimeState::HOT_THRESHOLD;

    /// A fresh, cold, unshared state — for a NEW source (reader, decoder,
    /// `make-byte-code`, pdump restore). Clones share instead.
    #[inline]
    pub fn new() -> Self {
        Self {
            shared: std::sync::Arc::new(RuntimeState::new()),
        }
    }
}

impl std::ops::Deref for Runtime {
    type Target = RuntimeState;
    #[inline]
    fn deref(&self) -> &RuntimeState {
        &self.shared
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for Runtime {
    /// A clone SHARES the source's state (see the type docs) — a
    /// `make-closure` instance inherits the prototype's heat, feedback and
    /// compiled leaf, and contributes its own calls to them.
    fn clone(&self) -> Self {
        Self {
            shared: std::sync::Arc::clone(&self.shared),
        }
    }
}

impl RuntimeState {
    /// Invocations before a function is "hot" enough to tier up.
    ///
    /// Lower-layer copy: the upper tiering extension and `Runtime`'s
    /// `HOT_THRESHOLD` both read this single value.
    pub const HOT_THRESHOLD: u32 = 1_000;
}

/// Copy the source guard's identity from a Runtime-origin shared handle.
/// No Runtime is constructed or attached. The Arc allocation header word is
/// copied, not Arc::as_ptr (which addresses the RuntimeState payload).
#[cfg(feature = "jit")]
#[doc(hidden)]
pub fn runtime_shared_identity_word(state: &std::sync::Arc<RuntimeState>) -> usize {
    use std::mem::ManuallyDrop;
    use std::sync::Arc;
    const _: () = assert!(std::mem::size_of::<Option<Runtime>>() == std::mem::size_of::<usize>());
    const _: () =
        assert!(std::mem::size_of::<Option<Arc<RuntimeState>>>() == std::mem::size_of::<usize>());
    const _: () = assert!(std::mem::offset_of!(Runtime, shared) == 0);
    let runtime = Arc::clone(state);
    let held: ManuallyDrop<Option<Arc<RuntimeState>>> =
        ManuallyDrop::new(Some(Arc::clone(&runtime)));
    // SAFETY: the option is one whole word (asserted above). The Runtime
    // source word is its Arc field at offset zero; retain both existing
    // clone/release pairs while copying that exact word.
    let word = unsafe { std::ptr::from_ref(&*held).cast::<usize>().read() };
    drop(ManuallyDrop::into_inner(held));
    word
}

impl FeedbackVec {
    #[inline]
    #[doc(hidden)]
    pub fn slots_ref(&self) -> &OnceLock<Box<[AtomicU64]>> {
        &self.slots
    }
}

impl RuntimeState {
    #[inline]
    #[doc(hidden)]
    pub fn aot_prewarmed_ref(&self) -> &std::sync::atomic::AtomicBool {
        &self.aot_prewarmed
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn aot_retiered_ref(&self) -> &std::sync::atomic::AtomicBool {
        &self.aot_retiered
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[doc(hidden)]
    pub const AOT_RETIERED_OFFSET: usize = core::mem::offset_of!(Self, aot_retiered);
    #[inline]
    #[doc(hidden)]
    pub fn feedback_ref(&self) -> &feedback::SourceFeedback {
        &self.feedback
    }
    #[inline]
    #[doc(hidden)]
    pub fn heat_ref(&self) -> &AtomicU32 {
        &self.heat
    }

    /// Test-support writer for the Tier-0 pin knob (P1-CLASSES-ALL-CRATES:
    /// a test-mode write; the Atomic itself is never handed out). Reached only
    /// through the value fence delegate `test_support::authority`.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_force_interpret_for_test(&self, on: bool) {
        self.force_interpret
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Test-support reader for the Tier-0 pin. Same `Relaxed` ordering as
    /// [`Self::set_force_interpret_for_test`]. The `AtomicBool` stays private.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[inline]
    pub(crate) fn force_interpret_loaded_for_test(&self) -> bool {
        self.force_interpret
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn hof_caller_ref(&self) -> &std::sync::atomic::AtomicU8 {
        &self.hof_caller
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn native_rejected_epoch_ref(&self) -> &AtomicU64 {
        &self.native_rejected_epoch
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn numeric_feedback_consumed_ref(&self) -> &std::sync::atomic::AtomicBool {
        &self.numeric_feedback_consumed
    }
    #[inline]
    #[doc(hidden)]
    pub fn patched_prefix_ref(&self) -> &AtomicU32 {
        &self.patched_prefix
    }
    #[inline]
    #[doc(hidden)]
    pub fn profit_deferred_heat_ref(&self) -> &AtomicU32 {
        &self.profit_deferred_heat
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn reopt_count_ref(&self) -> &std::sync::atomic::AtomicU8 {
        &self.reopt_count
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn reopt_level_ref(&self) -> &std::sync::atomic::AtomicU8 {
        &self.reopt_level
    }
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn t2_reopts_ref(&self) -> &std::sync::atomic::AtomicU8 {
        &self.t2_reopts
    }
}

#[cfg(all(test, feature = "jit"))]
mod nmjit_loop_slot_tests {
    use super::{NmjitLoopSlotProbe, RuntimeState, set_nmjit_loop_slot_word};

    #[test]
    fn probe_lifecycle_ineligible_is_permanent_and_cross_registry_republish_isolates_epochs() {
        // 1. Fresh state is Unclassified -> Compiled(A) -> Republish(B) makes A Stale.
        let rt = RuntimeState::new();
        assert_eq!(
            rt.probe_nmjit_loop_slot(1),
            NmjitLoopSlotProbe::Unclassified
        );
        assert!(unsafe { set_nmjit_loop_slot_word(&rt, 0x1000, 1) });
        assert_eq!(
            rt.probe_nmjit_loop_slot(1),
            NmjitLoopSlotProbe::Compiled(0x1000)
        );
        assert_eq!(rt.probe_nmjit_loop_slot(2), NmjitLoopSlotProbe::Stale);

        // Second registry republishes on the same RuntimeState: epoch 1 becomes Stale.
        assert!(unsafe { set_nmjit_loop_slot_word(&rt, 0x2000, 2) });
        assert_eq!(rt.probe_nmjit_loop_slot(1), NmjitLoopSlotProbe::Stale);
        assert_eq!(
            rt.probe_nmjit_loop_slot(2),
            NmjitLoopSlotProbe::Compiled(0x2000)
        );

        // mark_nmjit_loop_ineligible does not clobber an already-compiled slot.
        rt.mark_nmjit_loop_ineligible();
        assert_eq!(
            rt.probe_nmjit_loop_slot(2),
            NmjitLoopSlotProbe::Compiled(0x2000)
        );

        // 2. Permanent ineligible: once marked, set_nmjit_loop_slot_word returns false
        //    and probe stays Ineligible forever.
        let rt_ineligible = RuntimeState::new();
        rt_ineligible.mark_nmjit_loop_ineligible();
        assert_eq!(
            rt_ineligible.probe_nmjit_loop_slot(1),
            NmjitLoopSlotProbe::Ineligible
        );
        assert!(!unsafe { set_nmjit_loop_slot_word(&rt_ineligible, 0x3000, 1) });
        assert_eq!(
            rt_ineligible.probe_nmjit_loop_slot(1),
            NmjitLoopSlotProbe::Ineligible
        );
    }
}
