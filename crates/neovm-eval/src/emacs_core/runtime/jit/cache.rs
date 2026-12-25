//! Per-thread compiled-code cache and the baseline JIT tier-up entry point.
//!
//! The dispatch seam (`eval.rs`) calls [`try_run_compiled`] once a function is
//! hot ([`super::Plan::Compiled`]). Compiled code is cached **per thread**,
//! keyed by the function's stable [`super::Runtime::compiled_id`]:
//!
//! - A [`CompiledLeaf`] owns executable memory and a raw code pointer, so it is
//!   `!Send + !Sync`. Each mutator owns its compiled cache and activation state.
//!   The legacy shared source leaf slot also carries an address into this cache;
//!   it still requires an owner-local replacement before parallel activation.
//! - The id is monotonic and never reused, so a function that is GC'd (freeing
//!   the memory its compiled code baked constant pointers into) can never have
//!   its stale cache entry looked up again — even after the non-moving GC reuses
//!   its heap address, the new function there gets a *new* id. Stale entries for
//!   dead functions linger until thread exit (a bounded leak), never a
//!   use-after-free.

use super::compile::lowering::{RegallocChoice, RegallocPolicy, RegallocScope, forced_regalloc};
use super::compile::{
    CompileError, CompileRequest, compile_bytecode_function_requested, profit_defer_target_heat,
};
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::jit::compile::param_shape::JitParamShape;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::ReoptLevel;
use super::compile::{
    CompiledLeaf, LeafObsSnapshot, LeafTier, LeafTotals, NativeRun, stash_pending_flow,
    take_pending_flow,
};
use super::reopt::{DeoptEvent, LeafOrigin};
use super::stats;
use crate::emacs_core::bytecode::ByteCodeFunction;
use crate::emacs_core::eval::Context;
use crate::emacs_core::jit::RuntimeStateTieringExt;
use neovm_value::error::Flow;
use neovm_value::intern::SymId;
use neovm_value::symbol::Obarray;
use neovm_value::value::Value;

mod opt_evidence;
pub(crate) use opt_evidence::has_ready_opt_osr;
mod osr_wait;
#[path = "cache/source_detachment.rs"]
pub(crate) mod source_detachment;

/// Why a body is interpreted for now although it is hot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferReason {
    /// The profitability gate refused the body; its runtime carries the heat
    /// at which the compile is retried with the gate bypassed.
    NotProfitable,
    /// A deopt invalidated this body's leaf (`jit::reopt`): it re-profiles
    /// until its runtime's deferral heat, then recompiles with the tier the
    /// old leaf had earned.
    Reoptimize {
        regalloc: RegallocChoice,
        profit_gate_bypassed: bool,
        call_heavy: bool,
    },
    /// The background compile queue was full (`jit::bg`): the compile is
    /// asked again, as it was, once the body's heat doubled.
    Backlog,
    /// The compile depends on a pending optimized OSR compile of the body
    /// (`osr_wait`): asked again, as it was, once that job has settled.
    AwaitingOsr,
}

/// One thread's knowledge of a function's compiled state.
pub(crate) enum CacheEntry {
    /// Native code, ready to run. `Rc` so execution can happen *outside* the
    /// cache borrow — compiled code can `Call` back into elisp, and a hot callee
    /// re-enters this cache (a nested `borrow_mut` would panic).
    Compiled(Rc<CompiledLeaf>),
    /// A tier-spine upgrade in flight. The old leaf keeps serving native
    /// calls; both leaves' constants remain roots until install or cancel.
    /// Owned by one mutator, like Compiled; only the job's atomic cell is
    /// shared with its backend worker.
    CompiledUpgrading(Box<PendingUpgrade>),
    /// The body is outside the baseline JIT's supported subset; never retried.
    NotCompilable,
    /// Interpreted for now (see [`DeferReason`]); the runtime carries the
    /// heat at which the compile is retried (`RuntimeState::
    /// profit_deferred_heat`).
    Deferred(DeferReason),
    /// A compile whose backend runs elsewhere (`jit::bg`): interpreted until
    /// a probe installs its leaf. The pending leaf's reloc constants are GC
    /// roots like a compiled leaf's; dropping the entry cancels the job.
    Pending(Box<super::bg::PendingJob>),
}

/// A pending upgrade owned by one mutator. Boxing the pair keeps ordinary
/// dense-cache slots at two words; only the job's atomic backend cell is shared.
/// Both leaves stay rooted, and dropping the job still cancels its backend.
pub(crate) struct PendingUpgrade {
    old: Rc<CompiledLeaf>,
    job: Box<super::bg::PendingJob>,
}

impl CacheEntry {
    /// The native leaf currently serving calls, including while upgrading.
    #[inline]
    #[doc(hidden)]
    pub fn live_leaf(&self) -> Option<&Rc<CompiledLeaf>> {
        match self {
            Self::Compiled(leaf) => Some(leaf),
            Self::CompiledUpgrading(upgrade) => Some(&upgrade.old),
            Self::NotCompilable | Self::Deferred(_) | Self::Pending(_) => None,
        }
    }

    /// Consume the serving leaf; an upgrading entry's job is dropped/cancelled.
    #[doc(hidden)]
    pub fn into_live_leaf(self) -> Option<Rc<CompiledLeaf>> {
        match self {
            Self::Compiled(leaf) => Some(leaf),
            Self::CompiledUpgrading(upgrade) => Some(upgrade.old),
            Self::NotCompilable | Self::Deferred(_) | Self::Pending(_) => None,
        }
    }

    /// The front leaf remains rooted and its spec slots participate in unlinking.
    #[doc(hidden)]
    pub fn pending_job(&self) -> Option<&super::bg::PendingJob> {
        match self {
            Self::Pending(job) => Some(job),
            Self::CompiledUpgrading(upgrade) => Some(&upgrade.job),
            Self::Compiled(_) | Self::NotCompilable | Self::Deferred(_) => None,
        }
    }
}

/// Dense per-thread compiled-leaf store indexed by `compiled_id`. Ids are
/// small sequential process-uniques (`Runtime::compiled_id_or_assign`
/// fetch_adds from 1), so the id IS the index: the per-call cache probe on the
/// JIT dispatch seam becomes a bounds-checked vector load instead of a std
/// `HashMap` probe — whose SipHash alone was ~13% of a call-heavy benchmark's
/// CPU (every generic-shim call re-enters the seam and probes this cache).
#[derive(Default)]
#[doc(hidden)]
pub struct DenseCache {
    slots: Vec<Option<CacheEntry>>,
    /// Evicted Compiled leaves kept alive (see `remove`).
    retired: Vec<Rc<CompiledLeaf>>,
}

impl DenseCache {
    #[doc(hidden)]
    pub(crate) fn get(&self, id: u64) -> Option<&CacheEntry> {
        self.slots.get(id as usize).and_then(|s| s.as_ref())
    }

    #[doc(hidden)]
    pub fn remove(&mut self, id: u64) {
        if let Some(slot) = self.slots.get_mut(id as usize)
            && let Some(entry) = slot.take()
        {
            // RETIRE, don't drop: a removed Compiled leaf's raw pointer may
            // still live in some caller's SpecSlot (the disjointness rules in
            // resolve_compiled_leaf_ptr / evict_inline_dependents are believed
            // to prevent that, but the compile-everything soak segfaulted on a
            // freed-leaf read - the JIT-campaign entry crash). Keeping the Rc
            // alive makes any such pointer PERMANENTLY VALID; the spec epoch
            // guard already handles behavioral staleness. Bounded: eviction is
            // rare (inlined re-JITs on redefinition). `clear()` still drops
            // everything - a heap swap invalidates slots and leaves together.
            if let Some(leaf) = entry.into_live_leaf() {
                if leaf.obs.t2.due().is_some() {
                    super::tier2::upgrade_failed(&leaf);
                }
                self.retire(leaf);
            }
            // Every armed leaf slot (RuntimeState::leaf_slot) re-resolves:
            // a retired leaf stays ALLOCATED but is never CALLED again.
            bump_leaf_slot_epoch();
        }
    }

    /// Replace `id`'s entry with `next` (or empty it), RETIRING a compiled
    /// leaf that was there — like [`Self::remove`] but without the global
    /// leaf-slot epoch bump: the caller disarms the one leaf slot that can
    /// hold this source's leaf (`RuntimeState::disarm_leaf_slot`).
    #[doc(hidden)]
    pub(crate) fn retire_and_replace(&mut self, id: u64, next: Option<CacheEntry>) {
        let Some(slot) = self.slots.get_mut(id as usize) else {
            return;
        };
        if let Some(leaf) = std::mem::replace(slot, next).and_then(CacheEntry::into_live_leaf) {
            if leaf.obs.t2.due().is_some() {
                super::tier2::upgrade_failed(&leaf);
            }
            self.retire(leaf);
        }
    }

    /// Keep `leaf` allocated (and its reloc constants rooted) after it left
    /// its cache entry, marked [`CompiledLeaf::retired`].
    #[doc(hidden)]
    pub fn retire(&mut self, leaf: Rc<CompiledLeaf>) {
        leaf.retired.set(true);
        self.retired.push(leaf);
    }

    #[doc(hidden)]
    pub(crate) fn insert(&mut self, id: u64, entry: CacheEntry) {
        record_compiled_heap();
        let idx = id as usize;
        if self.slots.len() <= idx {
            self.slots.resize_with(idx + 1, || None);
        }
        match self.slots[idx].replace(entry) {
            Some(CacheEntry::Compiled(old)) => {
                if old.obs.t2.due().is_some() {
                    super::tier2::upgrade_failed(&old);
                }
                // No receipt on this path: keep the displaced leaf allocated.
                // Draining it is `clear`, which consumes a [`JitGracePeriod`].
                self.retire(old);
            }
            Some(CacheEntry::CompiledUpgrading(upgrade)) => {
                super::tier2::upgrade_failed(&upgrade.old);
                self.retire(upgrade.old);
            }
            _ => {}
        }
    }

    /// Take `id`'s entry out, leaving the slot empty (no retire: the caller
    /// owns what it took).
    #[doc(hidden)]
    pub(crate) fn take(&mut self, id: u64) -> Option<CacheEntry> {
        self.slots.get_mut(id as usize).and_then(Option::take)
    }

    /// `entry(id).or_insert_with(f)` equivalent.
    ///
    /// `f` receives this cache so a nested retire can park on `retired`
    /// while the caller already holds the mut borrow. `f` must not insert
    /// `id`; the slot is still empty when `f` runs.
    #[doc(hidden)]
    pub(crate) fn get_or_insert_with(
        &mut self,
        id: u64,
        f: impl FnOnce(&mut Self) -> CacheEntry,
    ) -> &mut CacheEntry {
        let idx = id as usize;
        if self.slots.len() <= idx {
            self.slots.resize_with(idx + 1, || None);
        }
        if self.slots[idx].is_none() {
            record_compiled_heap();
            let entry = f(self);
            if self.slots.len() <= idx {
                self.slots.resize_with(idx + 1, || None);
            }
            if self.slots[idx].is_none() {
                self.slots[idx] = Some(entry);
            }
        }
        self.slots[idx].as_mut().expect("slot just filled")
    }

    /// Occupied entries (id, entry) — skips empty slots.
    #[doc(hidden)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u64, &CacheEntry)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|e| (i as u64, e)))
    }

    #[doc(hidden)]
    pub(crate) fn values(&self) -> impl Iterator<Item = &CacheEntry> {
        self.slots.iter().filter_map(|s| s.as_ref())
    }

    /// Occupied-entry count (the HashMap `len()` this replaced).
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    /// Drop every slot and the retired list. `receipt` is the proof a serial
    /// mint already succeeded; only [`clear`] holds that receipt.
    #[doc(hidden)]
    pub fn clear(&mut self, receipt: &JitGracePeriod) {
        let JitGracePeriod { _private: () } = receipt;
        for entry in self.slots.iter().flatten() {
            if let Some(leaf) = entry.live_leaf() {
                if leaf.obs.t2.due().is_some() {
                    super::tier2::upgrade_failed(leaf);
                }
                fold_dropped_leaf(leaf);
            }
        }
        for leaf in &self.retired {
            fold_dropped_leaf(leaf);
        }
        self.slots.clear();
        self.retired.clear();
        bump_leaf_slot_epoch();
    }
}

thread_local! {
    /// Summed observability counters of the leaves this thread's caches
    /// dropped (heap-swap `clear`, OSR eviction), so the exit report's
    /// totals still include them. Cold: touched only when leaves are dropped.
    static DROPPED_LEAF_TOTALS: std::cell::Cell<LeafTotals> =
        const { std::cell::Cell::new(LeafTotals { leaves: 0, entries: 0, deopt_at: 0, deopt_rerun: 0, signals: 0 }) };
}

/// Park `leaf` on the entry cache's retired list.
///
/// `held` is that cache when the caller already has the mut borrow (the
/// entry compile that waits on an OSR job). Otherwise this borrows
/// `COMPILED`. The leaf stays on `retired`, which [`clear`] drains.
fn retire_displaced(held: Option<&mut DenseCache>, leaf: Rc<CompiledLeaf>) {
    if let Some(cache) = held {
        cache.retire(leaf);
        return;
    }
    COMPILED.with(|cache| cache.borrow_mut().retire(leaf));
}

fn insert_osr(held: Option<&mut DenseCache>, key: (u64, usize), entry: Option<OsrEntry>) {
    let previous = OSR_CACHE.with(|cache| cache.borrow_mut().insert(key, entry));
    if let Some(Some(old)) = previous {
        retire_displaced(held, old.leaf);
    }
}

/// Fold a leaf that is about to leave every cache into the dropped totals.
#[cold]
fn fold_dropped_leaf(leaf: &CompiledLeaf) {
    visit_leaf_family(leaf, &mut |leaf| {
        let snap = leaf.obs.snapshot();
        DROPPED_LEAF_TOTALS.with(|t| {
            let mut totals = t.get();
            totals.add(&snap);
            t.set(totals);
        });
    });
}

/// Visit the live/retired leaf and its retained T1 fallback. Each family
/// belongs to this mutator's cache; workers cannot access the fallback.
fn visit_leaf_family(leaf: &CompiledLeaf, visit: &mut impl FnMut(&CompiledLeaf)) {
    visit(leaf);
    if let Some(fallback) = leaf.tier1_fallback.borrow().as_ref() {
        visit_leaf_family(fallback, visit);
    }
}

fn leaf_reloc_count(leaf: &CompiledLeaf) -> usize {
    let mut count = 0;
    visit_leaf_family(leaf, &mut |leaf| count += leaf.reloc_values().len());
    count
}

fn leaf_gc_roots(leaf: &CompiledLeaf, roots: &mut Vec<Value>) {
    visit_leaf_family(leaf, &mut |leaf| {
        roots.extend_from_slice(leaf.reloc_values())
    });
}

/// Where a reported leaf sits in this thread's caches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum LeafState {
    /// The current leaf of its `compiled_id`.
    Live,
    /// Replaced (re-tier, stale inline, patched-prefix widening) but kept
    /// allocated for any spec slot still pointing at it.
    Retired,
    /// A T1 leaf retained by its T2 upgrade for a counted deopt's revert.
    Fallback,
    /// An OSR variant, entered only from the interpreter.
    Osr,
}

/// One leaf's line in the exit report (read at exit, on the owning thread).
#[derive(Clone, Debug)]
pub(crate) struct LeafRow {
    pub(crate) id: u64,
    /// The compile-time label (`lisp:<fn>#<id>:<tier>`), when naming was on.
    pub(crate) label: Option<Box<str>>,
    pub(crate) tier: LeafTier,
    pub(crate) state: LeafState,
    pub(crate) regalloc: RegallocChoice,
    pub(crate) clif_insts: u32,
    pub(crate) obs: LeafObsSnapshot,
    /// Immutable compiler census, copied only while collecting exit rows.
    pub(crate) opt: super::compile::opt_census::OptStats,
}

impl LeafRow {
    #[doc(hidden)]
    pub fn of(id: u64, leaf: &CompiledLeaf, state: LeafState) -> Self {
        LeafRow {
            id,
            label: leaf.obs.label.clone(),
            tier: leaf.tier(),
            state,
            regalloc: leaf.regalloc,
            clif_insts: leaf.clif_insts,
            obs: leaf.obs.snapshot(),
            opt: if super::compile::jit_opt_mode() == super::compile::OptMode::Opt {
                super::compile::opt_census::snapshot_leaf(leaf)
            } else {
                super::compile::opt_census::OptStats::default()
            },
        }
    }
}

/// Every leaf this thread still holds (live, retired, OSR), plus the summed
/// counters of the leaves it dropped. Report-time only.
pub(crate) fn leaf_report_rows() -> (Vec<LeafRow>, LeafTotals) {
    let mut rows = Vec::new();
    COMPILED.with(|c| {
        let cache = c.borrow();
        for (id, entry) in cache.iter() {
            if let Some(leaf) = entry.live_leaf() {
                rows.push(LeafRow::of(id, leaf, LeafState::Live));
                if let Some(fallback) = leaf.tier1_fallback.borrow().as_ref() {
                    visit_leaf_family(fallback, &mut |fallback| {
                        rows.push(LeafRow::of(id, fallback, LeafState::Fallback))
                    });
                }
            }
        }
        for leaf in &cache.retired {
            rows.push(LeafRow::of(leaf.obs.id, leaf, LeafState::Retired));
            if let Some(fallback) = leaf.tier1_fallback.borrow().as_ref() {
                visit_leaf_family(fallback, &mut |fallback| {
                    rows.push(LeafRow::of(leaf.obs.id, fallback, LeafState::Fallback))
                });
            }
        }
    });
    OSR_CACHE.with(|c| {
        for (&(id, _), entry) in c.borrow().iter() {
            if let Some(entry) = entry {
                rows.push(LeafRow::of(id, &entry.leaf, LeafState::Osr));
            }
        }
    });
    rows.sort_by_key(|r| (r.id, r.obs.osr_pc));
    (rows, DROPPED_LEAF_TOTALS.with(std::cell::Cell::get))
}

/// Validity epoch of every `RuntimeState::leaf_slot`: bumped whenever a
/// compiled entry leaves a cache (retire or clear), so a slot armed earlier
/// reads as empty and re-resolves through the cache. Starts at 1 so a fresh
/// slot (epoch 0) never matches.
/// This invalidation counter is not a cache-owner or lifetime capability. A
/// leaf slot can be dereferenced only by the mutator owning the live TLS entry.
static LEAF_SLOT_EPOCH: AtomicU64 = AtomicU64::new(1);

#[inline(always)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn leaf_slot_epoch() -> u64 {
    LEAF_SLOT_EPOCH.load(Ordering::Relaxed)
}

/// The address of the leaf-slot epoch, for a closure source site's direct
/// call (JIT-only: a baked process address).
pub(crate) fn leaf_slot_epoch_addr() -> usize {
    std::ptr::from_ref(&LEAF_SLOT_EPOCH) as usize
}

fn bump_leaf_slot_epoch() {
    LEAF_SLOT_EPOCH.fetch_add(1, Ordering::Relaxed);
}

thread_local! {
    /// Last `BYTECODE_CONSTANTS_MUTATION_EPOCH` synchronized on this thread.
    static LAST_CONSTANTS_MUTATION_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Synchronize this thread's JIT caches with any cross-thread or local
/// mutation of a bytecode constants vector: clear all armed spec/direct-call
/// slots, retire all compiled/inlined/OSR leaves (keeping retired leaves live
/// and GC-traced for any active native frames), and bump `LEAF_SLOT_EPOCH`.
#[cold]
#[inline(never)]
pub(crate) fn sync_constants_mutation_epoch_slow(epoch: u64) {
    LAST_CONSTANTS_MUTATION_EPOCH.with(|cell| cell.set(epoch));
    COMPILED.with(|c| {
        let mut cache = c.borrow_mut();
        for entry in cache.values() {
            if let Some(leaf) = entry.live_leaf() {
                visit_leaf_family(leaf, &mut |l| l.clear_all_spec_slots());
            }
            if let Some(job) = entry.pending_job() {
                job.leaf().clear_all_spec_slots();
            }
        }
        for leaf in &cache.retired {
            visit_leaf_family(leaf, &mut |l| l.clear_all_spec_slots());
        }
        let ids: Vec<u64> = cache.iter().map(|(id, _)| id).collect();
        for id in ids {
            cache.remove(id);
        }
    });
    INLINE_DEPS.with(|deps| deps.borrow_mut().clear());
    OSR_PENDING.with(|pending| pending.borrow_mut().clear());
    let retired_osr: Vec<_> = OSR_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .drain()
            .filter_map(|(_, entry)| entry.map(|entry| entry.leaf))
            .collect()
    });
    if !retired_osr.is_empty() {
        COMPILED.with(|c| {
            let mut cache = c.borrow_mut();
            for leaf in retired_osr {
                leaf.clear_all_spec_slots();
                cache.retire(leaf);
            }
        });
    }
    bump_leaf_slot_epoch();
}

#[inline(always)]
pub(crate) fn sync_constants_mutation_epoch() {
    let epoch = neovm_value::tagged::mutate::bytecode_constants_mutation_epoch();
    if epoch != LAST_CONSTANTS_MUTATION_EPOCH.with(std::cell::Cell::get) {
        sync_constants_mutation_epoch_slow(epoch);
    }
}

#[cold]
fn on_bytecode_constants_mutated() {
    sync_constants_mutation_epoch();
}

pub(crate) fn ensure_bytecode_constants_mutation_hook_registered() {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        neovm_value::tagged::mutate::register_bytecode_constants_mutation_hook(
            on_bytecode_constants_mutated,
        );
    });
}

/// Green admission reuses the existing generated/Rust epoch probes. Each
/// acquiring owner invalidates source slots before dispatch, so a World-shared
/// RuntimeState never admits a foreign owner's TLS leaf.
#[cold]
pub(crate) fn invalidate_green_leaf_slots() {
    bump_leaf_slot_epoch();
}

/// A parked owner cannot observe another owner's TLS reverse-dependency map.
/// On return after a function epoch move, retire its dependents before the next
/// dispatch. Retired entry leaves remain allocated for suspended native frames.
#[cold]
pub(crate) fn retire_green_inline_dependents() {
    let symbols: Vec<_> = INLINE_DEPS.with(|deps| deps.borrow().keys().copied().collect());
    for symbol in symbols {
        evict_inline_dependents(symbol);
    }
    // Legacy OSR does not register baseline arithmetic dependencies. A running
    // transfer owns an Rc, but that alone does not root the leaf's relocations
    // after its parked publication retires. Keep evicted OSR leaves in the same
    // traced retirement store as entry leaves until this heap is replaced.
    OSR_PENDING.with(|pending| pending.borrow_mut().clear());
    let retired_osr: Vec<_> = OSR_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .drain()
            .filter_map(|(_, entry)| entry.map(|entry| entry.leaf))
            .collect()
    });
    COMPILED.with(|cache| {
        let mut cache = cache.borrow_mut();
        for leaf in retired_osr {
            cache.retire(leaf);
        }
    });
}

/// Conservative cold check for a possible cached native activation. Production
/// dispatch retains every executable leaf in this owner's live/retired or OSR
/// stores. A cache containing only rejected/deferred entries has no activation;
/// pending jobs are included conservatively. No hot native-depth counter is
/// needed, and cached relocation tracing is never skipped on this basis.
#[cold]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn green_has_native_state() -> bool {
    COMPILED.with(|cache| {
        let cache = cache.borrow();
        !cache.retired.is_empty()
            || cache
                .iter()
                .any(|(_, entry)| entry.live_leaf().is_some() || entry.pending_job().is_some())
    }) || OSR_CACHE.with(|cache| cache.borrow().values().any(Option::is_some))
        || OSR_PENDING.with(|pending| !pending.borrow().is_empty())
}

#[derive(Clone)]
struct OsrEntry {
    leaf: Rc<CompiledLeaf>,
    stack_depth: usize,
    bind_depth: usize,
}

/// Heap identity pinned by the compiled-leaf cache.
///
/// Same 16-byte layout as `Option<usize>`: the refused state replaces the
/// old side flag instead of adding a thread-local. `SwapRefused` keeps the
/// identity that was current when the mint failed, and does not publish the
/// new heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompiledHeapPin {
    Unpinned,
    Pinned(usize),
    SwapRefused(usize),
}

const _: () =
    assert!(std::mem::size_of::<CompiledHeapPin>() == std::mem::size_of::<Option<usize>>());
const _: () =
    assert!(std::mem::align_of::<CompiledHeapPin>() == std::mem::align_of::<Option<usize>>());

impl CompiledHeapPin {
    fn from_identity(id: Option<usize>) -> Self {
        match id {
            Some(id) => Self::Pinned(id),
            None => Self::Unpinned,
        }
    }

    fn identity(self) -> Option<usize> {
        match self {
            Self::Unpinned => None,
            Self::Pinned(id) | Self::SwapRefused(id) => Some(id),
        }
    }

    fn refuse(self) -> Self {
        match self.identity() {
            Some(id) => Self::SwapRefused(id),
            None => Self::Unpinned,
        }
    }

    fn accept(self) -> Self {
        match self {
            Self::SwapRefused(id) => Self::Pinned(id),
            other => other,
        }
    }
}

thread_local! {
    /// `compiled_id` -> compiled state, owned by and private to this thread.
    static COMPILED: RefCell<DenseCache> = RefCell::new(DenseCache::default());

    /// Precise inline-dependency REVERSE map: callee `SymId` -> the set of caller
    /// `compiled_id`s that INLINED it. Populated at compile-miss (the `or_insert_with`
    /// closures register `leaf.inline_deps()`); consulted by `evict_inline_dependents`
    /// when a function is redefined, to evict exactly the affected callers. It is
    /// the only invalidation of inlined callees: every function-cell write reaches
    /// `evict_inline_dependents`.
    /// Same mutator-thread scope as COMPILED, OSR_CACHE and their pending jobs.
    /// With static closure inlining enabled, a caller id is the union of
    /// dependencies of all its live variants; off keeps the entry-only policy.
    static INLINE_DEPS: RefCell<HashMap<SymId, HashSet<u64>>> = RefCell::new(HashMap::default());

    /// How many times redefining a symbol evicted callers that had inlined it.
    /// A callee redefined over and over (a `cl-letf' in a loop, a mock
    /// reinstalled per test) would otherwise recompile its hot callers on
    /// every round; past [`UNSTABLE_INLINE_EVICTIONS`] it is not inlined again.
    static INLINE_EVICTIONS: RefCell<HashMap<SymId, u32>> = RefCell::new(HashMap::default());

    /// The tagged-heap identity the cached leaves were compiled against. The JIT
    /// cache is thread-local, but every leaf's reloc vector + baked addresses
    /// reference the heap live at compile time. If the thread's heap is replaced
    /// (a pdump load / in-process image reload / cache-replay test), the whole
    /// cache is stale — detected lazily by identity in `sync_cache_to_current_heap`
    /// and cleared before any stale reloc value is traced or run. Pinned by the
    /// first insert (`record_compiled_heap`), so `Unpinned` means "no leaf cached"
    /// and is adopted, never cleared on.
    static COMPILED_HEAP: std::cell::Cell<CompiledHeapPin> =
        const { std::cell::Cell::new(CompiledHeapPin::Unpinned) };

    /// The [`Obarray::generation`] the cached leaves were compiled against,
    /// pinned by the first compile that had an obarray (like `COMPILED_HEAP`,
    /// `None` means no leaf was built against one yet). A leaf may keep
    /// obarray-internal addresses; `sync_cache_to_obarray` drops the whole
    /// cache if the obarray it runs against is not this one.
    static COMPILED_OBARRAY: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };

    /// OSR (on-stack replacement) leaves, keyed by `(compiled_id, osr_pc)`. The
    /// value is `Some(OsrEntry)` when the function is OSR-eligible +
    /// compiled at that loop header, `None` when it is ineligible/uncompilable (a
    /// negative cache, so a hot loop that can't OSR is probed only once). Same
    /// thread/scope as COMPILED; cleared alongside it (heap-identity + `clear`).
    // The nested shape is private and directly documents positive/negative OSR
    // cache entries plus their operand and binding depths.
    #[allow(clippy::type_complexity)]
    static OSR_CACHE: RefCell<HashMap<(u64, usize), Option<OsrEntry>>> =
        RefCell::new(HashMap::default());

    /// OSR compiles whose backend runs elsewhere (`jit::bg`), keyed like
    /// `OSR_CACHE`: the loop keeps interpreting (its frame does not latch)
    /// and the next hot back-edge wrap probes again. Moved into `OSR_CACHE`
    /// when installed. Same thread/scope; cleared alongside it.
    static OSR_PENDING: RefCell<HashMap<(u64, usize), PendingOsr>> =
        RefCell::new(HashMap::default());
}

/// A pending OSR compile: the job and the header's entry depths the front
/// computed. A normal entry compile waiting on its outcome is parked on the
/// job (`osr_wait`), released when the backend publishes or the job leaves
/// `OSR_PENDING`, however it leaves.
struct PendingOsr {
    job: Box<super::bg::PendingJob>,
    stack_depth: usize,
    bind_depth: usize,
}

/// What an OSR attempt at a hot back-edge did ([`try_run_osr_probe`]).
pub(crate) enum OsrProbe {
    /// The loop ran in native code, with this outcome.
    Ran(NativeRun),
    /// No transfer: the function is not OSR-eligible here, its body did not
    /// compile, or the live state does not match the header's (latch).
    NoTransfer,
    /// The OSR leaf is compiling in the background: interpret on and probe
    /// again at the next hot wrap (no latch).
    Pending,
}

/// Where an OSR probe found its leaf.
enum OsrLookup {
    /// Compiled (`Some`) or refused (`None`), as `OSR_CACHE` records it.
    Entry(Option<OsrEntry>),
    /// Still compiling in the background.
    Pending,
}

// Test, debug, and test-support keep the real nesting counter. A production
// release has no `NATIVE_DEPTH` symbol: `native_depth` reads `CURRENT_LEAF_BASES`
// (0 outside, 1 inside). `release-native-depth` selects that reading in tests
// so this counter cannot mask a hole.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
thread_local! {
    /// Nesting depth of native leaf executions on this thread. The serial
    /// [`JitGracePeriod`] mint refuses while `native_depth` is non-zero.
    pub(crate) static NATIVE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Current native nesting depth (0 outside any leaf).
///
/// The counter build reports the real depth. The release build reports 0 or 1
/// from [`super::compile::CURRENT_LEAF_BASES`].
#[cfg(all(
    any(test, debug_assertions, feature = "test-support"),
    not(feature = "release-native-depth")
))]
#[inline]
pub(crate) fn native_depth() -> u32 {
    NATIVE_DEPTH.with(|d| d.get())
}

/// Release reading of [`native_depth`]: the 8-byte extent cell, not the counter.
#[cfg(not(all(
    any(test, debug_assertions, feature = "test-support"),
    not(feature = "release-native-depth")
)))]
#[inline]
pub(crate) fn native_depth() -> u32 {
    u32::from(super::compile::is_inside_native_extent())
}

// Last `CompiledLeaf` drops observed while `native_depth() > 0`.
// The owner pin reads this counter. It must not catch a panic.
#[cfg(test)]
thread_local! {
    static LIVE_FRAME_OWNER_DROPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_live_frame_owner_drops_for_test() {
    LIVE_FRAME_OWNER_DROPS.with(|drops| drops.set(0));
}

#[cfg(test)]
pub(crate) fn live_frame_owner_drops_for_test() -> u32 {
    LIVE_FRAME_OWNER_DROPS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn note_compiled_leaf_drop_for_test() {
    if native_depth() > 0 {
        LIVE_FRAME_OWNER_DROPS.with(|drops| drops.set(drops.get().saturating_add(1)));
    }
}

/// RAII marker for one native leaf execution (see `NATIVE_DEPTH`).
/// Unwind-safe: the decrement is in `Drop`.
///
/// Absent from a production release image, together with the counter.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
#[must_use = "the thread-local extent ends when this guard drops"]
#[derive(Debug)]
pub(crate) struct NativeDepthGuard {
    _scope: neovm_value::tls_scope::TlsScope<u32, std::cell::Cell<u32>>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
#[cfg(any(test, debug_assertions, feature = "test-support"))]
static_assertions::assert_not_impl_any!(NativeDepthGuard: Send, Sync);

#[cfg(any(test, debug_assertions, feature = "test-support"))]
impl NativeDepthGuard {
    #[inline]
    #[doc(hidden)]
    pub fn enter() -> Self {
        Self {
            _scope: neovm_value::tls_scope::TlsScope::restore(
                &NATIVE_DEPTH,
                NATIVE_DEPTH.with(|depth| depth.replace(depth.get().saturating_add(1))),
            ),
            _thread: std::marker::PhantomData,
        }
    }
}

/// Save records, unwind-protect and handler frames are not transferred by OSR.
/// Lexical bodies may use VarBind/Unbind: the entry validates and borrows the VM's
/// live binding stack, and a precise deopt returns its evolved state.
fn osr_body_has_unsupported_state(func: &ByteCodeFunction) -> bool {
    use crate::emacs_core::bytecode::Op;
    func.executable_ops().iter().any(|op| {
        matches!(
            op,
            Op::SaveExcursion
                | Op::SaveRestriction
                | Op::SaveCurrentBuffer
                | Op::SaveWindowExcursion
                | Op::UnwindProtectPop
                | Op::PushCatch(_)
                | Op::PushConditionCase(_)
                | Op::PushConditionCaseRaw(_)
        )
    })
}

/// Compile (once) the OSR variant of `func` entered at `osr_pc`, or `None` when
/// `func` is not OSR-eligible or the body doesn't compile. Eligibility: lexical
/// (params on the operand stack, so the seeded snapshot carries them), no
/// handler/save ops, and the loop header has well-defined operand and binding
/// depths with no active handlers. Both depths are checked against the live VM.
fn compile_osr_leaf(
    obarray: &Obarray,
    func: &ByteCodeFunction,
    osr_pc: usize,
    id: u64,
    name_hint: Option<SymId>,
) -> Option<OsrEntry> {
    record_compiled_obarray(Some(obarray));
    let diagnostic = stats::front_diag::begin(id, stats::CompileOrigin::Osr, None);
    let clock = stats::CompileClock::start(stats::CompileOrigin::Osr);
    let diagnostic_start = diagnostic.as_ref().map(|_| clock.started());
    let cpu_started = super::tier2::cpu_time_us();
    let entry = compile_osr_leaf_timed(obarray, func, osr_pc, id, name_hint);
    let elapsed = clock.finish(entry.is_some());
    let cpu_finished = super::tier2::cpu_time_us();
    if let Some(entry) = &entry {
        entry.leaf.obs.note_compile_time(elapsed);
        if cpu_started != 0 && cpu_finished != 0 {
            entry
                .leaf
                .obs
                .note_compile_cpu_time(std::time::Duration::from_micros(
                    cpu_finished.saturating_sub(cpu_started),
                ));
        }
    }
    if let (Some(diagnostic), Some(start)) = (diagnostic, diagnostic_start) {
        diagnostic.finish(start, elapsed, entry.is_some());
    }
    entry
}

/// [`compile_osr_leaf`]'s body, inside its compile clock.
fn compile_osr_leaf_timed(
    obarray: &Obarray,
    func: &ByteCodeFunction,
    osr_pc: usize,
    id: u64,
    name_hint: Option<SymId>,
) -> Option<OsrEntry> {
    let gate_phase = stats::enter_phase(stats::CompilePhase::Gate);
    let dbg = std::env::var_os("NEOMACS_OSR_DEBUG").is_some();
    // Deopt reoptimization gave up on this source: no native code at all.
    if func.jit_runtime().reopt_level() == ReoptLevel::Interpreter {
        if dbg {
            eprintln!("OSR_DEBUG reject: reopt level interpreter");
        }
        return None;
    }
    if !func.lexical() || osr_body_has_unsupported_state(func) {
        if dbg {
            eprintln!(
                "OSR_DEBUG reject pre: lexical={} dynstate={}",
                func.lexical(),
                osr_body_has_unsupported_state(func)
            );
        }
        return None;
    }
    let ops = func.executable_ops();
    let params = JitParamShape::try_from(func).ok()?;
    let optional = params.optional();
    let native_arity = params.entry_depth();
    let offset_map = func.executable_gnu_byte_offset_map();
    let cfg = match super::compile::analyze_cfg(ops, func.constants(), offset_map, native_arity) {
        Ok(cfg) => cfg,
        Err(e) => {
            if dbg {
                eprintln!("OSR_DEBUG reject analyze_cfg: {e:?} ops={}", ops.len());
            }
            return None;
        }
    };
    // The loop header must be a real block boundary with a known entry depth and
    // no active handler frames (belt-and-suspenders with the op scan).
    let Some(&entry_depth) = cfg.entry_depth.get(&osr_pc) else {
        if dbg {
            eprintln!("OSR_DEBUG reject: no entry depth at pc {osr_pc}");
        }
        return None;
    };
    let &bind_depth = cfg.entry_binds.get(&osr_pc)?;
    if !cfg.entry_handlers.get(&osr_pc).is_none_or(|h| h.is_empty()) {
        if dbg {
            eprintln!("OSR_DEBUG reject: handlers live at pc {osr_pc}");
        }
        return None;
    }
    // A loop that is already running gets the full allocator: its work per
    // entry is unbounded, so the code quality is worth the compile.
    let _regalloc = RegallocScope::enter(super::compile::regalloc_for(
        RegallocPolicy::Full,
        ops,
        func.constants(),
    ));
    // Same feedback the tier-up compile sees: without it every Float site
    // read FixnumOnly and an OSR'd float loop deopted straight back.
    let _numeric = if super::compile::array_snapshot::selected() {
        super::compile::snapshot::publish_numeric_feedback_with_arrays(func)
    } else {
        let _numeric = super::compile::publish_numeric_feedback(func);
        super::compile::snapshot::FrontFeedbackScope::Main { _scope: _numeric }
    };
    // Static inlining also applies to a running loop. The transfer keeps
    // the original header as its cache key and observation pc, while native
    // lowering enters its corresponding instruction in the fused body.
    // Off retains the original analyses, feedback and lowering inputs.
    let fused = if super::compile::jit_inline2_mode().enabled() && super::inline::jit_inline_on() {
        let _phase = stats::enter_phase(stats::CompilePhase::Fuse);
        let prefix = func.jit_runtime().patched_prefix();
        let masked;
        let constants: &[Value] = if prefix > 0 {
            masked = func
                .constants()
                .iter()
                .enumerate()
                .map(|(i, &value)| if i < prefix { Value::NIL } else { value })
                .collect::<Vec<_>>();
            &masked
        } else {
            func.constants().as_ref()
        };
        let feedback = (0..ops.len())
            .map(super::compile::active_numeric_feedback)
            .collect::<Vec<_>>();
        super::inline::fuse_calls_v2(ops, constants, offset_map, native_arity, &feedback)
            .map(Rc::new)
    } else {
        None
    };
    let fused_osr_pc = match &fused {
        Some(body) => body
            .caller_of_fused
            .iter()
            .enumerate()
            .find_map(|(pc, &caller)| {
                (caller == osr_pc
                    && body
                        .region_at(pc)
                        .is_none_or(|region| region.parent.is_none() && region.start == pc))
                .then_some(pc)
            })?,
        None => osr_pc,
    };
    let (ops, constants, offset_map) =
        fused
            .as_ref()
            .map_or((ops, func.constants().as_ref(), offset_map), |body| {
                (
                    body.ops.as_slice(),
                    body.constants.as_slice(),
                    body.offset_map.as_deref(),
                )
            });
    let _fused_scope = fused.clone().map(super::inline::FusedScope::enter);
    let _hof_regalloc =
        super::compile::inline_regalloc::for_admitted_hof(fused.as_deref(), ops, constants)
            .map(RegallocScope::enter);
    let _fused_feedback = fused
        .as_ref()
        .map(|body| super::compile::publish_numeric_feedback_vec(body.feedback.clone()));
    let _label = stats::naming_enabled()
        .then(|| stats::perf_map::LeafLabelScope::enter(id, name_hint, func));
    drop(gate_phase);
    let lower_phase = stats::enter_phase(stats::CompilePhase::Lower);
    let opt_params = (super::compile::jit_opt_mode() == super::compile::OptMode::Opt
        && func.jit_runtime().reopt_level() < ReoptLevel::BaselineOnly
        && super::compile::opt_profit::primitive_osr_source_admitted(func.executable_ops())
        && super::compile::opt_profit::osr_admitted(ops, constants, func.executable_ops().len()))
    .then_some(super::opt::ir::ParamShape {
        required: params.required(),
        optional,
        has_rest: params.rest().is_present(),
    });
    let mut leaf = match super::compile::opt_backend::lower_best(
        ops,
        constants,
        native_arity,
        offset_map,
        Some(obarray),
        Some(fused_osr_pc),
        func.jit_runtime().patched_prefix(),
        opt_params,
    ) {
        Ok(leaf) => leaf,
        Err(e) => {
            if dbg {
                eprintln!("OSR_DEBUG reject lower: {e:?}");
            }
            return None;
        }
    };
    drop(lower_phase);
    if dbg {
        eprintln!("OSR_DEBUG compiled: pc={osr_pc} depth={entry_depth} binds={bind_depth}");
    }
    leaf.obs.id = id;
    leaf.obs.osr_pc = u32::try_from(osr_pc).ok();
    leaf.compiled_level = func.jit_runtime().reopt_level();
    if let Some(body) = &fused
        && let Some(side) = &body.v2
    {
        let mut deps = leaf.inline_deps.to_vec();
        for site in side.hof_at.values() {
            let name = match site.kind {
                super::inline::HofKind::Mapc => "mapc",
                super::inline::HofKind::Mapcar => "mapcar",
            };
            let sym = neovm_value::intern::intern(name);
            if !deps.contains(&sym) {
                deps.push(sym);
            }
        }
        leaf.inline_deps = deps.into_boxed_slice();
    }
    Some(OsrEntry {
        leaf: Rc::new(leaf),
        stack_depth: entry_depth,
        bind_depth,
    })
}

/// OSR (on-stack replacement) dispatch: transfer a hot loop in `func` into native
/// code at loop-header `osr_pc`, given the live operand-stack snapshot `stack`
/// (bottom = the frame base). Returns `None` when OSR does not apply — ineligible
/// function, uncompilable body, or operand/binding depths that differ from the
/// compiled entry (a non-balanced back-edge; never transfer then). Otherwise the
/// [`NativeRun`] from the native OSR entry: `Ok(bits)` = the function completed
/// (its result); `Signal`/`Deopt*` = the interpreter handles the outcome. The OSR
/// variant is compiled once and cached (positively or negatively) per
/// `(func, osr_pc)`.
///
/// # Safety
/// `ctx` follows the same dormant-Context contract as [`try_run_compiled`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) unsafe fn try_run_osr(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    osr_pc: usize,
    stack: &[Value],
    binds: &[usize],
) -> Option<NativeRun> {
    // SAFETY: `ctx` follows the dormant-Context contract documented above.
    match unsafe { try_run_osr_probe(ctx, func, osr_pc, stack, binds) } {
        OsrProbe::Ran(run) => Some(run),
        OsrProbe::NoTransfer | OsrProbe::Pending => None,
    }
}

/// [`try_run_osr`], telling a background compile still in flight
/// ([`OsrProbe::Pending`]: the caller must not latch) from no transfer.
///
/// # Safety
/// `ctx` is the live owner `Context` the dispatch seam is executing in and
/// stays valid for the whole call; the caller holds the dormant-Context
/// contract described on [`try_run_compiled`].
pub(crate) unsafe fn try_run_osr_probe(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    osr_pc: usize,
    stack: &[Value],
    binds: &[usize],
) -> OsrProbe {
    if ctx.is_null() {
        return OsrProbe::NoTransfer;
    }
    // SAFETY: `ctx` is non-null and valid for this call per this function's contract.
    assert!(
        !unsafe { (*ctx).legacy_jit_withdrawn() },
        "contract breach: try_run_osr_probe called after legacy serial JIT withdrawal"
    );
    if sync_cache_to_current_heap().is_err() {
        return OsrProbe::NoTransfer;
    }
    let id = func.jit_runtime().compiled_id_or_assign();
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let cached = match unsafe { osr_lookup(ctx, func, osr_pc, id) } {
        OsrLookup::Entry(entry) => entry,
        OsrLookup::Pending => return OsrProbe::Pending,
    };
    let Some(OsrEntry {
        leaf,
        stack_depth: entry_depth,
        bind_depth,
    }) = cached
    else {
        return OsrProbe::NoTransfer;
    };
    // Only transfer when the live snapshot is exactly the header's entry stack.
    if stack.len() != entry_depth || binds.len() != bind_depth {
        if std::env::var_os("NEOMACS_OSR_DEBUG").is_some() {
            eprintln!(
                "OSR_DEBUG no-transfer: pc={osr_pc} snapshot depth {} / binds {} != entry {entry_depth} / {bind_depth}",
                stack.len(),
                binds.len()
            );
        }
        return OsrProbe::NoTransfer;
    }
    let arg_bits: Vec<i64> = stack.iter().map(|v| v.bits() as i64).collect();
    // Lend a COPY of the live interpreter binding stack. Its outer JIT prefix
    // belongs to suspended native callers and must survive this entire transfer.
    // Chains also need the transfer's specpdl floor when no bindings exist:
    // a materialized map activation can push a backtrace before its deopt.
    // No Lisp or GC can run between this seed and the native entry.
    let bind_frame = if leaf.has_binds {
        // SAFETY: dormant seam-provided Context; length reads and Vec writes only.
        // SAFETY (owner chain): (c) fails: this mutable seed owner ends with the bind_frame block
        // after extend_from_slice; invoke_osr receives the outer raw pointer only after that block,
        // and never reuses this reference.
        let ctx = unsafe { &mut *ctx };
        let spec_base = ctx.specpdl.len();
        if binds.last().is_some_and(|&base| base >= spec_base)
            || binds.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return OsrProbe::NoTransfer;
        }
        let stack_base = ctx.jit_bind_stack.len();
        ctx.jit_bind_stack.extend_from_slice(binds);
        Some((spec_base, stack_base))
    } else {
        debug_assert!(binds.is_empty());
        None
    };
    OSR_TRANSFER_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let run = unsafe {
        leaf.invoke_osr(
            ctx as *mut u8,
            arg_bits.as_ptr(),
            func.jit_constant_base(),
            bind_frame,
        )
    };
    if let Some((_, stack_base)) = bind_frame {
        // SAFETY: native execution has returned; only a dormant Context length read.
        // SAFETY (owner chain): (c) fails: the Vec::len receiver is a statement-local shared borrow;
        // only its copied length escapes the debug assertion, so subsequent raw deopt-hook calls do
        // not overlap a later use of that borrow.
        debug_assert_eq!(unsafe { (*ctx).jit_bind_stack.len() }, stack_base);
    }
    // The deopt hook runs before the interpreter installs the resume state
    // (the local `leaf` keeps the OSR leaf alive across it).
    let _verdict = match &run {
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        NativeRun::Deopt => unsafe {
            super::reopt::note_deopt(
                ctx,
                func,
                &leaf,
                LeafOrigin::Osr {
                    header_pc: osr_pc,
                    snapshot: stack,
                },
                DeoptEvent::Rerun,
            )
        },
        NativeRun::DeoptAt(resume) => {
            let origin = LeafOrigin::Osr {
                header_pc: osr_pc,
                snapshot: stack,
            };
            if let Some(inlined) = resume.inlined.as_ref() {
                let (inner, inner_pc, inner_stack) = inlined.frames.last().map_or(
                    (func, resume.pc, resume.stack.as_slice()),
                    |frame| {
                        (
                            frame.function.get_bytecode_data().expect("validated chain"),
                            frame.pc,
                            frame.stack.as_slice(),
                        )
                    },
                );
                // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
                unsafe {
                    super::reopt::note_deopt_chain(
                        ctx,
                        func,
                        inner,
                        &leaf,
                        origin,
                        inlined.guard_site_pc,
                        DeoptEvent::Precise {
                            pc: inner_pc,
                            stack: inner_stack,
                            cause: resume.cause,
                        },
                    )
                }
            } else {
                // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
                unsafe {
                    super::reopt::note_deopt(
                        ctx,
                        func,
                        &leaf,
                        origin,
                        DeoptEvent::Precise {
                            pc: resume.pc,
                            stack: &resume.stack,
                            cause: resume.cause,
                        },
                    )
                }
            }
        }
        NativeRun::Ok(_) | NativeRun::Signal => super::reopt::ReoptVerdict::Kept,
    };
    if std::env::var_os("NEOMACS_OSR_DEBUG").is_some() {
        let tag = match &run {
            NativeRun::Ok(_) => "ok",
            NativeRun::Deopt => "deopt",
            NativeRun::DeoptAt(_) => "deopt_at",
            NativeRun::Signal => "signal",
        };
        eprintln!("OSR_DEBUG transfer outcome: pc={osr_pc} {tag}");
    }
    OsrProbe::Ran(run)
}

/// The OSR leaf of `(id, osr_pc)`: installed if its background compile
/// finished, still pending, cached (compiled or refused), or compiled now --
/// deferring its backend when the mode allows (class `Osr`).
///
/// # Safety
/// `ctx` must point to the live, dormant owner-thread [`Context`] for the
/// duration of the lookup and any compilation/installation it performs.
unsafe fn osr_lookup(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    osr_pc: usize,
    id: u64,
) -> OsrLookup {
    let key = (id, osr_pc);
    // SAFETY: dormant seam-provided Context (as try_run_compiled); shared reads.
    // SAFETY (owner chain): (b) fails: the older ctx pointer reaches only callee_name_hint and
    // CompileEnvScope::enter shared reads; compilation/install take shared Context/Obarray metadata
    // and execute no native body. live is therefore not reused after an ancestor-pointer write.
    let live = unsafe { &*ctx };
    if super::bg::pending_count() != 0
        && let Some(lookup) = probe_osr_pending(key, Some(live))
    {
        return lookup;
    }
    if let Some(entry) = OSR_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        if entry.as_ref().is_some_and(|entry| entry.leaf.retired.get()) {
            // A borrow conflict put this leaf back. Move it onto `retired`
            // now that the entry cache is free, then compile again.
            let moved = COMPILED.with(|cache| {
                let Ok(mut cache) = cache.try_borrow_mut() else {
                    return false;
                };
                if let Some(Some(old)) = OSR_CACHE.with(|osr| osr.borrow_mut().remove(&key)) {
                    cache.retire(old.leaf);
                }
                true
            });
            if !moved {
                return OsrLookup::Pending;
            }
        } else {
            return OsrLookup::Entry(entry);
        }
    }
    if super::bg::pending_count() != 0 && adopt_pending_entry(id, func, live) {
        return OsrLookup::Pending;
    }
    // Respect an active `NotProfitable` entry deferral — or defer a large
    // (`> 96` op) call-heavy body that crossed `hot_threshold` via
    // `note_loop_work()` before entry profitability ever ran (e.g.
    // `org-element-create`, 2014 CLIF ops for 7 entries) — before starting a
    // NEW OSR compile. Already-pending OSR/entry jobs settled above still
    // complete. Return `Entry(None)` without writing `OSR_CACHE` so OSR engages
    // normally once heat reaches `profit_deferred_heat`.
    if super::compile::should_defer_osr_body(func) {
        return OsrLookup::Entry(None);
    }
    // The running function's own frame is the innermost one.
    let name_hint = stats::naming_enabled()
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        .then(|| unsafe { callee_name_hint(ctx, id) })
        .flatten();
    // A refused OSR job (the queue full of OSR jobs, or too many pending)
    // compiles in line: the loop is running now.
    let defer = super::bg::DeferScope::enter(
        super::bg::JobClass::for_origin(stats::CompileOrigin::Osr)
            .filter(|class| super::bg::may_defer(id) && !super::bg::refuses(*class)),
    );
    // The inline-variable environment (`NEOVM_JIT_INLINE_VARS`) is read by
    // the lowering, which runs here on the eval thread in every mode.
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let _vars = unsafe { super::compile::inline_vars::CompileEnvScope::enter(ctx) };
    let compiled = compile_osr_leaf(&live.obarray, func, osr_pc, id, name_hint);
    drop(defer);
    if let Some(entry) = &compiled {
        register_osr_inline_deps(id, osr_pc, &entry.leaf, EntryLeaves::Cached);
    }
    match (compiled, super::bg::take_deferred()) {
        (Some(entry), Some(code)) => {
            let OsrEntry {
                leaf,
                stack_depth,
                bind_depth,
            } = entry;
            let leaf = Rc::try_unwrap(leaf)
                .unwrap_or_else(|_| unreachable!("a fresh OSR leaf has one owner"));
            let job = super::bg::PendingJob::new_osr(id, leaf, code);
            OSR_PENDING.with(|p| {
                p.borrow_mut().insert(
                    key,
                    PendingOsr {
                        job,
                        stack_depth,
                        bind_depth,
                    },
                )
            });
            #[cfg(test)]
            if super::test_support::awaits_osr() {
                assert!(
                    super::bg::quiesce_for_test(std::time::Duration::from_secs(60)),
                    "native OSR observation waits for its worker"
                );
                return probe_osr_pending(key, Some(live)).unwrap_or(OsrLookup::Pending);
            }
            OsrLookup::Pending
        }
        (compiled, deferred) => {
            if let Some(code) = deferred {
                code.cancel();
            }
            insert_osr(None, key, compiled.clone());
            OsrLookup::Entry(compiled)
        }
    }
}

/// Whether an OSR request for `id` waits on the function's pending entry
/// compile instead of compiling the body a second time. A deferred entry
/// tier-up leaves the activations that run meanwhile -- the one that asked
/// first of all -- interpreting, and their loops then ask for OSR leaves
/// of the same body: a compile a synchronous tier-up never makes, since
/// the activation would have entered the leaf. While the entry job is
/// unfinished the loop interprets on and asks again at its next hot wrap.
/// A finished job is installed here and the wrap still waits: wraps count
/// the backward branches of every frame of the interpreter, so this one
/// may land in a short activation of the body. An activation still looping
/// at its next wrap has proven long enough for its own OSR leaf.
#[cold]
#[inline(never)]
fn adopt_pending_entry(id: u64, func: &ByteCodeFunction, ctx: &Context) -> bool {
    COMPILED.with(|c| {
        let Ok(mut cache) = c.try_borrow_mut() else {
            return false;
        };
        match cache.get(id) {
            Some(CacheEntry::Pending(job)) => {
                if job.is_ready() {
                    install_pending(&mut cache, id, Some(func.jit_runtime()), Some(ctx));
                }
                super::bg::note_osr_adopted();
                true
            }
            _ => false,
        }
    })
}

/// Whether `id`'s entry compile is pending and unfinished (an OSR request
/// waits on it, see [`adopt_pending_entry`]).
fn entry_compile_in_flight(id: u64) -> bool {
    COMPILED.with(|c| {
        c.try_borrow().is_ok_and(
            |cache| matches!(cache.get(id), Some(CacheEntry::Pending(job)) if !job.cell_done()),
        )
    })
}

/// `key`'s pending OSR compile: its lookup once installed (a refused
/// backend caches the refusal), `Pending` while running, `None` when there
/// is none (or the finished leaf was stale: compile again).
#[cold]
#[inline(never)]
fn probe_osr_pending(key: (u64, usize), ctx: Option<&Context>) -> Option<OsrLookup> {
    let ready = OSR_PENDING.with(|p| p.borrow().get(&key).map(|osr| osr.job.is_ready()))?;
    if !ready {
        super::bg::note_osr_wait();
        return Some(OsrLookup::Pending);
    }
    install_osr_pending(None, key, ctx, EntryLeaves::Cached)
}

/// Whose inline dependencies an OSR installation re-reads for `id`'s entry.
#[derive(Clone, Copy)]
enum EntryLeaves {
    /// The entry cache slot, outside any borrow of the cache.
    Cached,
    /// None: the entry cache is borrowed to compile this id, whose slot holds
    /// no leaf or job; that compile registers the entry and OSR leaves.
    Compiling,
}

/// Install `key`'s ready pending OSR job (see [`probe_osr_pending`]).
fn install_osr_pending(
    mut held: Option<&mut DenseCache>,
    key: (u64, usize),
    ctx: Option<&Context>,
    entry_leaves: EntryLeaves,
) -> Option<OsrLookup> {
    let PendingOsr {
        job,
        stack_depth,
        bind_depth,
    } = OSR_PENDING.with(|p| p.borrow_mut().remove(&key))?;
    let entry = match super::bg::install(job, None, ctx) {
        Ok(leaf) => Some(OsrEntry {
            leaf: Rc::new(leaf),
            stack_depth,
            bind_depth,
        }),
        Err(discarded) => {
            retire_displaced(held.as_deref_mut(), Rc::new(discarded.leaf));
            refresh_cached_inline_deps(key.0);
            match discarded.reason {
                super::bg::Discard::Rejected => None,
                super::bg::Discard::Stale(_) => return None,
            }
        }
    };
    if let Some(entry) = &entry {
        register_osr_inline_deps(key.0, key.1, &entry.leaf, entry_leaves);
    }
    // The settled job released a waiting entry: its next call compiles
    // against the installed (or refused) leaf.
    insert_osr(held, key, entry.clone());
    Some(OsrLookup::Entry(entry))
}

/// Whether `(func, osr_pc)`'s OSR compile -- or the function's entry
/// compile, which an OSR request waits on -- is still running in the
/// background: the back-edge skips its snapshot and interprets on without
/// latching. A finished one reads `false` (the probe installs it).
pub(crate) fn osr_compile_in_flight(func: &ByteCodeFunction, osr_pc: usize) -> bool {
    if super::bg::pending_count() == 0 {
        return false;
    }
    let Some(id) = func.jit_runtime().compiled_id() else {
        return false;
    };
    let running = OSR_PENDING.with(|p| {
        p.borrow()
            .get(&(id, osr_pc))
            .is_some_and(|osr| !osr.job.is_ready())
    });
    if running {
        super::bg::note_osr_wait();
        return true;
    }
    let adopted = !OSR_PENDING.with(|p| p.borrow().contains_key(&(id, osr_pc)))
        && entry_compile_in_flight(id);
    if adopted {
        super::bg::note_osr_adopted();
    }
    adopted
}

/// Drop `id`'s pending OSR compiles (cancelling their jobs).
fn drop_osr_pending(id: u64) {
    let _ = OSR_PENDING.try_with(|p| {
        if let Ok(mut p) = p.try_borrow_mut() {
            p.retain(|(fid, _), _| *fid != id);
        }
    });
}

/// Count of OSR transfers actually taken (a native OSR entry was invoked). Lets
/// tests prove the transfer fired rather than the interpreter finishing the loop.
pub(crate) static OSR_TRANSFER_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Register a freshly-compiled leaf's inlined-callee deps into the reverse map.
/// Called ONLY from the cache compile-miss path ([`compile_cache_entry`]), so
/// it runs once per compile, never on the hot dispatch path.
fn register_inline_deps(id: u64, leaf: &CompiledLeaf) {
    // A recompiled id (re-tier, stale inline, deferred re-attempt) may no
    // longer inline what its previous leaf did: forget the old membership
    // first, or a later redefinition finds a non-inlined leaf in a dep set
    // (the `evict_inline_dependents` invariant; tripped by the 2026-09-05
    // gate-off census run).
    forget_inline_deps(id);
    add_inline_deps(id, leaf);
    add_osr_inline_deps(id, None);
}

/// Replace one OSR variant's memberships while preserving the source's entry
/// leaf and other loop variants. This is cold compile/installation work on
/// the owning mutator thread, outside any cache borrow.
fn register_osr_inline_deps(
    id: u64,
    osr_pc: usize,
    leaf: &CompiledLeaf,
    entry_leaves: EntryLeaves,
) {
    if !super::compile::jit_inline2_mode().enabled() {
        return;
    }
    forget_inline_deps(id);
    match entry_leaves {
        EntryLeaves::Cached => add_entry_inline_deps(id),
        EntryLeaves::Compiling => {}
    }
    add_osr_inline_deps(id, Some(osr_pc));
    add_inline_deps(id, leaf);
}

/// Rebuild current memberships after an OSR job was discarded. The removed
/// job's values are never published; the remaining variants are owned by this
/// mutator's caches, outside any borrow of the entry cache.
fn refresh_cached_inline_deps(id: u64) {
    if !super::compile::jit_inline2_mode().enabled() {
        return;
    }
    // Invalidation can keep a borrowed entry or OSR cache. If it cannot be
    // inspected, retain its conservative memberships until the next rebuild.
    // All checks and reads run on this mutator without a Lisp reentry.
    if !COMPILED.with(|cache| cache.try_borrow().is_ok())
        || !OSR_CACHE.with(|cache| cache.try_borrow().is_ok())
        || !OSR_PENDING.with(|pending| pending.try_borrow().is_ok())
    {
        return;
    }
    forget_inline_deps(id);
    add_entry_inline_deps(id);
    add_osr_inline_deps(id, None);
}

fn add_entry_inline_deps(id: u64) {
    COMPILED.with(|cache| match cache.borrow().get(id) {
        Some(entry) => {
            if let Some(leaf) = entry.live_leaf() {
                add_inline_deps(id, leaf);
            }
            if let Some(job) = entry.pending_job() {
                add_inline_deps(id, job.leaf());
            }
        }
        _ => {}
    });
}

/// Add dependencies of every current OSR variant except one being replaced.
/// A leaf parked on the map `retired` by a refused clear is not current: it
/// never runs again, so its dependencies must not survive the invalidation
/// that retired it. All cache reads and reverse-map writes belong to the
/// current mutator.
fn add_osr_inline_deps(id: u64, skip: Option<usize>) {
    if !super::compile::jit_inline2_mode().enabled() {
        return;
    }
    OSR_CACHE.with(|cache| {
        for ((fid, pc), entry) in cache.borrow().iter() {
            if *fid == id
                && skip != Some(*pc)
                && let Some(entry) = entry
                && !entry.leaf.retired.get()
            {
                add_inline_deps(id, &entry.leaf);
            }
        }
    });
    OSR_PENDING.with(|pending| {
        for ((fid, pc), pending) in pending.borrow().iter() {
            if *fid == id && skip != Some(*pc) {
                add_inline_deps(id, pending.job.leaf());
            }
        }
    });
}

fn add_inline_deps(id: u64, leaf: &CompiledLeaf) {
    visit_leaf_family(leaf, &mut |leaf| {
        for &sym in leaf.inline_deps() {
            INLINE_DEPS.with(|m| m.borrow_mut().entry(sym).or_default().insert(id));
        }
    });
}

/// Drop `id` from every inline-dependency set (empty sets are removed).
fn forget_inline_deps(id: u64) {
    INLINE_DEPS.with(|m| {
        let mut m = m.borrow_mut();
        m.retain(|_, ids| {
            ids.remove(&id);
            !ids.is_empty()
        });
    });
}

/// Generation of NotCompilable verdicts. `RuntimeState::mark_native_rejected`
/// stamps a rejected function with the current value and the tier dispatcher
/// answers `Interpret` for it without probing this cache while the stamp is
/// current; [`clear`] bumps it, so a verdict is forgotten exactly when the
/// cache itself forgets (a heap change) and the next call re-consults the
/// cache as before. Process-global on purpose: a clear on any thread makes
/// every thread re-probe, which only ever re-finds `NotCompilable`.
static REJECTION_EPOCH: AtomicU64 = AtomicU64::new(1);

/// The current NotCompilable generation (see [`REJECTION_EPOCH`]).
pub(crate) fn rejection_epoch() -> u64 {
    REJECTION_EPOCH.load(Ordering::Relaxed)
}

/// The cache-miss JIT compile — the synchronous eval-thread stall this tier
/// pays once per function. Meters the stall into [`stats`] (timing ONLY the
/// compile call; an AOT-served miss never reaches here), records the precise
/// inline deps on success (so a later redefinition of an inlined callee evicts
/// this leaf), and maps the outcome to a [`CacheEntry`]. Runs solely from the
/// `or_insert_with` closures, never on the hot dispatch path.
/// `NEOVM_JIT_NUMERIC_STATS=1`: what the arithmetic sites of a body being
/// compiled have actually seen. The lowering guards fixnum and deopts on
/// anything else, so a body whose sites are all `Float` or `Other` is being
/// compiled into a guaranteed bail — this is how to tell which is which.
#[cold]
fn numeric_feedback_trace(id: u64, func: &ByteCodeFunction) {
    use crate::emacs_core::jit::NumericFeedback;
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("NEOVM_JIT_NUMERIC_STATS").as_deref() == Ok("1")) {
        return;
    }
    let rt = func.jit_runtime();
    let ops_len = func.executable_ops().len();
    let (mut fixnum, mut float, mut other) = (0u32, 0u32, 0u32);
    for pc in 0..ops_len {
        match rt.numeric_feedback(pc) {
            NumericFeedback::FixnumOnly => fixnum += 1,
            NumericFeedback::Float => float += 1,
            NumericFeedback::Other => other += 1,
        }
    }
    eprintln!(
        "[neovm-jit-numeric] compiling id={id} ops={ops_len} fixnum-or-unrun={fixnum} float={float} other={other}"
    );
}

fn compile_cache_entry(
    cache: &mut DenseCache,
    id: u64,
    func: &ByteCodeFunction,
    obarray: Option<&Obarray>,
    request: CompileRequest,
    name_hint: Option<SymId>,
) -> CacheEntry {
    // Deopt reoptimization gave up on this source (`ReoptLevel::Interpreter`):
    // remember the verdict like any rejected body. Also re-applies the level
    // after a `clear()` forgot the entry.
    let rt = func.jit_runtime();
    let spine_upgrade = super::compile::jit_tier2().on
        && matches!(request.tier, super::tier2::CompileTier::Upgrade(_));
    if rt.reopt_level() == ReoptLevel::Interpreter {
        rt.mark_native_rejected(rejection_epoch());
        return CacheEntry::NotCompilable;
    }
    let request = CompileRequest {
        bypass_profit_gate: request.bypass_profit_gate
            || super::aot::retier::earned_native_admission(rt),
        ..request
    };
    // Background OSR backends only: decide after the optimized OSR compile
    // this frontend depends on settles, as a synchronous compile would.
    if super::bg::pending_count() != 0
        && let Some(entry) = osr_wait::await_opt_osr(cache, id, func, obarray, request)
    {
        return entry;
    }
    numeric_feedback_trace(id, func);
    record_compiled_obarray(obarray);
    // Per-function entry names (perf map, CLIF/asm dumps), only when asked.
    let _label = stats::naming_enabled()
        .then(|| stats::perf_map::LeafLabelScope::enter(id, name_hint, func));
    // A tier-up may leave its backend to run elsewhere (`jit::bg`); the
    // front below is the stall either way.
    let class =
        super::bg::JobClass::for_origin(request.origin).filter(|_| super::bg::may_defer(id));
    if let Some(class) = class
        && super::bg::refuses(class)
    {
        // No room for its backend: no front either. Asked again once the
        // heat doubled, as the queue's own drops are.
        let heat = rt.heat();
        if !spine_upgrade {
            rt.defer_tier_up(heat.saturating_mul(2).max(heat.saturating_add(1)));
        }
        return CacheEntry::Deferred(DeferReason::Backlog);
    }
    let diagnostic = stats::front_diag::begin(id, request.origin, class);
    let defer = super::bg::DeferScope::enter(class);
    let clock = stats::CompileClock::start(request.origin);
    let diagnostic_start = diagnostic.as_ref().map(|_| clock.started());
    let cpu_started = super::tier2::cpu_time_us();
    let result = compile_bytecode_function_requested(func, obarray, request);
    drop(defer);
    let mut deferred = super::bg::take_deferred();
    let elapsed = clock.finish(result.is_ok());
    let cpu_finished = super::tier2::cpu_time_us();
    // Measure CPU for every compile: the T2 compile budget is CPU-accounted,
    // so a leaf's next upgrade estimate must not inherit a wall stall inflated
    // by descheduling. A missing CPU clock (0 at either end) leaves `None`: the
    // charge falls back to wall time and the estimate to the leaf's wall time.
    let cpu_elapsed = (cpu_started != 0 && cpu_finished != 0)
        .then(|| std::time::Duration::from_micros(cpu_finished.saturating_sub(cpu_started)));
    if spine_upgrade {
        // A missing CPU clock must not make every upgrade free. Wall
        // elapsed conservatively charges the fixed startup budget floor.
        super::tier2::charge_compile(cpu_elapsed.unwrap_or(elapsed));
    }
    stats::record_compile(elapsed, func.executable_ops().len(), &result);
    if let (Some(diagnostic), Some(start)) = (diagnostic, diagnostic_start) {
        diagnostic.finish(start, elapsed, result.is_ok());
    }
    if result.is_err()
        && let Some(code) = deferred.take()
    {
        code.cancel();
    }
    match result {
        Ok(mut leaf) => {
            leaf.obs.id = id;
            leaf.compiled_level = rt.reopt_level();
            leaf.obs.note_compile_time(elapsed);
            if let Some(cpu) = cpu_elapsed {
                leaf.obs.note_compile_cpu_time(cpu);
            }
            // Registered when the front finishes, so a redefinition of an
            // inlined callee removes a pending leaf as it would a compiled one.
            if spine_upgrade {
                add_inline_deps(id, &leaf);
            } else {
                register_inline_deps(id, &leaf);
            }
            match deferred {
                None => CacheEntry::Compiled(Rc::new(leaf)),
                Some(code) => CacheEntry::Pending(if spine_upgrade {
                    super::bg::PendingJob::new_upgrade(id, leaf, code, rt)
                } else {
                    super::bg::PendingJob::new(id, leaf, code, rt)
                }),
            }
        }
        Err(CompileError::NotProfitable) if super::profit_defer_factor() != 0 => {
            // Not a verdict, a deferral: come back once the body has the
            // calls to amortize its compile (see `profit_deferred_heat`).
            let rt = func.jit_runtime();
            let at = profit_defer_target_heat(func.executable_ops().len(), rt.heat());
            if !spine_upgrade {
                rt.defer_tier_up(at);
            }
            CacheEntry::Deferred(DeferReason::NotProfitable)
        }
        Err(_) => {
            // Remember the verdict where the dispatcher can see it. Measured
            // on the org editing probe (callgrind, 2026-09-05): 18 of the 21
            // functions that reached tier-up were rejected, and their ~80,000
            // later hot calls each still took the whole seam trip — argument
            // copy, scratch-root save/restore, cache probe, fallback — to be
            // told `NotCompilable` again; that trip was the bulk of the JIT's
            // +1.0% instruction tax on that workload.
            if !spine_upgrade {
                func.jit_runtime().mark_native_rejected(rejection_epoch());
            }
            CacheEntry::NotCompilable
        }
    }
}

/// Precise invalidation: function `sym` was just redefined — evict the JIT cache
/// entries of every caller that INLINED it, so each re-JITs against the new
/// definition on its next call, while unrelated callers stay cached.
///
/// MUST be called OUTSIDE any `COMPILED`/`INLINE_DEPS` borrow (the redefinition path
/// in symbol.rs is) — it takes the two thread_local borrows itself, separately and
/// briefly. Idempotent: an absent/already-evicted id is a no-op. Compiled-id never
/// reuses, so a stale id in a dep set just removes nothing.
/// Evict `id`'s compiled state (its leaf is RETIRED, not dropped — see
/// `DenseCache::remove` — and its OSR leaves join the same traced retirement
/// store, preserving their relocations while an active transfer can still run).
/// Used when a `make-closure` widened the source's patched prefix after a leaf
/// was compiled under the narrower one (`RuntimeState::note_patched_prefix`).
/// The symbol naming the function whose leaf `id` is about to be compiled,
/// for its perf-map label: the speculated callee a spec site is resolving,
/// else the function of the innermost backtrace frame (both tier-up seams
/// push the callee's frame before dispatching). Accepted only when that
/// symbol's function is the bytecode with this very `compiled_id`, so a
/// wrong frame falls back to an anonymous label. Read-only: no interning,
/// no allocation on the Lisp heap. Cold, and only called under naming.
/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
#[cold]
#[inline(never)]
unsafe fn callee_name_hint(ctx: *const Context, id: u64) -> Option<SymId> {
    let pending = stats::perf_map::take_pending_callee();
    if ctx.is_null() {
        return None;
    }
    // SAFETY: the dormant seam-provided Context (the same contract as
    // try_run_compiled); shared reads of the specpdl and obarray only.
    // SAFETY (owner chain): (b) fails: ctx now names the shared owner, and names_this_leaf captures
    // that owner; the incoming raw pointer is not retained or forwarded. Every later use reads
    // obarray/backtrace metadata.
    let ctx = unsafe { &*ctx };
    let names_this_leaf = |sym: SymId| {
        ctx.obarray
            .indirect_function_id(sym)
            .and_then(Value::bytecode_data_if_materialized)
            .is_some_and(|bc| bc.jit_runtime().compiled_id() == Some(id))
    };
    if let Some(sym) = pending
        && names_this_leaf(sym)
    {
        return Some(sym);
    }
    let sym = ctx.innermost_backtrace_function(64)?.as_bare_symbol_id()?;
    names_this_leaf(sym).then_some(sym)
}

pub(crate) fn evict_compiled(id: u64) {
    COMPILED.with(|c| c.borrow_mut().remove(id));
    drop_osr_pending(id);
    let retired_osr = OSR_CACHE.with(|c| {
        let mut retired = Vec::new();
        c.borrow_mut().retain(|(fid, _), entry| {
            let keep = *fid != id;
            if !keep && let Some(entry) = entry.take() {
                retired.push(entry.leaf);
            }
            keep
        });
        retired
    });
    COMPILED.with(|c| {
        let mut cache = c.borrow_mut();
        for leaf in retired_osr {
            // An active OSR transfer owns its Rc, but only the cache's traced
            // retirement store keeps its relocation roots visible across a GC
            // or a subsequent Green park. Fold statistics only at final drop.
            cache.retire(leaf);
        }
    });
    if super::compile::jit_inline2_mode().enabled() {
        forget_inline_deps(id);
    }
}

/// Point every caller on this thread that caches `dead` in a spec slot back
/// at the cache: clear each BYTECODE-kind spec slot of every live, retired
/// and OSR leaf whose cached callee leaf is `dead` (see
/// [`CompiledLeaf::unlink_spec_slots_to`]). Returns how many slots it
/// cleared. The next call through such a slot re-resolves its callee
/// (`call_spec_slow` -> `call_armed_callee_native` ->
/// `resolve_compiled_leaf_ptr`), which finds whatever the cache now holds.
///
/// O(spec slots on the thread): about 10K relaxed loads for 2,000 leaves of
/// 5 slots each. Used where a leaf stops being current: the deopt
/// invalidation (`jit::reopt`), the re-tier (`try_run_compiled`) and, later,
/// a per-symbol resync. Must run outside any `COMPILED`/`OSR_CACHE` borrow.
pub(crate) fn unlink_spec_slots(dead: *const CompiledLeaf) -> usize {
    COMPILED.with(|c| unlink_spec_slots_in(&c.borrow(), dead))
}

/// The install has already borrowed the cache; unlink before publishing
/// the replacement, without recursively borrowing COMPILED.
fn unlink_spec_slots_in(cache: &DenseCache, dead: *const CompiledLeaf) -> usize {
    let mut cleared = 0;
    for entry in cache.values() {
        if let Some(leaf) = entry.live_leaf() {
            visit_leaf_family(leaf, &mut |leaf| cleared += leaf.unlink_spec_slots_to(dead));
        }
        if let Some(job) = entry.pending_job() {
            cleared += job.leaf().unlink_spec_slots_to(dead);
        }
    }
    for leaf in &cache.retired {
        visit_leaf_family(leaf, &mut |leaf| cleared += leaf.unlink_spec_slots_to(dead));
    }
    OSR_CACHE.with(|c| {
        for entry in c.borrow().values().flatten() {
            cleared += entry.leaf.unlink_spec_slots_to(dead);
        }
    });
    cleared
}

thread_local! {
    /// Function objects a redefinition took out of a symbol's function cell,
    /// with the symbol and the identity of the heap they live in (see
    /// [`pin_redefined_function`]).
    static REDEFINED_PINS: RefCell<Vec<RedefinedPin>> = const { RefCell::new(Vec::new()) };
}

/// One pinned function: see [`pin_redefined_function`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct RedefinedPin {
    pub(crate) heap: usize,
    pub(crate) sym: SymId,
    pub(crate) function: Value,
}

/// `sym`'s function cell stopped holding `previous` (`fset`, `defalias`,
/// `fmakunbound`, advice, unintern). A compiled activation called through
/// `sym` may still be running `previous`, and its backtrace frame records
/// the symbol, as GNU's `Bcall` does -- not the object, which GNU's bytecode
/// frame keeps alive (`fp->fun`, src/bytecode.c:518) and which a deopt
/// resume or an interpreter rerun of that activation reads. So a
/// byte-code `previous` stays a GC root while any backtrace frame records
/// `sym` ([`trace_redefined_pins`]); with none, nothing can be running it
/// through `sym`, and the next collection drops the pin. Cold: one push per
/// redefinition of a byte-code function, none for a pair among the latest
/// pins (a `cl-letf` of a function in a loop alternates two values; an older
/// duplicate only waits for the next collection).
pub(crate) fn pin_redefined_function(sym: SymId, previous: Value) {
    let Some(heap) = neovm_value::tagged::gc::current_tagged_heap_identity() else {
        return;
    };
    pin_redefined_function_for_heap(heap, sym, previous);
}

/// Pin a redefined bytecode function explicitly under `heap` without relying
/// on thread-local heap installation (used by `ParkedJit::resume_reusing`,
/// which restores pins before `resume_owner` reinstalls carrier heap TLS).
pub(crate) fn pin_redefined_function_for_heap(heap: usize, sym: SymId, previous: Value) {
    /// How many of the latest pins a new one is compared with.
    const RECENT: usize = 16;
    if !previous.is_bytecode() {
        return;
    }
    REDEFINED_PINS.with(|pins| {
        let mut pins = pins.borrow_mut();
        if !pins
            .iter()
            .rev()
            .take(RECENT)
            .any(|pin| pin.heap == heap && pin.sym == sym && pin.function.bits() == previous.bits())
        {
            pins.push(RedefinedPin {
                heap,
                sym,
                function: previous,
            });
        }
    });
}

/// Whether any redefined function is pinned (the root walk's fast exit).
pub(crate) fn has_redefined_pins() -> bool {
    REDEFINED_PINS.with(|pins| !pins.borrow().is_empty())
}

/// Root walk of the heap `heap`: visit every function pinned in it whose
/// symbol a live backtrace frame records (`frame_calls`), and drop the
/// others -- another heap's pins too, which no frame of this one can need.
pub(crate) fn trace_redefined_pins(
    heap: usize,
    frame_calls: &dyn Fn(SymId) -> bool,
    visit: &mut dyn FnMut(Value),
) {
    visit_redefined_pins_for_heap(heap, frame_calls, &mut |_, function| visit(function));
}

/// Like [`trace_redefined_pins`], also yielding each live pin's symbol so
/// `ParkedJit::prepare_reusing` can preserve pre-park redefined pins in
/// `ParkedJit::sources` across `reset_carrier_tls()` and restore them on resume
/// with explicit heap identity (L6.7c (c) F1).
pub(crate) fn visit_redefined_pins_for_heap(
    heap: usize,
    frame_calls: &dyn Fn(SymId) -> bool,
    visit: &mut dyn FnMut(SymId, Value),
) {
    REDEFINED_PINS.with(|pins| {
        pins.borrow_mut().retain(|pin| {
            let live = pin.heap == heap && frame_calls(pin.sym);
            if live {
                visit(pin.sym, pin.function);
            }
            live
        });
    });
}

/// The pinned functions (tests).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn redefined_pins_for_test() -> Vec<RedefinedPin> {
    REDEFINED_PINS.with(|pins| pins.borrow().clone())
}

/// Whether `leaf` is still the leaf the caches hold for `func` at `origin`:
/// the entry leaf of its `compiled_id`, or the OSR leaf at its header. A
/// retired leaf never is.
pub(crate) fn leaf_is_current(
    func: &ByteCodeFunction,
    leaf: &CompiledLeaf,
    origin: LeafOrigin<'_>,
) -> bool {
    if leaf.retired.get() {
        return false;
    }
    let Some(id) = func.jit_runtime().compiled_id() else {
        return false;
    };
    match origin {
        LeafOrigin::Entry => COMPILED.with(|c| {
            c.try_borrow().is_ok_and(|c| {
                c.get(id).and_then(CacheEntry::live_leaf).is_some_and(|l| std::ptr::eq(Rc::as_ptr(l), leaf))
            })
        }),
        LeafOrigin::Osr { header_pc, .. } => OSR_CACHE.with(|c| {
            c.try_borrow().is_ok_and(|c| {
                matches!(c.get(&(id, header_pc)), Some(Some(e)) if std::ptr::eq(Rc::as_ptr(&e.leaf), leaf))
            })
        }),
    }
}

/// Whether `(func, osr_pc)` holds a decision a future probe can use: a
/// compiled entry, or a refusal. `Vm::osr_transfer` asks after a transfer
/// whose precise deopt it installed in place: an entry the deopt's
/// invalidation dropped means the next hot back-edge may transfer again,
/// into a leaf compiled from the widened feedback, instead of latching the
/// loop onto the interpreter. A leaf the invalidation parked on the map
/// `retired` (its `Rc` must outlive the borrowed, live frame that made the
/// clear refuse) is not such a decision: the next probe moves it onto
/// `retired` and compiles again, so it reports not cached.
pub(crate) fn osr_entry_cached(func: &ByteCodeFunction, osr_pc: usize) -> bool {
    let Some(id) = func.jit_runtime().compiled_id() else {
        return false;
    };
    OSR_CACHE.with(|c| {
        c.borrow()
            .get(&(id, osr_pc))
            .is_some_and(|entry| !entry.as_ref().is_some_and(|e| e.leaf.retired.get()))
    })
}

/// Deopt-driven invalidation of `func`'s compiled code on this thread
/// (`jit::reopt`), after its feedback was widened. Counts the invalidation
/// toward the source's backoff, makes the interpreter record feedback
/// again, and:
///
/// 1. retires the entry leaf, leaving `Deferred(Reoptimize)` (a re-profile
///    window of `heat` interpreted calls), nothing (`Reprofile::Immediate`:
///    the next hot dispatch recompiles) or `NotCompilable` (the level
///    reached `Interpreter`);
/// 2. retires the source's OSR leaves (compiled from the same feedback; kept
///    allocated and rooted, a running OSR frame also holds its own `Rc`);
/// 3. clears every caller's spec slot that caches the retired entry leaf,
///    and the source's own leaf slot, so nothing calls it again;
/// 4. forgets the source's inline dependencies (its entry is no longer a
///    compiled leaf that inlined anything).
///
/// Runs on a deopt exit before the resume state is seeded: no Lisp-heap
/// allocation, no safepoint. Cold.
#[cold]
#[inline(never)]
pub(crate) fn invalidate_for_reopt(
    func: &ByteCodeFunction,
    origin: LeafOrigin<'_>,
    floor: ReoptLevel,
    reprofile: super::reopt::Reprofile,
) {
    use super::reopt::Reprofile;
    let rt = func.jit_runtime();
    let id = rt.compiled_id_or_assign();
    let knobs = super::reopt::knobs();
    let level = rt.note_reopt(floor, knobs.max_reopts);
    rt.reopen_numeric_feedback();
    rt.clear_aot_prewarmed();
    rt.disarm_leaf_slot();
    // A pending compile (`jit::bg`) read the feedback being widened, as
    // the entry leaf did: it is dropped (its job cancelled) where the leaf
    // would be retired. Its hold before the job, for an immediate recompile.
    let mut dropped_pending_hold: Option<u32> = None;
    let retired_entry = COMPILED.with(|c| {
        let Ok(mut c) = c.try_borrow_mut() else {
            tracing::warn!(target: "neovm_jit::reopt", id, "cache borrowed; entry kept");
            return None;
        };
        let entry = c.get(id)?;
        let (old, earned) = if let Some(l) = entry.live_leaf() {
            (
                Some(Rc::clone(l)),
                (l.regalloc, l.profit_gate_bypassed, l.call_heavy),
            )
        } else if let CacheEntry::Pending(job) = entry {
            dropped_pending_hold = Some(job.saved_hold());
            let l = job.leaf();
            (None, (l.regalloc, l.profit_gate_bypassed, l.call_heavy))
        } else {
            return None;
        };
        let next = match (level, reprofile) {
            (ReoptLevel::Interpreter, _) => Some(CacheEntry::NotCompilable),
            (_, Reprofile::Immediate) => None,
            (_, Reprofile::Window) => Some(CacheEntry::Deferred(DeferReason::Reoptimize {
                regalloc: earned.0,
                profit_gate_bypassed: earned.1,
                call_heavy: earned.2,
            })),
        };
        c.retire_and_replace(id, next);
        old
    });
    if let Some(hold) = dropped_pending_hold {
        forget_inline_deps(id);
        match reprofile {
            Reprofile::Window if level != ReoptLevel::Interpreter => {
                rt.defer_tier_up(rt.heat().saturating_add(knobs.heat).max(1));
            }
            Reprofile::Window | Reprofile::Immediate => rt.defer_tier_up(hold),
        }
    }
    // Pending OSR compiles read the same feedback: drop them too.
    drop_osr_pending(id);
    let osr: Vec<((u64, usize), OsrEntry)> = OSR_CACHE.with(|c| {
        let Ok(mut c) = c.try_borrow_mut() else {
            return Vec::new();
        };
        let keys: Vec<(u64, usize)> = c
            .iter()
            .filter(|((fid, _), e)| *fid == id && e.is_some())
            .map(|(k, _)| *k)
            .collect();
        keys.iter()
            .filter_map(|k| c.remove(k).flatten().map(|e| (*k, e)))
            .collect()
    });
    let osr_leaf_count = osr.len();
    if !osr.is_empty() {
        let retired = COMPILED.with(|c| match c.try_borrow_mut() {
            Ok(mut c) => {
                for (_, entry) in &osr {
                    c.retire(Rc::clone(&entry.leaf));
                }
                true
            }
            Err(_) => false,
        });
        if !retired {
            // The entry cache is already borrowed on this thread, so these
            // leaves cannot join `retired` yet. Put them back on the OSR
            // map, marked retired, so the `Rc` is not dropped under a live
            // frame. The next lookup moves them onto `retired`.
            OSR_CACHE.with(|c| {
                let mut map = c.borrow_mut();
                for (key, entry) in osr {
                    entry.leaf.retired.set(true);
                    map.insert(key, Some(entry));
                }
            });
        }
    }
    let mut unlinked = 0;
    if super::compile::jit_inline2_mode().enabled() {
        refresh_cached_inline_deps(id);
    } else if retired_entry.is_some() {
        forget_inline_deps(id);
    }
    if let Some(old) = &retired_entry {
        // Its entry no longer names a compiled leaf that inlined anything,
        // so a redefinition of an inlined callee has nothing to evict.
        unlinked = unlink_spec_slots(Rc::as_ptr(old));
        if reprofile == Reprofile::Window && level != ReoptLevel::Interpreter {
            rt.defer_tier_up(rt.heat().saturating_add(knobs.heat).max(1));
        }
    }
    if level == ReoptLevel::Interpreter {
        rt.mark_native_rejected(rejection_epoch());
    }
    stats::record_reopt(level);
    tracing::debug!(
        target: "neovm_jit::reopt",
        id,
        osr = matches!(origin, LeafOrigin::Osr { .. }),
        floor = floor.name(),
        level = level.name(),
        count = rt.reopt_count(),
        entry = retired_entry.is_some(),
        osr_leaves = osr_leaf_count,
        unlinked,
        "invalidated"
    );
}

/// Evictions after which a callee counts as unstable (see `INLINE_EVICTIONS`).
const UNSTABLE_INLINE_EVICTIONS: u32 = 2;

/// Whether `sym` has been redefined out from under inlining callers often
/// enough that inlining it again would just buy another recompile.
pub(crate) fn inline_callee_is_unstable(sym: SymId) -> bool {
    INLINE_EVICTIONS.with(|m| {
        m.borrow()
            .get(&sym)
            .is_some_and(|&n| n >= UNSTABLE_INLINE_EVICTIONS)
    })
}

/// Evict any JIT inline-dependency or eviction-counter records keyed by a
/// released uninterned symbol before its `SymId` can be reused.
pub(crate) fn evict_released_symbol(sym: SymId) {
    evict_inline_dependents(sym);
    INLINE_EVICTIONS.with(|m| {
        let mut m = m.borrow_mut();
        if !m.is_empty() {
            m.remove(&sym);
        }
    });
}

pub(crate) fn evict_inline_dependents(sym: SymId) {
    let Some(dependents) = INLINE_DEPS.with(|m| m.borrow_mut().remove(&sym)) else {
        return;
    };
    stats::epoch::note_inline_evictions(dependents.len());
    INLINE_EVICTIONS.with(|m| *m.borrow_mut().entry(sym).or_default() += 1);
    if super::compile::jit_inline2_mode().enabled() {
        // A dependency can belong only to an OSR variant while the entry leaf
        // inlines nothing. Retire the source's entry and remove all loop variants
        // and pending jobs together, with their union memberships.
        for id in dependents {
            evict_compiled(id);
        }
    } else {
        COMPILED.with(|cache| {
            let mut cache = cache.borrow_mut();
            for id in dependents {
                // Only leaves that RECORDED inline deps are ever in a dep set. A
                // baseline bit-op leaf among them may sit in a spec or leaf slot
                // (see resolve_compiled_leaf_ptr): `remove` retires it, so the
                // pointer stays valid, and disarms the leaf slots. The predicate is
                // the dep list, NOT `inline_epoch`: a baseline leaf with an inlined
                // bit-op (LEVEL-B, `inline_arith_callee_syms`) records deps and
                // deliberately no epoch, and the 2026-09-05 gate-off census tripped
                // the epoch-based version of this assertion on exactly that.
                debug_assert!(
                    !matches!(cache.get(id), Some(CacheEntry::Compiled(leaf)) if {
                        let mut has_deps = false;
                        visit_leaf_family(leaf, &mut |leaf| has_deps |= !leaf.inline_deps().is_empty());
                        !has_deps
                    }),
                    "precise eviction must only touch leaves that recorded inline deps"
                );
                cache.remove(id);
            }
        });
    }
}

/// Test-only: what the cache holds for `id`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn cache_entry_kind_for_test(id: u64) -> &'static str {
    COMPILED.with(|c| match c.borrow().get(id) {
        Some(CacheEntry::Compiled(_)) => "compiled",
        Some(CacheEntry::CompiledUpgrading(_)) => "upgrading",
        Some(CacheEntry::NotCompilable) => "not-compilable",
        Some(CacheEntry::Deferred(DeferReason::NotProfitable)) => "deferred",
        Some(CacheEntry::Deferred(DeferReason::Reoptimize { .. })) => "deferred-reopt",
        Some(CacheEntry::Deferred(DeferReason::Backlog)) => "deferred-backlog",
        Some(CacheEntry::Deferred(DeferReason::AwaitingOsr)) => "deferred-osr",
        Some(CacheEntry::Pending(_)) => "pending",
        None => "none",
    })
}

/// Test-only: the register allocator of the leaf cached for `id`, if any.
#[cfg(test)]
pub(crate) fn compiled_regalloc_for_test(id: u64) -> Option<RegallocChoice> {
    COMPILED.with(|c| {
        c.borrow()
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .map(|l| l.regalloc)
    })
}

/// The identity of the compiled leaf cached for `id`, for the crate's
/// `#[doc(hidden)]` AOT self-tests. Those run from an integration-test
/// binary (no `cfg(test)`), so they cannot use the test-only accessor
/// below. Not a runtime contract: the caller must not keep the pointer
/// across a cache clear or eviction.
#[cfg(all(target_os = "linux", debug_assertions))]
pub(crate) fn testkit_leaf_ptr(id: u64) -> Option<*const CompiledLeaf> {
    COMPILED.with(|c| {
        c.borrow()
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .map(Rc::as_ptr)
    })
}

/// Crate-private compiled-leaf pointer. Content checks inside eval dereference
/// this. It is not a fence and not an A' surface.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn compiled_leaf_ptr_for_test(id: u64) -> Option<*const CompiledLeaf> {
    COMPILED.with(|c| {
        c.borrow()
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .map(Rc::as_ptr)
    })
}

/// Retain the current entry while the cache is borrowed. The owned handle
/// remains live across eviction, replacement, or a test callback clearing it.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn retained_current_leaf_for_test(id: u64) -> Option<Rc<CompiledLeaf>> {
    COMPILED.with(|cache| {
        cache
            .try_borrow()
            .ok()?
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .map(Rc::clone)
    })
}

/// Retain an OSR leaf before releasing the cache borrow or invoking a callback.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn retained_osr_leaf_for_test(
    func: &ByteCodeFunction,
    pc: usize,
) -> Option<Rc<CompiledLeaf>> {
    let id = func.jit_runtime().compiled_id()?;
    OSR_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&(id, pc))
            .and_then(Option::as_ref)
            .map(|entry| Rc::clone(&entry.leaf))
    })
}

/// Crate-private OSR-leaf pointer. Content checks inside eval dereference
/// this. It is not a fence and not an A' surface. The owning mutator retains
/// the leaf until eviction or clear; callers must not keep the pointer across
/// either.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn osr_leaf_ptr_for_test(
    func: &ByteCodeFunction,
    pc: usize,
) -> Option<*const CompiledLeaf> {
    let id = func.jit_runtime().compiled_id()?;
    OSR_CACHE.with(|c| {
        c.borrow()
            .get(&(id, pc))
            .and_then(|entry| entry.as_ref())
            .map(|entry| Rc::as_ptr(&entry.leaf))
    })
}

/// Test-only: is a compiled leaf currently cached for `id` on this thread?
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn is_compiled_for_test(id: u64) -> bool {
    COMPILED.with(|c| c.borrow().get(id).and_then(CacheEntry::live_leaf).is_some())
}

/// Test-only: whether the cached leaf for `id` is AOT-backed (served from a
/// loaded `.so`, NOT JIT-compiled). Proves the AOT cache consult engaged.
#[cfg(test)]
pub(crate) fn cached_leaf_is_aot_for_test(id: u64) -> Option<bool> {
    COMPILED.with(|c| {
        c.borrow()
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .map(|leaf| leaf.is_aot_backed())
    })
}

/// Whether the cached leaf for `func` is AOT-backed. Used by the call-bearing AOT
/// integration self-test (`aot::testkit_call_bearing_selftest`), which runs in
/// the lib (not `cfg(test)`), so this is a non-test accessor. `None` if `func`
/// has no cached `Compiled` leaf.
#[cfg(any(target_os = "linux", test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn cached_leaf_is_aot_for_func(func: &ByteCodeFunction) -> Option<bool> {
    let id = func.jit_runtime().compiled_id_or_assign();
    COMPILED.with(|c| {
        c.borrow()
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .map(|leaf| leaf.is_aot_backed())
    })
}

/// Test-only: how many callers are recorded as inlining `sym`.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn inline_dependent_count_for_test(sym: SymId) -> usize {
    INLINE_DEPS.with(|m| m.borrow().get(&sym).map_or(0, |s| s.len()))
}

/// R2 increment C (AOT PGO persistence): the `compiled_id`s of the PROVEN-HOT JIT
/// leaves the AOT tier did NOT already provide — every `COMPILED` entry that is
/// `Compiled` (not `NotCompilable`) AND NOT [`CompiledLeaf::is_aot_backed`]. This is
/// exactly the set the shutdown drain persists to `NEOVM_AOT_DIR` (∩ the obarray's
/// required-only bytecode fns) so next session serves them native from call 1.
/// Reads the thread-local `COMPILED`, so it MUST run on the eval thread that owns
/// the cache.
pub(crate) fn jit_compiled_ids() -> HashSet<u64> {
    COMPILED.with(|c| {
        c.borrow()
            .iter()
            .filter_map(|(id, e)| {
                e.live_leaf()
                    .filter(|leaf| !leaf.is_aot_backed())
                    .map(|_| id)
            })
            .collect()
    })
}

/// Selftest seam (AOT-PGO drain): JIT-compile `func` and cache it as a `Compiled`
/// leaf WITHOUT the AOT consult [`try_run_compiled`] performs — so the drain
/// self-test can stage a proven-hot JIT leaf WITHOUT the `try_load_leaf` →
/// `load_unit` call that would freeze the process-wide AOT unit index (a OnceLock)
/// BEFORE the drain writes its `.so`. Returns the leaf's `compiled_id`, or `None`
/// if the body is not JIT-compilable. Non-`cfg(test)` (integration self-tests
/// compile the lib with `cfg(test)` FALSE), mirroring [`cached_leaf_is_aot_for_func`].
#[cfg(any(target_os = "linux", test))]
pub(crate) fn compile_and_cache_jit_leaf(
    func: &ByteCodeFunction,
    obarray: Option<&Obarray>,
) -> Option<u64> {
    let id = func.jit_runtime().compiled_id_or_assign();
    let entry = COMPILED.with(|cache| {
        compile_cache_entry(
            &mut cache.borrow_mut(),
            id,
            func,
            obarray,
            CompileRequest {
                regalloc: RegallocPolicy::Auto,
                bypass_profit_gate: false,
                origin: stats::CompileOrigin::AotDrain,
                tier: super::tier2::CompileTier::Plain,
            },
            None,
        )
    });
    let compiled = matches!(entry, CacheEntry::Compiled(_));
    COMPILED.with(|c| {
        c.borrow_mut().insert(id, entry);
    });
    compiled.then_some(id)
}

/// Collect, as GC roots, the heap-object constants every currently-cached compiled
/// leaf loads through its reloc vector (R1a). Generated code holds NO heap-pointer
/// immediate — only an index into the leaf's `reloc_data` — so without this a
/// constant referenced solely by live native code could be swept. Walking COMPILED
/// (its entries AND its retired leaves, which can still run) keeps it precise: a
/// leaf the cache dropped (`clear`, an OSR eviction) drops out with it.
/// Clear the cache if the thread's tagged heap was replaced since the cache was
/// built (a pdump load / in-process image reload / cache-replay test): the cached
/// leaves' reloc vectors + baked addresses point into the now-gone heap, so they
/// must neither be traced nor run. Detected by heap identity — one thread-local
/// load + compare on the common no-change path; clears only on an actual change.
///
/// `Unpinned` is ADOPTED, never treated as a change: it means no
/// insert has pinned an identity yet (`record_compiled_heap`), i.e. the cache is
/// empty — nothing can be stale. Treating the first observation as a change was
/// the JIT-campaign entry crash (rr-proven): under the default no-AOT config the
/// first caller of this fn is the first GC's root walk, which then `clear()`ed
/// every leaf compiled so far — including the leaf whose shim call had triggered
/// that GC — freeing its `reloc_data`/`spec_slots` boxes under its own running
/// machine code; the next compile's `declare_function` name string landed in the
/// freed reloc cell and the leaf called `"neovm_jit_varbind"`'s bytes as a
/// function. See `resolve_compiled_leaf_ptr` for the invariant this preserves.
fn sync_cache_to_current_heap() -> Result<(), JitGraceRefuse> {
    let cur = neovm_value::tagged::gc::current_tagged_heap_identity();
    let changed = COMPILED_HEAP.with(|h| match h.get() {
        CompiledHeapPin::Unpinned => {
            h.set(CompiledHeapPin::from_identity(cur));
            false
        }
        CompiledHeapPin::Pinned(prev) | CompiledHeapPin::SwapRefused(prev) if Some(prev) != cur => {
            true
        }
        CompiledHeapPin::Pinned(_) | CompiledHeapPin::SwapRefused(_) => false,
    });
    if !changed {
        return Ok(());
    }
    // Mint before publishing the new identity. Retiring is wrong: a retired
    // leaf would keep reloc roots into the heap this swap replaced.
    let receipt = match JitGracePeriod::mint_serial() {
        Ok(receipt) => receipt,
        Err(err) => {
            COMPILED_HEAP.with(|h| h.set(h.get().refuse()));
            return Err(err);
        }
    };
    COMPILED_HEAP.with(|h| h.set(CompiledHeapPin::from_identity(cur)));
    clear(receipt);
    Ok(())
}

/// Pin the heap identity the cache's leaves are built against, at INSERT time
/// (first insert wins; later ones are necessarily the same heap, or a genuine
/// change that `sync_cache_to_current_heap` clears before any insert can run
/// under the new heap via the GC-root/OSR paths). This is what makes `Unpinned` in
/// `sync_cache_to_current_heap` mean "empty cache" rather than "unknown".
fn record_compiled_heap() {
    COMPILED_HEAP.with(|h| {
        if h.get() == CompiledHeapPin::Unpinned {
            h.set(CompiledHeapPin::from_identity(
                neovm_value::tagged::gc::current_tagged_heap_identity(),
            ));
        }
    });
}

/// Pin the obarray the cache's leaves are built against, at compile time
/// (first compile wins, as `record_compiled_heap` pins the heap).
fn record_compiled_obarray(obarray: Option<&Obarray>) {
    if let Some(obarray) = obarray {
        COMPILED_OBARRAY.with(|g| {
            if g.get().is_none() {
                g.set(Some(obarray.generation()));
            }
        });
    }
}

/// Clear the cache if its leaves were compiled against another obarray than
/// the one of GENERATION, the running Context's (`Obarray::generation`).
///
/// `ctx.obarray` is assigned only by the Context constructors, and a new
/// Context comes with a new heap, which `sync_cache_to_current_heap` already
/// catches -- so this is the belt to that brace, for the leaves that keep
/// obarray-internal addresses (symbol cells, BLV records, forwarder
/// descriptors). One thread-local compare per GC root walk; nothing per call.
pub(crate) fn sync_cache_to_obarray(generation: u64) -> Result<(), JitGraceRefuse> {
    let changed = COMPILED_OBARRAY.with(|g| g.get().is_some_and(|prev| prev != generation));
    if !changed {
        return Ok(());
    }
    let receipt = match JitGracePeriod::mint_serial() {
        Ok(receipt) => receipt,
        Err(err) => {
            COMPILED_HEAP.with(|h| h.set(h.get().refuse()));
            return Err(err);
        }
    };
    clear(receipt);
    COMPILED_OBARRAY.with(|g| g.set(Some(generation)));
    Ok(())
}

pub(crate) fn collect_jit_reloc_gc_roots_for_heap(roots: &mut Vec<Value>, heap_id: usize) {
    if sync_cache_to_current_heap().is_err() {
        return;
    }
    // One-shot: an obarray refuse leaves `SwapRefused` without clearing.
    // Consume it for this walk, the same way the old flag's `replace` did.
    let skipped = COMPILED_HEAP.with(|owner| {
        let pin = owner.get();
        if matches!(pin, CompiledHeapPin::SwapRefused(_)) {
            owner.set(pin.accept());
            true
        } else {
            false
        }
    });
    if skipped {
        return;
    }
    // Another live Context can collect while this thread's active view still
    // names the cached leaves' owner. Its reloc Values belong to that owner,
    // irrespective of which heap is currently installed in TLS.
    if COMPILED_HEAP.with(|owner| owner.get().identity() != Some(heap_id)) {
        return;
    }
    COMPILED.with(|c| {
        let cache = c.borrow();
        for entry in cache.values() {
            if let Some(leaf) = entry.live_leaf() {
                leaf_gc_roots(leaf, roots);
            }
            // A pending leaf's code will load these once installed (its
            // front already assigned their reloc slots), and nothing else
            // may keep them alive meanwhile: its source may die, and an
            // inlined callee may be redefined.
            if let Some(job) = entry.pending_job() {
                leaf_gc_roots(job.leaf(), roots);
            }
        }
        // RETIRED leaves too. A retired leaf stays allocated because an
        // outer native frame (recursion, a callee that redefined its caller)
        // or a caller's spec slot may still run it, and running it loads its
        // constants from `reloc_data`. Its source function keeps the body's
        // own constants alive, but not those of a callee the MIR tier inlined
        // and that has since been redefined, nor any constant once the source
        // itself is gone. Extra roots only mark more (SATB and
        // allocate-black alike), and `reloc_data` is immutable after the
        // compile, so no barrier is involved. Bounded: retiring is rare
        // (re-tier, stale inline, patched prefix, deopt invalidation).
        for leaf in &cache.retired {
            leaf_gc_roots(leaf, roots);
        }
    });
    // OSR leaves also bake heap-constant reloc vectors — root them too, else a GC
    // between an OSR compile and its next run could free the leaf's constants.
    OSR_CACHE.with(|c| {
        for entry in c.borrow().values().flatten() {
            if entry.leaf.retired.get() {
                // A borrow conflict put this leaf back here instead of on
                // `retired`. Root its fallback family until lookup moves it.
                leaf_gc_roots(&entry.leaf, roots);
            } else {
                roots.extend_from_slice(entry.leaf.reloc_values());
            }
        }
    });
    // And those of OSR leaves still compiling in the background.
    OSR_PENDING.with(|p| {
        for osr in p.borrow().values() {
            roots.extend_from_slice(osr.job.leaf().reloc_values());
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn collect_jit_reloc_gc_roots(roots: &mut Vec<Value>) {
    let heap_id = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
    collect_jit_reloc_gc_roots_for_heap(roots, heap_id);
}

/// GC handshake size probe: `(total COMPILED cache entries, total reloc slots
/// the root walk visits)` — the O() inputs of `collect_jit_reloc_gc_roots`.
/// The slots include the retired leaves' (the walk roots them too); the
/// entry count stays the cache's own. Read-only; called once per handshake
/// OUTSIDE the timed pause window.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn compiled_cache_probe() -> (usize, usize) {
    COMPILED.with(|c| {
        let cache = c.borrow();
        let live: usize = cache
            .values()
            .map(|entry| {
                entry.live_leaf().map_or(0, |leaf| leaf_reloc_count(leaf))
                    + entry
                        .pending_job()
                        .map_or(0, |job| leaf_reloc_count(job.leaf()))
            })
            .sum();
        let retired: usize = cache.retired.iter().map(|l| leaf_reloc_count(l)).sum();
        let osr_pending: usize = OSR_PENDING.with(|p| {
            p.borrow()
                .values()
                .map(|osr| osr.job.leaf().reloc_values().len())
                .sum()
        });
        (cache.len(), live + retired + osr_pending)
    })
}

/// R2-C3: insert AOT-prepopulated leaves into `COMPILED` so the loadup set serves
/// native FROM CALL 1. `leaves` is `(compiled_id, CompiledLeaf)` built by
/// `aot::prepopulate_aot_from_preload` from the preload `.so`. Returns how many
/// were actually inserted (cold slots filled — see INSERT-IF-ABSENT below).
///
/// TWO load-bearing invariants:
///
/// 1. ESTABLISH `COMPILED_HEAP` WITHOUT CLEARING (R1a + audit w0guiyma9). We set
///    `COMPILED_HEAP = current` directly (NOT via `sync_cache_to_current_heap`,
///    which would CLEAR on the first None→current transition). This stops the
///    first post-prepopulate GC's `sync_cache_to_current_heap` from wiping our
///    inserts (it will see current==current). Crucially it ALSO preserves any
///    VALID same-heap JIT leaf the after-pdump-load-hook compiled before us — a
///    plain sync-first would destroy it (and any spec-slot pointer into it) on
///    that None→current clear. The cache here was built against the current heap,
///    so it is valid; a genuine heap CHANGE still clears via the GC-root path.
///
/// 2. INSERT-IF-ABSENT, NEVER OVERWRITE (audit w0guiyma9). The
///    `after-pdump-load-hook` runs arbitrary elisp on this thread IMMEDIATELY
///    before prepopulate; it can JIT-compile (and GC) a loadup fn, leaving a
///    VALID JIT leaf in `COMPILED` whose `Rc` may already be pointed at by another
///    leaf's speculation slot (`Rc::as_ptr`) and whose `INLINE_DEPS` are
///    registered. Overwriting it with `cache.insert` would (a) drop that `Rc` →
///    free it → leave the spec slot dangling (USE-AFTER-FREE), and (b) replace a
///    JIT leaf without unregistering its inline deps → a later redefinition's
///    `evict_inline_dependents` trips the spec-slot-safety assert. So we only fill
///    COLD (absent) slots; an existing entry (JIT or AOT, Compiled or
///    NotCompilable) is kept untouched. The prewarm is purely additive.
///
/// REDEFINITION (occupancy note): a prepopulated AOT leaf is keyed by the loadup
/// fn's `compiled_id`. If that fn is later REDEFINED, the redefinition is a NEW
/// `ByteCodeFunction` with a NEW `compiled_id`, so the stale AOT leaf for the old
/// id is simply never looked up again (same staleness story as a JIT leaf — see
/// this module's header). And an AOT leaf (inline_epoch=None, no inline deps) is
/// never in any `INLINE_DEPS` set, so `evict_inline_dependents` never targets it —
/// the spec-slot-safety assert above only ever fires on genuinely-inlined leaves,
/// which AOT leaves are not.
pub(crate) fn prepopulate_aot_leaves(leaves: Vec<(u64, CompiledLeaf)>) -> Vec<u64> {
    // Establish COMPILED_HEAP == current WITHOUT clearing (audit w0guiyma9).
    // Historically a plain `sync_cache_to_current_heap` CLEARED on the very first
    // None→current transition; it now adopts (and every insert pins the identity
    // via `record_compiled_heap`), so this direct set is the same operation the
    // inserts below would perform — kept explicit so the prewarm's contract does
    // not depend on the cache being non-empty. The cache, if non-empty here, was
    // built against the CURRENT heap (the hook ran on this thread after the pdump
    // load), so it is valid and must be kept. Only a genuine heap CHANGE (a later
    // pdump reload) clears, via `sync_cache_to_current_heap` from the GC roots.
    COMPILED_HEAP.with(|h| {
        h.set(CompiledHeapPin::from_identity(
            neovm_value::tagged::gc::current_tagged_heap_identity(),
        ))
    });
    let mut inserted = Vec::new();
    COMPILED.with(|c| {
        let mut cache = c.borrow_mut();
        for (id, mut leaf) in leaves {
            // INSERT-IF-ABSENT: never clobber a pre-existing entry (a JIT leaf the
            // hook compiled may be spec-slot-referenced + INLINE_DEPS-registered).
            // AOT leaves never inline → no inline deps to register; their reloc
            // consts are rooted via the COMPILED walk in collect_jit_reloc_gc_roots.
            if cache.get(id).is_none() {
                leaf.obs.id = id;
                cache.insert(id, CacheEntry::Compiled(Rc::new(leaf)));
                inserted.push(id);
            }
        }
    });
    inserted
}

/// Serial receipt for dropping cache-owned compiled leaves.
///
/// The constructor is private. [`JitGracePeriod::mint_serial`] succeeds only
/// while `native_depth` is 0, including in release. The multi-mutator mint
/// stays with the stop proof and is not part of this receipt.
#[derive(Debug)]
pub struct JitGracePeriod {
    _private: (),
}

static_assertions::assert_not_impl_any!(JitGracePeriod: Clone, Copy);

/// A serial mint refused because a native frame is still on this thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitGraceRefuse {
    /// `native_depth` at the mint.
    pub depth: u32,
}

impl JitGracePeriod {
    pub(crate) fn mint_serial() -> Result<Self, JitGraceRefuse> {
        let depth = native_depth();
        if depth != 0 {
            return Err(JitGraceRefuse { depth });
        }
        Ok(Self { _private: () })
    }
}

/// Drop compiled leaves. External callers must pass a receipt; there is no
/// public constructor for one.
#[doc(hidden)]
pub fn reclaim_with_receipt(receipt: JitGracePeriod) {
    clear(receipt);
}

pub(crate) fn clear_with_serial_receipt() -> Result<(), JitGraceRefuse> {
    clear(JitGracePeriod::mint_serial()?);
    Ok(())
}

/// Drop all compiled state on this thread. Called when a pdump load replaces the
/// runtime image (and thus the heap that every cached leaf's reloc vector + baked
/// addresses reference) — so every cached leaf is now stale and must neither be run
/// nor GC-traced. No-op at the single startup load (the cache is empty then); it
/// matters when a process reloads an image in-place (e.g. the pdump round-trip
/// tests), where leaving stale leaves cached makes R1a's reloc roots trace
/// freed/reused memory.
///
/// `receipt` is the serial mint. It replaces the old depth assertion: a live
/// frame fails the mint in release and never reaches this function.
pub(crate) fn clear(receipt: JitGracePeriod) {
    COMPILED_HEAP.with(|h| h.set(h.get().accept()));
    COMPILED.with(|c| c.borrow_mut().clear(&receipt));
    let JitGracePeriod { _private: () } = receipt;
    INLINE_DEPS.with(|m| m.borrow_mut().clear());
    INLINE_EVICTIONS.with(|m| m.borrow_mut().clear());
    OSR_CACHE.with(|c| {
        let mut osr = c.borrow_mut();
        for entry in osr.values().flatten() {
            fold_dropped_leaf(&entry.leaf);
        }
        osr.clear();
    });
    OSR_PENDING.with(|p| p.borrow_mut().clear());
    // Every remembered NotCompilable verdict is now as stale as the cache.
    REJECTION_EPOCH.fetch_add(1, Ordering::Relaxed);
    // No leaf is left to be bound to an obarray.
    COMPILED_OBARRAY.with(|g| g.set(None));
    // The pinned functions belong to the heap being replaced.
    REDEFINED_PINS.with(|pins| pins.borrow_mut().clear());
    // Synchronize the carrier's observed constants-mutation epoch now that
    // every cached leaf on this carrier has been cleared.
    LAST_CONSTANTS_MUTATION_EPOCH.with(|cell| {
        cell.set(neovm_value::tagged::mutate::bytecode_constants_mutation_epoch());
    });
}

/// A tier-up probe of `id`'s pending compile (`jit::bg`): the installed leaf
/// when its backend finished, else `None` (interpret this call) with the
/// function parked in the interpreter until the backend publishes.
#[cold]
#[inline(never)]
fn probe_pending(
    cache: &mut DenseCache,
    id: u64,
    func: &ByteCodeFunction,
    ctx: Option<&Context>,
) -> Option<Rc<CompiledLeaf>> {
    let rt = func.jit_runtime();
    match cache.get(id) {
        Some(CacheEntry::Pending(job)) if job.is_ready() => {
            install_pending(cache, id, Some(rt), ctx)
        }
        Some(CacheEntry::Pending(job)) => {
            job.repark();
            None
        }
        _ => None,
    }
}

/// Publish a completed countdown upgrade. The cache slot has been taken
/// already, so the old leaf is moved either to the retired list (T1') or
/// the new T2's fallback. All of this runs on the owning mutator, with no
/// Lisp allocation or safepoint. Worker code is published with Release;
/// install acquires completion and serializes instruction fetch before
/// this mutator publishes the replacement cache entry.
#[cold]
#[inline(never)]
fn publish_upgrade(
    cache: &mut DenseCache,
    id: u64,
    old: Rc<CompiledLeaf>,
    leaf: Rc<CompiledLeaf>,
    kind: super::tier2::T2Upgrade,
    rt: &super::RuntimeState,
) -> Rc<CompiledLeaf> {
    match kind {
        super::tier2::T2Upgrade::Retier => cache.retire(Rc::clone(&old)),
        super::tier2::T2Upgrade::Feedback => {
            *leaf.tier1_fallback.borrow_mut() = Some(Rc::clone(&old));
        }
    }
    register_inline_deps(id, &leaf);
    let dead = Rc::as_ptr(&old);
    let mut unlinked = unlink_spec_slots_in(cache, dead);
    visit_leaf_family(&leaf, &mut |leaf| {
        unlinked += leaf.unlink_spec_slots_to(dead)
    });
    rt.disarm_leaf_slot();
    super::tier2::note_upgraded(&old, kind);
    cache.insert(id, CacheEntry::Compiled(Rc::clone(&leaf)));
    tracing::debug!(target: "neovm_jit::tier2", id, unlinked, ?kind, "upgrade installed");
    leaf
}

/// Compile an upgrade without removing the running T1 first. A refusal
/// or failure leaves that T1 native; a worker job retains it in the cache
/// until install. Entry compiles continue using their interpreter hold.
///
/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
#[cold]
#[inline(never)]
unsafe fn request_upgrade(
    cache: &mut DenseCache,
    id: u64,
    func: &ByteCodeFunction,
    old: Rc<CompiledLeaf>,
    kind: super::tier2::T2Upgrade,
    ctx: *mut Context,
) -> Rc<CompiledLeaf> {
    let rt = func.jit_runtime();
    // Recheck admission now that the compile will actually start. A Due
    // leaf holds no reservation, so intervening work may have filled the ledger.
    if !super::tier2::reserve_compile(&old) {
        // An opt request can become unaffordable between Due admission and
        // this compile seam. Retain the original T1/history and close Use/HOF
        // until a fresh affordable sample window; every legacy branch below
        // remains main's admission/re-arm policy.
        if super::compile::jit_opt_mode() == super::compile::OptMode::Opt
            && super::tier2::wait_for_opt_budget(&old, kind)
        {
            return old;
        }
        if old.is_aot_backed() {
            super::tier2::upgrade_deferred(rt, &old);
        } else {
            super::tier2::rearm_fallback(rt, &old);
        }
        return old;
    }
    // Legacy AOT requests originate at cache heat rather than a T2 shim.
    // Unlink their cached entries so a pending worker is probed again.
    rt.disarm_leaf_slot();
    unlink_spec_slots_in(cache, Rc::as_ptr(&old));
    // SAFETY: the dormant Context provided by the native dispatch seam.
    // SAFETY (owner chain): (b) fails: later raw ctx uses are the shared naming/environment readers;
    // compile_cache_entry receives only the typed obarray. Cache and runtime-state updates do not
    // write the borrowed Context/Obarray allocation through an older ctx pointer.
    let obarray = (!ctx.is_null()).then(|| unsafe { &*(*ctx).obarray });
    let name_hint = stats::naming_enabled()
        .then(|| unsafe { callee_name_hint(ctx, id) })
        .flatten();
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let _vars = unsafe { super::compile::inline_vars::CompileEnvScope::enter(ctx) };
    if kind == super::tier2::T2Upgrade::Retier {
        stats::record_retier();
    }
    let entry = compile_cache_entry(
        cache,
        id,
        func,
        obarray,
        CompileRequest {
            regalloc: RegallocPolicy::Full,
            // A hot AOT member has already earned native call-glue admission.
            bypass_profit_gate: old.profit_gate_bypassed || old.is_aot_backed(),
            origin: stats::CompileOrigin::Retier,
            tier: super::tier2::CompileTier::Upgrade(kind),
        },
        name_hint,
    );
    match entry {
        CacheEntry::Compiled(leaf) => {
            let _ = cache.take(id);
            publish_upgrade(cache, id, old, leaf, kind, rt)
        }
        CacheEntry::Pending(mut job) => {
            job.set_cancel_estimate(old.obs.t2.reserved_us.get());
            // Keep old and new inline dependencies until one is chosen.
            add_inline_deps(id, &old);
            let _ = cache.take(id);
            cache.insert(
                id,
                CacheEntry::CompiledUpgrading(Box::new(PendingUpgrade {
                    old: Rc::clone(&old),
                    job,
                })),
            );
            old
        }
        CacheEntry::Deferred(_) => {
            register_inline_deps(id, &old);
            super::tier2::upgrade_deferred(rt, &old);
            old
        }
        CacheEntry::NotCompilable => {
            register_inline_deps(id, &old);
            super::tier2::upgrade_failed(&old);
            old
        }
        CacheEntry::CompiledUpgrading(_) => unreachable!("a fresh compile is not upgrading"),
    }
}

/// Probe an upgrade, serving the old native leaf until the backend is
/// ready. Unlike an entry probe, this never holds the interpreter.
#[cold]
#[inline(never)]
fn probe_upgrade(cache: &mut DenseCache, id: u64, ctx: Option<&Context>) -> Rc<CompiledLeaf> {
    match cache.get(id) {
        Some(CacheEntry::CompiledUpgrading(upgrade)) if upgrade.job.is_ready() => {}
        Some(CacheEntry::CompiledUpgrading(upgrade)) => return Rc::clone(&upgrade.old),
        _ => unreachable!("probe only an upgrade"),
    }
    let Some(CacheEntry::CompiledUpgrading(upgrade)) = cache.take(id) else {
        unreachable!("take only an upgrade")
    };
    let PendingUpgrade { old, job } = *upgrade;
    let rt = job.upgrade_runtime().expect("upgrade holds its runtime");
    let super::tier2::T2Origin::Upgrade(kind) = job.leaf().obs.t2.origin else {
        unreachable!("upgrade job holds an upgraded front")
    };
    match super::bg::install(job, Some(&rt), ctx) {
        Ok(leaf) => publish_upgrade(cache, id, old, Rc::new(leaf), kind, &rt),
        Err(discarded) => {
            register_inline_deps(id, &old);
            match discarded.reason {
                super::bg::Discard::Rejected => super::tier2::upgrade_failed(&old),
                super::bg::Discard::Stale(_) => super::tier2::upgrade_deferred(&rt, &old),
            }
            cache.retire(Rc::new(discarded.leaf));
            cache.insert(id, CacheEntry::Compiled(Rc::clone(&old)));
            old
        }
    }
}

/// Keep all upgrade-only probes off the default entry path. The process flag
/// is published before any profiling leaf can exist; tests use their thread's
/// knob override. This helper owns no state beyond the borrowed mutator cache.
///
/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
#[cold]
#[inline(never)]
unsafe fn probe_tier2_upgrade(
    cache: &mut DenseCache,
    id: u64,
    func: &ByteCodeFunction,
    ctx: *mut Context,
) -> Option<Rc<CompiledLeaf>> {
    match cache.get(id) {
        Some(CacheEntry::CompiledUpgrading(_)) => {
            // SAFETY: the dispatch seam provides a dormant Context.
            // SAFETY (owner chain): (b) fails: this match arm forwards only live to the shared
            // installation path; the raw request_upgrade call belongs to the other arm. (c) also fails
            // because live is not used after probe_upgrade returns.
            let live = (!ctx.is_null()).then(|| unsafe { &*ctx });
            Some(probe_upgrade(cache, id, live))
        }
        Some(CacheEntry::Compiled(old)) => {
            let kind = old
                .obs
                .t2
                .due()
                .or_else(|| super::aot::retier::legacy_request(old, func.jit_runtime()))?;
            let old = Rc::clone(old);
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            Some(unsafe { request_upgrade(cache, id, func, old, kind, ctx) })
        }
        _ => None,
    }
}

/// Revert a counted T2 deopt to its retained T1 if this exact T2 remains
/// current. The owning mutator takes the fallback, retires/unlinks T2 and
/// reopens T1's countdown; a deopt from an obsolete activation cannot
/// replace a newer cache entry. No Lisp allocation or safepoint.
#[cold]
#[inline(never)]
pub(crate) fn revert_t2_to_t1(func: &ByteCodeFunction, leaf: &CompiledLeaf) -> bool {
    let rt = func.jit_runtime();
    let Some(id) = rt.compiled_id() else {
        return false;
    };
    COMPILED.with(|c| {
        let Ok(mut cache) = c.try_borrow_mut() else {
            return false;
        };
        if !cache
            .get(id)
            .and_then(CacheEntry::live_leaf)
            .is_some_and(|current| std::ptr::eq(Rc::as_ptr(current), leaf))
        {
            return false;
        }
        let Some(old) = leaf.tier1_fallback.borrow_mut().take() else {
            return false;
        };
        let Some(CacheEntry::Compiled(t2)) = cache.take(id) else {
            unreachable!("T2 is not upgrading")
        };
        cache.retire(t2);
        old.retired.set(false);
        super::tier2::rearm_fallback(rt, &old);
        register_inline_deps(id, &old);
        unlink_spec_slots_in(&cache, leaf);
        // The fallback was detached before retiring T2, so the cache
        // walker cannot see its self slots until it is inserted below.
        old.unlink_spec_slots_to(leaf);
        rt.disarm_leaf_slot();
        cache.insert(id, CacheEntry::Compiled(old));
        true
    })
}

/// Install `id`'s ready pending job: its leaf becomes the `Compiled` entry,
/// a failed backend makes the body `NotCompilable` (as a failed in-line
/// compile does), and a stale leaf leaves the entry empty for the next hot
/// call to compile again. `rt`: the function's runtime, and `ctx` the
/// running Context, when the caller has them (see `bg::install`).
fn install_pending(
    cache: &mut DenseCache,
    id: u64,
    rt: Option<&super::RuntimeState>,
    ctx: Option<&Context>,
) -> Option<Rc<CompiledLeaf>> {
    let Some(CacheEntry::Pending(job)) = cache.take(id) else {
        unreachable!("install only a pending entry")
    };
    match super::bg::install(job, rt, ctx) {
        Ok(leaf) => {
            let leaf = Rc::new(leaf);
            cache.insert(id, CacheEntry::Compiled(Rc::clone(&leaf)));
            Some(leaf)
        }
        Err(discarded) => {
            cache.retire(Rc::new(discarded.leaf));
            match discarded.reason {
                super::bg::Discard::Rejected => {
                    forget_inline_deps(id);
                    add_osr_inline_deps(id, None);
                    if let Some(rt) = rt {
                        rt.mark_native_rejected(rejection_epoch());
                    }
                    cache.insert(id, CacheEntry::NotCompilable);
                    None
                }
                super::bg::Discard::Stale(_) => {
                    forget_inline_deps(id);
                    add_osr_inline_deps(id, None);
                    None
                }
            }
        }
    }
}

/// Install every ready pending job of `cache` (see [`drain_ready_pending`]).
#[cold]
#[inline(never)]
fn drain_ready_in(cache: &mut DenseCache, ctx: Option<&Context>) {
    super::bg::drain_pending_ids(|id| match cache.get(id) {
        Some(CacheEntry::Pending(job)) if job.is_ready() => {
            install_pending(cache, id, None, ctx);
            false
        }
        Some(CacheEntry::Pending(_)) => true,
        Some(CacheEntry::CompiledUpgrading(upgrade)) if upgrade.job.is_ready() => {
            probe_upgrade(cache, id, ctx);
            false
        }
        Some(CacheEntry::CompiledUpgrading(_)) => true,
        _ => false,
    });
}

/// Install every pending compile of this thread whose backend finished, so
/// the leaf of a function that is not called again is not left pending
/// (and its job's result is not held forever). Runs at command-loop idle
/// and before each cache-miss compile; a no-op with nothing pending, and
/// when the cache is borrowed. `ctx`: the running Context, if any (see
/// `bg::install`).
pub(crate) fn drain_ready_pending(ctx: Option<&Context>) {
    if super::bg::pending_count() == 0 {
        return;
    }
    COMPILED.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            drain_ready_in(&mut cache, ctx);
        }
    });
    let ready: Vec<(u64, usize)> = OSR_PENDING.with(|p| {
        p.try_borrow()
            .map(|p| {
                p.iter()
                    .filter(|(_, osr)| osr.job.is_ready())
                    .map(|(key, _)| *key)
                    .collect()
            })
            .unwrap_or_default()
    });
    for key in ready {
        probe_osr_pending(key, ctx);
    }
}

/// Tier-up entry point: run `func`'s body as native code if possible.
///
/// - `Ok(Some(bits))` — native code produced the result (raw tagged bits).
/// - `Ok(None)` — fall back to the Tier-0 interpreter: the body is not
///   compilable by this tier, the arity didn't match (the interpreter must
///   signal wrong-number-of-arguments), or compiled code **deoptimized**. A
///   deopt can only happen before any side effect (the guard-after-call
///   poisoning analysis rejects everything else), so rerunning is sound.
/// - `Err(flow)` — a runtime call inside native code raised a non-local exit;
///   propagate it.
///
/// `ctx` is the `Context` the dispatch seam is executing in; runtime-call shims
/// re-enter elisp through it. Compiles on first use (per thread) and caches the
/// outcome, so a non-compilable body is only attempted once.
/// Debug aid: when `NEOVM_JIT_MAX_ID` is set, only functions whose
/// `compiled_id` is <= it run natively — bisecting a misbehaving compiled
/// function out of a workload (ids are assigned in first-hot order, so this is
/// a clean prefix bisection).
fn max_compiled_id() -> u64 {
    use std::sync::OnceLock;
    static MAX: OnceLock<u64> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("NEOVM_JIT_MAX_ID")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(u64::MAX)
    })
}

// Dispatch seam: `ctx` is a raw `*mut Context` from the native-call shim
// path; the documented dormant-Context contract (see the `unsafe` deref
// inside) makes the read sound.
//
/// # Safety
/// `ctx` is the live owner `Context` the dispatch seam is executing in and
/// stays valid for the whole call; the caller holds the dormant-Context
/// contract described above.
#[inline(never)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) unsafe fn try_run_compiled(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    args: &[Value],
) -> Result<Option<usize>, Flow> {
    // SAFETY: `ctx` is null or points to the live dormant owner `Context`.
    assert!(
        ctx.is_null() || !unsafe { (*ctx).legacy_jit_withdrawn() },
        "contract breach: try_run_compiled called after legacy serial JIT withdrawal"
    );
    ensure_bytecode_constants_mutation_hook_registered();
    sync_constants_mutation_epoch();
    if func_value.bytecode_constants_mutated() {
        return Ok(None);
    }
    let id = func.jit_runtime().compiled_id_or_assign();
    if id > max_compiled_id() {
        return Ok(None);
    }
    // Debug aid: dump the body of one compiled function by id.
    {
        use std::sync::OnceLock;
        static DEBUG_ID: OnceLock<Option<u64>> = OnceLock::new();
        let dbg = *DEBUG_ID.get_or_init(|| {
            std::env::var("NEOVM_JIT_DEBUG_ID")
                .ok()
                .and_then(|s| s.parse().ok())
        });
        if dbg == Some(id) {
            let consts: Vec<String> = func
                .constants()
                .iter()
                .map(crate::emacs_core::print::format_value_for_diagnostic)
                .collect();
            eprintln!(
                "[jit-debug] id={id} args={} ops={:?} constants={consts:?}",
                args.len(),
                func.executable_ops(),
            );
        }
    }
    // The fast-allocator leaf a re-tier retires, to unlink from its callers
    // once the cache borrow ends.
    let mut retiered: Option<Rc<CompiledLeaf>> = None;
    let leaf: Option<Rc<CompiledLeaf>> = COMPILED.with(|cache| {
        let mut cache = cache.borrow_mut();
        // SAFETY: the seam-provided Context is dormant for the whole native
        // dispatch (see neovm_jit_call's contract); a shared read of its obarray
        // for compile-time speculation. A null ctx (shim-free test bodies) just
        // disables speculation.
        // SAFETY (owner chain): (b) fails during this owner lifetime: upgrade/probe/naming/environment
        // operations only read Context metadata; AOT/JIT compilation takes typed obarray. The COMPILED
        // closure and this borrow end before run_resolved_leaf executes native code.
        let obarray = (!ctx.is_null()).then(|| unsafe { &*(*ctx).obarray });
        // A countdown upgrade keeps its T1 live until the replacement
        // really installs. The legacy heat-driven re-tier below is unchanged.
        if super::compile::jit_tier_upgrade_enabled()
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            && let Some(leaf) = unsafe { probe_tier2_upgrade(&mut cache, id, func, ctx) }
        {
            return Some(leaf).filter(|leaf| leaf.accepts(args.len()));
        }
        // A leaf that inlined a callee needs no epoch check here: every write
        // of a function cell (`note_function_redefined`: fset, defalias,
        // fmakunbound, the silent clear) evicts exactly the leaves that
        // inlined that symbol (`evict_inline_dependents`), and only
        // `compile_cache_entry` makes inlining leaves, registering their
        // deps. The old coarse check -- recompile whenever ANY function was
        // redefined -- made each unrelated `fset' (a `cl-letf' of
        // `message', an `advice-add', a `defalias' while a package loads)
        // re-JIT every hot inlining leaf, ~250K instructions apiece.
        //
        // Re-tier: a leaf built with the fast register allocator that the
        // interpreter keeps entering has proven hot — rebuild it with the
        // full allocator (`retier_heat`). A leaf that already earned `Full`
        // keeps it when an evicted inline makes it recompile: the tier is
        // earned, not re-decided. Never under a forced allocator, which
        // would rebuild `Fast` forever.
        // Under `NEOVM_JIT_TIER2` the re-tier is the upgrade a leaf's
        // countdown asked for (`tier2`); the heat crossing below is off.
        let (prev_regalloc, prev_bypassed, prev_call_heavy) = match cache.get(id) {
            Some(CacheEntry::Compiled(l)) => {
                (Some(l.regalloc), l.profit_gate_bypassed, l.call_heavy)
            }
            Some(CacheEntry::CompiledUpgrading(_)) => unreachable!("handled above"),
            Some(CacheEntry::Pending(_)) => {
                // SAFETY: the dormant seam-provided Context (shared reads).
                // SAFETY (owner chain): (b) fails: the pending arm passes only live into
                // probe_pending/install. It returns that result immediately, so (c) also fails; no
                // owner from this arm survives to raw native dispatch.
                let live = (!ctx.is_null()).then(|| unsafe { &*ctx });
                return probe_pending(&mut cache, id, func, live)
                    .filter(|leaf| leaf.accepts(args.len()));
            }
            Some(CacheEntry::NotCompilable | CacheEntry::Deferred(_)) => (None, false, false),
            None => {
                // A miss compiles below: install what finished meanwhile.
                if super::bg::pending_count() != 0 {
                    // SAFETY: as above.
                    // SAFETY (owner chain): (c) fails: the shared Context temporary is consumed by
                    // drain_ready_in and is not returned or used afterward. Its install/probe
                    // callbacks carry typed shared metadata; no older ctx writer runs inside this
                    // temporary extent.
                    drain_ready_in(&mut cache, (!ctx.is_null()).then(|| unsafe { &*ctx }));
                }
                (None, false, false)
            }
        };
        // A call-heavy body stays on the fast allocator however hot it gets:
        // its time is in its shim calls, not in the code around them.
        let retier = prev_regalloc == Some(RegallocChoice::Fast)
            && !prev_call_heavy
            && forced_regalloc().is_none()
            && super::retier_heat().is_some_and(|at| func.jit_runtime().heat() >= at);
        if retier {
            if let Some(CacheEntry::Compiled(old)) = cache.get(id) {
                retiered = Some(Rc::clone(old));
            }
            cache.remove(id);
        }
        if retier {
            stats::record_retier();
        }
        let policy = if retier || prev_regalloc == Some(RegallocChoice::Full) {
            RegallocPolicy::Full
        } else {
            RegallocPolicy::Auto
        };
        // A deferred body whose deferral ran out compiles now; one whose
        // deferral still holds stays interpreted (the dispatcher does not
        // probe for it, but the funcall seam and tests may).
        let deferred = match cache.get(id) {
            Some(CacheEntry::Deferred(reason)) => Some(*reason),
            _ => None,
        };
        if deferred.is_some() && !func.jit_runtime().profit_deferral_expired() {
            return None;
        }
        if deferred.is_some() {
            cache.remove(id);
        }
        let (policy, bypass_profit_gate) = match deferred {
            // A refused body that proved hot: compile it, gate bypassed.
            Some(DeferReason::NotProfitable) => (policy, true),
            // A deopt-invalidated body re-profiled: recompile with the tier
            // the old leaf had earned. The allocator is not re-decided, and
            // a leaf already past its re-tier heat gets the full allocator
            // now rather than a second compile on the next call.
            Some(DeferReason::Reoptimize {
                regalloc,
                profit_gate_bypassed,
                call_heavy,
            }) => {
                let retier_due = !call_heavy
                    && forced_regalloc().is_none()
                    && super::retier_heat().is_some_and(|at| func.jit_runtime().heat() >= at);
                let policy = if regalloc == RegallocChoice::Full || retier_due {
                    RegallocPolicy::Full
                } else {
                    policy
                };
                (policy, profit_gate_bypassed || prev_bypassed)
            }
            // A refused or waiting background compile, asked again as it was.
            Some(DeferReason::Backlog | DeferReason::AwaitingOsr) | None => (policy, prev_bypassed),
        };
        let request = CompileRequest {
            regalloc: policy,
            bypass_profit_gate,
            origin: stats::CompileOrigin::Dispatch,
            tier: if retier {
                super::tier2::CompileTier::Upgrade(super::tier2::T2Upgrade::Retier)
            } else {
                super::tier2::CompileTier::T1
            },
        };
        match cache.get_or_insert_with(id, |cache| {
            // R1c-6: consult AOT FIRST (additive — a miss/error falls through to
            // the JIT below, leaving JIT behavior unchanged). An AOT hit is a
            // PRE-WARMED leaf: native code already on disk, no JIT compile. Only
            // the required-only subset the AOT emitter supports is eligible
            // (no &optional/&rest — matches the MIR pure path's arity seeding).
            // AOT bodies bake every constant; a source with a make-closure
            // patched prefix needs the JIT's dynamic-prefix lowering.
            // A source a deopt invalidated never reloads its AOT leaf: that
            // leaf speculates exactly as the one that deopted.
            if super::aot::aot_enabled()
                && super::aot::retier::may_load(func.jit_runtime())
                && JitParamShape::try_from(func).is_ok_and(|params| params.fixed_arity().is_some())
                && func.jit_runtime().patched_prefix() == 0
                && func.jit_runtime().reopt_count() == 0
            {
                if let Some(mut leaf) =
                    super::aot::try_load_leaf_for(func, bypass_profit_gate, obarray)
                {
                    // AOT leaves never inline → no inline deps to register. Their
                    // reloc consts are rooted via the COMPILED walk (R1c-8).
                    leaf.frame_bytes = crate::emacs_core::bytecode::vm::bytecode_frame_bytes(
                        func.max_stack().get(),
                    );
                    leaf.obs.id = id;
                    super::aot::retier::prepare(&mut leaf, func.jit_runtime());
                    stats::record_aot_load(func.executable_ops().len());
                    return CacheEntry::Compiled(Rc::new(leaf));
                }
            }
            let name_hint = stats::naming_enabled()
                // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
                .then(|| unsafe { callee_name_hint(ctx, id) })
                .flatten();
            // The origin is only read on this cold miss path.
            let origin = if retier {
                stats::CompileOrigin::Retier
            } else if deferred.is_some() {
                stats::CompileOrigin::DeferralExpired
            } else {
                stats::CompileOrigin::Dispatch
            };
            // Inline variable ops classify against this context (P1.4 B).
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            let _vars = unsafe { super::compile::inline_vars::CompileEnvScope::enter(ctx) };
            compile_cache_entry(
                cache,
                id,
                func,
                obarray,
                CompileRequest { origin, ..request },
                name_hint,
            )
        }) {
            // Only run native for a valid call (lambda-list range); a mismatch
            // is a wrong-arg-count call the interpreter must signal.
            CacheEntry::Compiled(leaf) if leaf.accepts(args.len()) => Some(Rc::clone(leaf)),
            _ => None,
        }
    });
    // A re-tier retires the fast-allocator leaf without moving the function
    // epoch, so every caller's spec slot armed with it would keep calling
    // it -- valid code, but the full allocator's smaller frame and better
    // code never reached them. Point them back at the cache: their next
    // call resolves the full leaf.
    if let Some(old) = retiered {
        let unlinked = unlink_spec_slots(Rc::as_ptr(&old));
        tracing::debug!(target: "neovm_jit", id, unlinked, "re-tier unlinked the fast leaf");
    }
    // Execute OUTSIDE the cache borrow (see `CacheEntry::Compiled`).
    match leaf {
        None => Ok(None),
        Some(leaf) => {
            #[cfg(test)]
            super::test_support::note_native_dispatch();
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            unsafe { run_resolved_leaf(ctx, func, func_value, &leaf, args) }
        }
    }
}

/// A stable raw pointer to the compiled leaf for `func` (compiling it on first
/// use), or `None` if the body is `NotCompilable`. Used by the V3 speculated-call
/// fast path to cache a callee leaf handle in a spec slot, skipping the cache
/// hash lookup on subsequent calls.
///
/// POINTER VALIDITY (audit #1 — corrected): the pointer is sound NOT because the
/// cache "never evicts" (it CAN — `clear()` drops every leaf on a tagged-heap
/// identity change, reached from `sync_cache_to_current_heap` during GC root
/// collection). It is sound because the heap identity is STABLE during native
/// leaf execution: every `set_tagged_heap` caller is a top-level entry point
/// (Context build / eval entry / pdump load), never nested inside a running
/// native leaf, so `sync_cache_to_current_heap` never observes a change — hence
/// `clear()` never fires — while a spec-slot pointer is live on the native stack.
/// The spec slots are owned by the executing caller leaf, so a `clear()` would
/// drop the caller and its slots together; no stale slot can outlive it.
/// Slice C1 of the JIT call seam: the leaf the interpreter's `Bcall` arm may
/// enter DIRECTLY — no cache probe, no `LispArgVec` — with the premarshaled
/// shape the caller must supply: `(leaf, nonrest, has_rest)` = the first
/// `nonrest` slots are the args nil-padded for omitted `&optional`, plus one
/// consed `&rest` list when `has_rest` (what `call_consts` builds). `None` = take
/// `try_run_compiled`, which alone owns AOT loads, profit deferral, the
/// re-tier at `retier_heat()` (the slot steps aside on exactly that call so
/// the crossing is seen) and the `NEOVM_JIT_DEBUG_ID` trace. Only
/// inline-dep-free leaves are ever armed (`resolve_compiled_leaf_ptr`), so
/// the `inline_epoch` staleness backstop does not apply to them. Checked
/// BEFORE `dispatch_sized`: on a hit it advances the heat in its place.
#[inline]
pub(crate) fn armed_leaf_for_stack_call(
    func: &ByteCodeFunction,
    nargs: usize,
) -> Option<(*const CompiledLeaf, usize, bool)> {
    let rt = func.jit_runtime();
    // The lower layer hands back an opaque word; the arm contract makes it a
    // live `CompiledLeaf` address under this epoch (same mutator, P7.11).
    let leaf = rt.armed_leaf_word(leaf_slot_epoch())?.get() as *const CompiledLeaf;
    #[cfg(test)]
    if rt.force_interpret_for_test() {
        return None;
    }
    // SAFETY: armed from a live `COMPILED` entry under the current epoch;
    // every retire/clear bumps the epoch, and retired leaves stay allocated.
    let (has_rest, arity, accepts) =
        // SAFETY (owner chain): (b) fails: accepts only reads the leaf arity flags; the other tuple
        // members copy scalars. (c) also fails because its temporary receiver is gone before
        // RuntimeState heat updates or returning the raw identity.
        unsafe { ((*leaf).has_rest, (*leaf).arity, (*leaf).accepts(nargs)) };
    if !accepts {
        return None;
    }
    // This entry replaces `dispatch_sized` for an armed function (already
    // tiered up: its threshold/deferral/cap math is settled), so it advances
    // the heat itself and steps aside on the re-tier crossing.
    let now = rt.bump_heat();
    super::retier_heat().is_none_or(|at| now != at).then_some((
        leaf,
        arity - usize::from(has_rest),
        has_rest,
    ))
}

/// The armed leaf for a NATIVE-to-native call at `nargs`, or `None` to let the
/// generic seam handle this call.
///
/// Same probe as [`armed_leaf_for_stack_call`] — same epoch check, same arity
/// check, same heat bookkeeping in place of `dispatch_sized` — with one
/// difference that matters: it tests the re-tier crossing BEFORE advancing the
/// heat instead of after. A caller that declines here falls through to the
/// generic seam, which probes the same slot again; if this probe had already
/// bumped, the second bump would carry the heat PAST `retier_heat()` and the
/// re-tier would never fire for that function. Declining without a bump leaves
/// the crossing for the generic seam's own probe to see.
#[inline]
pub(crate) fn armed_leaf_for_native_call(
    func: &ByteCodeFunction,
    nargs: usize,
) -> Option<*const CompiledLeaf> {
    let rt = func.jit_runtime();
    // The lower layer hands back an opaque word; the arm contract makes it a
    // live `CompiledLeaf` address under this epoch (same mutator, P7.11).
    let leaf = rt.armed_leaf_word(leaf_slot_epoch())?.get() as *const CompiledLeaf;
    #[cfg(test)]
    if rt.force_interpret_for_test() {
        return None;
    }
    // SAFETY: armed from a live `COMPILED` entry under the current epoch — see
    // `armed_leaf_for_stack_call`.
    // SAFETY (owner chain): (b) fails: accepts only reads required/arity/rest flags and returns a
    // bool. Its temporary shared receiver ends with this test, so (c) fails before later heat
    // bookkeeping and raw identity return.
    if !unsafe { (*leaf).accepts(nargs) } {
        return None;
    }
    if super::retier_heat().is_some_and(|at| rt.peek_heat().saturating_add(1) == at) {
        return None;
    }
    rt.bump_heat();
    Some(leaf)
}

/// Run a leaf returned by `armed_leaf_for_stack_call` on `args_ptr`
/// (its premarshaled `Value` bits; exact-arity passthrough from `bc_buf` is
/// sound because the leaf prologue reads every argument word into its own
/// frame before any call or allocation can mutate `bc_buf`). Same result shape
/// as `try_run_compiled`: `Ok(None)` = interpret instead.
///
/// # Safety
/// `ctx` must point to the dormant owner-thread [`Context`], `leaf` must be a
/// live leaf pointer armed under the current `leaf_slot_epoch`, and `args_ptr`
/// must address `leaf.arity` readable tagged words through the leaf prologue.
#[inline(never)]
pub(crate) unsafe fn run_armed_leaf(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: *const CompiledLeaf,
    args_ptr: *const i64,
) -> Result<Option<usize>, Flow> {
    // SAFETY: `ctx` is null or points to the live dormant owner `Context`.
    assert!(
        ctx.is_null() || !unsafe { (*ctx).legacy_jit_withdrawn() },
        "contract breach: run_armed_leaf called after legacy serial JIT withdrawal"
    );
    ensure_bytecode_constants_mutation_hook_registered();
    sync_constants_mutation_epoch();
    if func_value.bytecode_constants_mutated() {
        return Ok(None);
    }
    // Outermost armed call: the raw entry publishes no bases. The live tag
    // says native code is on the stack. A nested armed call during a framed
    // tail must not hide that frame's pointer. No snapshot and no extra `Rc`:
    // the tag covers the raw callees this leaf reaches.
    let _armed = super::compile::enter_armed_live_extent();
    // SAFETY: see armed_leaf_for_stack_call.
    // SAFETY (owner chain): (b) fails for this owner: the incoming raw leaf is shadowed and only
    // &CompiledLeaf is forwarded. Native writes to Context target a different allocation; leaf
    // counters/spec cells use interior mutability, not an older mutable leaf pointer.
    let leaf = unsafe { &*leaf };
    super::stats::record_native_entry();
    match unsafe { run_resolved_leaf_native(ctx, func, func_value, leaf, args_ptr) } {
        NativeCallOutcome::Value(v) => Ok(Some(v.bits())),
        NativeCallOutcome::Fallback => Ok(None),
        NativeCallOutcome::FlowStashed => {
            Err(take_pending_flow()
                .expect("FlowStashed from a compiled leaf implies a stashed Flow"))
        }
    }
}

/// Arm `func`'s leaf slot after a tier-up entry ran its leaf, so the next
/// exact-arity call takes the direct entry. Reads the cache only (the entry
/// exists: the leaf just ran); Deferred/NotCompilable/inlining leaves leave
/// the slot empty.
///
/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
pub(crate) unsafe fn arm_leaf_slot(ctx: *mut Context, func: &ByteCodeFunction) {
    // SAFETY: `ctx` is null or points to the live dormant owner `Context`.
    assert!(
        ctx.is_null() || !unsafe { (*ctx).legacy_jit_withdrawn() },
        "contract breach: arm_leaf_slot called after legacy serial JIT withdrawal"
    );
    ensure_bytecode_constants_mutation_hook_registered();
    sync_constants_mutation_epoch();
    let rt = func.jit_runtime();
    let epoch = leaf_slot_epoch();
    if rt.armed_leaf_word(epoch).is_some() {
        return;
    }
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    if let Some(leaf) = unsafe { resolve_compiled_leaf_ptr(ctx, func) } {
        // SAFETY: `leaf` was resolved from this source's cache entry while the
        // entry is live and under `epoch`; the cache retires leaves without
        // freeing them, and the slot is armed and probed on this same mutator
        // (P7.11). The epoch is stored before the word, both Relaxed.
        unsafe {
            neovm_value::value::jit_runtime::set_leaf_slot_word(rt, leaf as u64, epoch);
        }
    }
}

/// A spec call can execute a retained T1 while its replacement is pending,
/// but must not arm that T1: the next call must still probe for installation.
pub(crate) enum SpecCallLeaf {
    Armable(*const CompiledLeaf),
    RetainedUpgrade(Rc<CompiledLeaf>),
}

/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
#[inline(never)]
pub(crate) unsafe fn resolve_compiled_leaf_ptr(
    ctx: *mut Context,
    func: &ByteCodeFunction,
) -> Option<*const CompiledLeaf> {
    // SAFETY: the existing raw resolver boundary requires a null or live,
    // dormant owner-thread Context throughout cache compilation/installation.
    match unsafe { resolve_spec_call_leaf(ctx, func) } {
        Some(SpecCallLeaf::Armable(ptr)) => Some(ptr),
        Some(SpecCallLeaf::RetainedUpgrade(_)) | None => None,
    }
}

/// Resolve a spec-call candidate without arming a retained pending upgrade.
///
/// # Safety
/// `ctx` must be null or point to a live owner-thread Context that remains
/// dormant for this call. Cache compilation and installation may inspect its
/// roots and compilation environment; no competing access may mutate them.
#[inline(never)]
pub(crate) unsafe fn resolve_spec_call_leaf(
    ctx: *mut Context,
    func: &ByteCodeFunction,
) -> Option<SpecCallLeaf> {
    // SAFETY: `ctx` is null or points to the live dormant owner `Context`.
    assert!(
        ctx.is_null() || !unsafe { (*ctx).legacy_jit_withdrawn() },
        "contract breach: resolve_spec_call_leaf called after legacy serial JIT withdrawal"
    );
    let id = func.jit_runtime().compiled_id_or_assign();
    if id > max_compiled_id() {
        return None;
    }
    COMPILED.with(|cache| {
        let mut cache = cache.borrow_mut();
        // SAFETY: same dormant-Context contract as try_run_compiled.
        // SAFETY (owner chain): (c) fails: live is last used by install_pending; the following raw
        // upgrade probe and insertion closure never use it again. The installation itself receives
        // only shared Context metadata, with no ancestor-pointer writer.
        let live = (!ctx.is_null()).then(|| unsafe { &*ctx });
        if matches!(cache.get(id), Some(CacheEntry::Pending(job)) if job.is_ready()) {
            install_pending(&mut cache, id, Some(func.jit_runtime()), live);
        }
        // An unfinished upgrade deliberately does not re-arm raw/spec
        // slots with old: those paths would stop probing forever. Spec
        // calls receive a retained handle instead, so a cold source need
        // not fall through the interpreter's initial heat threshold.
        if super::compile::jit_tier_upgrade_enabled() {
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            unsafe { probe_tier2_upgrade(&mut cache, id, func, ctx) };
        }
        // Do not eagerly FirstSight-compile large unheated callees on call #1
        // from a spec site (e.g. a 150-op rebalancing helper taking ~1 ms to
        // compile for ~1k calls). Already-compiled callees of any size are
        // still returned and armed immediately; large uncompiled callees wait
        // until they cross their own size-scaled heat threshold.
        const FIRST_SIGHT_MAX_OPS: usize = 96;
        let ops_len = func.executable_ops().len();
        if cache.get(id).is_none()
            && ops_len > FIRST_SIGHT_MAX_OPS
            && !func.jit_runtime().is_hot_for_ops(ops_len)
        {
            return None;
        }
        match cache.get_or_insert_with(id, |cache| {
            // SAFETY: same dormant-Context contract as try_run_compiled.
            // SAFETY (owner chain): (b) fails: the insertion closure passes raw ctx only to the shared
            // naming/environment readers, then passes typed obarray to compilation. It performs no
            // native execution or ancestor-pointer write to this borrowed allocation.
            let obarray = (!ctx.is_null()).then(|| unsafe { &*(*ctx).obarray });
            let name_hint = stats::naming_enabled()
                .then(|| unsafe { callee_name_hint(ctx, id) })
                .flatten();
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            let _vars = unsafe { super::compile::inline_vars::CompileEnvScope::enter(ctx) };
            compile_cache_entry(
                cache,
                id,
                func,
                obarray,
                CompileRequest {
                    regalloc: RegallocPolicy::Auto,
                    bypass_profit_gate: false,
                    origin: stats::CompileOrigin::FirstSight,
                    tier: super::tier2::CompileTier::T1,
                },
                name_hint,
            )
        }) {
            // MIR-INLINED leaves must NOT be fast-path-cached in a spec slot:
            // their validity depends on an inlined callee's epoch
            // (`inline_epoch`), which only try_run_compiled checks (it re-JITs
            // on a stale epoch). A baseline leaf that inlined a bit-op
            // (`inline_deps` with no epoch) is cached: redefining the bit-op
            // evicts it (`evict_inline_dependents`), which disarms every leaf
            // slot, and the same redefinition moves the function epoch, whose
            // re-arm drops a spec slot's cached leaf. Before, every call into
            // such a leaf — each bindat packer that masks with `logand` — took
            // the strict seam. A retired leaf stays allocated (`DenseCache::
            // remove`), so a pointer never dangles.
            CacheEntry::Compiled(leaf)
                if leaf.inline_deps().is_empty() || leaf.inline_epoch().is_none() =>
            {
                // A pending Fast result can arrive after its heat crossing.
                // Arming it now would bypass the strict re-tier branch forever:
                // armed handlers step aside only on the crossing itself. Refuse
                // this cold exposure and let the next actual strict call choose
                // Full through the existing replacement protocol. Keep the
                // same exemptions as that branch, including the T2 countdown.
                if leaf.regalloc == RegallocChoice::Fast
                    && !leaf.call_heavy
                    && forced_regalloc().is_none()
                    && super::retier_heat().is_some_and(|at| func.jit_runtime().heat() >= at)
                {
                    return None;
                }
                Some(SpecCallLeaf::Armable(Rc::as_ptr(leaf)))
            }
            CacheEntry::CompiledUpgrading(upgrade)
                if upgrade.old.inline_deps().is_empty() || upgrade.old.inline_epoch().is_none() =>
            {
                Some(SpecCallLeaf::RetainedUpgrade(Rc::clone(&upgrade.old)))
            }
            _ => None,
        }
    })
}

/// The cached leaf whose `LeafObs` is `obs`, while it is its source's
/// current entry leaf on this thread (`tier2`'s request asks). `None` for a
/// retired leaf, a leaf built outside the cache, or a cache borrowed by the
/// caller (the request then keeps the leaf).
pub(crate) fn current_leaf_of(obs: &super::compile::LeafObs) -> Option<Rc<CompiledLeaf>> {
    COMPILED.with(|c| {
        let c = c.try_borrow().ok()?;
        c.get(obs.id)
            .and_then(CacheEntry::live_leaf)
            .filter(|leaf| std::ptr::eq(&*leaf.obs, obs))
            .map(Rc::clone)
    })
}

/// The callee leaf's cached frame size when it was stamped from this
/// function, otherwise the live `max_stack`. A stamped size is what
/// [`bytecode_frame_bytes`] produced at compile; `0` is the unstamped
/// sentinel and must not charge an empty frame. Release hot paths of
/// cache-built leaves take the cached arm (one load, no max_stack walk).
#[inline(always)]
fn cached_frame_bytes(leaf: &CompiledLeaf, func: &ByteCodeFunction) -> usize {
    match leaf.frame_bytes {
        0 => crate::emacs_core::bytecode::vm::bytecode_frame_bytes(func.max_stack().get()),
        cached => {
            debug_assert_eq!(
                cached,
                crate::emacs_core::bytecode::vm::bytecode_frame_bytes(func.max_stack().get()),
                "cached frame_bytes diverged from the live function"
            );
            cached
        }
    }
}

/// Run an already-resolved `leaf` (the caller validated arity) with the full
/// `NativeRun` outcome handling — including precise-deopt resume via
/// `run_resumed_frame`. Shared by `try_run_compiled` and the V3 fast path so
/// both have byte-identical deopt/signal semantics. Same return shape as
/// `try_run_compiled`: `Ok(Some(bits))` success, `Ok(None)` fall-back, `Err`
/// on a non-local flow.
/// # Safety
/// `ctx` must be null (only for bodies needing no Context) or point to the
/// dormant owner-thread [`Context`] alive for the whole native run.
pub(crate) unsafe fn run_resolved_leaf(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    args: &[Value],
) -> Result<Option<usize>, Flow> {
    // The owned-args native entry charges and releases as
    // `run_resolved_leaf_native` does; an over-budget frame falls back to the
    // interpreter entry, which raises GNU's error.
    if ctx.is_null() {
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        return unsafe { run_resolved_leaf_inner(ctx, func, func_value, leaf, args) };
    }
    // SAFETY: the seam-provided Context is dormant for this native call.
    let charged = {
        // SAFETY (owner chain): (c) fails: this charge owner ends with the charged block. Raw native
        // dispatch begins afterward; the release reference below is newly formed after dispatch
        // returns, not a reuse of this earlier owner.
        let ctx_ref = unsafe { &mut *ctx };
        crate::emacs_core::bytecode::vm::charge_bytecode_frame_bytes(
            ctx_ref,
            cached_frame_bytes(leaf, func),
        )
    };
    let Some(saved_budget) = charged else {
        return Ok(None);
    };
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let outcome = unsafe {
        run_with_bytecode_stack_probe(ctx, |ctx| {
            run_resolved_leaf_inner(ctx, func, func_value, leaf, args)
        })
    };
    // SAFETY: as above; valid for this whole call.
    // SAFETY (owner chain): (b) fails: native dispatch has already returned, and
    // release_bytecode_frame writes through this current typed owner. No older ctx call follows; this
    // owner is not used after any such write, so (c) fails too.
    let ctx_ref = unsafe { &mut *ctx };
    crate::emacs_core::bytecode::vm::release_bytecode_frame(ctx_ref, saved_budget);
    outcome
}

/// # Safety
/// `ctx` must satisfy [`run_resolved_leaf`].
unsafe fn run_resolved_leaf_inner(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    args: &[Value],
) -> Result<Option<usize>, Flow> {
    super::stats::record_native_entry();
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    unsafe {
        finish_native_run(
            ctx,
            func,
            func_value,
            leaf,
            leaf.call_consts(ctx as *mut u8, func.jit_constant_base(), args),
        )
    }
}

/// Native-to-native variant of [`run_resolved_leaf`]: `args_ptr` addresses
/// exactly `leaf.arity` pre-marshaled argument words (the caller's native
/// call-args slot), and the leaf is a pure pass-through (no nil-pad / rest).
/// Skips the `LispArgVec` build and the `arg_bits` re-marshal entirely — the
/// per-call cost the call-heavy benchmark is dominated by.
///
/// # Safety
/// `ctx` must be null (only for bodies needing no Context) or point to the
/// dormant owner-thread [`Context`], and `args_ptr` must address `leaf.arity`
/// live tagged words with no GC safepoint before the native entry reads them.
#[inline(always)]
pub(crate) unsafe fn run_resolved_leaf_native(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    args_ptr: *const i64,
) -> NativeCallOutcome {
    // GNU's bytecode stack (`setup_frame`, src/bytecode.c:496-516): charge
    // the callee's DECLARED stack depth at every native entry, the same rule
    // `execute_from_stack_args` applies to the interpreter tier. The frame
    // is released once the native run -- including a precise-deopt resume,
    // which continues this same frame -- has finished; a fallback releases
    // before returning so the interpreter entry charges the frame once.
    if ctx.is_null() {
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        return unsafe { run_resolved_leaf_native_inner(ctx, func, func_value, leaf, args_ptr) };
    }
    // SAFETY: the seam-provided Context is dormant for this native call.
    let charged = {
        // SAFETY (owner chain): (c) fails: the charge reference ends in its own block before raw
        // stack-probed native dispatch. Release forms a fresh post-dispatch reference, so the charge
        // owner is never reused after native writes.
        let ctx_ref = unsafe { &mut *ctx };
        crate::emacs_core::bytecode::vm::charge_bytecode_frame_bytes(
            ctx_ref,
            cached_frame_bytes(leaf, func),
        )
    };
    let Some(saved_budget) = charged else {
        // Over budget: the interpreter fallback enters through
        // `execute_from_stack_args`, which raises GNU's error.
        return NativeCallOutcome::Fallback;
    };
    // The native run itself can recurse through this entry; grow the native
    // stack at the same sampled depths the interpreter entries use, so a
    // compiled leaf entered between samples never meets its own entry guard
    // before the bytecode budget is exhausted (the guard's threshold is
    // inside the probe reserve, see `maybe_grow_tracking_jit_limit`).
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let outcome = unsafe {
        run_with_bytecode_stack_probe(ctx, |ctx| {
            run_resolved_leaf_native_inner(ctx, func, func_value, leaf, args_ptr)
        })
    };
    // SAFETY: as above; valid for this whole call.
    // SAFETY (owner chain): (b) fails: dispatch has finished and release writes through this new typed
    // owner, not the older pointer. The function returns immediately afterward, leaving no later owner
    // use across an ancestor write.
    let ctx_ref = unsafe { &mut *ctx };
    crate::emacs_core::bytecode::vm::release_bytecode_frame(ctx_ref, saved_budget);
    outcome
}

/// Run one native byte-compiled entry under the sampled native-stack probe:
/// every [`VM_STACK_GROWTH_PROBE_INTERVAL`] Lisp levels (from
/// [`VM_STACK_GROWTH_PROBE_START_DEPTH`]), grow a stacker segment when the
/// remaining stack is inside the reserve, as `execute_from_stack_args` and
/// the other interpreter sites do. Below the sampling depth the entry runs
/// straight through: the shallow recursion is bounded by `max-lisp-eval-depth`
/// long before the stack matters.
///
/// The sampled branch is OUT OF LINE. Keeping it inline put the stacker
/// query, its thread-local lazy-init slow path and the adaptive reserve /
/// segment arithmetic into the leaf runner's body (and forced a frame on
/// every native entry), which the protected-codegen census counted as
/// run_armed_leaf +119 instructions. The hot path keeps only the depth test;
/// the probe runs once per sampled interval, on the segment it grows.
/// # Safety
/// `ctx` must point to the live, dormant owner-thread [`Context`].
#[inline(always)]
pub(crate) unsafe fn run_with_bytecode_stack_probe<R>(
    ctx: *mut Context,
    run: impl FnOnce(*mut Context) -> R,
) -> R {
    // SAFETY: the seam-provided Context is dormant for the whole entry.
    let depth = unsafe { (*ctx).depth };
    if depth < crate::emacs_core::bytecode::vm::VM_STACK_GROWTH_PROBE_START_DEPTH
        || !depth.is_multiple_of(crate::emacs_core::bytecode::vm::VM_STACK_GROWTH_PROBE_INTERVAL)
    {
        return run(ctx);
    }
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    unsafe { run_with_bytecode_stack_probe_sampled(ctx, run) }
}

/// The sampled half of [`run_with_bytecode_stack_probe`], deliberately out of
/// line: stacker's remaining-stack query and the adaptive reserve arithmetic
/// stay off the leaf entry path.
///
/// # Safety
/// `ctx` must point to the live, dormant owner-thread [`Context`].
#[inline(never)]
unsafe fn run_with_bytecode_stack_probe_sampled<R>(
    ctx: *mut Context,
    run: impl FnOnce(*mut Context) -> R,
) -> R {
    // SAFETY: as above; `maybe_grow_tracking_jit_limit` keeps the Context's
    // guard limit on the segment the callback runs on.
    // SAFETY (owner chain): (b) fails: maybe_grow_tracking_jit_limit supplies the callback a current
    // &mut Context; the callback casts that parameter, not a captured outer ctx pointer. Its native
    // writes are through a descendant of the active owner, including the helper post-callback limit
    // restoration.
    let ctx_ref = unsafe { &mut *ctx };
    crate::emacs_core::eval::native_stack::maybe_grow_tracking_jit_limit(
        ctx_ref,
        |ctx| ctx.jit_stack_limit_mut(),
        |ctx| ctx.native_stack_probe_mut(),
        crate::emacs_core::bytecode::vm::VM_STACK_RED_ZONE,
        crate::emacs_core::bytecode::vm::VM_STACK_SEGMENT,
        |ctx| run(ctx as *mut Context),
    )
}

/// # Safety
/// `ctx` and `args_ptr` must satisfy [`run_resolved_leaf_native`].
unsafe fn run_resolved_leaf_native_inner(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    args_ptr: *const i64,
) -> NativeCallOutcome {
    // Direct handler-free path: a body with no binds, no handler frames and
    // no sidecar runs WITHOUT its own invoke_native frame — no bases
    // snapshot and no CURRENT_LEAF_BASES publish of its own, no NativeRun
    // materialization. It executes inside the CALLER leaf's extent exactly
    // like any runtime shim the caller invokes (see
    // CompiledLeaf::direct_call_eligible for the containment/soundness
    // argument). The outermost publication is `run_armed_leaf`'s live tag,
    // and only when the cell is outside. Non-OK statuses are routed through
    // the same machinery invoke_native would use, out of line.
    //
    // `#[inline(always)]`: this is the shape test, the raw entry call and a
    // status compare; as a separate function it cost the call shims a frame
    // of its own (prologue, epilogue and the call) on every native call. The
    // shape was decided when the leaf was built (`EntryShape`), one compare
    // for the frameless memory-ABI body; the register-ABI raw entry, the
    // framed half and every cold exit stay out of line. The memory test
    // must stay the only shape test here: a second inline test (register
    // vs framed) compiles to a three-way switch that costs every memory-ABI
    // call four instructions (map-closure +1.1%); the register entry inlined
    // here also cost the memory path's callers five instructions a call in
    // register moves.
    if leaf.entry_shape == super::compile::EntryShape::RawMemory {
        let mut out: i64 = 0;
        // SAFETY: args_ptr addresses leaf.arity live words (the caller's
        // call-args slot, pure passthrough — checked by our caller); ctx is
        // the dormant seam Context.
        let status = unsafe {
            leaf.entry_call_raw_memory(ctx as *mut u8, func.jit_constant_base(), args_ptr, &mut out)
        };
        if status == super::compile::STATUS_OK {
            #[cfg(any(test, debug_assertions, feature = "test-support"))]
            NATIVE_OK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return NativeCallOutcome::Value(unsafe {
                /* SAFETY: JIT constant-pool word */
                Value::from_bits(out as usize)
            });
        }
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        count_native_status(status);
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        return unsafe { direct_call_cold(ctx, func, func_value, leaf, status) };
    }
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    unsafe { run_resolved_leaf_native_outlined(ctx, func, func_value, leaf, args_ptr) }
}

/// The out-of-line shapes of [`run_resolved_leaf_native`]: a frameless
/// register-ABI body's raw entry, and the framed half, where a body with
/// bindings, handler frames or a sidecar runs under its own `invoke_native`
/// frame. Out of line so the memory-ABI raw path above, inlined into the
/// call shims, stays a raw entry call and a status compare.
///
/// # Safety
/// `ctx` and `args_ptr` must satisfy [`run_resolved_leaf_native`].
#[inline(never)]
unsafe fn run_resolved_leaf_native_outlined(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    args_ptr: *const i64,
) -> NativeCallOutcome {
    if leaf.entry_shape == super::compile::EntryShape::RawRegister {
        // SAFETY: as the memory-ABI raw path's.
        let ret = unsafe {
            leaf.entry_call_raw_register(ctx as *mut u8, func.jit_constant_base(), args_ptr)
        };
        if ret.status == super::compile::STATUS_OK {
            #[cfg(any(test, debug_assertions, feature = "test-support"))]
            NATIVE_OK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return NativeCallOutcome::Value(unsafe {
                /* SAFETY: JIT constant-pool word */
                Value::from_bits(ret.value as usize)
            });
        }
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        count_native_status(ret.status);
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        return unsafe { direct_call_cold(ctx, func, func_value, leaf, ret.status) };
    }
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    let outcome = unsafe {
        leaf.call_premarshaled_consts(ctx as *mut u8, func.jit_constant_base(), args_ptr)
    };
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    unsafe { finish_framed_run(ctx, func, func_value, leaf, outcome) }
}

/// Map a framed native run's outcome to the shim's compact outcome: the
/// signal fold and the precise-deopt resume. Shared with the spec shim's
/// fast path, which makes the framed call itself and hands a non-OK
/// outcome here. `leaf` is the leaf that ran (the deopt hook's subject).
///
/// # Safety
/// `ctx` must be null or point to the dormant owner-thread [`Context`].
#[inline(never)]
pub(crate) unsafe fn finish_framed_run(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    outcome: NativeRun,
) -> NativeCallOutcome {
    #[cfg(any(test, debug_assertions, feature = "test-support"))]
    count_native_outcome(&outcome);
    match outcome {
        NativeRun::Ok(bits) => NativeCallOutcome::Value(unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits(bits)
        }),
        // call_premarshaled maps null-vmctx deopts to Deopt; defensive only —
        // the caller re-runs the callee on the interpreter.
        NativeRun::Deopt => {
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            unsafe {
                super::reopt::note_deopt(ctx, func, leaf, LeafOrigin::Entry, DeoptEvent::Rerun)
            };
            NativeCallOutcome::Fallback
        }
        // Fold a contained shim panic into its signal flow at exactly the
        // boundary the old Result-shaped path did (take_pending_flow owns the
        // panic-wins conversion), then put the flow straight back — the shim
        // reads STATUS from the compact outcome without re-materializing the
        // Flow. Cold path: signals only.
        NativeRun::Signal => {
            let flow = take_pending_flow()
                .expect("STATUS_SIGNAL from compiled code implies a stashed Flow");
            stash_pending_flow(flow);
            NativeCallOutcome::FlowStashed
        }
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        NativeRun::DeoptAt(resume) => unsafe {
            deopt_resume_outcome(ctx, func, func_value, leaf, *resume)
        },
    }
}

/// Precise-deopt resume shared by the wrapped and direct native paths: run
/// the Tier-0 interpreter mid-function off the [`DeoptResume`] payload.
/// `leaf` is the entry leaf that deopted (the deopt hook's subject).
/// # Safety
/// `ctx` must be null or point to the dormant owner-thread [`Context`].
unsafe fn deopt_resume_outcome(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    resume: crate::emacs_core::jit::compile::DeoptResume,
) -> NativeCallOutcome {
    if ctx.is_null() {
        return NativeCallOutcome::Fallback;
    }
    // SAFETY: the seam-provided &mut Context is dormant during the
    // native call — the same contract every runtime shim uses.
    // SAFETY (owner chain): (b) fails: the raw ctx binding is shadowed by this mutable owner and
    // resume_deopt receives the typed owner. Cache retains no older pointer for a callback; subsequent
    // match arms use only the returned value/flow.
    let ctx = unsafe { &mut *ctx };
    match super::compile::resumed_chain::resume_deopt(ctx, func, func_value, leaf, resume) {
        Ok(v) => NativeCallOutcome::Value(v),
        Err(flow) => {
            stash_pending_flow(flow);
            NativeCallOutcome::FlowStashed
        }
    }
}

/// Non-OK statuses of a direct handler-free native call, routed through the
/// same machinery `invoke_native` would apply — out of the hot path.
///
/// # Safety
/// `ctx` must point to the dormant owner-thread [`Context`].
#[cold]
#[inline(never)]
pub(crate) unsafe fn direct_call_cold(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    status: i64,
) -> NativeCallOutcome {
    use super::compile::{
        STATUS_DEOPT_AT, STATUS_SIGNAL, STATUS_STACK_FALLBACK, shim_panic_pending,
    };
    // The leaf's entry stack guard fired before the body ran: the callee did
    // nothing, so re-running the call on the interpreter is a fresh entry,
    // not a rerun of side effects. The caller's Fallback arm runs
    // `interp_fallback_native` on a stack whose probes grow segments; the
    // bytecode-stack accounting then raises GNU's error at GNU's depth.
    if status == STATUS_STACK_FALLBACK {
        leaf.obs.note_deopt_rerun();
        return NativeCallOutcome::Fallback;
    }
    if status == STATUS_SIGNAL {
        leaf.obs.note_signal();
        // A panic one of the callee's shims contained: leave its marker for
        // the caller leaf's healing exit (`cold_frame_exit` / the match
        // shim restore the boundary only while it is set); folding it here
        // would consume the marker with the panicked extent's residue --
        // depth, bytecode and condition frames -- still in place. The
        // direct callee runs in the caller's extent, so the caller is the
        // healing owner.
        if shim_panic_pending() {
            return NativeCallOutcome::FlowStashed;
        }
        let flow =
            take_pending_flow().expect("STATUS_SIGNAL from compiled code implies a stashed Flow");
        // Cleanup can replace the flow, so inspect the actual incoming carrier
        // at each boundary. A completed search needs only the same take/stash
        // pair as an ordinary native signal return; first dispatch still runs
        // with this activation's roots and arguments live.
        if let Some(sig) = flow.as_signal()
            && sig.search_complete()
        {
            stash_pending_flow(flow);
            return NativeCallOutcome::FlowStashed;
        }
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        return unsafe { dispatch_raw_signal(ctx, flow) };
    }
    if status == STATUS_DEOPT_AT {
        // Precise deopt: no bind/cond frames exist on the direct path (the
        // eligibility gate excludes them).
        // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
        return match unsafe { leaf.deopt_at_outcome(ctx as *mut u8, None, None) } {
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            NativeRun::DeoptAt(resume) => unsafe {
                deopt_resume_outcome(ctx, func, func_value, leaf, *resume)
            },
            // deopt_at_outcome only degrades to plain Deopt with a null vmctx.
            NativeRun::Signal => {
                let flow = take_pending_flow()
                    .expect("STATUS_SIGNAL from compiled code implies a stashed Flow");
                // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
                unsafe { dispatch_raw_signal(ctx, flow) }
            }
            _ => NativeCallOutcome::Fallback,
        };
    }
    // STATUS_DEOPT: rerun-from-start — sound only for side-effect-free bodies
    // (the same defensive rule invoke_native applies).
    leaf.obs.note_deopt_rerun();
    leaf.assert_rerunnable();
    // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
    unsafe { super::reopt::note_deopt(ctx, func, leaf, LeafOrigin::Entry, DeoptEvent::Rerun) };
    NativeCallOutcome::Fallback
}

/// GNU signal_or_quit runs the hook, handlers and debugger before unwinding
/// the signalling activation (eval.c:1974-2066). A raw leaf bypasses
/// invoke_native's frame exit, so dispatch while its callee frame and the
/// caller's argument slot are live. Taking the flow first frees the pending
/// slot for nested Lisp. The native runner supplies its mutator's Context;
/// no Lisp state is shared or cached here.
///
/// # Safety
/// `ctx` must point to the dormant owner-thread [`Context`].
#[cold]
#[inline(never)]
unsafe fn dispatch_raw_signal(ctx: *mut Context, flow: Flow) -> NativeCallOutcome {
    // SAFETY: the native call's dormant seam Context, as in the runner.
    // SAFETY (owner chain): (b) fails: the incoming raw ctx is shadowed; dispatch_signal_flow_cold
    // borrows this current owner. No cache closure or later call carries an older ctx pointer, and
    // only the returned outcome is converted.
    let ctx = unsafe { &mut *ctx };
    NativeCallOutcome::from_result(ctx.dispatch_signal_flow_cold(flow))
}

/// Register-sized outcome of a native-to-native call: the hot chain never
/// moves a fat `Result<_, Flow>` through sret. A signalling Flow stays in the
/// pending-flow slot ([`NativeCallOutcome::FlowStashed`]); the shim reports
/// STATUS_SIGNAL and the generated code's signal path consumes it as usual.
pub(crate) enum NativeCallOutcome {
    /// The callee returned this value.
    Value(Value),
    /// Could not run natively — the caller takes its strict/interpreter path.
    Fallback,
    /// A Flow is stashed in the pending slot (signal, or a deopt-resume error).
    FlowStashed,
}

impl NativeCallOutcome {
    /// Compact an `EvalResult`: the error flow goes into the pending slot.
    #[inline]
    #[doc(hidden)]
    pub fn from_result(res: Result<Value, Flow>) -> Self {
        match res {
            Ok(v) => NativeCallOutcome::Value(v),
            Err(flow) => {
                stash_pending_flow(flow);
                NativeCallOutcome::FlowStashed
            }
        }
    }
}

/// Map a [`NativeRun`] outcome to the `try_run_compiled` return shape, resuming
/// the interpreter mid-frame on a precise deopt. Shared by both resolved-leaf
/// runners so marshaled and native-to-native calls have identical semantics.
/// Phase-0 native-run outcome counters (mid-end campaign observability):
/// process-wide relaxed totals of how every native execution ended. Before
/// these, deopt rates were unmeasurable — a mid-end slice that changes guard
/// placement could not prove its effect. Read via
/// [`native_run_counters`]; the pattern follows `compile::SPEC_CALL_COUNT`.

pub(crate) static NATIVE_OK_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(crate) static NATIVE_DEOPT_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(crate) static NATIVE_DEOPT_AT_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(crate) static NATIVE_SIGNAL_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Phase-0: dispatch-seam fallbacks — `Plan::Compiled` was chosen but the
/// call still ran on the interpreter (`try_run_compiled` returned
/// `Ok(None)`: not compilable, stale epoch, or a rerun-from-start deopt).
/// Together with [`NATIVE_OK_COUNT`] this makes tier RESIDENCY measurable:
/// ok / (ok + fallback) is the native-execution rate of hot calls.
pub(crate) static SEAM_INTERP_FALLBACK_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Called by the eval dispatch seam on an `Ok(None)` native attempt.
#[inline]
pub(crate) fn note_seam_interp_fallback() {
    SEAM_INTERP_FALLBACK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Direct-path variant of [`count_native_outcome`]: the handler-free fast
/// path never materializes a `NativeRun`, only a raw status word.
///
/// Test/debug builds only, like the spec-site counters: a relaxed
/// `fetch_add` is still a locked read-modify-write on x86, ~20 cycles on
/// every native call in a release build that reads the total nowhere, so
/// production (no `test-support`) carries none.
///
/// CFG CONTRACT (RELEASE-TEST-SUPPORT-CFG): [`native_run_counters`] is
/// exposed to core's release test build under `test-support` and is read by
/// e.g. `green_release_class_b_test`; this gate must stay a superset of that
/// reader's (include `feature = "test-support"`), or the release test reads a
/// counter that can never move.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) fn count_native_status(status: i64) {
    use super::compile::{STATUS_DEOPT_AT, STATUS_SIGNAL};
    let counter = if status == STATUS_SIGNAL {
        &NATIVE_SIGNAL_COUNT
    } else if status == STATUS_DEOPT_AT {
        &NATIVE_DEOPT_AT_COUNT
    } else {
        &NATIVE_DEOPT_COUNT
    };
    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(any(test, debug_assertions, feature = "test-support"))]
fn count_native_outcome(outcome: &NativeRun) {
    let counter = match outcome {
        NativeRun::Ok(_) => &NATIVE_OK_COUNT,
        NativeRun::Deopt => &NATIVE_DEOPT_COUNT,
        NativeRun::DeoptAt(_) => &NATIVE_DEOPT_AT_COUNT,
        NativeRun::Signal => &NATIVE_SIGNAL_COUNT,
    };
    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// `(ok, deopt_rerun, deopt_at, signal)` totals across all native runs.
#[allow(dead_code)] // read by tests + measurement sessions
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn native_run_counters() -> (u64, u64, u64, u64) {
    use std::sync::atomic::Ordering;
    (
        NATIVE_OK_COUNT.load(Ordering::Relaxed),
        NATIVE_DEOPT_COUNT.load(Ordering::Relaxed),
        NATIVE_DEOPT_AT_COUNT.load(Ordering::Relaxed),
        NATIVE_SIGNAL_COUNT.load(Ordering::Relaxed),
    )
}

/// # Safety
/// `ctx` must be null or point to the dormant owner-thread [`Context`].
unsafe fn finish_native_run(
    ctx: *mut Context,
    func: &ByteCodeFunction,
    func_value: Value,
    leaf: &CompiledLeaf,
    outcome: NativeRun,
) -> Result<Option<usize>, Flow> {
    #[cfg(any(test, debug_assertions, feature = "test-support"))]
    count_native_outcome(&outcome);
    match outcome {
        NativeRun::Ok(bits) => Ok(Some(bits)),
        NativeRun::Deopt => {
            // SAFETY: `ctx` is the live owner `Context` guaranteed by this function's contract and any `args_ptr`/`leaf` arguments remain valid for the call.
            unsafe {
                super::reopt::note_deopt(ctx, func, leaf, LeafOrigin::Entry, DeoptEvent::Rerun)
            };
            Ok(None)
        }
        NativeRun::DeoptAt(resume) => {
            if ctx.is_null() {
                // call() maps null-vmctx deopts to Deopt; defensive only.
                return Ok(None);
            }
            // Precise deopt: resume the Tier-0 interpreter mid-function with
            // the live stack and the (still registered) frame state.
            // SAFETY: the seam-provided &mut Context is dormant during the
            // native call — the same contract every runtime shim uses.
            // SAFETY (owner chain): (b) fails: this DeoptAt arm shadows the raw ctx and forwards only
            // its typed owner to resume_deopt. The raw note_deopt call is in a different match arm and
            // cannot execute while this owner exists.
            let ctx = unsafe { &mut *ctx };
            super::compile::resumed_chain::resume_deopt(ctx, func, func_value, leaf, *resume)
                .map(|v| Some(v.bits()))
        }
        NativeRun::Signal => {
            Err(take_pending_flow()
                .expect("STATUS_SIGNAL from compiled code implies a stashed Flow"))
        }
    }
}

#[cfg(test)]
#[path = "cache/tests/cache_test.rs"]
mod tests;

#[cfg(test)]
#[path = "cache/tests/late_pending_retier_test.rs"]
mod late_pending_retier_tests;

#[cfg(test)]
#[path = "cache/tests/tier2_off_test.rs"]
mod tier2_off_test;

#[cfg(test)]
#[path = "cache/tests/gc_tls_ownership_test.rs"]
mod gc_tls_ownership_tests;

#[cfg(test)]
#[path = "cache/tests/osr_inline_test.rs"]
mod osr_inline_tests;

#[cfg(test)]
#[path = "cache/tests/hof_regalloc_test.rs"]
mod hof_regalloc_tests;

/// Install a directly compiled leaf for an exact-tier runtime observation.
/// Threading: the fixture owns this dormant Context and this mutator's cache;
/// the function cell roots the source, and the cache roots the leaf constants.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn install_leaf_for_test(
    ctx: &Context,
    func: &ByteCodeFunction,
    leaf: CompiledLeaf,
) -> Rc<CompiledLeaf> {
    sync_cache_to_current_heap().expect("serial jit grace");
    sync_cache_to_obarray(ctx.obarray.generation()).expect("serial jit grace");
    let id = func.jit_runtime().compiled_id_or_assign();
    let leaf = Rc::new(leaf);
    func.jit_runtime().disarm_leaf_slot();
    // Direct fixtures may still be cold. The insertion path grows their
    // cache storage and retires any leaf already installed for this ID.
    COMPILED.with(|cache| {
        cache
            .borrow_mut()
            .insert(id, CacheEntry::Compiled(Rc::clone(&leaf)));
    });
    func.jit_runtime().set_hot_for_test();
    func.jit_runtime().defer_tier_up(0);
    leaf
}

/// Prepare an entry through its real front/backend protocol without executing
/// the body. Native-observation tests call this at explicit fixture boundaries;
/// pending/cancellation tests use the production seam directly.
///
/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) unsafe fn prepare_entry_for_test(ctx: *mut Context, func: &ByteCodeFunction) {
    use std::time::Duration;
    sync_cache_to_current_heap().expect("serial jit grace");
    let id = func.jit_runtime().compiled_id_or_assign();
    COMPILED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.get(id).is_none() {
            // SAFETY: the fixture owns this dormant Context (null means no speculation).
            // SAFETY (owner chain): (b) fails: as_ref supplies the map closure its current shared
            // owner, from which obarray is reborrowed. The later raw ctx use is the read-only
            // CompileEnvScope::enter; compilation gets typed obarray and no native body runs.
            let obarray = unsafe { ctx.as_ref() }.map(|ctx| &*ctx.obarray);
            let _vars = unsafe { super::compile::inline_vars::CompileEnvScope::enter(ctx) };
            let entry = compile_cache_entry(
                &mut cache,
                id,
                func,
                obarray,
                CompileRequest {
                    regalloc: RegallocPolicy::Auto,
                    bypass_profit_gate: false,
                    origin: stats::CompileOrigin::Dispatch,
                    tier: super::tier2::CompileTier::T1,
                },
                None,
            );
            cache.insert(id, entry);
        }
    });
    assert!(
        super::bg::quiesce_for_test(Duration::from_secs(60)),
        "backend readiness timed out"
    );
    COMPILED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if matches!(cache.get(id), Some(CacheEntry::Pending(job)) if job.is_ready()) {
            // SAFETY: the fixture still owns the same dormant Context.
            install_pending(&mut cache, id, Some(func.jit_runtime()), unsafe {
                // SAFETY (owner chain): (b) fails: this temporary goes only to the shared
                // installation/validation path, not a raw Context writer. It is not returned or used
                // after install_pending, so (c) also fails before later RuntimeState bookkeeping.
                ctx.as_ref()
            });
        }
        if matches!(cache.get(id), Some(CacheEntry::Compiled(_))) {
            // An idle drain may already have installed without this RuntimeState.
            // This explicit native fixture boundary also clears an existing
            // admission hold; deferral-policy tests must use the raw seams.
            func.jit_runtime().defer_tier_up(0);
        }
    });
}

/// Compile/await OSR without transferring control into it: observations retain
/// their original counters, side effects, stack snapshot and binding depths.
///
/// # Safety
/// `ctx` must point to a live, dormant owner-thread [`Context`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) unsafe fn prepare_osr_for_test(ctx: *mut Context, func: &ByteCodeFunction, pc: usize) {
    use std::time::Duration;
    assert!(
        !ctx.is_null(),
        "OSR preparation requires the owning Context"
    );
    sync_cache_to_current_heap().expect("serial jit grace");
    let id = func.jit_runtime().compiled_id_or_assign();
    // SAFETY: `ctx` is the live owner `Context` passed into this test helper.
    let _ = unsafe { osr_lookup(ctx, func, pc, id) };
    assert!(
        super::bg::quiesce_for_test(Duration::from_secs(60)),
        "OSR backend readiness timed out"
    );
    assert!(
        matches!(
            // SAFETY: `ctx` is the live owner `Context` passed into this test helper.
            unsafe { osr_lookup(ctx, func, pc, id) },
            OsrLookup::Entry(_)
        ),
        "OSR job must finish"
    );
}

/// Observe an admitted upgrade without executing the retained T1 while its
/// backend is pending. The production probe keeps budget, policy and hold
/// decisions intact; this fixture helper does not promise an upgrade.
///
/// # Safety
/// `ctx` must be null or point to a live, dormant owner-thread [`Context`].
#[cfg(test)]
pub(crate) unsafe fn prepare_upgrade_for_test(ctx: *mut Context, func: &ByteCodeFunction) {
    use std::time::Duration;
    sync_cache_to_current_heap().expect("serial jit grace");
    let Some(id) = func.jit_runtime().compiled_id() else {
        return;
    };
    if super::compile::jit_tier_upgrade_enabled() {
        COMPILED.with(|cache| {
            // SAFETY: `ctx` is the live owner `Context` passed into this test helper.
            unsafe { probe_tier2_upgrade(&mut cache.borrow_mut(), id, func, ctx) };
        });
        assert!(
            super::bg::quiesce_for_test(Duration::from_secs(60)),
            "upgrade backend readiness timed out"
        );
        // SAFETY: the fixture owns this dormant Context, or uses no shims.
        // SAFETY (owner chain): (b) fails: the earlier raw upgrade probe and worker wait already
        // finished; drain_ready_pending carries only this shared metadata reference into installation.
        // No reference escapes this tail call, so (c) fails as well.
        drain_ready_pending(unsafe { ctx.as_ref() });
    }
}

/// Deferred between-jobs reset of compiled-leaf caches and native depth.
/// Runs when an idle carrier is reused, after the previous job returned and
/// before the new owner's prologue. Ordinary Green waits retain native frames
/// on their blocked carrier and must not call this reset. Cached relocation
/// Values are unrooted while idle, so the cache cannot enter the next job.
pub(crate) fn reset_carrier_tls() {
    // A live frame still owns its leaves. Zeroing the counter first would
    // let the mint succeed and drop those leaves under the frame.
    let Ok(receipt) = JitGracePeriod::mint_serial() else {
        return;
    };
    #[cfg(any(test, debug_assertions, feature = "test-support"))]
    NATIVE_DEPTH.with(|depth| depth.set(0));
    clear(receipt);
    COMPILED_HEAP.with(|slot| slot.set(CompiledHeapPin::Unpinned));
    DROPPED_LEAF_TOTALS.with(|totals| {
        totals.set(LeafTotals {
            leaves: 0,
            entries: 0,
            deopt_at: 0,
            deopt_rerun: 0,
            signals: 0,
        })
    });
}

/// Producer-private copied observations. The authority fence maps these
/// into its public observation type without the producer naming the fence.
#[cfg(feature = "test-support")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeDepthResetObservation {
    pub(crate) panicked: bool,
    pub(crate) retained_depth: u32,
    pub(crate) normal_reset_depth: u32,
}

/// Observe the actual deferred reset with a deliberately leaked native guard.
/// The core test host owns the assertions on the copied observations; the
/// producer retains the private TLS cleanup and never exposes a writable key.
/// The fresh OS thread is joined before returning, so the leaked guard never
/// inhabits the caller's native stack or TLS. Other panics propagate via join.
#[cfg(feature = "test-support")]
pub(crate) fn native_depth_reset_leak_probe_for_test() -> NativeDepthResetObservation {
    std::thread::spawn(|| {
        assert_eq!(native_depth(), 0, "the probe starts outside native code");
        let guard = NativeDepthGuard::enter();
        assert_eq!(native_depth(), 1, "the guard records one live native frame");
        std::mem::forget(guard);

        let reset = std::panic::catch_unwind(reset_carrier_tls);
        let retained_depth = native_depth();
        // Only the fixture repairs the deliberately leaked TLS, after observing
        // whether the refused reset preserved it. A normal reset must then finish.
        NATIVE_DEPTH.with(|depth| depth.set(0));
        reset_carrier_tls();
        NativeDepthResetObservation {
            panicked: reset.is_err(),
            retained_depth,
            normal_reset_depth: native_depth(),
        }
    })
    .join()
    .unwrap()
}

/// Test-only: count live plus retired entries in this thread's `COMPILED` cache.
#[cfg(test)]
pub(crate) fn compiled_entry_count_for_test() -> usize {
    COMPILED.with(|c| {
        let c = c.borrow();
        c.len() + c.retired.len()
    })
}

/// Test-only: count entries in this thread's `OSR_CACHE`.
#[cfg(test)]
pub(crate) fn osr_entry_count_for_test() -> usize {
    OSR_CACHE.with(|c| c.borrow().len())
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        COMPILED.with(|c| {
            let c = c.borrow();
            (c.len() as u64) ^ ((c.retired.len() as u64) << 32)
        }),
    );
    neovm_value::tls_fingerprint::mix(
        h,
        COMPILED_HEAP.with(|slot| u64::from(slot.get() != CompiledHeapPin::Unpinned)),
    );
    neovm_value::tls_fingerprint::mix(h, COMPILED_OBARRAY.with(|slot| slot.get().is_some() as u64));
    neovm_value::tls_fingerprint::mix_debug(h, DROPPED_LEAF_TOTALS.with(|slot| slot.get()));
    neovm_value::tls_fingerprint::mix(h, INLINE_DEPS.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, INLINE_EVICTIONS.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, OSR_CACHE.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, OSR_PENDING.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, REDEFINED_PINS.with(|slot| slot.borrow().len() as u64));
}
