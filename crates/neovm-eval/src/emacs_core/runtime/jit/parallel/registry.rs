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
    CompiledLoopCode, NmjitLoopClassification, NmjitLoopEntry, NmjitLoopPlan, classify_nmjit_loop,
};
use super::runtime_v2::{DeoptDesc, NmjitLoopExit, NmjitRunOutcome, OwnerRuntimeV2};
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
use neovm_value::value::jit_runtime::{NmjitLoopSlotProbe, set_nmjit_loop_slot_word};
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};

/// Explicit per-era upper bound on active compiled looping `nmjit` kernels
/// (`JIT-MODERN-r1` Item 3(c) memory-bound policy). When full, the oldest
/// compiled loop is retired for stop-bound grace reclamation.
pub(crate) const MAX_COMPILED_LOOPS: usize = 2048;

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
    min_constants_len: usize,
    is_cons_listlen: bool,
    supports_mid_body_deopt: bool,
    inlines_sqrt: bool,
    id: NmjitLeafId,
}

#[cfg(feature = "jit")]
impl NmjitLoopDispatch {
    #[inline(always)]
    pub(crate) fn is_cons_listlen(self) -> bool {
        self.is_cons_listlen
    }

    #[inline(always)]
    pub(crate) fn supports_mid_body_deopt(self) -> bool {
        self.supports_mid_body_deopt
    }

    #[inline(always)]
    pub(crate) fn inlines_sqrt(self) -> bool {
        self.inlines_sqrt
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

struct RegistryState {
    next_id: u64,
    active: HashMap<NmjitLeafId, RegisteredLeaf>,
    retired: Vec<RetiredEntry>,
    /// Map from monotonic per-template `RuntimeState::compiled_id` (`u64`,
    /// never a GC heap pointer or `Value::bits()`) to its active compiled loop
    /// id, pinned fast-dispatch handle pointer, and compiled `patched_prefix`
    /// width (`S2` / Item 6(a) / `R7`).
    by_source_id: HashMap<u64, (NmjitLeafId, u64, usize)>,
    /// FIFO eviction order of active compiled loops (bounded by
    /// `max_compiled_loops`, default [`MAX_COMPILED_LOOPS`]).
    loop_order: VecDeque<(u64, NmjitLeafId)>,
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
    /// Active native frame anchors pinned by mutators currently stopped or
    /// running nested Lisp inside `on_poll` (e.g., Main during `green_yield` or
    /// `maybe_quit_slow`). On EVERY `reclaim_with_grace(&mut EraGraceReceipt)`
    /// (`AllStopped`), the keeper walks every pinned anchor chain through the
    /// exact same `find_loop_by_pc` lookup used for parallel owners (`F1`).
    ///
    /// Stored as `(token, anchor_ptr_as_usize)` so `RegistryState` remains
    /// `Send`; [`PinnedNativeAnchorGuard`] removes the token under `self.state`
    /// before the mutator's stack frame holding `NativeFrameAnchor` unwinds.
    pinned_anchors: Vec<(u64, usize)>,
    next_anchor_token: u64,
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

/// Era-scoped owner of compiled `nmjit` code mappings.
///
/// Automatically `Send + Sync`: all `Send` executable owners reside inside
/// `RwLock<RegistryState>`. Readers copy finalized immutable entry pointers
/// under a shared read lock (zero shared atomic RMW `active_calls` counter);
/// retired mappings stay alive until stop-bound [`EraGraceReceipt`] AND
/// stop-time stack-scan liveness prove zero frames remain on any stopped stack.
pub(crate) struct NmjitCodeRegistry {
    heap: HeapIdentity,
    state: Mutex<RegistryState>,
    retired_count: AtomicUsize,
    /// Globally unique monotonic `u32` generation word gating lock-free
    /// per-function `RuntimeState::nmjit_loop_slot` dispatch (`S2` / `F3`).
    /// Re-minted on every `retire()` so retired kernels are never entered from
    /// per-function caches; `0` means exhausted (fail-closed, never matches).
    dispatch_epoch: AtomicU32,
    /// Deduplicates concurrent compiles of the same `source_id` across
    /// parallel owners and Main (`R6` / `S1`): ONLY the winner compiles and
    /// publishes; any concurrent caller seeing `source_id` already in flight
    /// immediately returns `Ok(None)` and runs the bytecode VM for that call
    /// (zero waiting, zero deadlock with Main/keeper stops).
    #[cfg(feature = "jit")]
    compiling_sources: Mutex<HashSet<u64>>,
    /// Test-only hook invoked inside the compile closure (outside `RunAccess`
    /// on parallel owners) to test deterministic races: prefix widening during
    /// compile (`S3`), keeper stop during owner compile (`S1`), and
    /// Main-as-loser non-blocking fallback (`S1`).
    #[cfg(all(test, feature = "jit"))]
    test_compile_hook: Mutex<Option<Box<dyn FnMut(u64) + Send>>>,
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
            state: Mutex::new(RegistryState {
                next_id: 1,
                active: HashMap::new(),
                retired: Vec::new(),
                by_source_id: HashMap::new(),
                loop_order: VecDeque::new(),
                max_compiled_loops: MAX_COMPILED_LOOPS,
                #[cfg(feature = "jit")]
                dispatch_handles: Vec::new(),
                #[cfg(feature = "jit")]
                free_dispatch_handles: Vec::new(),
                #[cfg(feature = "jit")]
                active_handle_idx: HashMap::new(),
                live_on_stopped_stacks: HashSet::new(),
                pinned_anchors: Vec::new(),
                next_anchor_token: 1,
                #[cfg(test)]
                test_stack_pins: HashMap::new(),
            }),
            retired_count: AtomicUsize::new(0),
            dispatch_epoch: AtomicU32::new(initial_epoch),
            #[cfg(feature = "jit")]
            compiling_sources: Mutex::new(HashSet::new()),
            #[cfg(all(test, feature = "jit"))]
            test_compile_hook: Mutex::new(None),
        }
    }

    /// Current lock-free dispatch epoch for per-function `nmjit_loop_slot`
    /// lookups (`S2`).
    #[inline(always)]
    pub(crate) fn dispatch_epoch(&self) -> u32 {
        self.dispatch_epoch.load(Ordering::Acquire)
    }

    /// Lock-free check for whether any retired `nmjit` code awaits stop-bound
    /// grace reclamation (`B18`).
    #[inline]
    pub(crate) fn has_retired(&self) -> bool {
        self.retired_count.load(Ordering::Acquire) > 0
    }

    #[inline]
    pub(crate) fn heap_identity(&self) -> HeapIdentity {
        self.heap
    }

    fn try_read_state(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        match self.state.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::WouldBlock) => Err(NmjitRegistryError::Busy),
            Err(TryLockError::Poisoned(_)) => Err(NmjitRegistryError::Poisoned),
        }
    }

    fn try_write_state(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        self.try_read_state()
    }

    fn read_state_blocking(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        self.state.lock().map_err(|_| NmjitRegistryError::Poisoned)
    }

    fn write_state_blocking(&self) -> Result<MutexGuard<'_, RegistryState>, NmjitRegistryError> {
        self.state.lock().map_err(|_| NmjitRegistryError::Poisoned)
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
        self.lookup_or_compile_loop_fast_with_decode(bc, false, |f| Ok(f()))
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
        self.lookup_or_compile_loop_fast_with_decode(bc, false, run_compile)
    }

    /// Main-thread entry point allowing lazy `.elc` opcode decoding on the cold
    /// compile slow path.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn lookup_or_compile_loop_fast_on_main(
        &self,
        bc: &ByteCodeFunction,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError> {
        self.lookup_or_compile_loop_fast_with_decode(bc, true, |f| Ok(f()))
    }

    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn swap_dispatch_epoch_for_test(&self, new_epoch: u32) -> u32 {
        self.dispatch_epoch.swap(new_epoch, Ordering::AcqRel)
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
        let epoch = self.dispatch_epoch.load(Ordering::Acquire);
        if epoch != 0 {
            match rt.probe_nmjit_loop_slot(epoch) {
                NmjitLoopSlotProbe::Ineligible => {
                    bc.mark_nmjit_ssa_ineligible_memo();
                    return NmjitBcallProbe::Ineligible;
                }
                NmjitLoopSlotProbe::Compiled(_) => return NmjitBcallProbe::DispatchNmjit,
                NmjitLoopSlotProbe::Stale => {
                    if rt.heat_ref().load(Ordering::Relaxed)
                        < crate::emacs_core::jit::hot_threshold()
                    {
                        let next = rt
                            .heat_ref()
                            .fetch_add(1, Ordering::Relaxed)
                            .saturating_add(1);
                        if next < crate::emacs_core::jit::hot_threshold() {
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
            if crate::emacs_core::eval::parallel_exec::vm::ready_bytecode_ops(bc).is_some() {
                bc.mark_nmjit_ssa_candidate_memo();
            }
        }
        let prev = rt.heat_ref().load(Ordering::Relaxed);
        let next = if prev < u32::MAX {
            rt.heat_ref()
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1)
        } else {
            u32::MAX
        };
        if next < crate::emacs_core::jit::hot_threshold() {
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
        let epoch = self.dispatch_epoch.load(Ordering::Acquire);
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
                    return Ok(Some(dispatch));
                }
                NmjitLoopSlotProbe::Unclassified => {
                    if !bc.is_nmjit_ssa_candidate_memo() {
                        if !bytecode_ssa_candidate_quick(bc) {
                            bc.mark_nmjit_ssa_ineligible_memo();
                            rt.mark_nmjit_loop_ineligible();
                            return Ok(None);
                        }
                        if crate::emacs_core::eval::parallel_exec::vm::ready_bytecode_ops(bc)
                            .is_some()
                        {
                            bc.mark_nmjit_ssa_candidate_memo();
                        }
                    }
                    let prev = rt.heat_ref().load(Ordering::Relaxed);
                    let next = if prev < u32::MAX {
                        rt.heat_ref()
                            .fetch_add(1, Ordering::Relaxed)
                            .saturating_add(1)
                    } else {
                        u32::MAX
                    };
                    if next < crate::emacs_core::jit::hot_threshold() {
                        return Ok(None);
                    }
                }
                NmjitLoopSlotProbe::Stale => {}
            }
        }
        self.compile_or_publish_loop_slow(bc, allow_decode, run_compile)
    }

    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    fn compile_or_publish_loop_slow<F>(
        &self,
        bc: &ByteCodeFunction,
        allow_decode: bool,
        run_compile: F,
    ) -> Result<Option<NmjitLoopDispatch>, NmjitRegistryError>
    where
        F: FnOnce(
            &mut dyn FnMut() -> Result<CompiledLoopCode, ParallelCompileError>,
        )
            -> Result<Result<CompiledLoopCode, ParallelCompileError>, RendezvousError>,
    {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt as _;
        /// RAII guard removing `source_id` from `compiling_sources` on every
        /// exit (success, error, or panic).
        struct InFlightGuard<'a> {
            set: &'a Mutex<HashSet<u64>>,
            source_id: u64,
        }
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                let mut s = self.set.lock().unwrap_or_else(|e| e.into_inner());
                s.remove(&self.source_id);
            }
        }

        // Respect Q6 heat threshold even when `bc.runtime()` was previously
        // `Stale` (e.g. after `retire()`) or when `dispatch_epoch == 0`.
        if let Some(rt) = bc.runtime().as_deref() {
            let cur_heat = rt.heat_ref().load(Ordering::Relaxed);
            if cur_heat < crate::emacs_core::jit::hot_threshold() {
                return Ok(None);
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
                    NmjitLoopClassification::Ineligible => (None, bytecode_ssa_eligible(bc)),
                }
            }
            NmjitLoopClassification::Ineligible => (None, bytecode_ssa_eligible(bc)),
        };
        if plan_opt.is_none() && !try_ssa {
            bc.mark_nmjit_ssa_ineligible_memo();
            if let Some(rt) = bc.runtime().as_deref() {
                rt.mark_nmjit_loop_ineligible();
            }
            return Ok(None);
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
        let cur_patched_prefix = bc.jit_runtime().patched_prefix();
        {
            let state = self.read_state_blocking()?;
            if let Some(&(existing_id, handle_ptr, compiled_prefix)) =
                state.by_source_id.get(&source_id)
                && state.active.contains_key(&existing_id)
                && compiled_prefix >= cur_patched_prefix
            {
                let epoch = self.dispatch_epoch.load(Ordering::Acquire);
                if epoch != 0
                    && let Some(rt) = rt_arc.as_deref()
                {
                    // SAFETY: `handle_ptr` points to a pinned `Box<NmjitLoopDispatch>`
                    // owned by `self`; `set_nmjit_loop_slot_word` serializes
                    // cross-registry publications internally.
                    let _ = unsafe { set_nmjit_loop_slot_word(rt, handle_ptr, epoch) };
                }
                // SAFETY: `self.state` lock is held (`state`), preventing
                // `reclaim_with_grace` from freeing any entry in
                // `state.dispatch_handles`, so `handle_ptr` points to a live
                // pinned `Box<NmjitLoopDispatch>`.
                let dispatch = unsafe { *(handle_ptr as *const NmjitLoopDispatch) };
                return Ok(Some(dispatch));
            }
        }
        // Non-blocking compile deduplication (`S1`): NEVER block on another
        // thread's compile. If `source_id` is already in flight, immediately
        // return `Ok(None)` so this caller runs the bytecode VM for this call
        // while the single winner compiles and publishes.
        {
            let mut in_flight = self
                .compiling_sources
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !in_flight.insert(source_id) {
                return Ok(None);
            }
        }
        let _in_flight_guard = InFlightGuard {
            set: &self.compiling_sources,
            source_id,
        };

        let (compiled, compiled_prefix) = if let Some(plan) = plan_opt {
            let mut plan_cell = Some(plan);
            let mut work = || {
                #[cfg(test)]
                self.invoke_test_compile_hook(source_id);
                let p = plan_cell.take().expect("compile work invoked once");
                CompiledLoopCode::compile(&p)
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
            let ops_len = crate::emacs_core::eval::parallel_exec::vm::ready_bytecode_ops(bc)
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
                self.invoke_test_compile_hook(source_id);
                let snap = snap_cell.take().expect("ssa compile work invoked once");
                snap.compile()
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
        let mut state = self.write_state_blocking()?;
        let mut epoch = self.dispatch_epoch.load(Ordering::Acquire);
        // Re-check permanent ineligibility and dynamic prefix width under the
        // state lock (`S3`/`S4`): discard the compiled leaf if another thread
        // force-marked this source ineligible OR widened `patched_prefix` while
        // we were compiling outside `RunAccess`.
        if let Some(rt) = rt_arc.as_deref() {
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
            state.by_source_id.get(&source_id)
            && state.active.contains_key(&existing_id)
        {
            if existing_prefix >= compiled_prefix {
                if epoch != 0
                    && let Some(rt) = rt_arc.as_deref()
                {
                    // SAFETY: pinned `Box<NmjitLoopDispatch>` owned by `self`.
                    let _ = unsafe { set_nmjit_loop_slot_word(rt, handle_ptr, epoch) };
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
            state.by_source_id.remove(&source_id);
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
        // when at capacity so executable code memory stays bounded per era.
        let mut evicted_any = false;
        while state.loop_order.len() >= state.max_compiled_loops {
            let Some((old_source_id, old_id)) = state.loop_order.pop_front() else {
                break;
            };
            if let Some(old_leaf) = state.active.remove(&old_id) {
                state.by_source_id.retain(|&sid, (existing_id, _, _)| {
                    !(sid == old_source_id && *existing_id == old_id)
                });
                let old_handle_idx = state.active_handle_idx.remove(&old_id);
                state.retired.push(RetiredEntry {
                    id: old_id,
                    leaf: old_leaf,
                    handle_idx: old_handle_idx,
                });
                evicted_any = true;
            }
        }
        if evicted_any {
            let fresh_epoch = alloc_nmjit_dispatch_epoch();
            self.dispatch_epoch.store(fresh_epoch, Ordering::Release);
            epoch = fresh_epoch;
            self.retired_count
                .store(state.retired.len(), Ordering::Release);
        }

        let id = NonZeroU64::new(state.next_id).ok_or(NmjitRegistryError::Exhausted)?;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or(NmjitRegistryError::Exhausted)?;
        let leaf_id = NmjitLeafId(id);
        // SAFETY: `compiled` is being inserted into `state.active` below and
        // stays alive until stop-bound grace reclamation proves zero live frames.
        let dispatch = NmjitLoopDispatch {
            entry: unsafe { compiled.raw_entry() },
            nargs: compiled.nargs(),
            optional_nargs: compiled.optional_nargs(),
            min_constants_len: compiled.min_constants_len(),
            is_cons_listlen: compiled.is_cons_listlen(),
            supports_mid_body_deopt: compiled.supports_mid_body_deopt(),
            inlines_sqrt: compiled.inlines_sqrt(),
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
            .by_source_id
            .insert(source_id, (leaf_id, handle_ptr, compiled_prefix));
        state.loop_order.push_back((source_id, leaf_id));
        if epoch != 0
            && let Some(rt) = rt_arc.as_deref()
        {
            // SAFETY: `handle_ptr >= 2` points to `boxed` owned by `state.dispatch_handles`
            // for the lifetime of `self`; `set_nmjit_loop_slot_word` serializes
            // cross-registry publications internally.
            let _ = unsafe { set_nmjit_loop_slot_word(rt, handle_ptr, epoch) };
        }
        Ok(Some(dispatch))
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
        let Some((leaf_id, handle_ptr, _)) = state.by_source_id.remove(&source_id) else {
            return false;
        };
        let Some(leaf) = state.active.remove(&leaf_id) else {
            return false;
        };
        state.loop_order.retain(|&(_, id)| id != leaf_id);
        if let Some(rt) = bc.runtime().as_deref() {
            rt.clear_nmjit_loop_slot_for_retire(handle_ptr);
        }
        self.dispatch_epoch
            .store(alloc_nmjit_dispatch_epoch(), Ordering::Release);
        let handle_idx = state.active_handle_idx.remove(&leaf_id);
        state.retired.push(RetiredEntry {
            id: leaf_id,
            leaf,
            handle_idx,
        });
        self.retired_count
            .store(state.retired.len(), Ordering::Release);
        true
    }

    /// Record a real runtime deopt on `leaf_id`; once the leaf reaches
    /// [`NMJIT_MAX_DEOPTS`], permanently mark `bc`'s slot ineligible FIRST and
    /// then retire ONLY this source's leaf (per-source retirement, WITHOUT
    /// re-minting the era-wide `dispatch_epoch`, so every other compiled
    /// function stays on its lock-free fast path; `R6` / `S4`).
    #[cfg(feature = "jit")]
    pub(crate) fn record_deopt_and_maybe_retire(
        &self,
        leaf_id: NmjitLeafId,
        bc: &ByteCodeFunction,
    ) -> bool {
        let count = {
            let Ok(state) = self.read_state_blocking() else {
                return false;
            };
            match state.active.get(&leaf_id) {
                Some(RegisteredLeaf::Loop(code)) => code.record_deopt(),
                _ => return false,
            }
        };
        if count >= NMJIT_MAX_DEOPTS {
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
            let Some((cur_leaf_id, _, _)) = state.by_source_id.remove(&source_id) else {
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
            self.retired_count
                .store(state.retired.len(), Ordering::Release);
            return true;
        }
        false
    }

    /// Test-only: install a callback invoked inside the compile closure (outside
    /// `RunAccess` on parallel owners) for deterministic concurrency tests.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn set_test_compile_hook(&self, hook: Option<Box<dyn FnMut(u64) + Send>>) {
        *self
            .test_compile_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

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

    /// Test-only: hold `source_id` in `compiling_sources` to simulate another
    /// thread mid-compile for non-blocking loser tests (`S1`).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn insert_in_flight_for_test(&self, source_id: u64) {
        self.compiling_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(source_id);
    }

    /// Test-only: release `source_id` from `compiling_sources`.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn remove_in_flight_for_test(&self, source_id: u64) {
        self.compiling_sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&source_id);
    }

    /// Test-only: number of slots allocated in `dispatch_handles` (`N5` slot reuse proof).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn dispatch_handle_capacity_for_test(&self) -> usize {
        self.read_state_blocking()
            .map(|state| state.dispatch_handles.len())
            .unwrap_or(0)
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
                Some(RegisteredLeaf::Loop(code)) => NmjitLoopDispatch {
                    // SAFETY: `self` never frees a mapping on `retire`:
                    // reclamation requires `&mut EraGraceReceipt` (`AllStopped`)
                    // AND stop-time stack-scan liveness proving no stopped
                    // stack contains a frame inside this code span.
                    entry: unsafe { code.raw_entry() },
                    nargs: code.nargs(),
                    optional_nargs: code.optional_nargs(),
                    min_constants_len: code.min_constants_len(),
                    is_cons_listlen: code.is_cons_listlen(),
                    supports_mid_body_deopt: code.supports_mid_body_deopt(),
                    inlines_sqrt: code.inlines_sqrt(),
                    id,
                },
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
        let mut state = self.state.lock().map_err(|_| RendezvousError::Poisoned)?;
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
            let state = self.state.lock().map_err(|_| RendezvousError::Poisoned)?;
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
            let state = self.state.lock().map_err(|_| RendezvousError::Poisoned)?;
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
            let state = self.state.lock().map_err(|_| RendezvousError::Poisoned)?;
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
        // Re-mint `dispatch_epoch` before releasing `state` so per-function
        // `RuntimeState::nmjit_loop_slot` readers immediately treat retired
        // entries as stale (`S2` / `F3`).
        self.dispatch_epoch
            .store(alloc_nmjit_dispatch_epoch(), Ordering::Release);
        #[cfg(feature = "jit")]
        let handle_idx = state.active_handle_idx.remove(&id);
        state.retired.push(RetiredEntry {
            id,
            leaf,
            #[cfg(feature = "jit")]
            handle_idx,
        });
        self.retired_count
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
        let mut state = self.write_state_blocking()?;
        let token = state.next_anchor_token;
        state.next_anchor_token = token.wrapping_add(1).max(1);
        if !anchor.is_null() {
            state.pinned_anchors.push((token, anchor as usize));
        }
        Ok(PinnedNativeAnchorGuard {
            registry: self,
            token,
            registered: !anchor.is_null(),
        })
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
        if receipt.heap_identity() != self.heap {
            return Err(NmjitRegistryError::WrongHeap);
        }
        let mut state = self.try_write_state()?;
        // Unified stop-time liveness scan (`F1`): re-walk every pinned native
        // anchor chain (e.g. Main parked across multiple stops in `green_yield`
        // or running nested Lisp inside `maybe_quit_slow`) on EVERY stop before
        // reclaiming retired code.
        #[cfg(feature = "jit")]
        {
            let mut pinned_live = Vec::new();
            for &(_, anchor_addr) in &state.pinned_anchors {
                let mut cur = anchor_addr as *const super::runtime_v2::NativeFrameAnchor;
                let mut depth = 0usize;
                while !cur.is_null() && depth < 1024 {
                    depth += 1;
                    // SAFETY: `PinnedNativeAnchorGuard` holds the anchor pinned
                    // on its mutator's stack until `Drop` removes it under
                    // `self.state`, and `&mut EraGraceReceipt` proves `AllStopped`
                    // (no mutator is concurrently unlinking or mutating its chain).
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
        self.retired_count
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
        Ok(NmjitRegistryStats {
            active: state.active.len(),
            retired: state.retired.len(),
            live_on_stack: state.live_stack_count(),
            pinned_anchors: state.pinned_anchors.len(),
        })
    }

    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self.state.lock().unwrap();
            panic!("intentional registry poison");
        }));
    }

    #[cfg(test)]
    pub(super) fn hold_state_lock_for_test<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.state.lock().unwrap();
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
            let mut state = self.state.lock().unwrap();
            *state.test_stack_pins.entry(id).or_insert(0) += 1;
        }
        struct Unpin<'a> {
            registry: &'a NmjitCodeRegistry,
            id: NmjitLeafId,
        }
        impl Drop for Unpin<'_> {
            fn drop(&mut self) {
                if let Ok(mut state) = self.registry.state.lock() {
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
        let state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        (state.active.len(), state.retired.len())
    }
}

/// RAII pin keeping a live [`super::runtime_v2::NativeFrameAnchor`] chain
/// registered with [`NmjitCodeRegistry`] across arbitrary keeper stops (`F1`).
///
/// Unregisters the anchor under `registry.state` on `Drop` BEFORE the owning
/// trampoline frame unlinks `NativeFrameAnchor`.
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
        if let Ok(mut state) = self.registry.state.lock()
            && let Some(pos) = state
                .pinned_anchors
                .iter()
                .rposition(|&(tok, _)| tok == self.token)
        {
            state.pinned_anchors.swap_remove(pos);
        }
    }
}

/// True if `bc` has decoded executable ops containing at least one backward jump
/// (loop back-edge). Straight-line helpers stay interpreted until Slice 3.3
/// inlining, matching `Q6` and Slice 3.1's loop-profitability discipline.
#[cfg(feature = "jit")]
fn bytecode_ssa_eligible(bc: &ByteCodeFunction) -> bool {
    let Some(ops) = crate::emacs_core::eval::parallel_exec::vm::ready_bytecode_ops(bc) else {
        return false;
    };
    if bytecode_has_backward_branch(bc) {
        return true;
    }
    // Straight-line bodies qualify only when large enough (>= 32 ops, e.g.
    // nbody's ~170-op `elb-applyforces`) to amortize native entry/exit cost;
    // tiny 8-31 op straight-line helpers (such as Magit's `or`/addition
    // combinators) stay negative-cached on the fast iterative interpreter path.
    ops.len() >= 32
}

/// Fast one-pass static eligibility filter for open-era Bcall tiering (`S4`).
///
/// Returns `true` when `bc` has not yet decoded its ops (so lazy `.elc`
/// functions are not prematurely rejected) or when every decoded opcode is in
/// the Slice 3.2b supported subset AND `bytecode_ssa_eligible(bc)` holds.
/// Non-candidates (e.g. dynamic bindings, `cons`-allocating helpers, or tiny
/// `< 32`-op straight-line wrappers) are immediately marked `Ineligible` on
/// Call 1 and cached in `Vm::recent_interpreter_call` with zero atomic heat
/// increments.
#[cfg(feature = "jit")]
fn bytecode_ssa_candidate_quick(bc: &ByteCodeFunction) -> bool {
    use crate::emacs_core::bytecode::Op;
    let Some(ops) = crate::emacs_core::eval::parallel_exec::vm::ready_bytecode_ops(bc) else {
        return true;
    };
    if !bytecode_ssa_eligible(bc) {
        return false;
    }
    let has_sqrt_const = bc.constants().as_slice().contains(&Value::symbol("sqrt"));
    ops.iter().all(|op| match *op {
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
        | Op::Aref
        | Op::Aset => true,
        Op::Call(1) => has_sqrt_const,
        _ => false,
    })
}

#[cfg(feature = "jit")]
fn bytecode_has_backward_branch(bc: &ByteCodeFunction) -> bool {
    use crate::emacs_core::bytecode::Op;
    let Some(ops) = crate::emacs_core::eval::parallel_exec::vm::ready_bytecode_ops(bc) else {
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
