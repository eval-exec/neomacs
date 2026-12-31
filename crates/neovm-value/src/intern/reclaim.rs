//! Reclamation of unreachable uninterned symbols.
//!
//! GNU frees every unmarked symbol outside the obarray in `sweep_symbols`
//! (alloc.c), and with it the symbol's name string. Neomacs keeps symbol
//! identity in this process-global registry and symbol cells in each World's
//! obarray, so reclaiming takes three steps:
//!
//! 1. Birth: a [`SymbolLifetime::Collectable`] symbol is recorded with the
//!    heap that created it and a birth sequence number.
//! 2. Condemnation: at the end of a full collection's mark, that heap hands
//!    over every collectable symbol of its own that was born before the cycle
//!    started and is unmarked ([`SymbolReclaimLock::condemn_unmarked`]). A
//!    condemned symbol leaves the collectable set, so no later cycle condemns
//!    it again.
//! 3. Release: the World resets the obarray cells of the condemned symbols it
//!    can release and returns them here ([`release_unreached_slots`]). The
//!    registry drops their name objects and puts their ids on the free list
//!    once G6 QSBR confirms all participants have passed a quiescent epoch.
//!
//! `HeapOnly` (`make-symbol`) and `ReaderAtom` (`#:foo`) uninterned symbols do
//! not intern a permanent `StringInterner` atom on creation, so repeated unique
//! uninterned names leak zero process-global atoms. Canonical/interned symbols
//! and legacy `&'static` name readers use deduplicated process-lifetime atoms.
//!
//! # Cross-heap ownership contract
//!
//! A [`SymbolLifetime::Collectable`] uninterned symbol belongs to its birth
//! [`TaggedHeap`]. `symbol-name` materialization from a foreign heap pins it
//! permanent (keeping both its exact `HeapOnly` name string and its obarray
//! cell alive across any in-flight collection on the birth heap by marking
//! every [`BirthState::PinnedAwaitingBirthScan`] id at the start of the birth
//! heap's post-mark adapters). Holding a bare uninterned `SymId` as an
//! immediate on a second `TaggedHeap` without pinning it (via `symbol-name`
//! materialization or explicit `pin_collectable_symbol`) is unsupported
//! because only the birth heap's collector traces its symbols; in the shipped
//! runtime all green/parallel owners of a World share one `TaggedHeap`.

use super::*;
use rustc_hash::FxHashSet;
use std::sync::atomic::{AtomicU32, AtomicUsize};

/// Fast global count of live `SymbolNameOrigin::HeapOnly` collectable symbols
/// (including `HeapOnly` symbols in [`BirthState::PinnedAwaitingBirthScan`]
/// awaiting drain on their birth heap's next locked cycle).
/// Allows the GC fixpoint adapter to skip acquiring the symbol-registry lock
/// entirely on workloads with zero live heap-only uninterned symbols.
static LIVE_HEAP_ONLY_SYMBOLS: AtomicUsize = AtomicUsize::new(0);

/// Fast global count of symbols currently in
/// [`BirthState::PinnedAwaitingBirthScan`] (both `HeapOnly` and `ReaderAtom`).
/// Keeps `visit_pending_pinned_for_gc` an O(1) atomic load on the common path
/// where no collectable symbol was pinned mid-cycle.
static PENDING_PINNED_BIRTH_SCANS: AtomicUsize = AtomicUsize::new(0);

/// Lowest `SymId` raw index ever assigned to a [`SymbolLifetime::Collectable`]
/// symbol in this process (`u32::MAX` while none exist).
///
/// Every canonical/bootstrap/permanent symbol with `id.0 < FIRST_COLLECTABLE_SYM_ID`
/// is guaranteed non-collectable (an `unintern` on a canonical symbol keeps
/// `SymbolLifetime::Permanent`), so hot paths such as JIT `neovm_jit_gc_push`
/// can reject them with a single relaxed atomic load + compare instead of
/// consulting TLS or the global symbol registry.
static FIRST_COLLECTABLE_SYM_ID: AtomicU32 = AtomicU32::new(u32::MAX);

#[cfg(debug_assertions)]
static SYMBOL_RECLAIM_WRITE_OWNER: parking_lot::Mutex<Option<std::thread::ThreadId>> =
    parking_lot::Mutex::new(None);

/// Debug tripwire asserting that the current thread does not already hold
/// [`SymbolReclaimLock`]'s exclusive write guard on `global_symbol_registry()`.
///
/// With `parking_lot::RwLock`, re-entering `read()` or `read_recursive()` from
/// the thread that holds a write guard deadlocks; failing loudly in debug
/// builds catches any future regression in `finish_stopped_mark_adapters`.
#[inline]
pub(super) fn debug_assert_not_holding_reclaim_write_lock(caller: &str) {
    #[cfg(debug_assertions)]
    {
        let owner = *SYMBOL_RECLAIM_WRITE_OWNER.lock();
        debug_assert_ne!(
            owner,
            Some(std::thread::current().id()),
            "re-entrant symbol registry read in `{caller}` while current thread holds SymbolReclaimLock write guard"
        );
    }
    #[cfg(not(debug_assertions))]
    let _ = caller;
}

struct HeldSymbolReclaimWriteGuard {
    guard: parking_lot::RwLockWriteGuard<'static, SymbolRegistry>,
}

impl HeldSymbolReclaimWriteGuard {
    fn new(guard: parking_lot::RwLockWriteGuard<'static, SymbolRegistry>) -> Self {
        #[cfg(debug_assertions)]
        {
            *SYMBOL_RECLAIM_WRITE_OWNER.lock() = Some(std::thread::current().id());
        }
        Self { guard }
    }
}

impl Drop for HeldSymbolReclaimWriteGuard {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        {
            *SYMBOL_RECLAIM_WRITE_OWNER.lock() = None;
        }
    }
}

enum SymbolReclaimLockInner {
    Locked(HeldSymbolReclaimWriteGuard),
    KeepAll,
}

/// Collector-side registry lock held across `finish_stopped_mark_adapters`.
///
/// Decides contention ONCE at the start of the post-mark adapters before
/// ephemeron, finalizer, and weak-table fixpoints run:
/// - `Locked`: uncontended full cycle holding an exclusive write guard; reads
///   canonical flags and `HeapOnly` names directly without re-locking and
///   condemns unreached collectable symbols at the end of the adapters.
/// - `KeepAll`: either a cycle that does not condemn (minor / first partition
///   cycle), or a full cycle whose `try_write()` contended with another thread
///   (for example, a stopped mutator holding a read guard). Every collectable
///   symbol cell and `HeapOnly` name string belonging to this heap is marked
///   inside the ordinary ephemeron/weak fixpoint before weak sweep runs, and
///   condemnation is skipped until a later cycle.
///
/// # Re-entrancy invariant
///
/// While a `Locked` guard is live on the current thread, nothing called within
/// `finish_stopped_mark_adapters` may lock `global_symbol_registry()` directly
/// (neither `read()`, `read_recursive()`, nor `write()`). All collector-side
/// queries inside that window MUST route through `&SymbolReclaimLock`. In debug
/// builds, [`debug_assert_not_holding_reclaim_write_lock`] checks this rule at
/// the collector-side entry points.
pub(crate) struct SymbolReclaimLock(SymbolReclaimLockInner);

impl SymbolReclaimLock {
    /// Acquire the registry lock for `finish_stopped_mark_adapters`.
    /// Minor and first-partition cycles pass `can_condemn = false` and never
    /// attempt a write lock.
    pub(crate) fn acquire_for_gc(can_condemn: bool) -> Self {
        if !can_condemn {
            return Self(SymbolReclaimLockInner::KeepAll);
        }
        match global_symbol_registry().try_write() {
            Some(guard) => Self(SymbolReclaimLockInner::Locked(
                HeldSymbolReclaimWriteGuard::new(guard),
            )),
            None => Self(SymbolReclaimLockInner::KeepAll),
        }
    }

    /// True when this cycle will not condemn collectable symbols and must keep
    /// every collectable symbol cell and `HeapOnly` name belonging to this heap
    /// alive across the imminent sweep.
    #[inline]
    pub(crate) fn keep_all(&self) -> bool {
        matches!(self.0, SymbolReclaimLockInner::KeepAll)
    }

    /// Check whether `id` is canonical without re-locking when `Locked`, or
    /// via `read_recursive()` when `KeepAll`.
    #[inline]
    pub(crate) fn is_canonical_id(&self, id: SymId) -> bool {
        match &self.0 {
            SymbolReclaimLockInner::Locked(held) => held.guard.is_canonical_id(id),
            SymbolReclaimLockInner::KeepAll => is_canonical_id_for_gc(id),
        }
    }

    /// Visit every symbol born on `heap` that was pinned permanent while a
    /// collection on `heap` may have been in flight
    /// ([`BirthState::PinnedAwaitingBirthScan`]) when `Locked`.
    ///
    /// Marking these ids in `TaggedHeap::marked_symbols` before the ephemeron
    /// and weak-table fixpoints run ensures that BOTH their `HeapOnly` name
    /// string and their armed obarray cell `(value, function, plist)` are
    /// traced through the single existing marked-symbol rule. Under `KeepAll`,
    /// every collectable symbol cell and `HeapOnly` name is already preserved
    /// unconditionally, so this is a no-op.
    pub(crate) fn visit_pending_pinned_for_gc(&self, heap: usize, mut visit: impl FnMut(SymId)) {
        if PENDING_PINNED_BIRTH_SCANS.load(Ordering::Acquire) == 0 {
            return;
        }
        if let SymbolReclaimLockInner::Locked(held) = &self.0 {
            let heap_id = SymbolNameHeapId(heap);
            for (&id, collectable) in &held.guard.collectable.births {
                if collectable.heap == heap_id
                    && collectable.state == BirthState::PinnedAwaitingBirthScan
                {
                    visit(id);
                }
            }
        }
    }

    /// Visit every live `HeapOnly` collectable or pending-pin symbol born on
    /// `heap` without re-locking when `Locked`, or via `read_recursive()` when
    /// `KeepAll`.
    pub(crate) fn visit_heap_only_names(
        &self,
        heap: usize,
        visit: impl FnMut(SymId, SymbolBirth, TaggedValue),
    ) {
        if live_heap_only_symbol_count() == 0 {
            return;
        }
        match &self.0 {
            SymbolReclaimLockInner::Locked(held) => {
                held.guard
                    .visit_heap_only_names(SymbolNameHeapId(heap), visit);
            }
            SymbolReclaimLockInner::KeepAll => {
                debug_assert_not_holding_reclaim_write_lock("visit_heap_only_names");
                let registry = global_symbol_registry().read_recursive();
                registry.visit_heap_only_names(SymbolNameHeapId(heap), visit);
            }
        }
    }

    /// Condemn every unreached collectable symbol born on `heap` before
    /// `cycle_start` (and drain any [`BirthState::PinnedAwaitingBirthScan`]
    /// entries whose names were just marked) when `Locked`; no-op when `KeepAll`.
    pub(crate) fn condemn_unmarked(
        &mut self,
        heap: usize,
        cycle_start: SymbolBirth,
        is_marked: impl FnMut(SymId) -> bool,
    ) -> Vec<(SymId, SymbolBirth)> {
        match &mut self.0 {
            SymbolReclaimLockInner::Locked(held) => {
                held.guard
                    .condemn_unmarked(SymbolNameHeapId(heap), cycle_start, is_marked)
            }
            SymbolReclaimLockInner::KeepAll => Vec::new(),
        }
    }
}

/// Fast global count of released `SymId`s currently sitting on
/// `CollectableSymbols::free_ids`, reported in the `garbage-collect` `symbols`
/// row's FREE column. Note: `SymId`s live in the process-global registry, so
/// this free-list count is process-global across heaps.
static FREE_SYMBOL_ID_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Position of a collectable symbol's birth in the process-wide sequence.
///
/// A cycle records the sequence at its start. Symbols born later were never
/// part of its start-of-cycle snapshot, so the cycle keeps them whatever its
/// marks say, as a concurrent mark allocates black.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[doc(hidden)]
pub struct SymbolBirth(u64);

/// Lifecycle state of an entry in `CollectableSymbols::births`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BirthState {
    /// Normal collectable uninterned symbol eligible for condemnation if
    /// unmarked on its birth heap.
    Collectable,
    /// A collectable symbol (`HeapOnly` or `ReaderAtom`) that was pinned
    /// permanent (e.g. by a foreign heap or non-releasable cell attachment),
    /// possibly AFTER the birth heap already snapshotted `name_value_roots`
    /// and armed its collectable cell ephemerons for an in-flight collection.
    /// Retained in `births` (keeping `PENDING_PINNED_BIRTH_SCANS` and, for
    /// `HeapOnly` symbols, `LIVE_HEAP_ONLY_SYMBOLS` non-zero) until the birth
    /// heap marks it in `marked_symbols` at the start of
    /// `finish_stopped_mark_adapters` and drains the entry under `Locked`
    /// `condemn_unmarked`.
    PinnedAwaitingBirthScan,
}

/// The heap and birth of one collectable symbol.
#[derive(Clone, Copy, Debug)]
struct CollectableBirth {
    heap: SymbolNameHeapId,
    birth: SymbolBirth,
    state: BirthState,
    /// Exact heap string object for [`SymbolNameOrigin::HeapOnly`] symbols,
    /// traced conditionally by the birth heap's collector instead of being
    /// unconditionally rooted in `name_value_roots`.
    heap_only_name: Option<HeapNameWord>,
}

/// Registry side of reclamation: the collectable set and the free list.
#[derive(Debug, Default)]
pub(super) struct CollectableSymbols {
    births: FxHashMap<SymId, CollectableBirth>,
    next_birth: SymbolBirth,
    free_ids: Vec<SymId>,
}

impl CollectableSymbols {
    pub(super) fn note_birth(
        &mut self,
        id: SymId,
        heap: SymbolNameHeapId,
        heap_only_name: Option<HeapNameWord>,
    ) {
        let birth = self.next_birth;
        self.next_birth = SymbolBirth(birth.0 + 1);
        FIRST_COLLECTABLE_SYM_ID.fetch_min(id.0, Ordering::Release);
        if heap_only_name.is_some() {
            LIVE_HEAP_ONLY_SYMBOLS.fetch_add(1, Ordering::Relaxed);
        }
        let old = self.births.insert(
            id,
            CollectableBirth {
                heap,
                birth,
                state: BirthState::Collectable,
                heap_only_name,
            },
        );
        debug_assert!(old.is_none(), "a new symbol id was already collectable");
    }

    /// A reclaimed id to reuse, if one is free and reuse is safe here.
    ///
    /// While this thread's heap runs a concurrent mark, new symbols take
    /// fresh ids: the termination re-traces the obarray cells created during
    /// the mark by slot range (`trace_new_symbol_cells`), which a reused low
    /// slot would escape.
    pub(super) fn take_free_id(&mut self) -> Option<SymId> {
        if crate::tagged::gc::current_heap_concurrent_mark_active() {
            return None;
        }
        let id = self.free_ids.pop()?;
        FREE_SYMBOL_ID_COUNT.fetch_sub(1, Ordering::Relaxed);
        Some(id)
    }
}

impl SymbolRegistry {
    /// Promote a collectable symbol to permanent lifetime (e.g., when a
    /// foreign heap reads its name or the World attaches non-releasable cell
    /// state such as a BLV, watcher, alias, or constant flag).
    pub(super) fn pin_collectable_symbol(&mut self, id: SymId) {
        let Some(entry) = self.collectable.births.get_mut(&id) else {
            return;
        };
        if entry.state == BirthState::PinnedAwaitingBirthScan {
            return;
        }
        let has_heap_only_name = entry.heap_only_name.is_some();
        let live = self
            .symbols
            .get(id)
            .is_some_and(|slot| slot.state == SymbolSlotState::Live);
        if live {
            self.symbols.set_lifetime(id, SymbolLifetime::Permanent);
            // Keep EVERY pinned collectable symbol (`HeapOnly` and `ReaderAtom`)
            // in `PinnedAwaitingBirthScan` until its birth heap's next locked
            // cycle marks it in `marked_symbols` (preserving both its armed
            // obarray cell ephemeron and any `HeapOnly` name string) and drains
            // the entry under `Locked` `condemn_unmarked`.
            entry.state = BirthState::PinnedAwaitingBirthScan;
            PENDING_PINNED_BIRTH_SCANS.fetch_add(1, Ordering::Release);
            if has_heap_only_name {
                self.symbols
                    .set_name_origin(id, SymbolNameOrigin::LispObject);
                if let Some(name_value) = self.name_values.get(&id).copied() {
                    self.name_value_roots.insert(name_value);
                }
            }
            return;
        }
        let removed = self.collectable.births.remove(&id);
        if removed.is_some_and(|e| e.heap_only_name.is_some()) {
            LIVE_HEAP_ONLY_SYMBOLS.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Make ID permanent when a heap other than its birth heap uses it.
    pub(super) fn pin_if_foreign(&mut self, id: SymId, heap: SymbolNameHeapId) {
        if self.collectable.births.get(&id).is_some_and(|collectable| {
            collectable.state == BirthState::Collectable && collectable.heap != heap
        }) {
            self.pin_collectable_symbol(id);
        }
    }

    fn visit_heap_only_names(
        &self,
        heap: SymbolNameHeapId,
        mut visit: impl FnMut(SymId, SymbolBirth, TaggedValue),
    ) {
        for (&id, collectable) in &self.collectable.births {
            if collectable.heap == heap
                && let Some(word) = collectable.heap_only_name
            {
                visit(id, collectable.birth, word.value());
            }
        }
    }

    fn condemn_unmarked(
        &mut self,
        heap: SymbolNameHeapId,
        cycle_start: SymbolBirth,
        mut is_marked: impl FnMut(SymId) -> bool,
    ) -> Vec<(SymId, SymbolBirth)> {
        let mut condemned = Vec::new();
        let mut condemned_heap_only = 0usize;
        let mut drained_pinned = 0usize;
        let mut drained_pinned_heap_only = 0usize;
        self.collectable.births.retain(|&id, collectable| {
            if collectable.heap != heap {
                return true;
            }
            match collectable.state {
                BirthState::PinnedAwaitingBirthScan => {
                    // `mark_pending_pinned_symbols_for_cycle` already marked
                    // `id` in `marked_symbols`, keeping both its obarray cell
                    // and any `HeapOnly` name string live across sweep. Drain.
                    debug_assert!(
                        is_marked(id),
                        "pending pin drained unmarked; mark_pending_pinned_symbols_for_cycle was skipped"
                    );
                    drained_pinned += 1;
                    if collectable.heap_only_name.is_some() {
                        drained_pinned_heap_only += 1;
                    }
                    false
                }
                BirthState::Collectable => {
                    let unreached = collectable.birth < cycle_start && !is_marked(id);
                    if unreached {
                        if collectable.heap_only_name.is_some() {
                            condemned_heap_only += 1;
                        }
                        condemned.push((id, collectable.birth));
                    }
                    !unreached
                }
            }
        });
        if drained_pinned > 0 {
            PENDING_PINNED_BIRTH_SCANS.fetch_sub(drained_pinned, Ordering::Release);
        }
        let total_removed_heap_only = condemned_heap_only + drained_pinned_heap_only;
        if total_removed_heap_only > 0 {
            LIVE_HEAP_ONLY_SYMBOLS.fetch_sub(total_removed_heap_only, Ordering::Relaxed);
        }
        if condemned_heap_only > 0 {
            // Detach `HeapOnly` name pointers BEFORE sweep can free the
            // unmarked `StringObj`s so `name_values` never holds a dangling
            // heap pointer across sweep.
            for &(id, _) in &condemned {
                if self.symbols.get(id).is_some_and(|slot| {
                    slot.state == SymbolSlotState::Live
                        && slot.name_origin == SymbolNameOrigin::HeapOnly
                }) {
                    self.name_values.remove(&id);
                    self.symbols.set_state(id, SymbolSlotState::Condemned);
                }
            }
        }
        condemned
    }

    fn release_unreached_slots_only(
        &mut self,
        heap: SymbolNameHeapId,
        ids: &[SymId],
    ) -> Vec<SymId> {
        let mut released = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some(slot) = self.symbols.get(id) else {
                debug_assert!(false, "released an unknown symbol id {id:?}");
                continue;
            };
            let state = slot.state;
            let canonical = slot.canonical.get();
            let lifetime = slot.lifetime;
            let name_origin = slot.name_origin;
            // Only an uninterned symbol is ever condemned, and nothing interns
            // an existing symbol object. Keep a symbol that somehow became
            // canonical rather than free an obarray member.
            if !matches!(state, SymbolSlotState::Live | SymbolSlotState::Condemned) || canonical {
                debug_assert!(false, "released a canonical or free symbol {id:?}");
                continue;
            }
            debug_assert_eq!(
                lifetime,
                SymbolLifetime::Collectable,
                "only collectable symbols may be released"
            );
            self.symbols.set_state(id, SymbolSlotState::Released);
            match name_origin {
                SymbolNameOrigin::LispObject => {
                    if let Some(name) = self.name_values.remove(&id) {
                        self.name_value_roots.release(name);
                    }
                }
                SymbolNameOrigin::HeapOnly => {
                    // Already detached during `condemn_unmarked`, before sweep.
                    self.name_values.remove(&id);
                }
                SymbolNameOrigin::ReaderAtom => {
                    self.reader_name_atoms.remove(&id);
                }
                SymbolNameOrigin::AtomOnly | SymbolNameOrigin::MultibyteAsciiAtom => {}
            }
            // A foreign heap materializing the name pinned the symbol, so
            // only its birth heap can hold a materialized name.
            let key = MaterializedSymbolNameKey {
                heap_id: heap,
                symbol: id,
            };
            if let Some(word) = self.materialized_name_values.remove(&key) {
                self.name_value_roots.release(SymbolNameValue {
                    word,
                    heap_id: heap,
                });
            }
            released.push(id);
        }
        released
    }

    /// Detach every heap-owned symbol name pointer belonging to `heap_id`
    /// before `TaggedHeap::drop` frees its string arena.
    ///
    /// Any still-live `HeapOnly` symbol born on `heap_id` materializes its
    /// spelling into `self.names` (`AtomOnly`) and becomes permanent so later
    /// `dump_symbol_table()` or cross-heap `materialize_symbol_name_value()`
    /// calls never dereference a freed `StringObj`.
    pub(super) fn on_tagged_heap_drop(&mut self, heap_id: SymbolNameHeapId) {
        let mut dropped_births = Vec::new();
        let mut removed_heap_only = 0usize;
        let mut removed_pending_pinned = 0usize;
        self.collectable.births.retain(|&id, entry| {
            if entry.heap == heap_id {
                if entry.heap_only_name.is_some() {
                    removed_heap_only += 1;
                }
                if entry.state == BirthState::PinnedAwaitingBirthScan {
                    removed_pending_pinned += 1;
                }
                dropped_births.push(id);
                false
            } else {
                true
            }
        });
        if removed_pending_pinned > 0 {
            PENDING_PINNED_BIRTH_SCANS.fetch_sub(removed_pending_pinned, Ordering::Release);
        }
        if removed_heap_only > 0 {
            LIVE_HEAP_ONLY_SYMBOLS.fetch_sub(removed_heap_only, Ordering::Relaxed);
        }
        for id in dropped_births {
            if self
                .symbols
                .get(id)
                .is_some_and(|slot| slot.state == SymbolSlotState::Live)
            {
                self.symbols.set_lifetime(id, SymbolLifetime::Permanent);
            }
        }
        // Materialize every live atom-less name owned by `heap_id` (including
        // pinned `HeapOnly` symbols whose birth entry was already drained on a
        // previous cycle) BEFORE detaching `name_values` and freeing the heap's
        // string arena.
        let symbols = &mut self.symbols;
        let names = &mut self.names;
        self.name_values.retain(|&id, nv| {
            if nv.heap_id == heap_id {
                if let Some(slot) = symbols.get(id)
                    && matches!(
                        slot.name_origin,
                        SymbolNameOrigin::LispObject | SymbolNameOrigin::HeapOnly
                    )
                {
                    let needs_atom =
                        slot.state == SymbolSlotState::Live && slot.name == NO_NAME_ATOM;
                    let atom = needs_atom
                        .then(|| {
                            nv.word
                                .value()
                                .as_lisp_string()
                                .map(|ls| names.intern_lisp_string(ls))
                        })
                        .flatten();
                    if let Some(atom) = atom {
                        symbols.set_name(id, atom);
                    }
                    symbols.set_name_origin(id, SymbolNameOrigin::AtomOnly);
                }
                false
            } else {
                true
            }
        });
        self.materialized_name_values
            .retain(|key, _| key.heap_id != heap_id);
        self.name_value_roots.by_heap.remove(&heap_id);
    }

    fn return_released_ids_to_free_list(&mut self, ids: &[SymId]) {
        self.collectable.free_ids.reserve(ids.len());
        for &id in ids {
            debug_assert!(
                self.symbols
                    .get(id)
                    .is_some_and(|slot| slot.state == SymbolSlotState::Released),
                "returning a non-released symbol id {id:?} to the free list"
            );
            self.collectable.free_ids.push(id);
        }
        FREE_SYMBOL_ID_COUNT.fetch_add(ids.len(), Ordering::Relaxed);
    }

    /// Restore condemned symbols whose World cell release was refused.
    ///
    /// For symbols whose registry slot is still `Live` (e.g. `ReaderAtom` or
    /// `LispObject` symbols with intact name storage), promote them to
    /// `Permanent` so they are never condemned again. A `HeapOnly` symbol
    /// already transitioned to `Condemned` had its `StringObj` name detached
    /// before sweep; leave it `Condemned` (already absent from `births`, never
    /// returned to `free_ids`, and safely emitted as a placeholder by
    /// `dump_symbol_table`) rather than inventing an empty `""` name.
    fn restore_refused_condemned(&mut self, ids: &[SymId]) {
        for &id in ids {
            if self
                .symbols
                .get(id)
                .is_some_and(|slot| slot.state == SymbolSlotState::Live)
            {
                self.symbols.set_lifetime(id, SymbolLifetime::Permanent);
            }
        }
    }
}

/// Fast pre-filter for hot GC rooting paths (such as JIT `neovm_jit_gc_push`):
/// returns `false` in one relaxed load + compare for every symbol born below
/// `FIRST_COLLECTABLE_SYM_ID` (including all bootstrap/pdump canonical symbols,
/// and all symbols before any collectable uninterned symbol has been created).
/// Above that watermark, falls back to `!is_canonical_id(id)`.
#[inline(always)]
pub fn may_be_collectable_id(id: SymId) -> bool {
    if id.0 < FIRST_COLLECTABLE_SYM_ID.load(Ordering::Acquire) {
        return false;
    }
    !is_canonical_id(id)
}

/// True iff `id` is a live collectable uninterned symbol (i.e. eligible for
/// reclamation if unreachable). Returns `false` for all canonical symbols
/// (fast lock-free TLS hit), permanent/pinned uninterned symbols, and
/// out-of-range synthetic test ids.
#[inline]
pub fn is_collectable_id(id: SymId) -> bool {
    if is_canonical_id(id) {
        return false;
    }
    let registry = global_symbol_registry().read();
    registry
        .slot(id)
        .is_some_and(|slot| slot.lifetime == SymbolLifetime::Collectable)
}

/// Fast atomic count of live `HeapOnly` collectable symbols across the process.
#[inline]
pub(crate) fn live_heap_only_symbol_count() -> usize {
    LIVE_HEAP_ONLY_SYMBOLS.load(Ordering::Relaxed)
}

/// Fast atomic count of pinned symbols awaiting birth-heap drain across the process.
#[cfg(test)]
#[inline]
pub(crate) fn pending_pinned_birth_scan_count() -> usize {
    PENDING_PINNED_BIRTH_SCANS.load(Ordering::Acquire)
}

/// Number of released `SymId`s currently available on the symbol free list.
#[inline]
pub(crate) fn free_symbol_id_count() -> usize {
    FREE_SYMBOL_ID_COUNT.load(Ordering::Relaxed)
}

/// Detach every heap-owned symbol name pointer belonging to `heap` before
/// `TaggedHeap::drop` frees its string arena.
pub(crate) fn on_tagged_heap_drop(heap: usize) {
    global_symbol_registry()
        .write()
        .on_tagged_heap_drop(SymbolNameHeapId(heap));
}

/// Pin a collectable uninterned symbol permanent (used by `Obarray` when
/// attaching non-releasable cell state such as BLV, alias, watcher, or
/// constant status).
#[inline]
pub(crate) fn pin_collectable_symbol(id: SymId) {
    if is_canonical_id(id) {
        return;
    }
    global_symbol_registry().write().pin_collectable_symbol(id);
}

/// Classify a set of `Obarray` collectable symbol cell ids against `heap`
/// under a single shared recursive registry read lock (so a stopped collector
/// never blocks behind a parked writer).
///
/// Calls `visit(id, Some(birth))` when `id` is a live collectable symbol born
/// on `heap` (so its cell should be traced conditionally as an ephemeron),
/// calls `visit(id, None)` when `id` is live in the registry but pinned or
/// owned by a foreign heap (so `heap` will not condemn it and must trace its
/// cell unconditionally), and skips `id` if it is already `Condemned` or
/// `Released`.
pub(crate) fn visit_collectable_symbol_births(
    heap: usize,
    ids: &FxHashSet<SymId>,
    mut visit: impl FnMut(SymId, Option<SymbolBirth>),
) {
    if ids.is_empty() {
        return;
    }
    debug_assert_not_holding_reclaim_write_lock("visit_collectable_symbol_births");
    let heap_id = SymbolNameHeapId(heap);
    let registry = global_symbol_registry().read_recursive();
    for &id in ids {
        if let Some(entry) = registry.collectable.births.get(&id) {
            if entry.state == BirthState::Collectable && entry.heap == heap_id {
                visit(id, Some(entry.birth));
            } else {
                visit(id, None);
            }
        } else if registry.slot(id).is_some() {
            visit(id, None);
        }
    }
}

/// The birth sequence a collection starting now records: every collectable
/// symbol born before this point belongs to the cycle's snapshot.
pub(crate) fn symbol_birth_watermark() -> SymbolBirth {
    debug_assert_not_holding_reclaim_write_lock("symbol_birth_watermark");
    global_symbol_registry()
        .read_recursive()
        .collectable
        .next_birth
}

/// Restore condemned symbols whose World obarray cell could not be released so
/// they return to `SymbolSlotState::Live` + `SymbolLifetime::Permanent`.
pub(crate) fn restore_refused_condemned_symbols(ids: &[SymId]) {
    if ids.is_empty() {
        return;
    }
    global_symbol_registry()
        .write()
        .restore_refused_condemned(ids);
}

/// Release the registry slots and name roots of symbols HEAP condemned and its
/// World reset, WITHOUT pushing their ids onto the free list yet.
///
/// The caller gates free-list reuse via G6 QSBR (`ReclaimRegistry`), calling
/// [`return_released_ids_to_free_list`] once all registered participants have
/// passed a quiescent epoch (or inline on the single-owner R1a fast path).
///
/// Because `Collectable` symbols are never cached in thread-local `SymId`
/// caches (`SYMBOL_CACHE`, `VISIBLE_SYMBOL_NAME_CACHE`), releasing them needs
/// no process-wide epoch bump and leaves warm canonical caches untouched.
pub(crate) fn release_unreached_slots(heap: usize, ids: &[SymId]) -> Vec<SymId> {
    if ids.is_empty() {
        return Vec::new();
    }
    let mut registry = global_symbol_registry().write();
    registry.release_unreached_slots_only(SymbolNameHeapId(heap), ids)
}

/// Return previously released symbol ids to the registry free list once the
/// G6 QSBR grace period has elapsed.
pub(crate) fn return_released_ids_to_free_list(ids: &[SymId]) {
    if ids.is_empty() {
        return;
    }
    let mut registry = global_symbol_registry().write();
    registry.return_released_ids_to_free_list(ids);
}

#[cfg(test)]
pub(crate) fn release_unreached_symbols(heap: usize, ids: &[SymId]) {
    let released = release_unreached_slots(heap, ids);
    return_released_ids_to_free_list(&released);
}

/// Whether ID is still on the collectable set (born, not yet pinned or condemned).
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn is_collectable_for_test(id: SymId) -> bool {
    global_symbol_registry()
        .read()
        .collectable
        .births
        .get(&id)
        .is_some_and(|entry| entry.state == BirthState::Collectable)
}

/// Test-only helper that acquires a shared read guard on the process-global
/// symbol registry so cross-crate GC tests can deterministically exercise
/// contended symbol condemnation.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn hold_symbol_registry_read_for_test() -> impl Drop {
    global_symbol_registry().read()
}

/// Test-only helper that holds the process-global registry write guard.
/// A collector canonical check must still answer while this guard is held.
#[cfg(test)]
#[doc(hidden)]
pub fn hold_symbol_registry_write_for_test() -> impl Drop {
    global_symbol_registry().write()
}

#[cfg(test)]
#[path = "tests/reclaim_test.rs"]
mod tests;
