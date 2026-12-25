//! Crate-private two-phase cons-write permit typestate and checked one-shot
//! public entry (`store_cons_slot`).

use super::ConsCell;
use super::sink::{
    BoundConsWriteSink, ConsAffinityError, ConsPrepareDecision, ConsSlot, ConsWriteRoute,
    ENGAGED_ITU_HEAPS,
};
use crate::tagged::collection_reads::{
    StoreState, WriteProjection, compiled_observation_window, is_observed,
    record_projected_write_in_store,
};
use crate::tagged::gc::{
    HeapWriteKind, TaggedHeap, note_heap_slot_write_in_store, note_mapped_cons_write_post_store,
};
use crate::tagged::value::{TAG_MASK, TaggedValue};
use std::marker::PhantomData;
use std::sync::atomic::Ordering;

/// Error returned by [`store_cons_slot`].
///
/// Mirrors GNU `Fsetcar`/`Fsetcdr` (`src/data.c:695-711`): `NotACons` is the
/// only recoverable error (`CHECK_CONS`). Foreign-heap or null-heap writes
/// while any heap is ITU-engaged are unreachable from Lisp and abort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsWriteError {
    NotACons,
}

/// Proof that `cell` was verified unobserved inside `store`'s active
/// observation window by [`classify_compiled_unobserved_cons`].
///
/// Private fields prevent downstream crates from forging a journal-skip token.
pub struct UnobservedConsProof<'a> {
    store_addr: usize,
    cell_bits: usize,
    _store: PhantomData<&'a StoreState>,
}

static_assertions::assert_not_impl_any!(UnobservedConsProof<'_>: Send, Sync);

impl<'a> UnobservedConsProof<'a> {
    /// Release-checked C2 binding verification: confirms `self` was minted for
    /// this exact `store` and `cell` inside `with_store_state`.
    #[inline(always)]
    fn matches(&self, store: &StoreState, cell: TaggedValue) -> bool {
        self.store_addr == store as *const StoreState as usize && self.cell_bits == cell.bits()
    }
}

/// Collection-journal policy enforced at [`store_cons_slot`].
pub enum ConsJournalPolicy<'a> {
    /// Ordinary path: applies the collection journal policy to each setter
    /// attempt, including rejected tags, before reserving or performing a store.
    Record,
    /// Compiled observed-mode unobserved path: skips the collection journal
    /// only with a proof minted by [`classify_compiled_unobserved_cons`].
    CompiledUnobserved(UnobservedConsProof<'a>),
}

/// Rust classifier run inside `with_store_state`: checks whether `cell` is
/// unobserved within the active compiled observation window.
///
/// Returns `Some(UnobservedConsProof<'a>)` bound to `store` and `cell` only
/// when `cell` is a cons cell verified unobserved; returns `None` when the
/// caller must use `ConsJournalPolicy::Record`.
#[inline]
pub fn classify_compiled_unobserved_cons<'a>(
    store: &'a StoreState,
    cell: TaggedValue,
) -> Option<UnobservedConsProof<'a>> {
    if !cell.is_cons() {
        return None;
    }
    let address = cell.bits() & !TAG_MASK;
    let (lo, hi) = compiled_observation_window();
    let observed = if lo <= address && address < hi {
        // SAFETY: `cell` passed the Cons tag check above; `is_observed` queries
        // side-bitmap metadata only and never dereferences `cell`.
        unsafe { is_observed(cell.bits()) }
    } else {
        false
    };
    if observed {
        return None;
    }
    Some(UnobservedConsProof {
        store_addr: store as *const StoreState as usize,
        cell_bits: cell.bits(),
        _store: PhantomData,
    })
}

enum WatchedPhase {
    Prepared(ConsWriteRoute),
    Premarked(ConsWriteRoute),
    Stored(ConsWriteRoute),
    Done,
}

enum PermitState {
    Unwatched,
    Watched {
        sink: BoundConsWriteSink,
        phase: WatchedPhase,
    },
}

/// Crate-private two-phase live cons-write permit.
///
/// Exposed under `test-support` only for trybuild compile-fail contract tests.
/// Production callers use the one-shot [`store_cons_slot`] entry so safe code
/// can never `mem::forget` a ticket or hold a reservation across a poll.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg_attr(feature = "test-support", doc(hidden))]
#[must_use = "consume a prepared ConsWritePermit with commit or let Drop cancel it"]
pub(in crate::tagged::cons_cell) struct ConsWritePermit<'a> {
    store: &'a StoreState,
    cell: TaggedValue,
    slot: ConsSlot,
    state: PermitState,
}

static_assertions::assert_not_impl_any!(ConsWritePermit<'_>: Send, Sync);

#[cold]
#[inline(never)]
fn abort_null_heap_while_engaged(cell: TaggedValue) -> ! {
    eprintln!(
        "neovm-value: fatal ITU invariant violation: live cons store on null heap (cell=0x{:x}) while ENGAGED_ITU_HEAPS > 0",
        cell.bits()
    );
    std::process::abort();
}

#[cold]
#[inline(never)]
fn abort_foreign_heap_while_engaged(
    expected: crate::tagged::gc::HeapIdentity,
    cell: TaggedValue,
) -> ! {
    eprintln!(
        "neovm-value: fatal ITU invariant violation: foreign-heap cons store (expected heap={:?}, cell=0x{:x}) while ENGAGED_ITU_HEAPS > 0",
        expected,
        cell.bits()
    );
    std::process::abort();
}

#[cold]
#[inline(never)]
fn abort_engaged_without_sink(cell: TaggedValue) -> ! {
    eprintln!(
        "neovm-value: fatal ITU invariant violation: heap marked engaged with no bound ConsWriteSink (cell=0x{:x})",
        cell.bits()
    );
    std::process::abort();
}

impl<'a> ConsWritePermit<'a> {
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    fn prepare_in_store(
        store: &'a StoreState,
        cell: TaggedValue,
        slot: ConsSlot,
    ) -> Result<Self, ConsWriteError> {
        if !cell.is_cons() {
            return Err(ConsWriteError::NotACons);
        }
        // Fast-path gate (L-1): `StoreWindows::itu_engaged != 0` implies this
        // heap is engaged, which implies `ENGAGED_ITU_HEAPS > 0` because
        // `set_itu_cons_engaged(true)` increments `ENGAGED_ITU_HEAPS` before
        // publishing `StoreWindows` and `set_itu_cons_engaged(false)` / `Drop`
        // reverses that order. Testing `ENGAGED_ITU_HEAPS == 0` with `Relaxed`
        // ordering therefore suffices with a single load and branch (avoiding
        // both a redundant hint load and an `LDAR` acquire barrier on aarch64):
        // - Same-thread program order guarantees an engaged heap sees >= 1.
        // - Cross-thread Green handoff is Release/Acquire synchronized, so a
        //   Green worker taking a World's baton/turn sees >= 1.
        // - Another thread on an unengaged World seeing 0 safely skips the sink;
        //   seeing >= 1 enters `prepare_in_store_slow` and verifies affinity
        //   plus authoritative `TaggedHeap::itu_cons_engaged_from_raw(heap)`.
        if ENGAGED_ITU_HEAPS.load(Ordering::Relaxed) == 0 {
            return Ok(Self {
                store,
                cell,
                slot,
                state: PermitState::Unwatched,
            });
        }
        Self::prepare_in_store_slow(store, cell, slot)
    }

    #[cold]
    #[inline(never)]
    fn prepare_in_store_slow(
        store: &'a StoreState,
        cell: TaggedValue,
        slot: ConsSlot,
    ) -> Result<Self, ConsWriteError> {
        let heap = store.heap.get();
        if heap.is_null() {
            abort_null_heap_while_engaged(cell);
        }
        // SAFETY: `heap` is live for the duration of `store` (C4 raw-place check).
        match unsafe { TaggedHeap::verify_cons_affinity_from_raw(heap, cell) } {
            Ok(_) => {}
            Err(ConsAffinityError::NotACons) => return Err(ConsWriteError::NotACons),
            Err(ConsAffinityError::ForeignHeap { expected }) => {
                abort_foreign_heap_while_engaged(expected, cell);
            }
        }
        // C1: decide engaged-vs-unengaged exclusively from authoritative
        // `TaggedHeap::itu_engaged` via raw place, never from the StoreWindows hint.
        if !unsafe { TaggedHeap::itu_cons_engaged_from_raw(heap) } {
            return Ok(Self {
                store,
                cell,
                slot,
                state: PermitState::Unwatched,
            });
        }
        let sink = unsafe { TaggedHeap::cons_write_sink_from_raw(heap) }
            .unwrap_or_else(|| abort_engaged_without_sink(cell));
        let cell_addr = cell.bits() & !TAG_MASK;
        let state = match unsafe { sink.prepare(cell_addr, slot) } {
            ConsPrepareDecision::Unwatched => PermitState::Unwatched,
            ConsPrepareDecision::Watched(route) => PermitState::Watched {
                sink,
                phase: WatchedPhase::Prepared(route),
            },
        };
        Ok(Self {
            store,
            cell,
            slot,
            state,
        })
    }

    #[cold]
    #[inline(never)]
    fn premark_watched(&mut self, cell_addr: usize) {
        if let PermitState::Watched { sink, phase } = &mut self.state
            && let WatchedPhase::Prepared(route) = *phase
        {
            // SAFETY: bound sink contract; `extern "C"` aborts on unwind.
            unsafe {
                match route {
                    ConsWriteRoute::Reserved(ticket) => sink.premark(cell_addr, self.slot, ticket),
                    ConsWriteRoute::Overflow => sink.bump_overflow(cell_addr, self.slot),
                }
            }
            *phase = WatchedPhase::Premarked(route);
        }
    }

    #[cold]
    #[inline(never)]
    fn publish_watched(&mut self, cell_addr: usize) {
        if let PermitState::Watched { sink, phase } = &mut self.state
            && let WatchedPhase::Stored(route) = *phase
        {
            // SAFETY: bound sink contract; `extern "C"` aborts on unwind.
            unsafe {
                match route {
                    ConsWriteRoute::Reserved(ticket) => sink.publish(cell_addr, self.slot, ticket),
                    ConsWriteRoute::Overflow => sink.complete_overflow(cell_addr, self.slot),
                }
            }
            *phase = WatchedPhase::Done;
        }
    }

    #[cold]
    #[inline(never)]
    fn drop_watched(&mut self) {
        if let PermitState::Watched { sink, phase } = &mut self.state {
            let cell_addr = self.cell.bits() & !TAG_MASK;
            match *phase {
                WatchedPhase::Prepared(ConsWriteRoute::Reserved(ticket))
                | WatchedPhase::Premarked(ConsWriteRoute::Reserved(ticket)) => {
                    // Pre-store abort/unwind: publish Cancel so no hole leaks.
                    unsafe { sink.cancel(ticket) };
                    *phase = WatchedPhase::Done;
                }
                WatchedPhase::Stored(ConsWriteRoute::Reserved(ticket)) => {
                    // Post-store unwind before publish: complete Ready.
                    unsafe { sink.publish(cell_addr, self.slot, ticket) };
                    *phase = WatchedPhase::Done;
                }
                WatchedPhase::Premarked(ConsWriteRoute::Overflow)
                | WatchedPhase::Stored(ConsWriteRoute::Overflow) => {
                    // L-e: close overflow writer interval once bump_overflow ran.
                    unsafe { sink.complete_overflow(cell_addr, self.slot) };
                    *phase = WatchedPhase::Done;
                }
                WatchedPhase::Prepared(ConsWriteRoute::Overflow) | WatchedPhase::Done => {}
            }
        }
    }

    #[inline(always)]
    fn transition_premarked_to_stored(&mut self) {
        if let PermitState::Watched { phase, .. } = &mut self.state
            && let WatchedPhase::Premarked(route) = *phase
        {
            *phase = WatchedPhase::Stored(route);
        }
    }

    /// Consume this permit: premark/overflow -> SATB/card + sole private
    /// Release store -> `Stored` -> mapped post-store -> publish.
    #[inline(always)]
    fn commit(mut self, value: TaggedValue) {
        let cell_addr = self.cell.bits() & !TAG_MASK;
        let is_watched = !matches!(self.state, PermitState::Unwatched);

        // 1. Premark or pre-store overflow bump (BEFORE live store).
        if is_watched {
            self.premark_watched(cell_addr);
        }

        // 2. Pre-store GC SATB/card barrier + SOLE private Release store.
        let (kind, slot_idx) = match self.slot {
            ConsSlot::Car => (HeapWriteKind::ConsCar, 0usize),
            ConsSlot::Cdr => (HeapWriteKind::ConsCdr, 1usize),
        };
        let hit_real_window =
            note_heap_slot_write_in_store(self.store, self.cell, kind, slot_idx, value);
        let owner = cell_addr as *const ConsCell;
        // SAFETY: `prepare_in_store` validated live Cons tag and heap affinity.
        unsafe {
            match self.slot {
                ConsSlot::Car => (*owner).car.store_atomic_private(value),
                ConsSlot::Cdr => (*owner).cdr_or_next.store_atomic_private(value),
            }
        }

        // L-d: transition to `Stored` immediately after the Release store,
        // BEFORE `note_mapped_cons_write_post_store`.
        self.transition_premarked_to_stored();

        #[cfg(test)]
        if POST_STORE_TEST_PANIC_HOOK.swap(false, Ordering::AcqRel) {
            panic!("injected post-store unwind before publish (L-d test)");
        }

        if hit_real_window {
            note_mapped_cons_write_post_store(self.cell);
        }

        // 3. Publish completion (AFTER live store).
        if is_watched {
            self.publish_watched(cell_addr);
            self.state = PermitState::Unwatched;
        }
    }

    /// Test-support entry for trybuild contract fixtures (H1).
    ///
    /// # Safety
    /// Caller must never `mem::forget` the returned permit and must not cross
    /// any poll, park, Lisp call, GC, heap (un)installation, or nested prepare
    /// before consuming or dropping it.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub unsafe fn prepare_in_store_for_test(
        store: &'a StoreState,
        cell: TaggedValue,
        slot: ConsSlot,
    ) -> Result<Self, ConsWriteError> {
        Self::prepare_in_store(store, cell, slot)
    }

    /// Test-support consumer for trybuild contract fixtures (H1).
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn commit_for_test(self, value: TaggedValue) {
        self.commit(value);
    }

    #[cfg(test)]
    pub(super) fn prepare_for_unit_test(
        store: &'a StoreState,
        cell: TaggedValue,
        slot: ConsSlot,
    ) -> Result<Self, ConsWriteError> {
        Self::prepare_in_store(store, cell, slot)
    }

    #[cfg(test)]
    pub(super) fn premark_for_unit_test(&mut self) {
        let cell_addr = self.cell.bits() & !TAG_MASK;
        self.premark_watched(cell_addr);
    }
}

#[cfg(test)]
static POST_STORE_TEST_PANIC_HOOK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(super) fn arm_post_store_test_panic_hook() {
    POST_STORE_TEST_PANIC_HOOK.store(true, Ordering::Release);
}

impl Drop for ConsWritePermit<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if !matches!(self.state, PermitState::Unwatched) {
            self.drop_watched();
        }
    }
}

/// Checked one-shot live cons store.
///
/// Validates `cell.is_cons()`, applies the collection `journal` policy,
/// reserves through the per-heap ITU sink when engaged, executes the GC
/// barrier + sole private Release store, and publishes completion inside one
/// non-polling, non-Lisp body.
///
/// When `ENGAGED_ITU_HEAPS == 0` (the default ITU-Off regime), this takes a
/// zero-permit inline fast path with one `Relaxed` load + branch, avoiding any
/// `ConsWritePermit` stack materialization or `Drop` glue so callers such as
/// `Vm::run_loop` and `builtin_setcar_values` inline the entire store.
/// Post-store drop guard for cons mutations that could alter a syntax-table
/// entry `(CODE+FLAGS . MATCHING-CHAR)` in place (`setcar` / `setcdr`),
/// matching `CategoryWatchedBumpGuard`'s post-store publication discipline.
struct SyntaxConsBumpGuard(bool);

impl Drop for SyntaxConsBumpGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.0 {
            crate::value::bump_syntax_cons_write_tick();
        }
    }
}

/// Post-store drop guard for external Lisp cons mutations (`setcar`/`setcdr`)
/// targeting a cons cell belonging to an exposed text-property interval plist.
/// Advances the exposed-plist mutation epoch AFTER the store completes so any
/// reader seeing the new epoch also observes the written value.
struct ExposedPlistWriteGuard(bool);

impl Drop for ExposedPlistWriteGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.0 {
            crate::tagged::gc::bump_exposed_plist_mutation_epoch();
        }
    }
}

/// Who issued a cons store, as the exposed-interval-plist epoch sees it.
///
/// Crate-private: only `TextPropertyTable`'s typed plist edits may claim
/// [`ConsWriteOrigin::TextPropertyTable`]; every public store is
/// [`ConsWriteOrigin::External`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsWriteOrigin {
    /// Lisp `setcar`/`setcdr`, the VM, or any Rust code outside the
    /// text-property table. A store into an exposed interval plist advances
    /// the exposed-plist mutation epoch.
    External,
    /// `TextPropertyTable`'s own plist edit (`put-text-property`,
    /// `remove-text-properties`, ...). It already advances `property_names`,
    /// `props_modified_tick` and `PlistRevisions::writes`, so it must not also
    /// advance the external epoch.
    TextPropertyTable,
}

#[inline(always)]
pub fn store_cons_slot<'a>(
    store: &'a StoreState,
    cell: TaggedValue,
    slot: ConsSlot,
    value: TaggedValue,
    journal: ConsJournalPolicy<'a>,
) -> Result<(), ConsWriteError> {
    store_cons_slot_from(store, cell, slot, value, journal, ConsWriteOrigin::External)
}

#[inline(always)]
pub(crate) fn store_cons_slot_from<'a>(
    store: &'a StoreState,
    cell: TaggedValue,
    slot: ConsSlot,
    value: TaggedValue,
    journal: ConsJournalPolicy<'a>,
    origin: ConsWriteOrigin,
) -> Result<(), ConsWriteError> {
    if !cell.is_cons() {
        return reject_non_cons_store(store, cell);
    }
    let owner = (cell.bits() & !TAG_MASK) as *const ConsCell;
    // SAFETY: `cell.is_cons()` was verified above on this mutator thread.
    // A syntax-table entry is `(FIXNUM . FIXNUM_OR_NIL)`, so:
    // - `setcar` can alter a syntax class/flags only when old or new `car` is a fixnum.
    // - `setcdr` can alter a matching char only when `car` is a fixnum and old or new
    //   `cdr` is a fixnum (proper-list `setcdr` never touches fixnum cdrs).
    let touches_syntax_cons = unsafe {
        match slot {
            ConsSlot::Car => (*owner).car.get().is_fixnum() || value.is_fixnum(),
            ConsSlot::Cdr => {
                (*owner).car.get().is_fixnum()
                    && ((*owner).cdr_or_next.get().is_fixnum() || value.is_fixnum())
            }
        }
    };
    let _syntax_bump = SyntaxConsBumpGuard(touches_syntax_cons);
    let touches_exposed_plist = match origin {
        ConsWriteOrigin::External => {
            crate::tagged::gc::external_cons_write_touches_exposed_plist(cell)
        }
        ConsWriteOrigin::TextPropertyTable => false,
    };
    let _exposed_plist_bump = ExposedPlistWriteGuard(touches_exposed_plist);
    match journal {
        ConsJournalPolicy::Record => {
            let _ = record_projected_write_in_store(store, cell, WriteProjection::Cons);
        }
        ConsJournalPolicy::CompiledUnobserved(proof) => {
            if !proof.matches(store, cell) {
                let _ = record_projected_write_in_store(store, cell, WriteProjection::Cons);
            }
        }
    }
    if ENGAGED_ITU_HEAPS.load(Ordering::Relaxed) == 0 {
        let (kind, slot_idx) = match slot {
            ConsSlot::Car => (HeapWriteKind::ConsCar, 0usize),
            ConsSlot::Cdr => (HeapWriteKind::ConsCdr, 1usize),
        };
        let hit_real_window = note_heap_slot_write_in_store(store, cell, kind, slot_idx, value);
        // SAFETY: `cell.is_cons()` was verified above; `ENGAGED_ITU_HEAPS == 0`
        // guarantees zero heaps in the process have active ITU cons watches.
        unsafe {
            match slot {
                ConsSlot::Car => (*owner).car.store_atomic_private(value),
                ConsSlot::Cdr => (*owner).cdr_or_next.store_atomic_private(value),
            }
        }
        if hit_real_window {
            note_mapped_cons_write_post_store(cell);
        }
        return Ok(());
    }
    store_cons_slot_engaged(store, cell, slot, value)
}

// Rejected setters retain the shared journal's conservative attempted-write
// history. The failed Cons projection records no pointer dependency and never
// enters the ITU sink or a GC/store barrier. An unobserved proof cannot match
// this owner: the classifier mints proofs only for Cons-tagged values.
#[cold]
#[inline(never)]
fn reject_non_cons_store(store: &StoreState, cell: TaggedValue) -> Result<(), ConsWriteError> {
    let _ = record_projected_write_in_store(store, cell, WriteProjection::Cons);
    Err(ConsWriteError::NotACons)
}

#[cold]
#[inline(never)]
fn store_cons_slot_engaged(
    store: &StoreState,
    cell: TaggedValue,
    slot: ConsSlot,
    value: TaggedValue,
) -> Result<(), ConsWriteError> {
    let permit = ConsWritePermit::prepare_in_store_slow(store, cell, slot)?;
    permit.commit(value);
    Ok(())
}
