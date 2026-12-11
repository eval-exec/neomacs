//! Era-scoped `nmjit` executable code registry with stop-time stack-scan code
//! liveness and stop-bound grace reclamation (`JIT-MODERN-r1` D1, D2; E7-P.1).
//!
//! `NmjitCodeRegistry` owns finalized `nmjit` mappings (straight-line Tier-1
//! scalar/cell leaves AND Slice 3.1 looping kernels with Cranelift `0.134.3`
//! `UserStackMap` + `DeoptDesc` tables) independently of the withdrawn legacy
//! serial JIT cache (`COMPILED` / `OSR_CACHE` / `bg`).
//!
//! **Zero shared `active_calls` entry counter (`D2`):** Multiple admitted
//! parallel owners and Main execute registered code concurrently with NO
//! shared atomic RMW on the entry path. Retiring an entry moves its executable
//! owner out of `active` into `retired` without freeing it. Retired mappings
//! are freed ONLY when the keeper supplies a matching `&mut EraGraceReceipt`
//! (minted exclusively from `&mut AllStopped<'era>`) AND stop-time stack-scan
//! liveness proves no stopped owner's stack contains a frame inside that code
//! object, or when the registry itself is dropped at terminal era teardown.
#[cfg(feature = "jit")]
use super::loop_compiler::{
    CompiledLoopCode, ConsReadOrder, NmjitLoopClassification, NmjitLoopEntry, NmjitLoopPlan,
    classify_nmjit_loop,
};
use super::runtime_v2::{
    DeoptDesc, DirectCallSpec, NmjitLoopExit, NmjitRunOutcome, OwnerRuntimeV2,
};
#[cfg(feature = "jit")]
use super::ssa_compiler::SsaBuildSnapshot;
#[cfg(all(test, feature = "jit"))]
use super::ssa_compiler::{SsaCompileOptions, compile_bytecode_ssa, compile_opt_ssa};
use super::*;
#[cfg(feature = "jit")]
use crate::emacs_core::bytecode::ByteCodeFunction;
#[cfg(feature = "jit")]
use crate::emacs_core::jit::RuntimeStateTieringExt as _;
use neovm_value::tagged::gc::{EraGraceReceipt, HeapIdentity, RendezvousError};
use neovm_value::tagged::value::TaggedValue;
use neovm_value::value::Value;
#[cfg(feature = "jit")]
use neovm_value::value::jit_runtime::NmjitLoopSlotProbe;
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroU64;
#[cfg(feature = "jit")]
use std::sync::atomic::AtomicBool;
#[cfg(all(test, feature = "jit"))]
use std::sync::atomic::AtomicU8;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
#[cfg(feature = "jit")]
use std::sync::{Condvar, OnceLock};

/// Bounded non-blocking capacity of the per-era `nmjit` background compile
/// queue (`Slice 3.2c`).
#[cfg(feature = "jit")]
pub(crate) const NMJIT_BG_QUEUE_CAP: usize = 64;

/// How hot `nmjit` compiles execute (`NEOVM_NMJIT_BG`, `Slice 3.2c`).
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitBgMode {
    /// Compile inline on the calling thread (outside `RunAccess` on parallel
    /// owners). Default under `cfg(test)` so deterministic single-thread tests
    /// do not race a worker thread.
    Sync,
    /// Snapshot under `RunAccess`, enqueue non-blocking to the era's background
    /// compiler worker, and let the mutator continue interpreting until the
    /// worker publishes the compiled leaf. Default in production builds.
    Background,
}

#[cfg(feature = "jit")]
pub(crate) fn nmjit_bg_mode() -> NmjitBgMode {
    static MODE: OnceLock<NmjitBgMode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("NEOVM_NMJIT_BG").ok().as_deref() {
        Some("sync" | "0" | "off" | "false") => NmjitBgMode::Sync,
        Some("on" | "1" | "bg" | "background" | "true") => NmjitBgMode::Background,
        _ => {
            #[cfg(test)]
            {
                NmjitBgMode::Sync
            }
            #[cfg(not(test))]
            {
                NmjitBgMode::Background
            }
        }
    })
}

/// Snapshot of per-era `nmjit` background queue counters (`Slice 3.2c`).
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NmjitBgStats {
    pub(crate) pending: usize,
    pub(crate) completed: usize,
    pub(crate) dropped: usize,
}

#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OsrCacheKey {
    pub(crate) source_id: u64,
    pub(crate) target_pc: u32,
    pub(crate) stack_depth: u16,
}

#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
pub(crate) enum NmjitOsrProbe {
    /// Compiled OSR entry ready to invoke for `(source_id, target_pc, stack_depth)`.
    Compiled(NmjitLoopDispatch),
    /// Background compilation is in flight (or just enqueued); keep interpreting
    /// and retry on a later back-edge wrap.
    Pending,
    /// This `(source_id, target_pc, stack_depth)` is ineligible for OSR; latch
    /// `osr_tried = true` for this frame.
    Ineligible,
}

#[cfg(feature = "jit")]
enum NmjitBgPayload {
    LoopPlan {
        plan: NmjitLoopPlan,
        patched_prefix: usize,
    },
    Ssa(SsaBuildSnapshot),
    Osr {
        key: OsrCacheKey,
        snap: SsaBuildSnapshot,
    },
    /// A `DirectCall`-only leaf for a native Main caller (#45 step 1).
    DirectCall {
        snap: SsaBuildSnapshot,
    },
}

#[cfg(feature = "jit")]
struct NmjitBgJob {
    source_id: u64,
    cons_read_order: ConsReadOrder,
    rt_arc: Option<neovm_value::value::jit_runtime::Runtime>,
    /// Per-function `RuntimeState::redefined_count` snapshot at enqueue time
    /// (`N1`): before installing a background-compiled leaf, the worker checks
    /// that THIS bytecode object was not overwritten by `fset`/`defalias`/
    /// `fmakunbound` while queued, without discarding unrelated functions on
    /// global `Obarray::function_epoch` bumps (e.g. `autoload`/`require`).
    enqueued_redefined_count: u32,
    payload: NmjitBgPayload,
}

// SAFETY: `NmjitBgPayload::Ssa` is 100% pointer-free (`ir::Func` holds only
// `ValueBits(usize)` and integers, never dereferencing Lisp heap pointers).
// `NmjitBgPayload::LoopPlan` is enqueued ONLY after verifying
// `plan.collect_reloc_roots().is_empty()` (only `Slot`/`Fixnum`/immediate
// `NIL`/`T`, zero GC heap pointers), and `Runtime` is `Arc<RuntimeState>`
// (`Send + Sync`, non-GC).
#[cfg(feature = "jit")]
unsafe impl Send for NmjitBgJob {}

#[cfg(feature = "jit")]
struct NmjitBgWorker {
    tx: Option<crossbeam_channel::Sender<NmjitBgJob>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Explicit per-era upper bound on active compiled looping `nmjit` kernels
/// (`JIT-MODERN-r1` Item 3(c) memory-bound policy). When full, the oldest
/// compiled loop is retired for stop-bound grace reclamation.
pub(crate) const MAX_COMPILED_LOOPS: usize = 2048;

/// The most `DirectCall`-only leaves one registry keeps live (#45 step 1).
/// Installing one more evicts the oldest (FIFO, like every other compiled
/// leaf), so a workload that keeps meeting new tiny callees keeps adapting
/// while their executable memory stays bounded. A live cap rather than a
/// lifetime budget: a budget would silently stop compiling in a long session.
#[cfg(feature = "jit")]
pub(crate) const DIRECT_CALL_TARGET_LIVE_CAP: usize = 512;

/// Maximum non-interrupt deopts before a compiled `nmjit` loop is retired and
/// negatively cached so late-deopting functions stop paying native+rerun (`R6`).
#[cfg(feature = "jit")]
pub(crate) const NMJIT_MAX_DEOPTS: u32 = 16;

/// Process-unique monotonic non-zero `u32` dispatch epoch shared across ALL
/// `NmjitCodeRegistry` instances and `retire()` generations (`S2` / `F3`).
///
/// Exhaustion at `u32::MAX` fails closed by returning `0`, which disables
/// per-function slot publication/caching instead of wrapping into a live epoch.
static NEXT_NMJIT_DISPATCH_EPOCH: AtomicU32 = AtomicU32::new(1);

#[inline]
fn alloc_nmjit_dispatch_epoch() -> u32 {
    NEXT_NMJIT_DISPATCH_EPOCH
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            cur.checked_add(1)
        })
        .unwrap_or(0)
}

/// Immutable fast-dispatch descriptor pinned in [`NmjitCodeRegistry`] so Main
/// and parallel owners enter compiled looping kernels with ZERO registry mutex
/// acquisition (`D2` / `S2`).
#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
pub(crate) struct NmjitLoopDispatch {
    entry: NmjitLoopEntry,
    nargs: usize,
    optional_nargs: usize,
    has_rest: bool,
    min_constants_len: usize,
    is_cons_listlen: bool,
    supports_mid_body_deopt: bool,
    inlined_pure_subrs: u16,
    is_direct_call_leaf: bool,
    is_speculative_direct_call_leaf: bool,
    speculative_dc_misses_addr: usize,
    direct_call_specs_addr: usize,
    direct_call_specs_len: usize,
    cons_read_order: ConsReadOrder,
    has_cons_reads: bool,
    id: NmjitLeafId,
}

#[cfg(feature = "jit")]
impl NmjitLoopDispatch {
    #[inline(always)]
    pub(crate) fn cons_read_order(self) -> ConsReadOrder {
        self.cons_read_order
    }

    /// True iff this compiled leaf is valid for a caller requiring `order`:
    /// a leaf that emits ZERO cons reads produces bit-for-bit identical machine
    /// code under `MainPlain` and `OwnerAtomic` and shares lock-free across
    /// Main and parallel owners without recompilation.
    #[inline(always)]
    pub(crate) fn matches_cons_read_order(self, order: ConsReadOrder) -> bool {
        !self.has_cons_reads || self.cons_read_order == order
    }

    #[inline(always)]
    pub(crate) fn entry_addr(self) -> usize {
        self.entry as usize
    }

    #[inline(always)]
    pub(crate) fn nargs(self) -> usize {
        self.nargs
    }

    #[inline(always)]
    pub(crate) fn max_args(self) -> usize {
        if self.has_rest {
            usize::MAX
        } else {
            self.nargs.saturating_add(self.optional_nargs)
        }
    }

    #[inline(always)]
    pub(crate) fn min_constants_len(self) -> usize {
        self.min_constants_len
    }

    #[inline(always)]
    pub(crate) fn is_cons_listlen(self) -> bool {
        self.is_cons_listlen
    }

    #[inline(always)]
    pub(crate) fn supports_mid_body_deopt(self) -> bool {
        self.supports_mid_body_deopt
    }

    #[inline(always)]
    pub(crate) fn inlined_pure_subrs(self) -> u16 {
        self.inlined_pure_subrs
    }

    #[inline(always)]
    pub(crate) fn inlines_sqrt(self) -> bool {
        (self.inlined_pure_subrs & super::runtime_v2::PURE_SUBR_BIT_SQRT) != 0
    }

    /// Invoke a compiled poll-free, call-free leaf directly on Main without
    /// constructing `NmjitPollContext` or cloning registry handles.
    ///
    /// # Safety
    /// Caller must hold `BatonWorldTurn` on Main, `self` must come from a live
    /// registry whose code cannot be reclaimed during this non-GC leaf call,
    /// `rt` must have valid `callee_func`/`callee_constants_ptr`/`world_heap`/
    /// `world_ctx`/`deopt_out`, and `args_ptr` must be valid for `nargs` words.
    #[inline(always)]
    pub(crate) unsafe fn invoke_leaf_raw(
        self,
        rt: &mut OwnerRuntimeV2,
        args_ptr: *const usize,
        nargs: usize,
        out_bits: &mut usize,
    ) -> i32 {
        unsafe {
            (self.entry)(
                rt as *mut OwnerRuntimeV2,
                args_ptr,
                nargs,
                out_bits as *mut usize,
            )
        }
    }

    #[inline(always)]
    pub(crate) fn is_direct_call_leaf(self) -> bool {
        self.is_direct_call_leaf
    }

    #[inline(always)]
    pub(crate) fn is_speculative_direct_call_leaf(self) -> bool {
        self.is_speculative_direct_call_leaf
    }

    /// Lock-free check for whether this speculative `DirectCall` leaf has been
    /// disqualified after repeated `DirectCallSpeculation` deopts (1 relaxed
    /// byte load, zero locks, zero hashing).
    #[inline(always)]
    pub(crate) fn is_speculative_dc_disabled(self) -> bool {
        if self.speculative_dc_misses_addr == 0 {
            return false;
        }
        // SAFETY: `CompiledLoopCode::speculative_dc_misses` is a heap-pinned
        // `Box<AtomicU8>` kept alive by `NmjitCodeRegistry` until stop-bound
        // grace reclamation proves zero live frames and `dispatch_epoch` has
        // invalidated all `NmjitLoopDispatch` copies.
        unsafe {
            (*(self.speculative_dc_misses_addr as *const std::sync::atomic::AtomicU8))
                .load(Ordering::Relaxed)
                >= 2
        }
    }

    #[inline(always)]
    pub(crate) fn has_direct_calls(self) -> bool {
        self.direct_call_specs_len > 0 && self.direct_call_specs_addr != 0
    }

    /// Borrow the pinned [`DirectCallSpec`] slice owned by this compiled code
    /// object (`Slice 3.2c`).
    ///
    /// # Safety
    /// Caller must hold a live execution authority keeping this `dispatch`'s
    /// owning `NmjitCodeRegistry` alive (identical lifetime to `self.entry`).
    #[inline(always)]
    pub(crate) unsafe fn direct_call_specs<'a>(self) -> &'a [DirectCallSpec] {
        if self.direct_call_specs_len == 0 || self.direct_call_specs_addr == 0 {
            &[]
        } else {
            // SAFETY: `CompiledLoopCode::direct_call_specs` is a pinned boxed
            // slice kept alive until stop-bound grace reclamation under
            // `AllStopped`.
            unsafe {
                std::slice::from_raw_parts(
                    self.direct_call_specs_addr as *const DirectCallSpec,
                    self.direct_call_specs_len,
                )
            }
        }
    }

    #[inline(always)]
    pub(crate) fn id(self) -> NmjitLeafId {
        self.id
    }
}

/// Fast-path Bcall classification for open-era bytecode-to-bytecode calls (`S4`).
///
/// Keeps non-`nmjit` callees on the interpreter's `RecentInterpreterCall`
/// cache with zero atomic heat increments and zero out-of-line tier dispatch,
/// while still warming and dispatching eligible `nmjit` candidates.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NmjitBcallProbe {
    /// Function is ineligible in this era; safe to run via
    /// `InterpreterPrepared` AND cache in `RecentInterpreterCall`.
    Ineligible,
    /// Function is a valid `nmjit` candidate whose heat is still below
    /// `hot_threshold()`; heat was incremented inline, run via
    /// `InterpreterPrepared` directly without caching in `RecentInterpreterCall`.
    Warming,
    /// Function is compiled or just reached `hot_threshold()` / `Stale`;
    /// route through `dispatch_bytecode_tier` -> `nmjit`.
    DispatchNmjit,
}

/// Opaque identifier of a compiled `nmjit` code object inside one
/// [`NmjitCodeRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NmjitLeafId(NonZeroU64);

impl NmjitLeafId {
    #[inline]
    pub(crate) const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    #[inline]
    pub(crate) const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Summary returned by [`NmjitCodeRegistry::reclaim_with_grace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NmjitGraceReclaim {
    pub(crate) reclaimed: usize,
    pub(crate) remaining_active: usize,
}

/// Point-in-time counts of active entries, retired entries awaiting grace,
/// and code objects currently marked live by stop-time stack scans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NmjitRegistryStats {
    pub(crate) active: usize,
    pub(crate) retired: usize,
    pub(crate) live_on_stack: usize,
    pub(crate) pinned_anchors: usize,
}

/// Typed refusal from [`NmjitCodeRegistry`] operations.
#[derive(Debug)]
pub(crate) enum NmjitRegistryError {
    Compile(ParallelCompileError),
    Entry(ParallelEntryError),
    Rendezvous(RendezvousError),
    WrongHeap,
    RetiredOrMissing,
    Busy,
    Poisoned,
    Exhausted,
}

impl From<ParallelCompileError> for NmjitRegistryError {
    fn from(error: ParallelCompileError) -> Self {
        Self::Compile(error)
    }
}

impl From<ParallelEntryError> for NmjitRegistryError {
    fn from(error: ParallelEntryError) -> Self {
        Self::Entry(error)
    }
}

enum RegisteredLeaf {
    Scalar(ParallelCompiledCode),
    Cell(ParallelCompiledCellCode),
    #[cfg(feature = "jit")]
    Loop(CompiledLoopCode),
}

struct RetiredEntry {
    id: NmjitLeafId,
    leaf: RegisteredLeaf,
    #[cfg(feature = "jit")]
    handle_idx: Option<usize>,
}

#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LoopSourceKey {
    source_id: u64,
    cons_read_order: ConsReadOrder,
}

#[cfg(not(feature = "jit"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LoopSourceKey {
    source_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopOrderEntry {
    Source(LoopSourceKey),
    #[cfg(feature = "jit")]
    Osr(OsrCacheKey),
    /// A `DirectCall`-only leaf keyed by its template (#45 step 1; see
    /// `RegistryState::direct_call_by_source`).
    #[cfg(feature = "jit")]
    DirectCallTarget(DirectCallSource),
}

/// A compiled template's `source_id` (`RuntimeState::compiled_id`) as the key
/// of its `DirectCall`-only leaf (#45 step 1).
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DirectCallSource(u64);

/// An installed `DirectCall`-only leaf (#45 step 1).
#[cfg(feature = "jit")]
struct DirectCallTargetEntry {
    leaf: NmjitLeafId,
    /// The pinned dispatch handle published in the template's slot.
    handle_ptr: u64,
    /// The `patched_prefix` width the leaf was compiled under: constants at
    /// or past it are baked, so a wider prefix makes the leaf stale (`R7`).
    compiled_prefix: usize,
    /// The template's runtime, so evicting the leaf clears only that slot
    /// instead of re-minting the era-wide dispatch epoch.
    runtime: std::sync::Weak<neovm_value::value::jit_runtime::RuntimeState>,
}

/// Test-only: the next `Sync` `DirectCall` compile on Main fails, as a body
/// the compile cannot make a call- and poll-free leaf would.
#[cfg(all(test, feature = "jit"))]
pub(crate) static FAIL_NEXT_DIRECT_CALL_COMPILE_FOR_TEST: AtomicBool = AtomicBool::new(false);

/// Who installs a `DirectCall`-only leaf (#45 step 1): a background install
/// is dropped once the era is closing.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallOrigin {
    /// Main, compiling in `Sync` mode.
    Main,
    /// The era's background compiler worker.
    BackgroundWorker,
}

/// How [`NmjitCodeRegistry::resolve_direct_call_target`] may obtain a
/// `DirectCall`-only leaf for a native Main caller (#45 step 1).
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirectCallResolve {
    /// Inside a transition (`refresh_after_transition`): bind an installed
    /// leaf (republishing a `Stale` one), never compile.
    BindOnly,
    /// At a native entry: also compile, or queue the compile of, a template
    /// that is not classified yet.
    CompileAtEntry,
}

struct RegistryState {
    next_id: u64,
    active: HashMap<NmjitLeafId, RegisteredLeaf>,
    retired: Vec<RetiredEntry>,
    /// Map from `(source_id, cons_read_order)` (`u64` monotonic template id +
    /// Main plain vs Owner atomic cons-read flavor; never a GC heap pointer or
    /// `Value::bits()`) to its active compiled loop id, pinned fast-dispatch
    /// handle pointer, and compiled `patched_prefix` width (`S2` / Item 6(a) /
    /// `R7` / `#20299` Item 1).
    by_source_id: HashMap<LoopSourceKey, (NmjitLeafId, u64, usize)>,
    /// Unified FIFO eviction order of ALL active compiled loops (both function
    /// entries and Main-side OSR entries), bounded by `max_compiled_loops`
    /// (default [`MAX_COMPILED_LOOPS`]) so total executable code memory stays
    /// strictly bounded per era.
    loop_order: VecDeque<(LoopOrderEntry, NmjitLeafId)>,
    /// Active Main-side OSR compiled entries keyed by `(source_id, target_pc,
    /// stack_depth)` (`Slice 3.3b`). Stored in `active`/`retired` alongside
    /// function entries so `find_loop_by_pc`, `pin_native_anchor`, and
    /// `reclaim_with_grace` protect OSR mappings uniformly.
    #[cfg(feature = "jit")]
    osr_by_key: HashMap<OsrCacheKey, (NmjitLeafId, u64, usize)>,
    /// Negatively cached OSR entries (compile failure or `NMJIT_MAX_DEOPTS`
    /// exceeded). Scoped per `(source_id, target_pc, stack_depth)` so failing
    /// one OSR point never poisons regular function-entry compilation.
    #[cfg(feature = "jit")]
    osr_ineligible: HashSet<OsrCacheKey>,
    /// Active `DirectCall`-only leaves (#45 step 1) keyed by template
    /// template ([`DirectCallTargetEntry`]). Published only
    /// into `RuntimeState::nmjit_direct_call_slot`, which only Main's
    /// `populate_direct_calls` reads, so no interpreter-entry path ever
    /// enters one. Stored in `active`/`retired` and `loop_order` like every
    /// other leaf, so eviction, `pin_native_anchor` and `reclaim_with_grace`
    /// treat them uniformly.
    #[cfg(feature = "jit")]
    direct_call_by_source: HashMap<DirectCallSource, DirectCallTargetEntry>,
    /// [`DIRECT_CALL_TARGET_LIVE_CAP`] (lowered by rows that exercise eviction).
    #[cfg(feature = "jit")]
    direct_call_target_live_cap: usize,
    max_compiled_loops: usize,
    /// Pinned fast-dispatch handles kept allocated across retire/evict until
    /// `reclaim_with_grace(&mut EraGraceReceipt)` (`AllStopped`) proves zero
    /// concurrent lock-free readers can dereference a retired handle pointer;
    /// reclaimed slots are pushed to `free_dispatch_handles` and reused (`N5`).
    #[cfg(feature = "jit")]
    dispatch_handles: Vec<Option<Box<NmjitLoopDispatch>>>,
    #[cfg(feature = "jit")]
    free_dispatch_handles: Vec<usize>,
    #[cfg(feature = "jit")]
    active_handle_idx: HashMap<NmjitLeafId, usize>,
    /// Code IDs observed on any stopped owner's native stack during the
    /// current stop epoch (`D2` stop-time stack-scan liveness). Cleared after
    /// each `reclaim_with_grace` pass.
    live_on_stopped_stacks: HashSet<NmjitLeafId>,
    /// Test-only stack-liveness pin scope (proves retired entries live on a
    /// stopped stack defer reclamation cleanly without poisoning).
    #[cfg(test)]
    test_stack_pins: HashMap<NmjitLeafId, usize>,
}

impl RegistryState {
    fn is_live_on_stack(&self, id: NmjitLeafId) -> bool {
        if self.live_on_stopped_stacks.contains(&id) {
            return true;
        }
        #[cfg(test)]
        if self.test_stack_pins.get(&id).copied().unwrap_or(0) > 0 {
            return true;
        }
        false
    }

    fn live_stack_count(&self) -> usize {
        let mut count = self.live_on_stopped_stacks.len();
        #[cfg(test)]
        {
            for (&id, &n) in &self.test_stack_pins {
                if n > 0 && !self.live_on_stopped_stacks.contains(&id) {
                    count += 1;
                }
            }
        }
        count
    }

    #[cfg(feature = "jit")]
    fn find_loop_by_pc(&self, pc: usize) -> Option<(NmjitLeafId, &CompiledLoopCode)> {
        for (&id, leaf) in &self.active {
            if let RegisteredLeaf::Loop(code) = leaf {
                let (start, end) = code.code_span();
                if pc >= start && pc <= end {
                    return Some((id, code));
                }
            }
        }
        for entry in &self.retired {
            if let RegisteredLeaf::Loop(code) = &entry.leaf {
                let (start, end) = code.code_span();
                if pc >= start && pc <= end {
                    return Some((entry.id, code));
                }
            }
        }
        None
    }

    #[cfg(feature = "jit")]
    fn find_loop_by_id(&self, id: NmjitLeafId) -> Option<&CompiledLoopCode> {
        if let Some(RegisteredLeaf::Loop(code)) = self.active.get(&id) {
            return Some(code);
        }
        for entry in &self.retired {
            if entry.id == id
                && let RegisteredLeaf::Loop(code) = &entry.leaf
            {
                return Some(code);
            }
        }
        None
    }
}

/// Shared interior owned via `Arc` by [`NmjitCodeRegistry`] and its optional
/// background compiler worker thread (`Slice 3.2c`).
///
/// The background worker holds ONLY `Arc<NmjitRegistryCore>` (never
/// `Arc<NmjitCodeRegistry>`), so dropping [`NmjitCodeRegistry`] always runs on
/// the era teardown thread, sets `bg_closing`, closes the queue channel, and
/// joins the worker without any `Arc` cycle or self-join risk.
/// Registered native-frame anchor entry held in `NmjitRegistryCore::pinned_anchors`.
#[derive(Clone)]
enum PinnedAnchorEntry {
    /// Direct pointer to a pinned [`NativeFrameAnchor`] on a mutator's stack.
    Direct(usize),
    /// Pointer to a live activation's pinned `OwnerRuntimeV2::last_native_frame`
    /// (`AtomicUsize`), registered once per activation instead of per call/poll.
    HeadSlot(usize),
    /// Weak handle to Main's era-level pre-pinned anchor-chain head
    /// (`NmjitMainEraCache::main_anchor_head`), registered ONCE per era so Main
    /// activations publish/restore with a single `AtomicUsize::swap`/`store`
    /// and zero mutex locks.
    SharedHeadSlot(std::sync::Weak<AtomicUsize>),
}

impl PinnedAnchorEntry {
    #[inline]
    unsafe fn resolve_addr(&self) -> usize {
        match self {
            Self::Direct(addr) => *addr,
            Self::HeadSlot(slot_addr) => {
                // SAFETY: caller holds `pinned_anchors` lock and guard drops
                // before the owning `OwnerRuntimeV2` stack frame exits.
                let slot = *slot_addr as *const AtomicUsize;
                unsafe { (*slot).load(Ordering::Acquire) }
            }
            Self::SharedHeadSlot(weak) => weak.upgrade().map_or(0, |a| a.load(Ordering::Acquire)),
        }
    }
}

struct NmjitRegistryCore {
    state: Mutex<RegistryState>,
    /// Dedicated lock for live pinned native anchors (`(next_token, entries)`)
    /// so `CallGeneral` / `on_poll` transitions never contend with `state`
    /// (`S4`). Walked at `AllStopped` by `reclaim_with_grace` /
    /// `reclaim_solo_stopped` (`F1`).
    pinned_anchors: Mutex<(u64, Vec<(u64, PinnedAnchorEntry)>)>,
    retired_count: AtomicUsize,
    /// Globally unique monotonic `u32` generation word gating lock-free
    /// per-function `RuntimeState::nmjit_loop_slot` dispatch (`S2` / `F3`).
    /// Re-minted on every `retire()` so retired kernels are never entered from
    /// per-function caches; `0` means exhausted (fail-closed, never matches).
    dispatch_epoch: AtomicU32,
    /// Deduplicates concurrent compiles of the same `source_id` across
    /// parallel owners, Main, and the background compiler worker (`R6` / `S1` /
    /// `Slice 3.2c`).
    #[cfg(feature = "jit")]
    compiling_sources: Mutex<HashSet<LoopSourceKey>>,
    /// Deduplicates concurrent OSR compiles of the same `(source_id, target_pc,
    /// stack_depth)` key (`Slice 3.3b`).
    #[cfg(feature = "jit")]
    compiling_osr_keys: Mutex<HashSet<OsrCacheKey>>,
    /// Set `true` during era teardown before joining the background worker.
    #[cfg(feature = "jit")]
    bg_closing: AtomicBool,
    #[cfg(feature = "jit")]
    bg_pending: AtomicUsize,
    /// Deduplicates background `DirectCall`-target compiles of one template
    /// (#45 step 1).
    #[cfg(feature = "jit")]
    compiling_direct_call_sources: Mutex<HashSet<DirectCallSource>>,
    /// `DirectCall`-only leaves installed (#45 step 1).
    #[cfg(feature = "jit")]
    direct_call_target_installs: AtomicUsize,
    /// `DirectCall`-target compiles Main started (captured and compiled, or
    /// queued) (#45 step 1).
    #[cfg(feature = "jit")]
    direct_call_target_compile_attempts: AtomicUsize,
    /// `DirectCall`-target compiles that ran on Main (`Sync` mode).
    #[cfg(all(test, feature = "jit"))]
    direct_call_target_main_compiles: AtomicUsize,
    /// `DirectCall`-only leaves evicted to stay within
    /// [`DIRECT_CALL_TARGET_LIVE_CAP`].
    #[cfg(feature = "jit")]
    direct_call_target_evictions: AtomicUsize,
    #[cfg(feature = "jit")]
    bg_completed: AtomicUsize,
    #[cfg(feature = "jit")]
    bg_dropped: AtomicUsize,
    #[cfg(feature = "jit")]
    bg_idle_lock: Mutex<()>,
    #[cfg(feature = "jit")]
    bg_idle_cv: Condvar,
    /// Test-only hook invoked inside the compile closure (outside `RunAccess`
    /// on parallel owners, or on the background worker thread) for deterministic
    /// concurrency tests.
    #[cfg(all(test, feature = "jit"))]
    test_compile_hook: Mutex<Option<Box<dyn FnMut(u64) + Send>>>,
    /// Test-only hook run inside `install_direct_call_target` after its
    /// prefix check and before the publication, under the state lock: lets a
    /// row widen `patched_prefix` in exactly the window the publish-lock
    /// re-check closes.
    #[cfg(all(test, feature = "jit"))]
    test_before_direct_publish_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

impl NmjitRegistryCore {
    #[cfg(all(test, feature = "jit"))]
    fn invoke_test_compile_hook(&self, source_id: u64) {
        let hook = self
            .test_compile_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut f) = hook {
            f(source_id);
        }
    }

    #[cfg(feature = "jit")]
    fn evict_oldest_loops_locked(&self, state: &mut RegistryState) -> Option<u32> {
        let mut evicted_any = false;
        let mut evicted_source = false;
        while state.loop_order.len() >= state.max_compiled_loops {
            let Some((entry, old_id)) = state.loop_order.pop_front() else {
                break;
            };
            // A `DirectCall`-only leaf: its own template's slot is cleared
            // instead of re-minting the era-wide epoch
            // (`evict_direct_call_entry_locked`).
            if let LoopOrderEntry::DirectCallTarget(source) = entry {
                self.evict_direct_call_entry_locked(state, source, old_id);
                continue;
            }
            if let Some(old_leaf) = state.active.remove(&old_id) {
                match entry {
                    LoopOrderEntry::Source(old_source_key) => {
                        state.by_source_id.retain(|&sk, (existing_id, _, _)| {
                            !(sk == old_source_key && *existing_id == old_id)
                        });
                        evicted_source = true;
                    }
                    LoopOrderEntry::Osr(old_key) => {
                        state.osr_by_key.retain(|&k, (existing_id, _, _)| {
                            !(k == old_key && *existing_id == old_id)
                        });
                    }
                    LoopOrderEntry::DirectCallTarget(_) => {}
                }
                let old_handle_idx = state.active_handle_idx.remove(&old_id);
                state.retired.push(RetiredEntry {
                    id: old_id,
                    leaf: old_leaf,
                    handle_idx: old_handle_idx,
                });
                evicted_any = true;
            }
        }
        let mut fresh_epoch = None;
        if evicted_source {
            let e = alloc_nmjit_dispatch_epoch();
            self.dispatch_epoch.store(e, Ordering::Release);
            fresh_epoch = Some(e);
        }
        if evicted_any {
            self.retired_count
                .store(state.retired.len(), Ordering::Release);
        }
        fresh_epoch
    }

    /// Allocate a leaf id and a pinned dispatch handle for `compiled` and
    /// insert it into `state.active` (shared by function-entry and
    /// `DirectCall`-target installs). The caller records the source mapping,
    /// the eviction order and the slot publication.
    #[cfg(feature = "jit")]
    fn insert_active_loop_locked(
        state: &mut RegistryState,
        compiled: CompiledLoopCode,
        cons_read_order: ConsReadOrder,
    ) -> Result<(NmjitLoopDispatch, u64), NmjitRegistryError> {
        let id = NonZeroU64::new(state.next_id).ok_or(NmjitRegistryError::Exhausted)?;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or(NmjitRegistryError::Exhausted)?;
        let leaf_id = NmjitLeafId(id);
        // SAFETY: `compiled` is being inserted into `state.active` below and
        // stays alive until stop-bound grace reclamation proves zero live frames.
        let (direct_call_specs_addr, direct_call_specs_len) = compiled.direct_call_specs_raw();
        let dispatch = NmjitLoopDispatch {
            entry: unsafe { compiled.raw_entry() },
            nargs: compiled.nargs(),
            optional_nargs: compiled.optional_nargs(),
            has_rest: compiled.has_rest(),
            min_constants_len: compiled.min_constants_len(),
            is_cons_listlen: compiled.is_cons_listlen(),
            supports_mid_body_deopt: compiled.supports_mid_body_deopt(),
            inlined_pure_subrs: compiled.inlined_pure_subrs(),
            is_direct_call_leaf: compiled.is_direct_call_leaf(),
            is_speculative_direct_call_leaf: compiled.is_speculative_direct_call_leaf(),
            speculative_dc_misses_addr: compiled.speculative_dc_misses_addr(),
            direct_call_specs_addr,
            direct_call_specs_len,
            cons_read_order,
            has_cons_reads: compiled.has_cons_reads(),
            id: leaf_id,
        };
        let boxed = Box::new(dispatch);
        let handle_ptr = std::ptr::from_ref(boxed.as_ref()) as u64;
        let handle_idx = if let Some(idx) = state.free_dispatch_handles.pop() {
            state.dispatch_handles[idx] = Some(boxed);
            idx
        } else {
            let idx = state.dispatch_handles.len();
            state.dispatch_handles.push(Some(boxed));
            idx
        };
        state.active_handle_idx.insert(leaf_id, handle_idx);
        state.active.insert(leaf_id, RegisteredLeaf::Loop(compiled));
        Ok((dispatch, handle_ptr))
    }

    /// Republish an already-installed `DirectCall`-only leaf for `source`
    /// into `rt`'s slot (after an unrelated epoch bump left it `Stale`). A
    /// leaf compiled under a narrower `patched_prefix` than `rt`'s current
    /// one is not republished: it bakes constants that are now per-instance,
    /// so the caller recompiles (and the install retires the narrow leaf).
    #[cfg(feature = "jit")]
    fn republish_direct_call_target(
        &self,
        source: DirectCallSource,
        rt: &neovm_value::value::jit_runtime::RuntimeState,
    ) -> Option<NmjitLoopDispatch> {
        let state = self.state.lock().ok()?;
        let entry = state.direct_call_by_source.get(&source)?;
        if !state.active.contains_key(&entry.leaf) || entry.compiled_prefix < rt.patched_prefix() {
            return None;
        }
        // SAFETY: `self.state` is locked, so `reclaim_with_grace` cannot free
        // the pinned handle behind `handle_ptr`.
        let dispatch = unsafe { *(entry.handle_ptr as *const NmjitLoopDispatch) };
        // A refused publication (a prefix widened under the publish lock, or
        // an `Ineligible` slot) binds nothing.
        Self::publish_direct_call_slot(
            rt,
            entry.handle_ptr,
            self.dispatch_epoch.load(Ordering::Acquire),
            entry.compiled_prefix,
        )
        .then_some(dispatch)
    }

    /// Install a compiled `DirectCall`-only leaf for `source` (#45 step 1),
    /// compiled under `patched_prefix` width `compiled_prefix`, and publish it
    /// into `rt`'s `nmjit_direct_call_slot`. Called on Main (`Sync` mode) or
    /// on the background compiler worker. An already-active entry for the
    /// same template at least as wide is republished and returned instead; a
    /// narrower one is retired first and the new leaf replaces it in the
    /// template's slot (no era-wide epoch bump: the slot is the narrow leaf's
    /// only publication, and a native caller that still binds it re-resolves
    /// at its next transition, `R7`). A leaf compiled under a prefix that has
    /// widened since is discarded, here and again under the publish lock.
    #[cfg(feature = "jit")]
    fn install_direct_call_target(
        &self,
        source: DirectCallSource,
        rt: &neovm_value::value::jit_runtime::Runtime,
        compiled: CompiledLoopCode,
        compiled_prefix: usize,
        origin: InstallOrigin,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)?;
        if origin == InstallOrigin::BackgroundWorker && self.bg_closing.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut epoch = self.dispatch_epoch.load(Ordering::Acquire);
        if matches!(
            rt.probe_nmjit_direct_call_slot(epoch),
            NmjitLoopSlotProbe::Ineligible
        ) || rt.patched_prefix() > compiled_prefix
        {
            return Ok(None);
        }
        if let Some(entry) = state.direct_call_by_source.get(&source)
            && state.active.contains_key(&entry.leaf)
        {
            if entry.compiled_prefix >= compiled_prefix {
                let handle_ptr = entry.handle_ptr;
                // SAFETY: `self.state` is locked, so `reclaim_with_grace`
                // cannot free the pinned handle behind `handle_ptr`.
                let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                let existing_prefix = entry.compiled_prefix;
                return Ok(
                    Self::publish_direct_call_slot(rt, handle_ptr, epoch, existing_prefix)
                        .then_some(dispatch),
                );
            }
            let narrow = entry.leaf;
            let narrow_handle = entry.handle_ptr;
            state.direct_call_by_source.remove(&source);
            rt.clear_nmjit_direct_call_slot_for_retire(narrow_handle);
            if let Some(old_leaf) = state.active.remove(&narrow) {
                state.loop_order.retain(|&(_, id)| id != narrow);
                let old_handle_idx = state.active_handle_idx.remove(&narrow);
                state.retired.push(RetiredEntry {
                    id: narrow,
                    leaf: old_leaf,
                    handle_idx: old_handle_idx,
                });
                self.retired_count
                    .store(state.retired.len(), Ordering::Release);
            }
        }
        if let Some(fresh_epoch) = self.evict_oldest_loops_locked(&mut state) {
            epoch = fresh_epoch;
        }
        self.evict_oldest_direct_call_targets_locked(&mut state);
        let (dispatch, handle_ptr) =
            Self::insert_active_loop_locked(&mut state, compiled, ConsReadOrder::MainPlain)?;
        state.direct_call_by_source.insert(
            source,
            DirectCallTargetEntry {
                leaf: dispatch.id,
                handle_ptr,
                compiled_prefix,
                runtime: Arc::downgrade(rt.shared()),
            },
        );
        state
            .loop_order
            .push_back((LoopOrderEntry::DirectCallTarget(source), dispatch.id));
        self.direct_call_target_installs
            .fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        if let Some(mut hook) = self
            .test_before_direct_publish_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            hook();
        }
        // The leaf stays installed even if the checked publication refuses
        // it (a prefix widened since the check above): the next resolve
        // finds it narrower than the template and recompiles.
        Ok(
            Self::publish_direct_call_slot(rt, handle_ptr, epoch, compiled_prefix)
                .then_some(dispatch),
        )
    }

    /// Retire the `DirectCall`-only leaf `entry` for `source`, evicted for
    /// capacity (not invalidated): only its template's slot is cleared, with
    /// no era-wide epoch bump, so no other compiled leaf goes `Stale`. A
    /// native caller that still binds the leaf keeps running it, unchanged
    /// code, until its next transition re-resolves the entry; a stop (the only
    /// place `reclaim_with_grace` frees code) needs Main at a safepoint, which
    /// is such a transition, and a `DirectCall` leaf is call- and poll-free,
    /// so no stopped stack is ever inside one.
    #[cfg(feature = "jit")]
    fn evict_direct_call_entry_locked(
        &self,
        state: &mut RegistryState,
        source: DirectCallSource,
        leaf_id: NmjitLeafId,
    ) {
        if state
            .direct_call_by_source
            .get(&source)
            .is_some_and(|entry| entry.leaf == leaf_id)
            && let Some(entry) = state.direct_call_by_source.remove(&source)
            && let Some(rt) = entry.runtime.upgrade()
        {
            rt.clear_nmjit_direct_call_slot_for_retire(entry.handle_ptr);
        }
        let Some(old_leaf) = state.active.remove(&leaf_id) else {
            return;
        };
        let handle_idx = state.active_handle_idx.remove(&leaf_id);
        state.retired.push(RetiredEntry {
            id: leaf_id,
            leaf: old_leaf,
            handle_idx,
        });
        self.direct_call_target_evictions
            .fetch_add(1, Ordering::Relaxed);
        self.retired_count
            .store(state.retired.len(), Ordering::Release);
    }

    /// Evict the oldest `DirectCall`-only leaves until one more fits under
    /// [`DIRECT_CALL_TARGET_LIVE_CAP`] (see
    /// [`Self::evict_direct_call_entry_locked`]; a caller that still needs an
    /// evicted leaf recompiles it on its next native entry).
    #[cfg(feature = "jit")]
    fn evict_oldest_direct_call_targets_locked(&self, state: &mut RegistryState) {
        while state.direct_call_by_source.len() >= state.direct_call_target_live_cap {
            let Some(pos) = state
                .loop_order
                .iter()
                .position(|(entry, _)| matches!(entry, LoopOrderEntry::DirectCallTarget(_)))
            else {
                break;
            };
            let Some((LoopOrderEntry::DirectCallTarget(source), old_id)) =
                state.loop_order.remove(pos)
            else {
                break;
            };
            self.evict_direct_call_entry_locked(state, source, old_id);
        }
    }

    #[cfg(feature = "jit")]
    #[must_use]
    fn publish_direct_call_slot(
        rt: &neovm_value::value::jit_runtime::RuntimeState,
        handle_ptr: u64,
        epoch: u32,
        compiled_prefix: usize,
    ) -> bool {
        if epoch == 0 {
            return false;
        }
        // SAFETY: `handle_ptr >= 2` points to a pinned `Box<NmjitLoopDispatch>`
        // owned by `self.state.dispatch_handles` under the live `epoch`.
        unsafe {
            neovm_value::value::jit_runtime::set_nmjit_direct_call_slot_word(
                rt,
                handle_ptr,
                epoch,
                compiled_prefix,
            )
        }
    }

    #[cfg(feature = "jit")]
    fn publish_loop_slot_if_compatible(
        rt: &neovm_value::value::jit_runtime::RuntimeState,
        handle_ptr: u64,
        epoch: u32,
        cons_read_order: ConsReadOrder,
        compiled_prefix: usize,
    ) {
        if epoch == 0 {
            return;
        }
        // Main's lock-free fast slot prioritizes `MainPlain` so shared
        // Main+Owner functions never force Main onto slow-path lookups; pure
        // owner functions still populate the fast slot with `OwnerAtomic`.
        if cons_read_order == ConsReadOrder::OwnerAtomic
            && let NmjitLoopSlotProbe::Compiled(existing_ptr) = rt.probe_nmjit_loop_slot(epoch)
        {
            // SAFETY: seqlock verified `epoch` matches an active handle owned by `self`.
            let existing = unsafe { *(existing_ptr as *const NmjitLoopDispatch) };
            if existing.cons_read_order == ConsReadOrder::MainPlain {
                return;
            }
        }
        // SAFETY: `handle_ptr >= 2` points to a pinned `Box<NmjitLoopDispatch>`
        // owned by `self.state.dispatch_handles`; the publication serializes
        // cross-registry writers internally and refuses a leaf narrower than
        // the template's current `patched_prefix` under the publish lock
        // (`R7`).
        let _ = unsafe {
            neovm_value::value::jit_runtime::set_nmjit_loop_slot_word_for_prefix(
                rt,
                handle_ptr,
                epoch,
                compiled_prefix,
            )
        };
    }

    /// Install a compiled loop leaf under `self.state` lock, enforcing S2/S3/S4
    /// ineligibility + prefix re-checks and bounded FIFO eviction. Shared
    /// identically by inline sync compilation and the background worker.
    #[cfg(feature = "jit")]
    fn install_compiled_loop(
        &self,
        source_id: u64,
        cons_read_order: ConsReadOrder,
        rt_arc: Option<&neovm_value::value::jit_runtime::RuntimeState>,
        compiled: CompiledLoopCode,
        compiled_prefix: usize,
        from_bg_worker: bool,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError> {
        let source_key = LoopSourceKey {
            source_id,
            cons_read_order,
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)?;
        if from_bg_worker && self.bg_closing.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut epoch = self.dispatch_epoch.load(Ordering::Acquire);
        // Re-check permanent ineligibility and dynamic prefix width under the
        // state lock (`S3`/`S4`): discard the compiled leaf if another thread
        // force-marked this source ineligible OR widened `patched_prefix` while
        // we were compiling outside `RunAccess`.
        if let Some(rt) = rt_arc {
            if matches!(
                rt.probe_nmjit_loop_slot(epoch),
                NmjitLoopSlotProbe::Ineligible
            ) {
                return Ok(None);
            }
            if rt.patched_prefix() > compiled_prefix {
                return Ok(None);
            }
        }
        if let Some(&(existing_id, handle_ptr, existing_prefix)) =
            state.by_source_id.get(&source_key)
            && state.active.contains_key(&existing_id)
        {
            if existing_prefix >= compiled_prefix {
                if let Some(rt) = rt_arc {
                    Self::publish_loop_slot_if_compatible(
                        rt,
                        handle_ptr,
                        epoch,
                        cons_read_order,
                        existing_prefix,
                    );
                }
                // SAFETY: `self.state` write lock is held (`state`), preventing
                // `reclaim_with_grace` from freeing any entry in
                // `state.dispatch_handles`, so `handle_ptr` points to a live
                // pinned `Box<NmjitLoopDispatch>`.
                let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                return Ok(Some(dispatch));
            }
            // `note_patched_prefix` widened the dynamic constant prefix (`R7`):
            // retire the stale leaf for stop-bound grace reclamation before
            // installing the freshly compiled leaf.
            state.by_source_id.remove(&source_key);
            if let Some(old_leaf) = state.active.remove(&existing_id) {
                state.loop_order.retain(|&(_, id)| id != existing_id);
                let old_handle_idx = state.active_handle_idx.remove(&existing_id);
                state.retired.push(RetiredEntry {
                    id: existing_id,
                    leaf: old_leaf,
                    handle_idx: old_handle_idx,
                });
                let fresh_epoch = alloc_nmjit_dispatch_epoch();
                self.dispatch_epoch.store(fresh_epoch, Ordering::Release);
                epoch = fresh_epoch;
                self.retired_count
                    .store(state.retired.len(), Ordering::Release);
            }
        }
        // Bounded-memory FIFO eviction (Item 3(c)): retire oldest compiled loop
        // or OSR leaf when at capacity so executable code memory stays bounded
        // per era.
        if let Some(fresh_epoch) = self.evict_oldest_loops_locked(&mut state) {
            epoch = fresh_epoch;
        }

        let (dispatch, handle_ptr) =
            Self::insert_active_loop_locked(&mut state, compiled, cons_read_order)?;
        let leaf_id = dispatch.id;
        state
            .by_source_id
            .insert(source_key, (leaf_id, handle_ptr, compiled_prefix));
        state
            .loop_order
            .push_back((LoopOrderEntry::Source(source_key), leaf_id));
        if let Some(rt) = rt_arc {
            Self::publish_loop_slot_if_compatible(
                rt,
                handle_ptr,
                epoch,
                cons_read_order,
                compiled_prefix,
            );
        }
        Ok(Some(dispatch))
    }

    /// Install a compiled Main-side OSR leaf under `self.state` lock,
    /// enforcing per-key ineligibility, dynamic-prefix freshness, and bounded
    /// FIFO eviction (`Slice 3.3b`). Shared by sync and background OSR compiles.
    #[cfg(feature = "jit")]
    fn install_compiled_osr(
        &self,
        key: OsrCacheKey,
        rt_arc: Option<&neovm_value::value::jit_runtime::RuntimeState>,
        compiled: CompiledLoopCode,
        compiled_prefix: usize,
        from_bg_worker: bool,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)?;
        if from_bg_worker && self.bg_closing.load(Ordering::Acquire) {
            return Ok(None);
        }
        if state.osr_ineligible.contains(&key) {
            return Ok(None);
        }
        if let Some(rt) = rt_arc
            && rt.patched_prefix() > compiled_prefix
        {
            return Ok(None);
        }
        if let Some(&(existing_id, handle_ptr, existing_prefix)) = state.osr_by_key.get(&key)
            && state.active.contains_key(&existing_id)
        {
            if existing_prefix >= compiled_prefix {
                // SAFETY: `self.state` lock is held (`state`), preventing
                // `reclaim_with_grace` from freeing any entry in
                // `state.dispatch_handles`.
                let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                return Ok(Some(dispatch));
            }
            state.osr_by_key.remove(&key);
            if let Some(old_leaf) = state.active.remove(&existing_id) {
                state.loop_order.retain(|&(_, id)| id != existing_id);
                let old_handle_idx = state.active_handle_idx.remove(&existing_id);
                state.retired.push(RetiredEntry {
                    id: existing_id,
                    leaf: old_leaf,
                    handle_idx: old_handle_idx,
                });
                self.retired_count
                    .store(state.retired.len(), Ordering::Release);
            }
        }
        let _ = self.evict_oldest_loops_locked(&mut state);

        let id = NonZeroU64::new(state.next_id).ok_or(NmjitRegistryError::Exhausted)?;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or(NmjitRegistryError::Exhausted)?;
        let leaf_id = NmjitLeafId(id);
        // SAFETY: `compiled` is being inserted into `state.active` below and
        // stays alive until stop-bound grace reclamation proves zero live frames.
        let (direct_call_specs_addr, direct_call_specs_len) = compiled.direct_call_specs_raw();
        let dispatch = NmjitLoopDispatch {
            entry: unsafe { compiled.raw_entry() },
            nargs: compiled.nargs(),
            optional_nargs: compiled.optional_nargs(),
            has_rest: compiled.has_rest(),
            min_constants_len: compiled.min_constants_len(),
            is_cons_listlen: compiled.is_cons_listlen(),
            supports_mid_body_deopt: compiled.supports_mid_body_deopt(),
            inlined_pure_subrs: compiled.inlined_pure_subrs(),
            is_direct_call_leaf: compiled.is_direct_call_leaf(),
            is_speculative_direct_call_leaf: compiled.is_speculative_direct_call_leaf(),
            speculative_dc_misses_addr: compiled.speculative_dc_misses_addr(),
            direct_call_specs_addr,
            direct_call_specs_len,
            cons_read_order: ConsReadOrder::MainPlain,
            has_cons_reads: compiled.has_cons_reads(),
            id: leaf_id,
        };
        let boxed = Box::new(dispatch);
        let handle_ptr = std::ptr::from_ref(boxed.as_ref()) as u64;
        let handle_idx = if let Some(idx) = state.free_dispatch_handles.pop() {
            state.dispatch_handles[idx] = Some(boxed);
            idx
        } else {
            let idx = state.dispatch_handles.len();
            state.dispatch_handles.push(Some(boxed));
            idx
        };
        state.active_handle_idx.insert(leaf_id, handle_idx);
        state.active.insert(leaf_id, RegisteredLeaf::Loop(compiled));
        state
            .osr_by_key
            .insert(key, (leaf_id, handle_ptr, compiled_prefix));
        state
            .loop_order
            .push_back((LoopOrderEntry::Osr(key), leaf_id));
        Ok(Some(dispatch))
    }

    /// Background half of `compile_direct_call_target_on_main` (#45 step 1):
    /// compile the snapshot, and install it if it is a call- and poll-free
    /// leaf (the install re-checks the template's `patched_prefix`);
    /// otherwise record the template, absorbingly, as not a `DirectCall`
    /// target.
    #[cfg(feature = "jit")]
    fn finish_bg_direct_call(
        core: &NmjitRegistryCore,
        source: DirectCallSource,
        rt_arc: Option<neovm_value::value::jit_runtime::Runtime>,
        snap: SsaBuildSnapshot,
    ) {
        let Some(rt) = rt_arc else {
            return;
        };
        let compiled_prefix = snap.dynamic_prefix;
        let compiled = snap
            .compile_with_order(ConsReadOrder::MainPlain)
            .ok()
            .filter(CompiledLoopCode::is_direct_call_leaf);
        let Some(compiled) = compiled else {
            rt.force_mark_nmjit_direct_call_ineligible();
            return;
        };
        if core.bg_closing.load(Ordering::Acquire) {
            return;
        }
        if core
            .install_direct_call_target(
                source,
                &rt,
                compiled,
                compiled_prefix,
                InstallOrigin::BackgroundWorker,
            )
            .is_ok_and(|installed| installed.is_some())
        {
            core.bg_completed.fetch_add(1, Ordering::Release);
        }
    }

    #[cfg(feature = "jit")]
    fn run_bg_worker_loop(
        core: Arc<NmjitRegistryCore>,
        rx: crossbeam_channel::Receiver<NmjitBgJob>,
    ) {
        struct BgJobFinishGuard<'a> {
            core: &'a NmjitRegistryCore,
            source_key: LoopSourceKey,
            osr_key: Option<OsrCacheKey>,
            direct_call: Option<DirectCallSource>,
        }
        impl Drop for BgJobFinishGuard<'_> {
            fn drop(&mut self) {
                if let Some(source) = self.direct_call {
                    self.core
                        .compiling_direct_call_sources
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&source);
                } else if let Some(key) = self.osr_key {
                    self.core
                        .compiling_osr_keys
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                } else {
                    self.core
                        .compiling_sources
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&self.source_key);
                }
                let prev = self.core.bg_pending.fetch_sub(1, Ordering::AcqRel);
                if prev <= 1 {
                    let _lock = self
                        .core
                        .bg_idle_lock
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    self.core.bg_idle_cv.notify_all();
                }
            }
        }

        while let Ok(job) = rx.recv() {
            let osr_key = match &job.payload {
                NmjitBgPayload::Osr { key, .. } => Some(*key),
                NmjitBgPayload::LoopPlan { .. }
                | NmjitBgPayload::Ssa(_)
                | NmjitBgPayload::DirectCall { .. } => None,
            };
            let direct_call = matches!(job.payload, NmjitBgPayload::DirectCall { .. })
                .then_some(DirectCallSource(job.source_id));
            let cons_read_order = job.cons_read_order;
            let _guard = BgJobFinishGuard {
                core: &core,
                source_key: LoopSourceKey {
                    source_id: job.source_id,
                    cons_read_order,
                },
                osr_key,
                direct_call,
            };
            if core.bg_closing.load(Ordering::Acquire) {
                continue;
            }
            #[cfg(test)]
            core.invoke_test_compile_hook(job.source_id);
            if core.bg_closing.load(Ordering::Acquire) {
                continue;
            }
            let result = match job.payload {
                // A `DirectCall`-only leaf installs through its own path.
                NmjitBgPayload::DirectCall { snap } => {
                    Self::finish_bg_direct_call(
                        &core,
                        DirectCallSource(job.source_id),
                        job.rt_arc,
                        snap,
                    );
                    continue;
                }
                NmjitBgPayload::LoopPlan {
                    plan,
                    patched_prefix,
                } => CompiledLoopCode::compile_with_order(&plan, cons_read_order)
                    .map(|code| (code, patched_prefix, false)),
                NmjitBgPayload::Ssa(snap) => {
                    let prefix = snap.dynamic_prefix;
                    snap.compile_with_order(cons_read_order)
                        .map(|code| (code, prefix, true))
                }
                NmjitBgPayload::Osr { snap, .. } => {
                    let prefix = snap.dynamic_prefix;
                    snap.compile_with_order(ConsReadOrder::MainPlain)
                        .map(|code| (code, prefix, true))
                }
            };
            match result {
                Ok((code, prefix, mark_feedback_consumed)) => {
                    if core.bg_closing.load(Ordering::Acquire) {
                        continue;
                    }
                    // `N1`: if `fset` / `defalias` / `fmakunbound` overwrote THIS
                    // bytecode function's symbol cell while this compile was
                    // queued, discard the stale leaf without installing it into
                    // a `MAX_COMPILED_LOOPS` slot. Unrelated `autoload`/`defun`/
                    // `fset` on other symbols never discard this compile.
                    if let Some(rt) = job.rt_arc.as_deref()
                        && rt.redefined_count() != job.enqueued_redefined_count
                    {
                        if osr_key.is_some() {
                            rt.heat_ref().store(0, Ordering::Relaxed);
                        }
                        continue;
                    }
                    if mark_feedback_consumed && let Some(rt) = job.rt_arc.as_deref() {
                        rt.note_numeric_feedback_consumed();
                    }
                    let installed = if let Some(key) = osr_key {
                        core.install_compiled_osr(key, job.rt_arc.as_deref(), code, prefix, true)
                    } else {
                        core.install_compiled_loop(
                            job.source_id,
                            cons_read_order,
                            job.rt_arc.as_deref(),
                            code,
                            prefix,
                            true,
                        )
                    };
                    if installed.is_ok_and(|opt| opt.is_some()) {
                        core.bg_completed.fetch_add(1, Ordering::Release);
                    }
                }
                Err(_) => {
                    if let Some(key) = osr_key {
                        if let Ok(mut state) = core.state.lock() {
                            state.osr_ineligible.insert(key);
                        }
                    } else if let Some(rt) = job.rt_arc.as_deref() {
                        rt.mark_nmjit_loop_ineligible();
                    }
                }
            }
        }
    }
}

/// Era-scoped owner of compiled `nmjit` code mappings.
///
/// Automatically `Send + Sync`: all `Send` executable owners reside inside
/// `Mutex<RegistryState>`. Readers copy finalized immutable entry pointers
/// under a lock-free seqlock (zero shared atomic RMW `active_calls` counter);
/// retired mappings stay alive until stop-bound [`EraGraceReceipt`] AND
/// stop-time stack-scan liveness prove zero frames remain on any stopped stack.
pub(crate) struct NmjitCodeRegistry {
    heap: HeapIdentity,
    core: Arc<NmjitRegistryCore>,
    /// Lazily spawned per-era background compiler worker (`Slice 3.2c`).
    #[cfg(feature = "jit")]
    bg_worker: Mutex<Option<NmjitBgWorker>>,
    /// Test-only per-registry background mode override (`0 = default`, `1 = Sync`,
    /// `2 = Background`) so parallel unit tests never race a process-global knob.
    #[cfg(all(test, feature = "jit"))]
    bg_mode_override: AtomicU8,
}

impl Drop for NmjitCodeRegistry {
    fn drop(&mut self) {
        #[cfg(feature = "jit")]
        self.shutdown_bg_worker();
    }
}

static_assertions::assert_impl_all!(NmjitCodeRegistry: Send, Sync);
static_assertions::assert_not_impl_any!(NmjitCodeRegistry: Clone, Copy);

impl NmjitCodeRegistry {
    /// Create a fresh registry bound to the GEN1 heap proved by `quiescent`.
    pub(crate) fn new(quiescent: &Gen1Admission<'_>) -> Self {
        Self::for_era_heap(quiescent.heap_identity())
    }

    /// Create a fresh era-scoped registry bound to an admitted era's GEN1 heap
    /// (called by `KeeperEra::new`, which holds a real `&ParallelHeapEra`).
    pub(crate) fn for_era_heap(heap: HeapIdentity) -> Self {
        let initial_epoch = alloc_nmjit_dispatch_epoch();
        Self {
            heap,
            core: Arc::new(NmjitRegistryCore {
                state: Mutex::new(RegistryState {
                    next_id: 1,
                    active: HashMap::new(),
                    retired: Vec::new(),
                    by_source_id: HashMap::new(),
                    loop_order: VecDeque::new(),
                    #[cfg(feature = "jit")]
                    osr_by_key: HashMap::new(),
                    #[cfg(feature = "jit")]
                    osr_ineligible: HashSet::new(),
                    #[cfg(feature = "jit")]
                    direct_call_by_source: HashMap::new(),
                    #[cfg(feature = "jit")]
                    direct_call_target_live_cap: DIRECT_CALL_TARGET_LIVE_CAP,
                    max_compiled_loops: MAX_COMPILED_LOOPS,
                    #[cfg(feature = "jit")]
                    dispatch_handles: Vec::new(),
                    #[cfg(feature = "jit")]
                    free_dispatch_handles: Vec::new(),
                    #[cfg(feature = "jit")]
                    active_handle_idx: HashMap::new(),
                    live_on_stopped_stacks: HashSet::new(),
                    #[cfg(test)]
                    test_stack_pins: HashMap::new(),
                }),
                pinned_anchors: Mutex::new((1, Vec::new())),
                retired_count: AtomicUsize::new(0),
                dispatch_epoch: AtomicU32::new(initial_epoch),
                #[cfg(feature = "jit")]
                compiling_sources: Mutex::new(HashSet::new()),
                #[cfg(feature = "jit")]
                compiling_osr_keys: Mutex::new(HashSet::new()),
                #[cfg(feature = "jit")]
                bg_closing: AtomicBool::new(false),
                #[cfg(feature = "jit")]
                bg_pending: AtomicUsize::new(0),
                #[cfg(feature = "jit")]
                compiling_direct_call_sources: Mutex::new(HashSet::new()),
                #[cfg(feature = "jit")]
                direct_call_target_installs: AtomicUsize::new(0),
                #[cfg(feature = "jit")]
                direct_call_target_compile_attempts: AtomicUsize::new(0),
                #[cfg(all(test, feature = "jit"))]
                direct_call_target_main_compiles: AtomicUsize::new(0),
                #[cfg(feature = "jit")]
                direct_call_target_evictions: AtomicUsize::new(0),
                #[cfg(feature = "jit")]
                bg_completed: AtomicUsize::new(0),
                #[cfg(feature = "jit")]
                bg_dropped: AtomicUsize::new(0),
                #[cfg(feature = "jit")]
                bg_idle_lock: Mutex::new(()),
                #[cfg(feature = "jit")]
                bg_idle_cv: Condvar::new(),
                #[cfg(all(test, feature = "jit"))]
                test_compile_hook: Mutex::new(None),
                #[cfg(all(test, feature = "jit"))]
                test_before_direct_publish_hook: Mutex::new(None),
            }),
            #[cfg(feature = "jit")]
            bg_worker: Mutex::new(None),
            #[cfg(all(test, feature = "jit"))]
            bg_mode_override: AtomicU8::new(0),
        }
    }

    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn effective_bg_mode(&self) -> NmjitBgMode {
        #[cfg(test)]
        match self.bg_mode_override.load(Ordering::Acquire) {
            1 => return NmjitBgMode::Sync,
            2 => return NmjitBgMode::Background,
            _ => {}
        }
        nmjit_bg_mode()
    }

    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn set_bg_mode_for_test(&self, mode: NmjitBgMode) {
        let code = match mode {
            NmjitBgMode::Sync => 1,
            NmjitBgMode::Background => 2,
        };
        self.bg_mode_override.store(code, Ordering::Release);
    }

    #[cfg(feature = "jit")]
    pub(crate) fn bg_stats(&self) -> NmjitBgStats {
        NmjitBgStats {
            pending: self.core.bg_pending.load(Ordering::Acquire),
            completed: self.core.bg_completed.load(Ordering::Acquire),
            dropped: self.core.bg_dropped.load(Ordering::Acquire),
        }
    }

    /// Wait until all currently queued background compile jobs finish (used by
    /// tests and diagnostics; never called on hot mutator paths).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn drain_bg_queue(&self) {
        let mut guard = self
            .core
            .bg_idle_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while self.core.bg_pending.load(Ordering::Acquire) > 0 {
            guard = self
                .core
                .bg_idle_cv
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Shut down and join the era's background compiler worker thread (called
    /// automatically on [`Drop`] and safe to invoke idempotently on era close).
    #[cfg(feature = "jit")]
    pub(crate) fn shutdown_bg_worker(&self) {
        self.core.bg_closing.store(true, Ordering::Release);
        let worker = self
            .bg_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut worker) = worker {
            drop(worker.tx.take());
            if let Some(handle) = worker.handle.take()
                && handle.thread().id() != std::thread::current().id()
            {
                let _ = handle.join();
            }
        }
    }

    #[cfg(feature = "jit")]
    fn submit_bg_job(&self, job: NmjitBgJob) -> bool {
        if self.core.bg_closing.load(Ordering::Acquire) {
            return false;
        }
        let mut slot = self.bg_worker.lock().unwrap_or_else(|e| e.into_inner());
        if self.core.bg_closing.load(Ordering::Acquire) {
            return false;
        }
        if slot.is_none() {
            let (tx, rx) = crossbeam_channel::bounded::<NmjitBgJob>(NMJIT_BG_QUEUE_CAP);
            let core = Arc::clone(&self.core);
            match std::thread::Builder::new()
                .name("neomacs-nmjit-bg".into())
                .spawn(move || NmjitRegistryCore::run_bg_worker_loop(core, rx))
            {
                Ok(handle) => {
                    *slot = Some(NmjitBgWorker {
                        tx: Some(tx),
                        handle: Some(handle),
                    });
                }
                Err(_) => {
                    self.core.bg_dropped.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
            }
        }
        let Some(tx) = slot.as_ref().and_then(|w| w.tx.as_ref()) else {
            self.core.bg_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        // Increment `bg_pending` BEFORE `try_send` so `drain_bg_queue` never
        // observes `0` while a submitted job is still queued or running.
        self.core.bg_pending.fetch_add(1, Ordering::AcqRel);
        match tx.try_send(job) {
            Ok(()) => true,
            Err(_) => {
                let prev = self.core.bg_pending.fetch_sub(1, Ordering::AcqRel);
                if prev <= 1 {
                    let _lock = self
                        .core
                        .bg_idle_lock
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    self.core.bg_idle_cv.notify_all();
                }
                self.core.bg_dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Current lock-free dispatch epoch for per-function `nmjit_loop_slot`
    /// lookups (`S2`).
    #[inline(always)]
    pub(crate) fn dispatch_epoch(&self) -> u32 {
        self.core.dispatch_epoch.load(Ordering::Acquire)
    }

    /// Record a `DirectCallSpeculation` deopt (a speculative `DirectCall` leaf
    /// reached a cold `Op::Call*` while `in_direct_call_leaf != 0`). After 2
    /// misses, disqualifies `leaf_id` from speculative `DirectCall` binding
    /// (without retiring the leaf for normal calls) and bumps `dispatch_epoch`.
    #[cfg(feature = "jit")]
    #[cold]
    pub(crate) fn record_speculative_dc_miss(&self, leaf_id: NmjitLeafId) {
        let disabled_now = {
            let state = self.core.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .find_loop_by_id(leaf_id)
                .is_some_and(CompiledLoopCode::record_speculative_dc_miss)
        };
        if disabled_now {
            let next = alloc_nmjit_dispatch_epoch();
            if next != 0 {
                self.core.dispatch_epoch.store(next, Ordering::Release);
            }
        }
    }

    /// Lock-free check for whether any retired `nmjit` code awaits stop-bound
    /// grace reclamation (`B18`).
    #[inline]
    pub(crate) fn has_retired(&self) -> bool {
        self.core.retired_count.load(Ordering::Acquire) > 0
    }

    #[inline]
    pub(crate) fn heap_identity(&self) -> HeapIdentity {
        self.heap
    }

    fn try_read_state(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        match self.core.state.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::WouldBlock) => Err(NmjitRegistryError::Busy),
            Err(TryLockError::Poisoned(_)) => Err(NmjitRegistryError::Poisoned),
        }
    }

    fn try_write_state(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        self.try_read_state()
    }

    fn read_state_blocking(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        self.core
            .state
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)
    }

    fn write_state_blocking(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        self.core
            .state
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)
    }

    fn insert_leaf(&self, leaf: RegisteredLeaf) -> Result<NmjitLeafId, NmjitRegistryError> {
        let mut state = self.write_state_blocking()?;
        let id = NonZeroU64::new(state.next_id).ok_or(NmjitRegistryError::Exhausted)?;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or(NmjitRegistryError::Exhausted)?;
        let leaf_id = NmjitLeafId(id);
        state.active.insert(leaf_id, leaf);
        Ok(leaf_id)
    }

    /// Compile and register a straight-line Tier-1 scalar leaf kernel.
    /// Returns `Err(Compile(BackendUnavailable))` when built without `jit`.
    pub(crate) fn compile_scalar(
        &self,
        quiescent: &Gen1Admission<'_>,
        program: ScalarProgram,
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        if quiescent.heap_identity() != self.heap {
            return Err(NmjitRegistryError::WrongHeap);
        }
        let compiled = ParallelCompiledCode::compile(quiescent, program)?;
        self.insert_leaf(RegisteredLeaf::Scalar(compiled))
    }

    /// Compile and register a bounded Tier-1 symbol-cell leaf kernel.
    /// Returns `Err(Compile(BackendUnavailable))` when built without `jit`.
    pub(crate) fn compile_cell(
        &self,
        quiescent: &Gen1Admission<'_>,
        read: CellRead,
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        if quiescent.heap_identity() != self.heap {
            return Err(NmjitRegistryError::WrongHeap);
        }
        let compiled = ParallelCompiledCellCode::compile(quiescent, read)?;
        self.insert_leaf(RegisteredLeaf::Cell(compiled))
    }

    /// Test-only: compile and register a scalar leaf inside an already-open
    /// live era without constructing a separate pre-era `Gen1Admission`.
    #[cfg(test)]
    pub(crate) fn compile_scalar_for_era_test(
        &self,
        program: ScalarProgram,
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        #[cfg(feature = "jit")]
        {
            let native = native::NativeCompiledCode::compile(EntryPlan::Scalar(program))?;
            self.insert_leaf(RegisteredLeaf::Scalar(ParallelCompiledCode { native }))
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = program;
            Err(NmjitRegistryError::Compile(
                ParallelCompileError::BackendUnavailable,
            ))
        }
    }

    /// Compile and register a Slice 3.1 looping `nmjit` kernel from an explicit
    /// [`NmjitLoopPlan`].
    #[cfg(feature = "jit")]
    pub(crate) fn compile_loop_plan(
        &self,
        plan: &NmjitLoopPlan,
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        let compiled = CompiledLoopCode::compile(plan)?;
        self.insert_leaf(RegisteredLeaf::Loop(compiled))
    }

    /// Lock-free hot lookup + cold heat-gated compile/publish for Slice 3.1
    /// looping `nmjit` kernels (`S2` / `D2` / `Q6`).
    ///
    /// - Ineligible bytecode templates hit the per-template negative cache in
    ///   ONE `Acquire` load (zero registry mutex, zero heat bump, zero re-classify).
    /// - Compiled loop templates hit the per-template dispatch slot in THREE
    ///   `Acquire` loads (seqlock `meta1 -> slot -> meta2`, zero registry mutex,
    ///   zero atomic RMW).
    /// - Unclassified templates accumulate call heat (plus loop-wrap heat via
    ///   `note_loop_work`) and compile only once `heat >= hot_threshold()`
    ///   (default `1000`, honoring `NEOVM_JIT_THRESHOLD`).
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn lookup_or_compile_loop_fast(
        &self,
        bc: &ByteCodeFunction,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError> {
        self.lookup_or_compile_loop_fast_with_decode(
            bc,
            false,
            ConsReadOrder::OwnerAtomic,
            None,
            |f| Ok(f()),
        )
    }

    /// Parallel-owner variant of [`Self::lookup_or_compile_loop_fast`]: on the
    /// cold compile slow path, captures a pointer-free compile input under
    /// `RunAccess` and invokes `run_compile` so the owner can run Cranelift
    /// compilation completely outside `RunAccess` (`Mode::NativeStopped`,
    /// zero STW blocking; `R6`).
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn lookup_or_compile_loop_fast_outside_run_access<F>(
        &self,
        bc: &ByteCodeFunction,
        run_compile: F,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError>
    where
        F: FnOnce(
            &mut dyn FnMut() -> Result<CompiledLoopCode, ParallelCompileError>,
        )
            -> Result<Result<CompiledLoopCode, ParallelCompileError>, RendezvousError>,
    {
        self.lookup_or_compile_loop_fast_with_decode(
            bc,
            false,
            ConsReadOrder::OwnerAtomic,
            None,
            run_compile,
        )
    }

    /// Main-thread entry point allowing lazy `.elc` opcode decoding on the cold
    /// compile slow path, plus an optional `(function_epoch_word_ptr, epoch)`
    /// guard (`N1`) for background publication.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn lookup_or_compile_loop_fast_on_main(
        &self,
        bc: &ByteCodeFunction,
        enqueued_function_epoch: Option<(usize, u64)>,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError> {
        self.lookup_or_compile_loop_fast_with_decode(
            bc,
            true,
            ConsReadOrder::MainPlain,
            enqueued_function_epoch,
            |f| Ok(f()),
        )
    }

    /// Main-thread OSR lookup/compile keyed by `(source_id, target_pc,
    /// stack_depth)` (`Slice 3.3b`).
    ///
    /// Never writes to `RuntimeState::nmjit_loop_slot` (which is reserved for
    /// function-entry calls) and never marks the whole function ineligible when
    /// one OSR point fails to compile or exceeds `NMJIT_MAX_DEOPTS`.
    #[cfg(feature = "jit")]
    pub(crate) fn lookup_or_compile_osr_on_main(
        &self,
        bc: &ByteCodeFunction,
        target_pc: usize,
        stack_depth: usize,
        enqueued_function_epoch: Option<(usize, u64)>,
    ) -> Result<NmjitOsrProbe, NmjitRegistryError> {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt as _;
        struct OsrInFlightGuard<'a> {
            set: &'a Mutex<HashSet<OsrCacheKey>>,
            key: OsrCacheKey,
        }
        impl Drop for OsrInFlightGuard<'_> {
            fn drop(&mut self) {
                self.set
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&self.key);
            }
        }

        if target_pc > u32::MAX as usize || stack_depth > u16::MAX as usize {
            return Ok(NmjitOsrProbe::Ineligible);
        }
        if crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc).is_none() {
            let _ = bc.executable_ops();
        }
        let rt_arc = bc.runtime();
        let source_id = bc.jit_runtime().compiled_id_or_assign();
        let cur_patched_prefix = bc.jit_runtime().patched_prefix();
        let key = OsrCacheKey {
            source_id,
            target_pc: target_pc as u32,
            stack_depth: stack_depth as u16,
        };
        {
            let state = self.read_state_blocking()?;
            if state.osr_ineligible.contains(&key) {
                return Ok(NmjitOsrProbe::Ineligible);
            }
            if let Some(&(existing_id, handle_ptr, compiled_prefix)) = state.osr_by_key.get(&key)
                && state.active.contains_key(&existing_id)
                && compiled_prefix >= cur_patched_prefix
            {
                // SAFETY: `self.core.state` lock is held (`state`), preventing
                // `reclaim_with_grace` from freeing any entry in
                // `state.dispatch_handles`.
                let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                return Ok(NmjitOsrProbe::Compiled(dispatch));
            }
        }
        let ops_len = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
            .map_or(0, |ops| ops.len());
        if let Some(rt) = rt_arc.as_deref()
            && let Some(ops) =
                crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
        {
            let Some(required) = nmjit_required_osr_tier_threshold(
                ops,
                bc.constants().as_slice(),
                cur_patched_prefix,
            ) else {
                if let Ok(mut state) = self.write_state_blocking() {
                    state.osr_ineligible.insert(key);
                }
                return Ok(NmjitOsrProbe::Ineligible);
            };
            let cur_heat = rt.heat_ref().load(Ordering::Relaxed);
            if cur_heat < required {
                rt.profit_deferred_heat_ref()
                    .fetch_max(required, Ordering::Relaxed);
                return Ok(NmjitOsrProbe::Pending);
            }
        }
        {
            let bg_mode = self.effective_bg_mode() == NmjitBgMode::Background
                && !self.core.bg_closing.load(Ordering::Acquire);
            let mut in_flight = self
                .core
                .compiling_osr_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if in_flight.contains(&key)
                || (bg_mode && in_flight.iter().any(|k| k.source_id == source_id))
            {
                return Ok(NmjitOsrProbe::Pending);
            }
            if bg_mode
                && self.core.bg_pending.load(Ordering::Relaxed) > 0
                && self
                    .core
                    .compiling_sources
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&LoopSourceKey {
                        source_id,
                        cons_read_order: ConsReadOrder::MainPlain,
                    })
            {
                return Ok(NmjitOsrProbe::Pending);
            }
            in_flight.insert(key);
        }
        let in_flight_guard = OsrInFlightGuard {
            set: &self.core.compiling_osr_keys,
            key,
        };
        let feedback: Vec<crate::emacs_core::jit::NumericFeedback> = (0..ops_len)
            .map(|pc| bc.jit_runtime().numeric_feedback(pc))
            .collect();
        let snapshot = match SsaBuildSnapshot::capture_osr(bc, target_pc, stack_depth, &feedback) {
            Ok(snap) => snap,
            Err(_) => {
                if let Ok(mut state) = self.write_state_blocking() {
                    state.osr_ineligible.insert(key);
                }
                return Ok(NmjitOsrProbe::Ineligible);
            }
        };
        if self.effective_bg_mode() == NmjitBgMode::Background
            && !self.core.bg_closing.load(Ordering::Acquire)
        {
            let enqueued_redefined_count = rt_arc.as_deref().map_or(0, |rt| rt.redefined_count());
            let job = NmjitBgJob {
                source_id,
                cons_read_order: ConsReadOrder::MainPlain,
                rt_arc: rt_arc.clone(),
                enqueued_redefined_count,
                payload: NmjitBgPayload::Osr {
                    key,
                    snap: snapshot,
                },
            };
            if self.submit_bg_job(job) {
                // Ownership of the `compiling_osr_keys` slot transfers to
                // `BgJobFinishGuard` on the background worker.
                std::mem::forget(in_flight_guard);
            } else if let Some(rt) = rt_arc.as_deref() {
                // Queue-full backoff: reset heat to 0 so Main waits a full warm
                // window instead of re-capturing `SsaBuildSnapshot::capture_osr`
                // on every 256 back-edges while the 64-slot bg queue drains.
                rt.heat_ref().store(0, Ordering::Relaxed);
            }
            return Ok(NmjitOsrProbe::Pending);
        }
        #[cfg(test)]
        self.core.invoke_test_compile_hook(source_id);
        let snap_prefix = snapshot.dynamic_prefix;
        let compiled = match snapshot.compile() {
            Ok(code) => {
                if let Some(rt) = rt_arc.as_deref() {
                    rt.note_numeric_feedback_consumed();
                }
                code
            }
            Err(_) => {
                if let Ok(mut state) = self.write_state_blocking() {
                    state.osr_ineligible.insert(key);
                }
                return Ok(NmjitOsrProbe::Ineligible);
            }
        };
        let _keep_in_flight = in_flight_guard;
        match self.core.install_compiled_osr(
            key,
            rt_arc.as_deref(),
            compiled,
            snap_prefix,
            false,
        )? {
            Some(dispatch) => Ok(NmjitOsrProbe::Compiled(dispatch)),
            None => Ok(NmjitOsrProbe::Ineligible),
        }
    }

    /// True if `id` is still in `state.active` (not retired or reclaimed).
    /// Used on the cold `!maybe_quit_hot_ok()` pre-entry path to prove a
    /// previously probed `NmjitLoopDispatch` was not retired and reclaimed by
    /// Lisp running inside `maybe_quit()` before native code pinned its anchor.
    #[cfg(feature = "jit")]
    pub(crate) fn is_leaf_active(&self, id: NmjitLeafId) -> bool {
        self.read_state_blocking()
            .is_ok_and(|state| state.active.contains_key(&id))
    }

    /// True if an active compiled OSR entry is currently cached for `(bc,
    /// target_pc, stack_depth)` and has not been negatively cached.
    #[cfg(feature = "jit")]
    pub(crate) fn is_osr_entry_cached(
        &self,
        bc: &ByteCodeFunction,
        target_pc: usize,
        stack_depth: usize,
    ) -> bool {
        if target_pc > u32::MAX as usize || stack_depth > u16::MAX as usize {
            return false;
        }
        let Some(source_id) = bc.runtime().as_ref().and_then(|rt| rt.compiled_id()) else {
            return false;
        };
        let key = OsrCacheKey {
            source_id,
            target_pc: target_pc as u32,
            stack_depth: stack_depth as u16,
        };
        let Ok(state) = self.read_state_blocking() else {
            return false;
        };
        if state.osr_ineligible.contains(&key) {
            return false;
        }
        state
            .osr_by_key
            .get(&key)
            .is_some_and(|&(id, _, _)| state.active.contains_key(&id))
    }

    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn swap_dispatch_epoch_for_test(&self, new_epoch: u32) -> u32 {
        self.core.dispatch_epoch.swap(new_epoch, Ordering::AcqRel)
    }

    /// Cold open-era Bcall probe (`S4`): classifies non-candidates as
    /// [`NmjitBcallProbe::Ineligible`] on Call 1 (memoizing `INELIGIBLE` on
    /// both `LazyGnuCode::nmjit_ssa_memo` and `RuntimeState::nmjit_loop_slot`
    /// so polymorphic mixes hit in 1 byte load on `LazyGnuCode` with zero
    /// registry probes and zero atomic heat increments), warms eligible
    /// candidates, and routes hot / compiled candidates to
    /// `dispatch_bytecode_tier`.
    #[cfg(feature = "jit")]
    pub(crate) fn probe_bcall_tier(&self, bc: &ByteCodeFunction) -> NmjitBcallProbe {
        let Some(rt) = bc.runtime().as_deref() else {
            bc.mark_nmjit_ssa_ineligible_memo();
            return NmjitBcallProbe::Ineligible;
        };
        if rt.is_nmjit_loop_ineligible_relaxed() {
            bc.mark_nmjit_ssa_ineligible_memo();
            return NmjitBcallProbe::Ineligible;
        }
        let epoch = self.core.dispatch_epoch.load(Ordering::Acquire);
        if epoch != 0 {
            match rt.probe_nmjit_loop_slot(epoch) {
                NmjitLoopSlotProbe::Ineligible => {
                    bc.mark_nmjit_ssa_ineligible_memo();
                    return NmjitBcallProbe::Ineligible;
                }
                NmjitLoopSlotProbe::Compiled(_) => return NmjitBcallProbe::DispatchNmjit,
                NmjitLoopSlotProbe::Stale => {
                    let Some(thresh) = nmjit_effective_tier_threshold(bc, rt) else {
                        bc.mark_nmjit_ssa_ineligible_memo();
                        rt.mark_nmjit_loop_ineligible();
                        return NmjitBcallProbe::Ineligible;
                    };
                    if rt.heat_ref().load(Ordering::Relaxed) < thresh {
                        let next = rt
                            .heat_ref()
                            .fetch_add(1, Ordering::Relaxed)
                            .saturating_add(1);
                        if next < thresh {
                            return NmjitBcallProbe::Warming;
                        }
                    }
                    return NmjitBcallProbe::DispatchNmjit;
                }
                NmjitLoopSlotProbe::Unclassified => {}
            }
        }
        if !bc.is_nmjit_ssa_candidate_memo() {
            if !bytecode_ssa_candidate_quick(bc) {
                bc.mark_nmjit_ssa_ineligible_memo();
                rt.mark_nmjit_loop_ineligible();
                return NmjitBcallProbe::Ineligible;
            }
            if crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc).is_some() {
                bc.mark_nmjit_ssa_candidate_memo();
            }
        }
        let Some(thresh) = nmjit_effective_tier_threshold(bc, rt) else {
            bc.mark_nmjit_ssa_ineligible_memo();
            rt.mark_nmjit_loop_ineligible();
            return NmjitBcallProbe::Ineligible;
        };
        let prev = rt.heat_ref().load(Ordering::Relaxed);
        let next = if prev < u32::MAX {
            rt.heat_ref()
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1)
        } else {
            u32::MAX
        };
        if next < thresh {
            NmjitBcallProbe::Warming
        } else {
            NmjitBcallProbe::DispatchNmjit
        }
    }

    #[cfg(feature = "jit")]
    #[inline(always)]
    fn lookup_or_compile_loop_fast_with_decode<F>(
        &self,
        bc: &ByteCodeFunction,
        allow_decode: bool,
        cons_read_order: ConsReadOrder,
        enqueued_function_epoch: Option<(usize, u64)>,
        run_compile: F,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError>
    where
        F: FnOnce(
            &mut dyn FnMut() -> Result<CompiledLoopCode, ParallelCompileError>,
        )
            -> Result<Result<CompiledLoopCode, ParallelCompileError>, RendezvousError>,
    {
        if let Some(rt) = bc.runtime().as_deref()
            && rt.is_nmjit_loop_ineligible_relaxed()
        {
            bc.mark_nmjit_ssa_ineligible_memo();
            return Ok(None);
        }
        let epoch = self.core.dispatch_epoch.load(Ordering::Acquire);
        if epoch != 0
            && let Some(rt) = bc.runtime().as_deref()
        {
            match rt.probe_nmjit_loop_slot(epoch) {
                NmjitLoopSlotProbe::Ineligible => {
                    bc.mark_nmjit_ssa_ineligible_memo();
                    return Ok(None);
                }
                NmjitLoopSlotProbe::Compiled(ptr) => {
                    // SAFETY: `probe_nmjit_loop_slot` verified the seqlock
                    // `nmjit_loop_meta` matched `epoch` both before and after
                    // reading `ptr`, proving `ptr` points to a live pinned
                    // `Box<NmjitLoopDispatch>` in `self.state.dispatch_handles`.
                    // `reclaim_with_grace` frees retired handles only inside
                    // `AllStopped` after retirement/eviction bumped
                    // `dispatch_epoch` (and a running reader blocks
                    // `AllStopped`), so `ptr` stays valid for this read.
                    let dispatch = unsafe { *(ptr as *const NmjitLoopDispatch) };
                    if dispatch.matches_cons_read_order(cons_read_order) {
                        return Ok(Some(dispatch));
                    }
                    // Fast slot carries the other cons-reading flavor (e.g.
                    // `MainPlain` when an owner needs `OwnerAtomic` for a
                    // cons-reading function); resolve/compile our flavor in
                    // `by_source_id`.
                }
                NmjitLoopSlotProbe::Unclassified => {
                    if !bc.is_nmjit_ssa_candidate_memo() {
                        if !bytecode_ssa_candidate_quick(bc) {
                            bc.mark_nmjit_ssa_ineligible_memo();
                            rt.mark_nmjit_loop_ineligible();
                            return Ok(None);
                        }
                        if crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
                            .is_some()
                        {
                            bc.mark_nmjit_ssa_candidate_memo();
                        }
                    }
                    let Some(thresh) = nmjit_effective_tier_threshold(bc, rt) else {
                        bc.mark_nmjit_ssa_ineligible_memo();
                        rt.mark_nmjit_loop_ineligible();
                        return Ok(None);
                    };
                    let prev = rt.heat_ref().load(Ordering::Relaxed);
                    let next = if prev < u32::MAX {
                        rt.heat_ref()
                            .fetch_add(1, Ordering::Relaxed)
                            .saturating_add(1)
                    } else {
                        u32::MAX
                    };
                    if next < thresh {
                        return Ok(None);
                    }
                }
                NmjitLoopSlotProbe::Stale => {}
            }
        }
        self.compile_or_publish_loop_slow(
            bc,
            allow_decode,
            cons_read_order,
            enqueued_function_epoch,
            run_compile,
        )
    }

    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    fn compile_or_publish_loop_slow<F>(
        &self,
        bc: &ByteCodeFunction,
        allow_decode: bool,
        cons_read_order: ConsReadOrder,
        enqueued_function_epoch: Option<(usize, u64)>,
        run_compile: F,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError>
    where
        F: FnOnce(
            &mut dyn FnMut() -> Result<CompiledLoopCode, ParallelCompileError>,
        )
            -> Result<Result<CompiledLoopCode, ParallelCompileError>, RendezvousError>,
    {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt as _;
        /// RAII guard removing `(source_id, cons_read_order)` from
        /// `compiling_sources` on every exit (success, error, or panic).
        struct InFlightGuard<'a> {
            set: &'a Mutex<HashSet<LoopSourceKey>>,
            source_key: LoopSourceKey,
        }
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                let mut s = self.set.lock().unwrap_or_else(|e| e.into_inner());
                s.remove(&self.source_key);
            }
        }

        // Respect Q6 heat threshold (size-scaled & deferred) even when
        // `bc.runtime()` was previously `Stale` or when `dispatch_epoch == 0`.
        if let Some(rt) = bc.runtime().as_deref() {
            let Some(thresh) = nmjit_effective_tier_threshold(bc, rt) else {
                bc.mark_nmjit_ssa_ineligible_memo();
                rt.mark_nmjit_loop_ineligible();
                return Ok(None);
            };
            let cur_heat = rt.heat_ref().load(Ordering::Relaxed);
            if cur_heat < thresh {
                return Ok(None);
            }
            // `S4`: If a background compile is already in flight for this
            // `(source_id, cons_read_order)`, bail out BEFORE re-running
            // `classify_nmjit_loop`, `bytecode_ssa_candidate_quick`, or locking
            // `state`.
            if self.core.bg_pending.load(Ordering::Relaxed) > 0 {
                let sid = rt.compiled_id_word();
                if sid != 0
                    && self
                        .core
                        .compiling_sources
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&LoopSourceKey {
                            source_id: sid,
                            cons_read_order,
                        })
                {
                    return Ok(None);
                }
            }
        }
        let (plan_opt, try_ssa) = match classify_nmjit_loop(bc) {
            NmjitLoopClassification::Eligible(plan) => (Some(plan), false),
            NmjitLoopClassification::NotYetDecoded => {
                if !allow_decode {
                    return Ok(None);
                }
                let _ = bc.executable_ops();
                match classify_nmjit_loop(bc) {
                    NmjitLoopClassification::Eligible(plan) => (Some(plan), false),
                    NmjitLoopClassification::NotYetDecoded => return Ok(None),
                    NmjitLoopClassification::Ineligible => (None, bytecode_ssa_candidate_quick(bc)),
                }
            }
            NmjitLoopClassification::Ineligible => (None, bytecode_ssa_candidate_quick(bc)),
        };
        if plan_opt.is_none() && !try_ssa {
            bc.mark_nmjit_ssa_ineligible_memo();
            if let Some(rt) = bc.runtime().as_deref() {
                rt.mark_nmjit_loop_ineligible();
            }
            return Ok(None);
        }
        // Now that lazy `.elc` ops are decoded, enforce size-scaled and
        // call-heavy deferred tier-up thresholds (matching legacy JIT's
        // `SIZE_UNIT`, `MAX_TIER_OPS`, and `PROFIT_DEFER_FACTOR`) so call-heavy
        // Org/Magit/font-lock bodies don't saturate `neomacs-nmjit-bg`.
        if plan_opt.is_none()
            && let Some(rt) = bc.runtime().as_deref()
            && let Some(ops) =
                crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
        {
            let dyn_prefix = rt.patched_prefix_ref().load(Ordering::Relaxed) as usize;
            let Some(required) =
                nmjit_required_tier_threshold(ops, bc.constants().as_slice(), dyn_prefix)
            else {
                bc.mark_nmjit_ssa_ineligible_memo();
                rt.mark_nmjit_loop_ineligible();
                return Ok(None);
            };
            let cur_heat = rt.heat_ref().load(Ordering::Relaxed);
            if cur_heat < required {
                rt.profit_deferred_heat_ref()
                    .fetch_max(required, Ordering::Relaxed);
                return Ok(None);
            }
        }
        if allow_decode && let Some(ref plan) = plan_opt {
            let _ = bc.lazy_iterative_admission(plan.nargs());
        }
        // Key by monotonic per-template `RuntimeState::compiled_id` (`u64`),
        // NEVER by GC heap address (`func_val.bits()`). Clone the non-GC
        // `Arc<RuntimeState>` and `Option<Arc<LazyGnuCode>>` BEFORE
        // `run_compile` so we never dereference `&bc` after `run_compile`
        // (which may have parked in `Mode::NativeStopped` across a moving GC).
        let rt_arc = bc.runtime();
        let lazy_arc = bc.lazy_gnu_code().clone();
        let source_id = bc.jit_runtime().compiled_id_or_assign();
        let source_key = LoopSourceKey {
            source_id,
            cons_read_order,
        };
        let cur_patched_prefix = bc.jit_runtime().patched_prefix();
        {
            let state = self.read_state_blocking()?;
            let other_order = match cons_read_order {
                ConsReadOrder::MainPlain => ConsReadOrder::OwnerAtomic,
                ConsReadOrder::OwnerAtomic => ConsReadOrder::MainPlain,
            };
            let other_key = LoopSourceKey {
                source_id,
                cons_read_order: other_order,
            };
            let matched = state
                .by_source_id
                .get(&source_key)
                .copied()
                .filter(|&(existing_id, _, compiled_prefix)| {
                    state.active.contains_key(&existing_id) && compiled_prefix >= cur_patched_prefix
                })
                .map(|(_, handle_ptr, compiled_prefix)| {
                    // SAFETY: `self.core.state` lock is held (`state`),
                    // preventing `reclaim_with_grace` from freeing any entry
                    // in `state.dispatch_handles`.
                    let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                    (handle_ptr, dispatch, compiled_prefix)
                })
                .or_else(|| {
                    let &(existing_id, handle_ptr, compiled_prefix) =
                        state.by_source_id.get(&other_key)?;
                    if !state.active.contains_key(&existing_id)
                        || compiled_prefix < cur_patched_prefix
                    {
                        return None;
                    }
                    // SAFETY: `self.core.state` lock is held (`state`),
                    // preventing `reclaim_with_grace` from freeing any entry
                    // in `state.dispatch_handles`.
                    let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                    (!dispatch.has_cons_reads).then_some((handle_ptr, dispatch, compiled_prefix))
                });
            if let Some((handle_ptr, dispatch, compiled_prefix)) = matched {
                let epoch = self.core.dispatch_epoch.load(Ordering::Acquire);
                if let Some(rt) = rt_arc.as_deref() {
                    NmjitRegistryCore::publish_loop_slot_if_compatible(
                        rt,
                        handle_ptr,
                        epoch,
                        dispatch.cons_read_order,
                        compiled_prefix,
                    );
                }
                return Ok(Some(dispatch));
            }
        }
        // Non-blocking compile deduplication (`S1`): NEVER block on another
        // thread's compile. If `(source_id, cons_read_order)` is already in
        // flight, immediately return `Ok(None)` so this caller runs the
        // bytecode VM for this call while the single winner compiles and
        // publishes.
        {
            let mut in_flight = self
                .core
                .compiling_sources
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !in_flight.insert(source_key) {
                return Ok(None);
            }
        }
        let in_flight_guard = InFlightGuard {
            set: &self.core.compiling_sources,
            source_key,
        };

        // Heat-gated non-blocking background compile queue (`Slice 3.2c`):
        // capture the GC-independent payload synchronously under `RunAccess`
        // (zero Cranelift work on the mutator), submit non-blocking to the
        // era's background compiler worker, and immediately return `Ok(None)`
        // so the mutator interprets with zero compile pause until published.
        if self.effective_bg_mode() == NmjitBgMode::Background
            && !self.core.bg_closing.load(Ordering::Acquire)
            && plan_opt
                .as_ref()
                .is_none_or(|p| p.collect_reloc_roots().is_empty())
        {
            let payload = if let Some(plan) = plan_opt {
                NmjitBgPayload::LoopPlan {
                    plan,
                    patched_prefix: cur_patched_prefix,
                }
            } else {
                let ops_len =
                    crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
                        .map_or(0, |ops| ops.len());
                let feedback: Vec<crate::emacs_core::jit::NumericFeedback> = (0..ops_len)
                    .map(|pc| bc.jit_runtime().numeric_feedback(pc))
                    .collect();
                match SsaBuildSnapshot::capture(bc, &feedback) {
                    Ok(snap) => NmjitBgPayload::Ssa(snap),
                    Err(_) => {
                        if let Some(rt) = rt_arc.as_deref() {
                            rt.mark_nmjit_loop_ineligible();
                        }
                        return Ok(None);
                    }
                }
            };
            let enqueued_redefined_count = rt_arc.as_deref().map_or(0, |rt| rt.redefined_count());
            let job = NmjitBgJob {
                source_id,
                cons_read_order,
                rt_arc: rt_arc.clone(),
                enqueued_redefined_count,
                payload,
            };
            if self.submit_bg_job(job) {
                // Ownership of the `compiling_sources` slot transfers to
                // `BgJobFinishGuard` on the background worker.
                std::mem::forget(in_flight_guard);
            } else if let Some(rt) = rt_arc.as_deref() {
                // `S4` queue-full backoff: reset heat to 0 so Main does not
                // re-capture `SsaBuildSnapshot` on every subsequent call while
                // the 64-slot background queue drains.
                rt.heat_ref().store(0, Ordering::Relaxed);
            }
            return Ok(None);
        }

        let (compiled, compiled_prefix) = if let Some(plan) = plan_opt {
            let mut plan_cell = Some(plan);
            let mut work = || {
                #[cfg(test)]
                self.core.invoke_test_compile_hook(source_id);
                let p = plan_cell.take().expect("compile work invoked once");
                CompiledLoopCode::compile_with_order(&p, cons_read_order)
            };
            let code = match run_compile(&mut work) {
                Ok(Ok(code)) => code,
                Ok(Err(e)) => return Err(NmjitRegistryError::Compile(e)),
                // Fail-closed (`S1`): never swallow a `RendezvousError` (e.g.
                // failed `leave_native` leaving an owner `NativeStopped`).
                Err(err) => return Err(NmjitRegistryError::Rendezvous(err)),
            };
            (code, cur_patched_prefix)
        } else {
            // Capture a GC-independent `SsaBuildSnapshot` (including live
            // `NumericFeedback` and optional epoch-guarded `sqrt` sites) while
            // holding `RunAccess`, then run the `opt` passes + Cranelift
            // codegen inside `run_compile` (which parks parallel owners in
            // `Mode::NativeStopped` so STW never waits on Cranelift; `R6`).
            let ops_len = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
                .map_or(0, |ops| ops.len());
            let feedback: Vec<crate::emacs_core::jit::NumericFeedback> = (0..ops_len)
                .map(|pc| bc.jit_runtime().numeric_feedback(pc))
                .collect();
            let snapshot = match SsaBuildSnapshot::capture(bc, &feedback) {
                Ok(snap) => snap,
                Err(_) => {
                    if let Some(rt) = rt_arc.as_deref() {
                        rt.mark_nmjit_loop_ineligible();
                        if rt.is_nmjit_loop_ineligible_relaxed()
                            && let Some(lazy) = lazy_arc.as_deref()
                        {
                            lazy.set_nmjit_ssa_ineligible();
                        }
                    }
                    return Ok(None);
                }
            };
            let snap_prefix = snapshot.dynamic_prefix;
            let mut snap_cell = Some(snapshot);
            let mut work = || {
                #[cfg(test)]
                self.core.invoke_test_compile_hook(source_id);
                let snap = snap_cell.take().expect("ssa compile work invoked once");
                snap.compile_with_order(cons_read_order)
            };
            let code = match run_compile(&mut work) {
                Ok(Ok(code)) => {
                    if let Some(rt) = rt_arc.as_deref() {
                        rt.note_numeric_feedback_consumed();
                    }
                    code
                }
                Ok(Err(_)) => {
                    if let Some(rt) = rt_arc.as_deref() {
                        rt.mark_nmjit_loop_ineligible();
                        if rt.is_nmjit_loop_ineligible_relaxed()
                            && let Some(lazy) = lazy_arc.as_deref()
                        {
                            lazy.set_nmjit_ssa_ineligible();
                        }
                    }
                    return Ok(None);
                }
                // Fail-closed (`S1`): propagate `RendezvousError` directly so
                // an owner never interprets while `NativeStopped`.
                Err(err) => return Err(NmjitRegistryError::Rendezvous(err)),
            };
            (code, snap_prefix)
        };
        let _keep_in_flight = in_flight_guard;
        self.core.install_compiled_loop(
            source_id,
            cons_read_order,
            rt_arc.as_deref(),
            compiled,
            compiled_prefix,
            false,
        )
    }

    /// Retire any compiled `nmjit` loop entry associated with `bc` (called on
    /// `fset` / `defalias` redefinition when replacing a previous bytecode
    /// function). Clears `bc`'s per-template dispatch slot via the ABA-free
    /// seqlock clear and moves the mapping to `retired` for stop-bound grace
    /// reclamation. Returns `true` if an active entry was retired.
    #[cfg(feature = "jit")]
    pub(crate) fn retire_for_bytecode(&self, bc: &ByteCodeFunction) -> bool {
        let Some(source_id) = bc.runtime().as_ref().and_then(|rt| rt.compiled_id()) else {
            return false;
        };
        let Ok(mut state) = self.write_state_blocking() else {
            return false;
        };
        let mut retired_any = false;
        for cons_read_order in [ConsReadOrder::MainPlain, ConsReadOrder::OwnerAtomic] {
            let source_key = LoopSourceKey {
                source_id,
                cons_read_order,
            };
            if let Some((leaf_id, handle_ptr, _)) = state.by_source_id.remove(&source_key)
                && let Some(leaf) = state.active.remove(&leaf_id)
            {
                state.loop_order.retain(|&(_, id)| id != leaf_id);
                if let Some(rt) = bc.runtime().as_deref() {
                    rt.clear_nmjit_loop_slot_for_retire(handle_ptr);
                }
                self.core
                    .dispatch_epoch
                    .store(alloc_nmjit_dispatch_epoch(), Ordering::Release);
                let handle_idx = state.active_handle_idx.remove(&leaf_id);
                state.retired.push(RetiredEntry {
                    id: leaf_id,
                    leaf,
                    handle_idx,
                });
                retired_any = true;
            }
        }
        if let Some(entry) = state
            .direct_call_by_source
            .remove(&DirectCallSource(source_id))
            && let Some(leaf) = state.active.remove(&entry.leaf)
        {
            let leaf_id = entry.leaf;
            state.loop_order.retain(|&(_, id)| id != leaf_id);
            if let Some(rt) = bc.runtime().as_deref() {
                rt.clear_nmjit_direct_call_slot_for_retire(entry.handle_ptr);
            }
            // The cleared slot was the leaf's only publication: no era-wide
            // epoch bump (a bound caller re-resolves at its next transition).
            let handle_idx = state.active_handle_idx.remove(&leaf_id);
            state.retired.push(RetiredEntry {
                id: leaf_id,
                leaf,
                handle_idx,
            });
            retired_any = true;
        }
        let osr_keys: Vec<OsrCacheKey> = state
            .osr_by_key
            .keys()
            .copied()
            .filter(|k| k.source_id == source_id)
            .collect();
        for key in osr_keys {
            if let Some((leaf_id, _, _)) = state.osr_by_key.remove(&key)
                && let Some(leaf) = state.active.remove(&leaf_id)
            {
                state.loop_order.retain(|&(_, id)| id != leaf_id);
                let handle_idx = state.active_handle_idx.remove(&leaf_id);
                state.retired.push(RetiredEntry {
                    id: leaf_id,
                    leaf,
                    handle_idx,
                });
                retired_any = true;
            }
        }
        state.osr_ineligible.retain(|k| k.source_id != source_id);
        if retired_any {
            self.core
                .retired_count
                .store(state.retired.len(), Ordering::Release);
        }
        retired_any
    }

    /// A bound `DirectCall` site's leaf `leaf_id` exited with a non-resumable
    /// `Fallback` (#45 step 1). Counted toward [`NMJIT_MAX_DEOPTS`] only when
    /// the leaf is `bc`'s `DirectCall`-only entry, which then retires as for
    /// a resumable deopt; a loop leaf keeps the interpreter-entry rule, which
    /// does not count `Fallback`, so its loop slot and SSA memo are never
    /// condemned from here.
    #[cfg(feature = "jit")]
    pub(crate) fn record_direct_call_fallback(
        &self,
        leaf_id: NmjitLeafId,
        bc: &ByteCodeFunction,
    ) -> bool {
        let Some(source_id) = bc.runtime().as_ref().and_then(|rt| rt.compiled_id()) else {
            return false;
        };
        let is_direct_call_only = self.read_state_blocking().is_ok_and(|state| {
            state
                .direct_call_by_source
                .get(&DirectCallSource(source_id))
                .is_some_and(|entry| entry.leaf == leaf_id)
        });
        is_direct_call_only && self.record_deopt_and_maybe_retire(leaf_id, bc)
    }

    /// Record a real runtime deopt on `leaf_id`; once the leaf reaches
    /// [`NMJIT_MAX_DEOPTS`], permanently mark `bc`'s slot ineligible FIRST and
    /// then retire ONLY this source's leaf (per-source retirement, WITHOUT
    /// re-minting the era-wide `dispatch_epoch`, so every other compiled
    /// function stays on its lock-free fast path; `R6` / `S4`).
    ///
    /// For OSR entries (`Slice 3.3b`), marks ONLY that `(source_id, target_pc,
    /// stack_depth)` key ineligible and retires ONLY that OSR leaf without
    /// poisoning regular function-entry compilation.
    #[cfg(feature = "jit")]
    pub(crate) fn record_deopt_and_maybe_retire(
        &self,
        leaf_id: NmjitLeafId,
        bc: &ByteCodeFunction,
    ) -> bool {
        let (count, osr_entry) = {
            let Ok(state) = self.read_state_blocking() else {
                return false;
            };
            match state.active.get(&leaf_id) {
                Some(RegisteredLeaf::Loop(code)) => (code.record_deopt(), code.osr_entry()),
                _ => return false,
            }
        };
        if count >= NMJIT_MAX_DEOPTS {
            if let Some((target_pc, stack_depth)) = osr_entry {
                let Some(source_id) = bc.runtime().as_ref().and_then(|rt| rt.compiled_id()) else {
                    return false;
                };
                let key = OsrCacheKey {
                    source_id,
                    target_pc,
                    stack_depth,
                };
                let Ok(mut state) = self.write_state_blocking() else {
                    return false;
                };
                state.osr_ineligible.insert(key);
                let Some((cur_leaf_id, _, _)) = state.osr_by_key.remove(&key) else {
                    return false;
                };
                let Some(leaf) = state.active.remove(&cur_leaf_id) else {
                    return false;
                };
                state.loop_order.retain(|&(_, id)| id != cur_leaf_id);
                let handle_idx = state.active_handle_idx.remove(&cur_leaf_id);
                state.retired.push(RetiredEntry {
                    id: cur_leaf_id,
                    leaf,
                    handle_idx,
                });
                self.core
                    .retired_count
                    .store(state.retired.len(), Ordering::Release);
                return true;
            }
            // A `DirectCall`-only leaf (#45 step 1) is published in its
            // template's `nmjit_direct_call_slot`, not through `by_source_id`:
            // close that slot FIRST (absorbing, no era-wide epoch bump, `S4`)
            // and retire only that entry. The interpreter's `nmjit_loop_slot`
            // verdict and the template's SSA memo are not this leaf's.
            if let Some(rt) = bc.runtime().as_deref()
                && let Some(source_id) = rt.compiled_id()
            {
                let Ok(mut state) = self.write_state_blocking() else {
                    return false;
                };
                let source = DirectCallSource(source_id);
                if state
                    .direct_call_by_source
                    .get(&source)
                    .is_some_and(|entry| entry.leaf == leaf_id)
                {
                    rt.force_mark_nmjit_direct_call_ineligible();
                    state.direct_call_by_source.remove(&source);
                    if let Some(leaf) = state.active.remove(&leaf_id) {
                        state.loop_order.retain(|&(_, id)| id != leaf_id);
                        let handle_idx = state.active_handle_idx.remove(&leaf_id);
                        state.retired.push(RetiredEntry {
                            id: leaf_id,
                            leaf,
                            handle_idx,
                        });
                        self.core
                            .retired_count
                            .store(state.retired.len(), Ordering::Release);
                    }
                    return true;
                }
            }
            // 1. Force-mark `bc`'s per-template slot and `LazyGnuCode` memo
            //    absorbing `INELIGIBLE` FIRST so no concurrent reader can enter
            //    or recompile it (`S4`).
            bc.mark_nmjit_ssa_ineligible_memo();
            if let Some(rt) = bc.runtime().as_deref() {
                rt.force_mark_nmjit_loop_ineligible();
            }
            // 2. Retire ONLY this source's active leaf under `state` without
            //    bumping `self.dispatch_epoch`: `force_mark_nmjit_loop_ineligible`
            //    already closed this slot's lock-free fast path, and any
            //    in-flight reader blocks `AllStopped` until after it finishes
            //    reading `dispatch_handles`.
            let Some(source_id) = bc.runtime().as_ref().and_then(|rt| rt.compiled_id()) else {
                return false;
            };
            let Ok(mut state) = self.write_state_blocking() else {
                return false;
            };
            let mut retired_any = false;
            for cons_read_order in [ConsReadOrder::MainPlain, ConsReadOrder::OwnerAtomic] {
                let source_key = LoopSourceKey {
                    source_id,
                    cons_read_order,
                };
                if let Some((cur_leaf_id, _, _)) = state.by_source_id.remove(&source_key)
                    && let Some(leaf) = state.active.remove(&cur_leaf_id)
                {
                    state.loop_order.retain(|&(_, id)| id != cur_leaf_id);
                    let handle_idx = state.active_handle_idx.remove(&cur_leaf_id);
                    state.retired.push(RetiredEntry {
                        id: cur_leaf_id,
                        leaf,
                        handle_idx,
                    });
                    retired_any = true;
                }
            }
            if !retired_any {
                return false;
            }
            self.core
                .retired_count
                .store(state.retired.len(), Ordering::Release);
            return true;
        }
        false
    }

    /// Test-only: run `hook` once inside the next `DirectCall` install, after
    /// its prefix check and before its publication.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn set_test_before_direct_publish_hook(&self, hook: Box<dyn FnMut() + Send>) {
        *self
            .core
            .test_before_direct_publish_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Test-only: install `compiled` as `bc`'s `DirectCall`-only leaf, as a
    /// `Sync` compile on Main would (rows that need a leaf shape the bytecode
    /// compiler does not produce, such as a frameless guard).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn install_direct_call_target_for_test(
        &self,
        bc: &ByteCodeFunction,
        compiled: CompiledLoopCode,
    ) -> Option<NmjitLoopDispatch> {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt as _;
        let rt = bc.runtime().as_ref()?;
        let source = DirectCallSource(bc.jit_runtime().compiled_id_or_assign());
        self.core
            .install_direct_call_target(source, rt, compiled, 0, InstallOrigin::Main)
            .ok()
            .flatten()
    }

    /// Test-only: install a callback invoked inside the compile closure (outside
    /// `RunAccess` on parallel owners) for deterministic concurrency tests.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn set_test_compile_hook(&self, hook: Option<Box<dyn FnMut(u64) + Send>>) {
        *self
            .core
            .test_compile_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// Test-only: hold `source_id` in `compiling_sources` to simulate another
    /// thread mid-compile for non-blocking loser tests (`S1`).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn insert_in_flight_for_test(&self, source_id: u64) {
        let mut set = self
            .core
            .compiling_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.insert(LoopSourceKey {
            source_id,
            cons_read_order: ConsReadOrder::MainPlain,
        });
        set.insert(LoopSourceKey {
            source_id,
            cons_read_order: ConsReadOrder::OwnerAtomic,
        });
    }

    /// Test-only: release `source_id` from `compiling_sources`.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn remove_in_flight_for_test(&self, source_id: u64) {
        let mut set = self
            .core
            .compiling_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.remove(&LoopSourceKey {
            source_id,
            cons_read_order: ConsReadOrder::MainPlain,
        });
        set.remove(&LoopSourceKey {
            source_id,
            cons_read_order: ConsReadOrder::OwnerAtomic,
        });
    }

    /// Test-only: number of slots allocated in `dispatch_handles` (`N5` slot reuse proof).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn dispatch_handle_capacity_for_test(&self) -> usize {
        self.read_state_blocking()
            .map(|state| state.dispatch_handles.len())
            .unwrap_or(0)
    }

    /// Test-only: number of negatively cached OSR entries in `osr_ineligible`.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn osr_ineligible_len_for_test(&self) -> usize {
        self.read_state_blocking()
            .map(|state| state.osr_ineligible.len())
            .unwrap_or(0)
    }

    /// Test-only: lower [`DIRECT_CALL_TARGET_LIVE_CAP`] so `DirectCall`-leaf
    /// eviction can be tested without installing 513 leaves.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn set_direct_call_target_live_cap_for_test(&self, cap: usize) {
        if let Ok(mut state) = self.core.state.lock() {
            state.direct_call_target_live_cap = cap.max(1);
        }
    }

    /// Test-only: lower the FIFO compiled-loop capacity bound so eviction and
    /// stop-bound grace reclamation can be tested deterministically without
    /// compiling 2049 functions.
    #[cfg(test)]
    pub(crate) fn set_max_compiled_loops_for_test(&self, max: usize) {
        if let Ok(mut state) = self.write_state_blocking() {
            state.max_compiled_loops = max.max(1);
        }
    }

    /// Compile and register a verified pointer-free `jit/opt/` SSA [`ir::Func`]
    /// directly in this registry (`Slice 3.2a`).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn compile_ssa_func(
        &self,
        func: &crate::emacs_core::jit::opt::ir::Func,
        options: SsaCompileOptions,
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        let compiled = compile_opt_ssa(func, options)?;
        self.register_compiled_code(compiled)
    }

    /// Compile and register a [`ByteCodeFunction`] through the pointer-free
    /// `jit/opt/` SSA pipeline (`Slice 3.2a` / `Slice 3.2b`).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn compile_ssa_bytecode(
        &self,
        bc: &ByteCodeFunction,
        feedback: &[crate::emacs_core::jit::NumericFeedback],
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        let compiled = compile_bytecode_ssa(bc, feedback)?;
        self.register_compiled_code(compiled)
    }

    #[cfg(all(test, feature = "jit"))]
    fn register_compiled_code(
        &self,
        compiled: CompiledLoopCode,
    ) -> Result<NmjitLeafId, NmjitRegistryError> {
        let mut state = self.write_state_blocking()?;
        let id = NonZeroU64::new(state.next_id).ok_or(NmjitRegistryError::Exhausted)?;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or(NmjitRegistryError::Exhausted)?;
        let leaf_id = NmjitLeafId(id);
        state.active.insert(leaf_id, RegisteredLeaf::Loop(compiled));
        Ok(leaf_id)
    }

    /// Look up a [`DeoptDesc`] by `(leaf_id, deopt_id)` across BOTH active and
    /// retired leaves (a leaf may be FIFO-evicted while still executing on stack).
    #[cfg(feature = "jit")]
    pub(crate) fn deopt_desc_for_leaf(&self, id: NmjitLeafId, deopt_id: u32) -> Option<DeoptDesc> {
        let state = self.read_state_blocking().ok()?;
        if let Some(RegisteredLeaf::Loop(code)) = state.active.get(&id) {
            return code.deopt_desc(deopt_id).cloned();
        }
        for entry in &state.retired {
            if entry.id == id
                && let RegisteredLeaf::Loop(code) = &entry.leaf
            {
                return code.deopt_desc(deopt_id).cloned();
            }
        }
        None
    }

    /// Execute a pinned [`NmjitLoopDispatch`] returning a typed
    /// [`NmjitRunOutcome`] (keeping unboxed `f64` returns type-separated from
    /// tagged `Value`s) with ZERO registry mutex and ZERO shared `active_calls`
    /// atomic counter (`D2` / `S2` / `T5`).
    ///
    /// Populates `rt.callee_func` and `rt.callee_constants_ptr` for the current
    /// callee before entering the shared template kernel so `make-closure`
    /// instances and live `aset` mutations observe exact per-callee constants.
    ///
    /// # Safety
    ///
    /// - `dispatch` must have been obtained from `self` during the current era.
    /// - Caller must hold a live execution authority (`NmjitExecutionWitness`
    ///   for a parallel owner's `RunAccess` or Main's `BatonWorldTurn`) keeping
    ///   `self` and its era alive across any stop or safepoint poll.
    /// - `rt` must remain pinned and valid for the entire native call, with
    ///   valid `poll_word_ptr`, `world_bases`, `registry`, `deopt_out`, and
    ///   (when non-null) `poll_ctx`.
    /// - `func_value`, `constants`, and `args` must remain live and rooted for
    ///   the duration of the native call.
    /// Lock-free probe of `bc`'s per-template dispatch slot without triggering
    /// heat bumps or compilation (used to populate `DirectCall` entries on
    /// `run_nmjit_dispatch_on_main` entry, `Slice 3.2c`).
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn probe_compiled_dispatch_lockfree(
        &self,
        bc: &ByteCodeFunction,
    ) -> Option<NmjitLoopDispatch> {
        let epoch = self.core.dispatch_epoch.load(Ordering::Acquire);
        if epoch == 0 {
            return None;
        }
        let rt = bc.runtime().as_deref()?;
        match rt.probe_nmjit_loop_slot(epoch) {
            NmjitLoopSlotProbe::Compiled(ptr) => {
                // SAFETY: seqlock verified `epoch` before & after reading `ptr`;
                // caller holds a live execution authority blocking `AllStopped`.
                let dispatch = unsafe { *(ptr as *const NmjitLoopDispatch) };
                dispatch
                    .matches_cons_read_order(ConsReadOrder::MainPlain)
                    .then_some(dispatch)
            }
            _ => None,
        }
    }

    /// Lock-free probe of `bc`'s `DirectCall`-target slot (#45 step 1): a
    /// compiled leaf only a native caller binds (see
    /// `RuntimeState::nmjit_direct_call_slot`).
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn probe_direct_call_target_lockfree(
        &self,
        bc: &ByteCodeFunction,
    ) -> Option<NmjitLoopDispatch> {
        let epoch = self.core.dispatch_epoch.load(Ordering::Acquire);
        if epoch == 0 {
            return None;
        }
        let rt = bc.runtime().as_deref()?;
        match rt.probe_nmjit_direct_call_slot(epoch) {
            // SAFETY: seqlock verified `epoch` before & after reading `ptr`;
            // caller holds a live execution authority blocking `AllStopped`.
            NmjitLoopSlotProbe::Compiled(ptr) => {
                Some(unsafe { *(ptr as *const NmjitLoopDispatch) })
            }
            NmjitLoopSlotProbe::Ineligible
            | NmjitLoopSlotProbe::Unclassified
            | NmjitLoopSlotProbe::Stale => None,
        }
    }

    /// The `DirectCall`-only leaf a native Main caller binds for `bc` (#45
    /// step 1), per `mode`:
    /// - a published leaf is returned lock-free;
    /// - a `Stale` publication (an unrelated epoch bump) is republished under
    ///   the state lock, in both modes, so a transition does not drop a still
    ///   installed leaf to `CallGeneral` for the rest of a native run;
    /// - an unclassified template is compiled only at a native entry
    ///   ([`DirectCallResolve::CompileAtEntry`], see
    ///   [`Self::compile_direct_call_target_on_main`]);
    /// - an `Ineligible` template is never retried.
    ///
    /// No function-epoch guard: the leaf is keyed by its template, which an
    /// `fset` does not change (a redefinition binds a different template).
    #[cfg(feature = "jit")]
    pub(crate) fn resolve_direct_call_target(
        &self,
        bc: &ByteCodeFunction,
        mode: DirectCallResolve,
    ) -> Option<NmjitLoopDispatch> {
        let epoch = self.core.dispatch_epoch.load(Ordering::Acquire);
        if epoch == 0 {
            return None;
        }
        let rt_arc = bc.runtime();
        let rt = rt_arc.as_ref()?;
        match rt.probe_nmjit_direct_call_slot(epoch) {
            // SAFETY: seqlock verified `epoch` before & after reading `ptr`;
            // Main holds `BatonWorldTurn`, which blocks `AllStopped`.
            NmjitLoopSlotProbe::Compiled(ptr) => {
                Some(unsafe { *(ptr as *const NmjitLoopDispatch) })
            }
            NmjitLoopSlotProbe::Ineligible => None,
            NmjitLoopSlotProbe::Stale => rt
                .compiled_id()
                .and_then(|id| {
                    self.core
                        .republish_direct_call_target(DirectCallSource(id), rt)
                })
                .or_else(|| match mode {
                    DirectCallResolve::BindOnly => None,
                    DirectCallResolve::CompileAtEntry => {
                        self.compile_direct_call_target_on_main(bc, rt)
                    }
                }),
            NmjitLoopSlotProbe::Unclassified => match mode {
                DirectCallResolve::BindOnly => None,
                DirectCallResolve::CompileAtEntry => {
                    self.compile_direct_call_target_on_main(bc, rt)
                }
            },
        }
    }

    /// Compile `bc` as a `DirectCall` target for Main (#45 step 1): a body too
    /// small for interpreter entry (no back edge, under 32 ops), called from
    /// an already-compiled native caller, where a native-to-native call costs
    /// nothing and a `CallGeneral` transition plus an interpreted body costs
    /// the most.
    ///
    /// Reached only from [`Self::resolve_direct_call_target`] at a Main native
    /// entry, where Main holds `BatonWorldTurn`. In the production
    /// [`NmjitBgMode::Background`] mode Main only captures the pointer-free SSA
    /// snapshot and queues it (one job per template in flight); the
    /// background worker compiles and installs it, and the caller binds the
    /// leaf at a later entry or transition, so no Cranelift compile runs
    /// while Main holds the World and owners wait for a turn. `Sync` mode
    /// (tests, `NEOVM_NMJIT_BG=sync`) compiles here.
    ///
    /// The compiled leaf must be call-free and poll-free
    /// (`is_direct_call_leaf`), or the template is recorded, absorbingly, as
    /// not a `DirectCall` target and never retried; a redefinition is a new
    /// template and gets a fresh try. The leaf goes only into
    /// `nmjit_direct_call_slot`, so the interpreter's `Ineligible` verdict in
    /// `nmjit_loop_slot` (and `SymbolByteCodeCallCache`'s prepared fast path)
    /// stays exactly as it was.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    fn compile_direct_call_target_on_main(
        &self,
        bc: &ByteCodeFunction,
        rt_arc: &neovm_value::value::jit_runtime::Runtime,
    ) -> Option<NmjitLoopDispatch> {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt as _;
        let rt: &neovm_value::value::jit_runtime::RuntimeState = rt_arc;
        // A lazily decoded `.elc` leaf a native caller reaches before the
        // interpreter ever ran it: decode it now (Main, `BatonWorldTurn`), as
        // `lookup_or_compile_osr_on_main` does, instead of recording it as no
        // `DirectCall` target for good.
        if crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc).is_none() {
            let _ = bc.executable_ops();
        }
        if !bytecode_direct_call_target_candidate(bc) {
            rt.force_mark_nmjit_direct_call_ineligible();
            return None;
        }
        let source = DirectCallSource(bc.jit_runtime().compiled_id_or_assign());
        if let Some(dispatch) = self.core.republish_direct_call_target(source, rt) {
            return Some(dispatch);
        }
        let background = self.effective_bg_mode() == NmjitBgMode::Background
            && !self.core.bg_closing.load(Ordering::Acquire);
        if background
            && !self
                .core
                .compiling_direct_call_sources
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(source)
        {
            // A compile for this template is already queued or running.
            return None;
        }
        self.core
            .direct_call_target_compile_attempts
            .fetch_add(1, Ordering::Relaxed);
        let ops_len = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
            .map_or(0, |ops| ops.len());
        let feedback: Vec<crate::emacs_core::jit::NumericFeedback> = (0..ops_len)
            .map(|pc| bc.jit_runtime().numeric_feedback(pc))
            .collect();
        let Ok(snapshot) = SsaBuildSnapshot::capture(bc, &feedback) else {
            if background {
                self.core
                    .compiling_direct_call_sources
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&source);
            }
            rt.force_mark_nmjit_direct_call_ineligible();
            return None;
        };
        if background {
            let job = NmjitBgJob {
                source_id: source.0,
                cons_read_order: ConsReadOrder::MainPlain,
                rt_arc: Some(rt_arc.clone()),
                enqueued_redefined_count: 0,
                payload: NmjitBgPayload::DirectCall { snap: snapshot },
            };
            if !self.submit_bg_job(job) {
                // Queue full or worker gone: release the in-flight mark so a
                // later entry tries again.
                self.core
                    .compiling_direct_call_sources
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&source);
            }
            return None;
        }
        #[cfg(test)]
        {
            self.core.invoke_test_compile_hook(source.0);
            self.core
                .direct_call_target_main_compiles
                .fetch_add(1, Ordering::Relaxed);
        }
        let compiled_prefix = snapshot.dynamic_prefix;
        #[cfg(test)]
        let forced_failure = FAIL_NEXT_DIRECT_CALL_COMPILE_FOR_TEST.swap(false, Ordering::AcqRel);
        #[cfg(not(test))]
        let forced_failure = false;
        let Some(compiled) = snapshot
            .compile_with_order(ConsReadOrder::MainPlain)
            .ok()
            .filter(|code| !forced_failure && code.is_direct_call_leaf())
        else {
            rt.force_mark_nmjit_direct_call_ineligible();
            return None;
        };
        self.core
            .install_direct_call_target(
                source,
                rt_arc,
                compiled,
                compiled_prefix,
                InstallOrigin::Main,
            )
            .ok()
            .flatten()
    }

    /// `DirectCall`-only leaves this registry installed and evicted (#45 step
    /// 1), for `neomacs-parallel-stats`.
    #[cfg(feature = "jit")]
    pub(crate) fn direct_call_target_counts(&self) -> (usize, usize) {
        (
            self.core
                .direct_call_target_installs
                .load(Ordering::Relaxed),
            self.core
                .direct_call_target_evictions
                .load(Ordering::Relaxed),
        )
    }

    /// `DirectCall`-target compile attempts on Main (a snapshot captured and
    /// compiled here, or queued for the background worker).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn direct_call_target_compile_attempts_for_test(&self) -> usize {
        self.core
            .direct_call_target_compile_attempts
            .load(Ordering::Relaxed)
    }

    /// `DirectCall`-target compiles that ran on Main (`Sync` mode).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn direct_call_target_main_compiles_for_test(&self) -> usize {
        self.core
            .direct_call_target_main_compiles
            .load(Ordering::Relaxed)
    }

    /// `DirectCall`-only leaves installed (#45 step 1).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn direct_call_target_installs_for_test(&self) -> usize {
        self.direct_call_target_counts().0
    }

    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) unsafe fn run_loop_dispatch_outcome(
        &self,
        dispatch: NmjitLoopDispatch,
        rt: &mut OwnerRuntimeV2,
        func_value: Value,
        constants: &[Value],
        args: &[Value],
    ) -> Result<NmjitRunOutcome, NmjitRegistryError> {
        let max_args = dispatch.nargs.saturating_add(dispatch.optional_nargs);
        if args.len() < dispatch.nargs
            || args.len() > max_args
            || constants.len() < dispatch.min_constants_len
        {
            return Ok(NmjitRunOutcome::Deopt);
        }
        rt.set_callee(func_value, constants);
        let mut out_bits: usize = Value::NIL.bits();
        // SAFETY: caller upheld all `OwnerRuntimeV2`, callee, argument, and
        // liveness invariants; `Value` is `#[repr(transparent)]` over `usize`.
        let status = unsafe {
            (dispatch.entry)(
                std::ptr::from_mut(rt),
                args.as_ptr().cast::<usize>(),
                args.len(),
                std::ptr::from_mut(&mut out_bits),
            )
        };
        let exit = NmjitLoopExit::checked(status).ok_or(NmjitRegistryError::Entry(
            ParallelEntryError::MalformedStatus,
        ))?;
        Ok(match exit {
            // SAFETY: compiled kernel wrote a valid tagged `Value` word.
            NmjitLoopExit::Returned => {
                NmjitRunOutcome::Returned(unsafe { Value::from_bits(out_bits) })
            }
            NmjitLoopExit::ReturnedF64 => {
                NmjitRunOutcome::ReturnedF64(f64::from_bits(out_bits as u64))
            }
            NmjitLoopExit::Deopt => NmjitRunOutcome::Deopt,
            NmjitLoopExit::Error => NmjitRunOutcome::Error,
            NmjitLoopExit::Signal => NmjitRunOutcome::Signal,
        })
    }

    /// Execute a registered `nmjit` kernel by [`NmjitLeafId`], returning a typed
    /// [`NmjitRunOutcome`].
    ///
    /// # Safety
    ///
    /// Same preconditions as [`Self::run_loop_kernel`].
    #[cfg(all(test, feature = "jit"))]
    pub(crate) unsafe fn run_loop_kernel_outcome(
        &self,
        id: NmjitLeafId,
        rt: &mut OwnerRuntimeV2,
        args: &[Value],
    ) -> Result<NmjitRunOutcome, NmjitRegistryError> {
        let dispatch = {
            let state = self.read_state_blocking()?;
            match state.active.get(&id) {
                Some(RegisteredLeaf::Loop(code)) => {
                    let (direct_call_specs_addr, direct_call_specs_len) =
                        code.direct_call_specs_raw();
                    NmjitLoopDispatch {
                        // SAFETY: `self` never frees a mapping on `retire`:
                        // reclamation requires `&mut EraGraceReceipt` (`AllStopped`)
                        // AND stop-time stack-scan liveness proving no stopped
                        // stack contains a frame inside this code span.
                        entry: unsafe { code.raw_entry() },
                        nargs: code.nargs(),
                        optional_nargs: code.optional_nargs(),
                        has_rest: code.has_rest(),
                        min_constants_len: code.min_constants_len(),
                        is_cons_listlen: code.is_cons_listlen(),
                        supports_mid_body_deopt: code.supports_mid_body_deopt(),
                        inlined_pure_subrs: code.inlined_pure_subrs(),
                        is_direct_call_leaf: code.is_direct_call_leaf(),
                        is_speculative_direct_call_leaf: code.is_speculative_direct_call_leaf(),
                        speculative_dc_misses_addr: code.speculative_dc_misses_addr(),
                        direct_call_specs_addr,
                        direct_call_specs_len,
                        cons_read_order: ConsReadOrder::MainPlain,
                        has_cons_reads: code.has_cons_reads(),
                        id,
                    }
                }
                Some(_) => {
                    return Err(NmjitRegistryError::Entry(
                        ParallelEntryError::UnexpectedEntryKind,
                    ));
                }
                None => return Err(NmjitRegistryError::RetiredOrMissing),
            }
        };
        let func_val = unsafe { Value::from_bits(rt.callee_func as usize) };
        let empty_consts: &[Value] = &[];
        let consts = if dispatch.min_constants_len == 0 {
            empty_consts
        } else if !rt.callee_constants_ptr.is_null() {
            // SAFETY: caller pre-populated `rt.set_callee(...)` when invoking
            // a slot-bearing template via `run_loop_kernel_outcome`.
            unsafe {
                std::slice::from_raw_parts(
                    rt.callee_constants_ptr.cast::<Value>(),
                    dispatch.min_constants_len,
                )
            }
        } else {
            empty_consts
        };
        // SAFETY: forwarded directly from caller's `run_loop_kernel_outcome` contract.
        unsafe { self.run_loop_dispatch_outcome(dispatch, rt, func_val, consts, args) }
    }

    /// Execute a registered Slice 3.1 looping `nmjit` kernel by [`NmjitLeafId`]
    /// with ZERO shared `active_calls` atomic counter on the entry path (`D2` / `T5`).
    ///
    /// # Safety
    ///
    /// - Caller must hold a live execution authority keeping `self` and its era
    ///   alive across any stop or safepoint poll.
    /// - `rt` must remain pinned and valid for the entire native call, with
    ///   valid `poll_word_ptr`, `world_bases`, `registry`, `deopt_out`, and
    ///   (when non-null) `poll_ctx`.
    /// - `args` must hold valid tagged `Value` bit patterns.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) unsafe fn run_loop_kernel(
        &self,
        id: NmjitLeafId,
        rt: &mut OwnerRuntimeV2,
        args: &[Value],
        out_result: &mut Value,
    ) -> Result<NmjitLoopExit, NmjitRegistryError> {
        // SAFETY: forwarded from caller.
        match unsafe { self.run_loop_kernel_outcome(id, rt, args)? } {
            NmjitRunOutcome::Returned(val) => {
                *out_result = val;
                Ok(NmjitLoopExit::Returned)
            }
            NmjitRunOutcome::ReturnedF64(f) => {
                *out_result = Value::make_float(f);
                Ok(NmjitLoopExit::ReturnedF64)
            }
            NmjitRunOutcome::Deopt => Ok(NmjitLoopExit::Deopt),
            NmjitRunOutcome::Error => Ok(NmjitLoopExit::Error),
            NmjitRunOutcome::Signal => Ok(NmjitLoopExit::Signal),
        }
    }

    /// Record `code_ids` observed on a stopped owner's native stack so
    /// [`Self::reclaim_with_grace`] retains them until their frames exit (`D2`).
    pub(crate) fn record_live_code_ids(
        &self,
        code_ids: &[NmjitLeafId],
    ) -> Result<(), RendezvousError> {
        if code_ids.is_empty() {
            return Ok(());
        }
        let mut state = self
            .core
            .state
            .lock()
            .map_err(|_| RendezvousError::Poisoned)?;
        for &id in code_ids {
            state.live_on_stopped_stacks.insert(id);
        }
        Ok(())
    }

    /// Exact live-root count for the safepoint at finalized return address `pc`
    /// (`peer #17985 #3`: exact count, never an upper bound).
    pub(crate) fn safepoint_root_count_for_pc(&self, pc: usize) -> Result<usize, RendezvousError> {
        #[cfg(feature = "jit")]
        {
            let state = self
                .core
                .state
                .lock()
                .map_err(|_| RendezvousError::Poisoned)?;
            let (_id, code) = state
                .find_loop_by_pc(pc)
                .ok_or(RendezvousError::Publication)?;
            let sp = code
                .safepoints()
                .binary_search_by_key(&pc, |s| s.pc)
                .ok()
                .map(|idx| &code.safepoints()[idx])
                .ok_or(RendezvousError::Publication)?;
            Ok(sp.sp_root_offsets.len())
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = pc;
            Err(RendezvousError::Publication)
        }
    }

    /// Exact `(CodeId, sp_root_offsets)` for the safepoint at return address `pc`.
    pub(crate) fn safepoint_offsets_for_pc(
        &self,
        pc: usize,
    ) -> Result<(NmjitLeafId, Vec<u32>), RendezvousError> {
        #[cfg(feature = "jit")]
        {
            let state = self
                .core
                .state
                .lock()
                .map_err(|_| RendezvousError::Poisoned)?;
            let (id, code) = state
                .find_loop_by_pc(pc)
                .ok_or(RendezvousError::Publication)?;
            let sp = code
                .safepoints()
                .binary_search_by_key(&pc, |s| s.pc)
                .ok()
                .map(|idx| &code.safepoints()[idx])
                .ok_or(RendezvousError::Publication)?;
            let mut out = Vec::new();
            out.try_reserve_exact(sp.sp_root_offsets.len())
                .map_err(|_| RendezvousError::Capacity)?;
            out.extend_from_slice(&sp.sp_root_offsets);
            Ok((id, out))
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = pc;
            Err(RendezvousError::Publication)
        }
    }

    /// Look up the [`DeoptDesc`] for `(code_id, deopt_id)`.
    pub(crate) fn deopt_desc_for_id(
        &self,
        id: NmjitLeafId,
        deopt_id: u32,
    ) -> Result<Option<DeoptDesc>, NmjitRegistryError> {
        #[cfg(feature = "jit")]
        {
            let state = self.read_state_blocking()?;
            let Some(code) = state.find_loop_by_id(id) else {
                return Err(NmjitRegistryError::RetiredOrMissing);
            };
            Ok(code.deopt_desc(deopt_id).cloned())
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (id, deopt_id);
            Ok(None)
        }
    }

    /// Append every GC relocation root embedded in all `active` and `retired`
    /// compiled code entries into `out` (`JIT-MODERN-r1` D2 / `EraCore::collect_stopped_kind`).
    pub(crate) fn trace_reloc_roots(
        &self,
        out: &mut Vec<TaggedValue>,
    ) -> Result<(), RendezvousError> {
        #[cfg(feature = "jit")]
        {
            let state = self
                .core
                .state
                .lock()
                .map_err(|_| RendezvousError::Poisoned)?;
            for leaf in state.active.values() {
                if let RegisteredLeaf::Loop(code) = leaf {
                    out.extend(code.reloc_roots().iter().copied());
                }
            }
            for entry in &state.retired {
                if let RegisteredLeaf::Loop(code) = &entry.leaf {
                    out.extend(code.reloc_roots().iter().copied());
                }
            }
            Ok(())
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = out;
            Ok(())
        }
    }

    /// Execute a registered Tier-1 scalar leaf kernel inside an admitted
    /// `RunAccess` (`IN_SLICE`) with no registry lock held across native code
    /// and zero shared `active_calls` atomic counter (`D2`).
    pub(crate) fn run_scalar<'era>(
        &self,
        id: NmjitLeafId,
        admission: &ParallelExecutionAdmission<'era>,
        run: &mut RunAccess<'_, 'era>,
        destination: &OwnerRootSlot<'era>,
        input: ImmediateResult,
    ) -> Result<(), NmjitRegistryError> {
        if admission.heap_identity() != self.heap {
            return Err(NmjitRegistryError::WrongHeap);
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (id, run, destination, input);
            Err(NmjitRegistryError::Compile(
                ParallelCompileError::BackendUnavailable,
            ))
        }
        #[cfg(feature = "jit")]
        {
            admission
                .with_activation(run, destination, |activation| {
                    let entry = {
                        let state = self.read_state_blocking()?;
                        match state.active.get(&id) {
                            Some(RegisteredLeaf::Scalar(code)) => {
                                // SAFETY: `IN_SLICE` (`activation`) is live before
                                // this read lock drops, and `reclaim_with_grace`
                                // requires `&mut EraGraceReceipt` (`AllStopped`,
                                // `IN_SLICE == 0`) before dropping retired mappings.
                                unsafe { code.raw_entry() }
                            }
                            Some(_) => {
                                return Err(NmjitRegistryError::Entry(
                                    ParallelEntryError::UnexpectedEntryKind,
                                ));
                            }
                            None => return Err(NmjitRegistryError::RetiredOrMissing),
                        }
                    };
                    let activation_address = std::ptr::from_mut(activation).cast();
                    let runtime = ParallelRuntime {
                        version: NativeAbiVersion::V1,
                        publication: activation.publication(),
                    };
                    let input = ScalarInput { word: input.word() };
                    let mut output = ScalarOutput {
                        word: ImmediateResult::Nil.word(),
                    };
                    // SAFETY: `self` owns `ExecutableMemory` inside `self.state`
                    // and never frees a mapping on `retire`: reclamation requires
                    // `&mut EraGraceReceipt` (`AllStopped`, `IN_SLICE == 0`), which
                    // is impossible while this activation holds `IN_SLICE`.
                    let status = unsafe {
                        entry(
                            &runtime,
                            activation_address,
                            std::ptr::from_ref(&input).cast(),
                            &mut output,
                        )
                    };
                    drop(runtime);
                    match NativeStatus::checked(status)? {
                        NativeStatus::Returned => {
                            let result = ImmediateResult::from_word(output.word).map_err(
                                |error| match error {
                                    ImmediateResultError::NotImmediate => {
                                        ParallelEntryError::NonImmediateResult
                                    }
                                },
                            )?;
                            activation
                                .store_immediate(result)
                                .map_err(ParallelEntryError::Authority)?;
                            Ok(())
                        }
                        NativeStatus::UnsupportedAbi => Err(NmjitRegistryError::Entry(
                            ParallelEntryError::UnsupportedAbi,
                        )),
                        NativeStatus::CellReadReady | NativeStatus::SlotAbsent => Err(
                            NmjitRegistryError::Entry(ParallelEntryError::UnexpectedEntryKind),
                        ),
                    }
                })
                .map_err(|err| NmjitRegistryError::Entry(ParallelEntryError::Authority(err)))?
        }
    }

    /// Execute a registered Tier-1 symbol-cell leaf kernel inside an admitted
    /// `RunAccess` (`IN_SLICE`) with no registry lock held across native code
    /// and zero shared `active_calls` atomic counter (`D2`).
    pub(crate) fn run_cell<'era>(
        &self,
        id: NmjitLeafId,
        admission: &ParallelExecutionAdmission<'era>,
        run: &mut RunAccess<'_, 'era>,
        destination: &OwnerRootSlot<'era>,
        symbol: &SymbolHandle,
    ) -> Result<(), NmjitRegistryError> {
        if admission.heap_identity() != self.heap {
            return Err(NmjitRegistryError::WrongHeap);
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (id, run, destination, symbol);
            Err(NmjitRegistryError::Compile(
                ParallelCompileError::BackendUnavailable,
            ))
        }
        #[cfg(feature = "jit")]
        {
            admission
                .with_activation(run, destination, |activation| {
                    let (entry, operation) = {
                        let state = self.read_state_blocking()?;
                        match state.active.get(&id) {
                            Some(RegisteredLeaf::Cell(code)) => {
                                // SAFETY: `IN_SLICE` (`activation`) is live before
                                // this read lock drops, and `reclaim_with_grace`
                                // requires `&mut EraGraceReceipt` (`AllStopped`,
                                // `IN_SLICE == 0`) before dropping retired mappings.
                                (unsafe { code.raw_entry() }, code.read_kind())
                            }
                            Some(_) => {
                                return Err(NmjitRegistryError::Entry(
                                    ParallelEntryError::UnexpectedEntryKind,
                                ));
                            }
                            None => return Err(NmjitRegistryError::RetiredOrMissing),
                        }
                    };
                    // SAFETY: `self` retains the finalized mapping until a
                    // stop-bound grace pass (`AllStopped`, `IN_SLICE == 0`).
                    unsafe { super::cell::lookup(entry, activation, symbol) }?;
                    activation
                        .read_cell(symbol, operation)
                        .map_err(ParallelEntryError::CellRead)?;
                    Ok(())
                })
                .map_err(|err| NmjitRegistryError::Entry(ParallelEntryError::Authority(err)))?
        }
    }

    /// Retire an active entry without freeing its executable mapping.
    /// In-flight owners complete safely; future lookups return `RetiredOrMissing`.
    pub(crate) fn retire(&self, id: NmjitLeafId) -> Result<(), NmjitRegistryError> {
        let mut state = self.write_state_blocking()?;
        let leaf = state
            .active
            .remove(&id)
            .ok_or(NmjitRegistryError::RetiredOrMissing)?;
        state
            .by_source_id
            .retain(|_, (existing_id, _, _)| *existing_id != id);
        state
            .loop_order
            .retain(|&(_, existing_id)| existing_id != id);
        #[cfg(feature = "jit")]
        state
            .osr_by_key
            .retain(|_, (existing_id, _, _)| *existing_id != id);
        #[cfg(feature = "jit")]
        state
            .direct_call_by_source
            .retain(|_, entry| entry.leaf != id);
        // Re-mint `dispatch_epoch` before releasing `state` so per-function
        // `RuntimeState::nmjit_loop_slot` readers immediately treat retired
        // entries as stale (`S2` / `F3`).
        self.core
            .dispatch_epoch
            .store(alloc_nmjit_dispatch_epoch(), Ordering::Release);
        #[cfg(feature = "jit")]
        let handle_idx = state.active_handle_idx.remove(&id);
        state.retired.push(RetiredEntry {
            id,
            leaf,
            #[cfg(feature = "jit")]
            handle_idx,
        });
        self.core
            .retired_count
            .store(state.retired.len(), Ordering::Release);
        Ok(())
    }

    /// Pin a live [`NativeFrameAnchor`] chain in `self` for the duration of a
    /// mutator's safepoint (`on_poll` — covering both `maybe_quit_slow` Lisp
    /// hooks and `green_yield` parks across arbitrary subsequent keeper stops).
    ///
    /// On EVERY [`Self::reclaim_with_grace`] pass (`AllStopped`), the keeper
    /// walks every pinned anchor chain via `find_loop_by_pc` before deciding
    /// which retired mappings may be freed (`F1`).
    ///
    /// # Safety
    ///
    /// `anchor` and every node reachable via `(*anchor).prev` must remain valid
    /// and pinned on the calling thread's stack until the returned
    /// [`PinnedNativeAnchorGuard`] is dropped.
    pub(crate) unsafe fn pin_native_anchor(
        &self,
        anchor: *const super::runtime_v2::NativeFrameAnchor,
    ) -> Result<PinnedNativeAnchorGuard<'_>, NmjitRegistryError> {
        if anchor.is_null() {
            return Ok(PinnedNativeAnchorGuard {
                registry: self,
                token: 0,
                registered: false,
            });
        }
        let mut guard = self
            .core
            .pinned_anchors
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)?;
        let token = guard.0;
        guard.0 = token.wrapping_add(1).max(1);
        guard
            .1
            .push((token, PinnedAnchorEntry::Direct(anchor as usize)));
        Ok(PinnedNativeAnchorGuard {
            registry: self,
            token,
            registered: true,
        })
    }

    /// Pin an activation's `OwnerRuntimeV2::last_native_frame` head slot ONCE
    /// per native activation so `reclaim_with_grace` / `reclaim_solo_stopped`
    /// observes every live anchor chain at stop time without locking per call
    /// or per poll.
    ///
    /// # Safety
    ///
    /// `slot` must remain live and pinned on the calling thread's stack until
    /// the returned [`PinnedNativeAnchorGuard`] is dropped.
    #[cfg(feature = "jit")]
    pub(crate) unsafe fn pin_native_anchor_slot(
        &self,
        slot: *const AtomicUsize,
    ) -> Result<PinnedNativeAnchorGuard<'_>, NmjitRegistryError> {
        if slot.is_null() {
            return Ok(PinnedNativeAnchorGuard {
                registry: self,
                token: 0,
                registered: false,
            });
        }
        let mut guard = self
            .core
            .pinned_anchors
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)?;
        let token = guard.0;
        guard.0 = token.wrapping_add(1).max(1);
        guard
            .1
            .push((token, PinnedAnchorEntry::HeadSlot(slot as usize)));
        Ok(PinnedNativeAnchorGuard {
            registry: self,
            token,
            registered: true,
        })
    }

    /// Register a shared, era-lived `AtomicUsize` anchor-chain head ONCE for
    /// Main so per-activation and per-call native transitions never acquire
    /// `pinned_anchors`. Returns the unregistration token (or `0` on poison).
    #[cfg(feature = "jit")]
    pub(crate) fn pin_shared_anchor_slot(&self, slot: &Arc<AtomicUsize>) -> u64 {
        let Ok(mut guard) = self.core.pinned_anchors.lock() else {
            return 0;
        };
        let token = guard.0;
        guard.0 = token.wrapping_add(1).max(1);
        guard.1.push((
            token,
            PinnedAnchorEntry::SharedHeadSlot(Arc::downgrade(slot)),
        ));
        token
    }

    /// Unregister a shared anchor-chain head previously registered via
    /// [`Self::pin_shared_anchor_slot`].
    #[cfg(feature = "jit")]
    pub(crate) fn unpin_shared_anchor_slot(&self, token: u64) {
        if token == 0 {
            return;
        }
        if let Ok(mut guard) = self.core.pinned_anchors.lock()
            && let Some(pos) = guard.1.iter().position(|(t, _)| *t == token)
        {
            guard.1.swap_remove(pos);
        }
    }

    /// Reclaim retired executable mappings (never `active`) once a matching
    /// stop-bound [`EraGraceReceipt`] proves all mutators are stopped AND
    /// stop-time stack-scan liveness proves zero stopped stacks hold a frame
    /// inside each reclaimed entry (`D2`).
    ///
    /// Refuses `WrongHeap` on a foreign receipt, `Busy` if the state lock is
    /// contended or every retired entry is still live on a stopped stack, and
    /// `Poisoned` (retaining all active and retired mappings) if poisoned.
    pub(crate) fn reclaim_with_grace(
        &self,
        receipt: &mut EraGraceReceipt<'_, '_>,
    ) -> Result<NmjitGraceReclaim, NmjitRegistryError> {
        self.reclaim_retired_stopped_inner(receipt.heap_identity())
    }

    /// Reclaim retired `nmjit` mappings during a solo-Main stopped GC (no
    /// parallel era open).
    ///
    /// # Safety contract (caller-checked)
    /// Caller must be the sole mutator (`ring_waiter.is_none()`, `&mut Context`)
    /// at a GC completion boundary where every live native frame above this
    /// safepoint has its `NativeFrameAnchor` pinned in `self.core.pinned_anchors`.
    #[cfg(feature = "jit")]
    pub(crate) fn reclaim_solo_stopped(
        &self,
        heap_identity: HeapIdentity,
    ) -> Result<NmjitGraceReclaim, NmjitRegistryError> {
        self.reclaim_retired_stopped_inner(heap_identity)
    }

    fn reclaim_retired_stopped_inner(
        &self,
        heap_identity: HeapIdentity,
    ) -> Result<NmjitGraceReclaim, NmjitRegistryError> {
        if heap_identity != self.heap {
            return Err(NmjitRegistryError::WrongHeap);
        }
        let mut state = self.try_write_state()?;
        // Unified stop-time liveness scan (`F1`): re-walk every pinned native
        // anchor chain (e.g. Main parked across multiple stops in `green_yield`
        // or running nested Lisp inside `maybe_quit_slow`) on EVERY stop before
        // reclaiming retired code.
        #[cfg(feature = "jit")]
        {
            let pinned_guard = self
                .core
                .pinned_anchors
                .lock()
                .map_err(|_| NmjitRegistryError::Poisoned)?;
            let mut pinned_live = Vec::new();
            for (_, entry) in &pinned_guard.1 {
                // SAFETY: guard holds the entry live until Drop under `pinned_anchors`.
                let mut cur =
                    unsafe { entry.resolve_addr() } as *const super::runtime_v2::NativeFrameAnchor;
                let mut depth = 0usize;
                while !cur.is_null() && depth < 1024 {
                    depth += 1;
                    // SAFETY: `PinnedNativeAnchorGuard` holds the anchor pinned
                    // on its mutator's stack until `Drop` removes it under
                    // `self.core.pinned_anchors`, and `&mut EraGraceReceipt` proves
                    // `AllStopped` (no mutator is concurrently unlinking or mutating
                    // its chain).
                    let frame = unsafe { &*cur };
                    if let Some((leaf_id, _)) = state.find_loop_by_pc(frame.ret_pc) {
                        pinned_live.push(leaf_id);
                    }
                    cur = frame.prev;
                }
            }
            for id in pinned_live {
                state.live_on_stopped_stacks.insert(id);
            }
        }
        let mut kept = Vec::new();
        let mut reclaimed = 0usize;
        let mut deferred = 0usize;
        let retired = std::mem::take(&mut state.retired);
        for entry in retired {
            if state.is_live_on_stack(entry.id) {
                kept.push(entry);
                deferred += 1;
            } else {
                // SAFETY invariant: `&mut EraGraceReceipt` proves `AllStopped`
                // on the matching heap AND `!is_live_on_stack(entry.id)` proves
                // zero stopped stacks contain a frame inside this mapping.
                // Recycle the fast-dispatch handle slot ONLY here under
                // `AllStopped`, after `dispatch_epoch` already invalidated every
                // cached pointer (`N5`).
                #[cfg(feature = "jit")]
                if let Some(idx) = entry.handle_idx {
                    state.dispatch_handles[idx] = None;
                    state.free_dispatch_handles.push(idx);
                }
                drop(entry);
                reclaimed += 1;
            }
        }
        state.retired = kept;
        state.retired.shrink_to_fit();
        state.live_on_stopped_stacks.clear();
        self.core
            .retired_count
            .store(state.retired.len(), Ordering::Release);
        if reclaimed == 0 && deferred > 0 {
            return Err(NmjitRegistryError::Busy);
        }
        let remaining_active = state.active.len();
        Ok(NmjitGraceReclaim {
            reclaimed,
            remaining_active,
        })
    }

    pub(crate) fn stats(&self) -> Result<NmjitRegistryStats, NmjitRegistryError> {
        let state = self.try_read_state()?;
        let pinned_anchors = self
            .core
            .pinned_anchors
            .lock()
            .map_err(|_| NmjitRegistryError::Poisoned)?
            .1
            .iter()
            .filter(|(_, entry)| {
                // SAFETY: `pinned_anchors` lock held; only inspecting non-nullness.
                unsafe { entry.resolve_addr() != 0 }
            })
            .count();
        Ok(NmjitRegistryStats {
            active: state.active.len(),
            retired: state.retired.len(),
            live_on_stack: state.live_stack_count(),
            pinned_anchors,
        })
    }

    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self.core.state.lock().unwrap();
            panic!("intentional registry poison");
        }));
    }

    #[cfg(test)]
    pub(super) fn hold_state_lock_for_test<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.core.state.lock().unwrap();
        f()
    }

    /// Test helper proving stop-time stack-scan liveness defers reclamation of
    /// a retired code object while a stopped stack holds a frame inside `id`.
    #[cfg(test)]
    pub(crate) fn pin_stack_liveness_for_test<R>(
        &self,
        id: NmjitLeafId,
        body: impl FnOnce() -> R,
    ) -> R {
        {
            let mut state = self.core.state.lock().unwrap();
            *state.test_stack_pins.entry(id).or_insert(0) += 1;
        }
        struct Unpin<'a> {
            registry: &'a NmjitCodeRegistry,
            id: NmjitLeafId,
        }
        impl Drop for Unpin<'_> {
            fn drop(&mut self) {
                if let Ok(mut state) = self.registry.core.state.lock() {
                    if let Some(count) = state.test_stack_pins.get_mut(&self.id) {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            state.test_stack_pins.remove(&self.id);
                        }
                    }
                }
            }
        }
        let _unpin = Unpin { registry: self, id };
        body()
    }

    #[cfg(test)]
    pub(crate) fn retained_counts_ignoring_poison_for_test(&self) -> (usize, usize) {
        let state = match self.core.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        (state.active.len(), state.retired.len())
    }
}

/// RAII pin keeping a live [`super::runtime_v2::NativeFrameAnchor`] chain
/// registered with [`NmjitCodeRegistry`] across arbitrary keeper stops (`F1`).
///
/// Unregisters the anchor under `registry.core.pinned_anchors` on `Drop` BEFORE
/// the owning trampoline frame unlinks `NativeFrameAnchor`.
#[must_use = "hold PinnedNativeAnchorGuard across the entire safepoint"]
pub(crate) struct PinnedNativeAnchorGuard<'a> {
    registry: &'a NmjitCodeRegistry,
    token: u64,
    registered: bool,
}

impl Drop for PinnedNativeAnchorGuard<'_> {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        if let Ok(mut guard) = self.registry.core.pinned_anchors.lock()
            && let Some(pos) = guard.1.iter().rposition(|&(tok, _)| tok == self.token)
        {
            guard.1.swap_remove(pos);
        }
    }
}

/// Cheap prefilter for a `DirectCall` target (#45 step 1): decoded, no back
/// edge, no `Op::Call`, under the 32-op straight-line threshold (a larger
/// straight-line body already compiles through the ordinary entry path).
/// The SSA capture and compile remain the authority on the supported op set.
#[cfg(feature = "jit")]
fn bytecode_direct_call_target_candidate(bc: &ByteCodeFunction) -> bool {
    use crate::emacs_core::bytecode::Op;
    let Some(ops) = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc) else {
        return false;
    };
    ops.len() < 32
        && !bytecode_has_backward_branch(bc)
        && !ops.iter().any(|op| matches!(op, Op::Call(_)))
}

/// True if `bc` has decoded executable ops containing at least one backward jump
/// (loop back-edge). Straight-line helpers stay interpreted until Slice 3.3
/// inlining, matching `Q6` and Slice 3.1's loop-profitability discipline.
#[cfg(feature = "jit")]
#[inline(always)]
fn nmjit_size_tier_threshold(ops_len: usize) -> Option<u32> {
    let cap = crate::emacs_core::jit::max_tier_ops();
    if cap != 0 && ops_len > cap as usize {
        return None;
    }
    let base = crate::emacs_core::jit::hot_threshold();
    let unit = crate::emacs_core::jit::size_unit() as usize;
    let factor = if unit == 0 || ops_len <= unit {
        1
    } else {
        u32::try_from(ops_len / unit).unwrap_or(u32::MAX).max(1)
    };
    Some(base.saturating_mul(factor))
}

#[cfg(feature = "jit")]
#[inline(always)]
fn nmjit_effective_tier_threshold(
    bc: &ByteCodeFunction,
    rt: &neovm_value::value::jit_runtime::RuntimeState,
) -> Option<u32> {
    let ops_len = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc)
        .map_or(0, |o| o.len());
    let base = nmjit_size_tier_threshold(ops_len)?;
    let defer = rt.profit_deferred_heat_ref().load(Ordering::Relaxed);
    Some(base.max(defer))
}

#[cfg(feature = "jit")]
fn nmjit_required_osr_tier_threshold(
    ops: &[crate::emacs_core::bytecode::Op],
    constants: &[neovm_value::value::Value],
    dyn_prefix: usize,
) -> Option<u32> {
    let base_thresh = nmjit_size_tier_threshold(ops.len())?;
    let defer_factor = crate::emacs_core::jit::profit_defer_factor();
    // Small OSR loops (`<= 120` ops, e.g. `lisp--match-hidden-arg`) compile in
    // microseconds and pay back immediately; large call-heavy bodies (`> 120`
    // ops) defer to `profit_defer_factor * base_thresh` so OSR never bypasses
    // entry deferral with multi-header 50 KB compiles.
    if ops.len() > 120
        && crate::emacs_core::jit::hot_threshold() > 4
        && bytecode_ssa_is_call_heavy(ops, constants, dyn_prefix)
    {
        if defer_factor == 0 {
            return None;
        }
        if defer_factor > 1 {
            return Some(base_thresh.saturating_mul(defer_factor));
        }
    }
    Some(base_thresh)
}

#[cfg(feature = "jit")]
fn nmjit_required_tier_threshold(
    ops: &[crate::emacs_core::bytecode::Op],
    constants: &[neovm_value::value::Value],
    dyn_prefix: usize,
) -> Option<u32> {
    let base_thresh = nmjit_size_tier_threshold(ops.len())?;
    let defer_factor = crate::emacs_core::jit::profit_defer_factor();
    if crate::emacs_core::jit::hot_threshold() > 4
        && bytecode_ssa_is_call_heavy(ops, constants, dyn_prefix)
    {
        if defer_factor == 0 {
            return None;
        }
        if defer_factor > 1 {
            return Some(base_thresh.saturating_mul(defer_factor));
        }
    }
    Some(base_thresh)
}

#[cfg(feature = "jit")]
struct SsaOpProfile {
    has_call: bool,
    has_bind: bool,
    call_count: usize,
    compute_count: usize,
    handler_count: usize,
    has_heavy_compute: bool,
    has_sqrt_call: bool,
    has_inlined_pure_subr: bool,
}

#[cfg(feature = "jit")]
fn scan_ssa_op_profile(
    ops: &[crate::emacs_core::bytecode::Op],
    consts: &[neovm_value::value::Value],
    dyn_prefix: usize,
) -> Option<SsaOpProfile> {
    use crate::emacs_core::bytecode::Op;
    let mut has_call = false;
    let mut has_bind = false;
    let mut call_count: usize = 0;
    let mut compute_count: usize = 0;
    let mut handler_count: usize = 0;
    let mut has_heavy_compute = false;
    let mut has_sqrt_call = false;
    let mut has_inlined_pure_subr = false;
    // Exact zero-allocation basic-block stack simulation tagging callee
    // constants: 0 = other, 1 = `sqrt`, 2 = 1-arg inlined pure subr
    // (`recordp`, `type-of`, `cl-type-of`, `symbol-with-pos-p`, `fboundp`,
    // `vectorp`, `byte-code-function-p`), 3 = 2-arg inlined pure subr
    // (`plist-get`), 4 = 2-or-3-arg inlined pure subr (`gethash`).
    let mut callee_stack = [0u8; 64];
    let mut sp: usize = 0;
    let push = |stack: &mut [u8; 64], sp: &mut usize, val: u8| {
        if *sp < stack.len() {
            stack[*sp] = val;
        }
        *sp += 1;
    };
    let pop = |stack: &[u8; 64], sp: &mut usize| -> u8 {
        if *sp == 0 {
            return 0;
        }
        *sp -= 1;
        if *sp < stack.len() { stack[*sp] } else { 0 }
    };
    for op in ops {
        match *op {
            Op::Constant(idx) => {
                let tag = if usize::from(idx) >= dyn_prefix {
                    consts
                        .get(idx as usize)
                        .and_then(|c| c.as_bare_symbol_id())
                        .filter(|&id| neovm_value::intern::is_canonical_id(id))
                        .map_or(0, |id| match neovm_value::intern::resolve_sym(id) {
                            "sqrt" => 1,
                            "recordp"
                            | "type-of"
                            | "cl-type-of"
                            | "symbol-with-pos-p"
                            | "fboundp"
                            | "vectorp"
                            | "byte-code-function-p" => 2,
                            "plist-get" => 3,
                            "gethash" => 4,
                            _ => 0,
                        })
                } else {
                    0
                };
                push(&mut callee_stack, &mut sp, tag);
            }
            Op::Nil | Op::True => push(&mut callee_stack, &mut sp, 0),
            Op::Dup => {
                let top = if sp > 0 && sp - 1 < callee_stack.len() {
                    callee_stack[sp - 1]
                } else {
                    0
                };
                push(&mut callee_stack, &mut sp, top);
            }
            Op::StackRef(n) => {
                let depth = usize::from(n);
                let val = if depth < sp && sp - 1 - depth < callee_stack.len() {
                    callee_stack[sp - 1 - depth]
                } else {
                    0
                };
                push(&mut callee_stack, &mut sp, val);
            }
            Op::Pop => {
                let _ = pop(&callee_stack, &mut sp);
            }
            Op::StackSet(n) => {
                let val = pop(&callee_stack, &mut sp);
                let depth = usize::from(n);
                if depth > 0 && depth <= sp && sp - depth < callee_stack.len() {
                    callee_stack[sp - depth] = val;
                }
            }
            Op::DiscardN(n) => {
                let keep_tos = (n & 0x80) != 0;
                let count = usize::from(n & 0x7f);
                let tos = if keep_tos {
                    pop(&callee_stack, &mut sp)
                } else {
                    0
                };
                sp = sp.saturating_sub(count);
                if keep_tos {
                    push(&mut callee_stack, &mut sp, tos);
                }
            }
            Op::Goto(_)
            | Op::GotoIfNil(_)
            | Op::GotoIfNotNil(_)
            | Op::GotoIfNilElsePop(_)
            | Op::GotoIfNotNilElsePop(_)
            | Op::Switch
            | Op::Return => {
                sp = 0;
            }
            Op::VarRef(_) => {
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::VarSet(_) => {
                let _ = pop(&callee_stack, &mut sp);
            }
            Op::VarBind(_) => {
                has_bind = true;
                let _ = pop(&callee_stack, &mut sp);
            }
            Op::UnwindProtectPop => {
                has_bind = true;
                handler_count += 1;
                let _ = pop(&callee_stack, &mut sp);
            }
            Op::Unbind(_)
            | Op::SaveCurrentBuffer
            | Op::SaveExcursion
            | Op::SaveRestriction
            | Op::PopHandler => {
                has_bind = true;
            }
            Op::PushConditionCase(_) => {
                has_bind = true;
                handler_count += 1;
            }
            Op::PushConditionCaseRaw(_) | Op::PushCatch(_) => {
                has_bind = true;
                handler_count += 1;
                let _ = pop(&callee_stack, &mut sp);
            }
            Op::Throw => {
                has_bind = true;
                sp = 0;
            }
            Op::Add1 | Op::Sub1 | Op::Negate => {
                compute_count += 1;
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Null
            | Op::Not
            | Op::Consp
            | Op::Listp
            | Op::Symbolp
            | Op::Integerp
            | Op::Numberp
            | Op::Stringp
            | Op::Car
            | Op::Cdr
            | Op::CarSafe
            | Op::CdrSafe
            | Op::Length
            | Op::Nreverse
            | Op::SymbolFunction
            | Op::SymbolValue => {
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Add
            | Op::Sub
            | Op::Eqlsign
            | Op::Lss
            | Op::Gtr
            | Op::Leq
            | Op::Geq
            | Op::Max
            | Op::Min => {
                compute_count += 1;
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Eq
            | Op::Cons
            | Op::Setcar
            | Op::Setcdr
            | Op::Nth
            | Op::Nthcdr
            | Op::Elt
            | Op::Memq
            | Op::Member
            | Op::Assq
            | Op::Equal
            | Op::StringEqual
            | Op::StringLessp
            | Op::Nconc
            | Op::Set
            | Op::Get => {
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Fset => {
                call_count += 1;
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Substring | Op::Put => {
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::List(n) | Op::Concat(n) if n <= super::ssa_compiler::MAX_NMJIT_LIST_ARGS => {
                for _ in 0..n {
                    let _ = pop(&callee_stack, &mut sp);
                }
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Mul | Op::Div | Op::Rem | Op::Aref => {
                has_heavy_compute = true;
                compute_count += 1;
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Aset => {
                has_heavy_compute = true;
                compute_count += 1;
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Call(n) if (n as usize) <= super::runtime_v2::MAX_NMJIT_CALL_ARGS => {
                for _ in 0..n {
                    let _ = pop(&callee_stack, &mut sp);
                }
                let callee_tag = pop(&callee_stack, &mut sp);
                if n == 1 && callee_tag == 1 {
                    has_call = true;
                    has_sqrt_call = true;
                    compute_count += 1;
                } else if (n == 1 && callee_tag == 2)
                    || (n == 2 && callee_tag == 3)
                    || ((n == 2 || n == 3) && callee_tag == 4)
                {
                    has_inlined_pure_subr = true;
                    compute_count += 1;
                } else {
                    has_call = true;
                    call_count += 1;
                }
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::Apply(n) if (n as usize) <= super::runtime_v2::MAX_NMJIT_CALL_ARGS => {
                has_call = true;
                call_count += 1;
                for _ in 0..n {
                    let _ = pop(&callee_stack, &mut sp);
                }
                let _ = pop(&callee_stack, &mut sp);
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::CallBuiltinSym(sym, n)
                if (n as usize) <= super::runtime_v2::MAX_NMJIT_CALL_ARGS =>
            {
                if super::ssa_compiler::detect_inlined_cbsym(sym, n).is_some() {
                    compute_count += 1;
                    has_inlined_pure_subr = true;
                } else {
                    has_call = true;
                    call_count += 1;
                }
                for _ in 0..n {
                    let _ = pop(&callee_stack, &mut sp);
                }
                push(&mut callee_stack, &mut sp, 0);
            }
            Op::CallBuiltin(_, n) if (n as usize) <= super::runtime_v2::MAX_NMJIT_CALL_ARGS => {
                has_call = true;
                call_count += 1;
                for _ in 0..n {
                    let _ = pop(&callee_stack, &mut sp);
                }
                push(&mut callee_stack, &mut sp, 0);
            }
            _ => return None,
        }
    }
    Some(SsaOpProfile {
        has_call,
        has_bind,
        call_count,
        compute_count,
        handler_count,
        has_heavy_compute,
        has_sqrt_call,
        has_inlined_pure_subr,
    })
}

#[cfg(feature = "jit")]
fn bytecode_ssa_is_call_heavy(
    ops: &[crate::emacs_core::bytecode::Op],
    constants: &[neovm_value::value::Value],
    dyn_prefix: usize,
) -> bool {
    match scan_ssa_op_profile(ops, constants, dyn_prefix) {
        Some(p) => p.call_count > p.compute_count,
        None => true,
    }
}

#[cfg(feature = "jit")]
fn bytecode_ssa_eligible(bc: &ByteCodeFunction) -> bool {
    let Some(ops) = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc) else {
        return false;
    };
    if bytecode_has_backward_branch(bc) {
        return true;
    }
    // With zero-lock fast leaf entry (`run_nmjit_leaf_fast_on_main`) and
    // lazy first-transition pinning, hot straight-line functions >= 4 ops
    // (e.g. `org-element-type`, `eieio-object-p`, `class-p`,
    // `org-element--property-idx`, `eieio-barf-if-slot-unbound`) amortize
    // native entry cleanly; tiny 1-3 op wrappers stay on the iterative VM.
    ops.len() >= 4
}

/// Fast one-pass static eligibility filter for Main/open-era Bcall tiering (`S4`).
///
/// Returns `true` when `bc` has not yet decoded its ops (so lazy `.elc`
/// functions are not prematurely rejected) or when every decoded opcode is in
/// the supported SSA subset AND profitability holds.
#[cfg(feature = "jit")]
fn bytecode_ssa_candidate_quick(bc: &ByteCodeFunction) -> bool {
    let Some(ops) = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc) else {
        return true;
    };
    if !bytecode_ssa_eligible(bc) {
        return false;
    }
    let dyn_prefix = bc.runtime().as_ref().map_or(0, |r| {
        r.patched_prefix_ref().load(Ordering::Relaxed) as usize
    });
    let Some(p) = scan_ssa_op_profile(ops, bc.constants().as_slice(), dyn_prefix) else {
        return false;
    };
    let has_backedge = bytecode_has_backward_branch(bc);
    if !has_backedge {
        return (!p.has_bind && !p.has_call && (ops.len() >= 8 || p.has_inlined_pure_subr))
            || (p.has_sqrt_call && ops.len() >= 32)
            || ops.len() >= 12;
    }
    !p.has_call
        || p.has_sqrt_call
        || (p.has_heavy_compute && p.call_count <= p.compute_count)
        || ops.len() >= 24
}

#[cfg(all(test, feature = "jit"))]
pub(crate) fn bytecode_ssa_candidate_quick_for_test(bc: &ByteCodeFunction) -> bool {
    bytecode_ssa_candidate_quick(bc)
}

#[cfg(feature = "jit")]
fn bytecode_has_backward_branch(bc: &ByteCodeFunction) -> bool {
    use crate::emacs_core::bytecode::Op;
    let Some(ops) = crate::emacs_core::eval::parallel_exec::dispatch::ready_bytecode_ops(bc) else {
        return false;
    };
    ops.iter().enumerate().any(|(pc, op)| match *op {
        Op::Goto(t)
        | Op::GotoIfNil(t)
        | Op::GotoIfNotNil(t)
        | Op::GotoIfNilElsePop(t)
        | Op::GotoIfNotNilElsePop(t) => (t as usize) <= pc,
        _ => false,
    })
}
