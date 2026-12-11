//! Heap side of uninterned-symbol reclamation (`intern::reclaim`).
//!
//! GNU `sweep_symbols` frees every unmarked symbol that is not interned. A
//! full collection here condemns its unmarked collectable symbols; between
//! collections the World resets their obarray cells and the heap releases
//! their registry ids.

use super::*;
use crate::intern::{SymId, SymbolBirth};

/// Snapshot of one collectable uninterned symbol's obarray cell armed at GC
/// root-seeding time so its `(value, function, plist)` are traced conditionally
/// only when the symbol itself is reached (or cannot be condemned on this cycle).
#[derive(Clone, Copy, Debug)]
pub(crate) struct CollectableSymbolCellEphemeron {
    pub(crate) id: SymId,
    /// `Some(birth)` when `id` is a live collectable symbol born on this heap;
    /// `None` when `id` is foreign/pinned so its cell must be traced unconditionally.
    pub(crate) birth: Option<SymbolBirth>,
    pub(crate) value: TaggedValue,
    pub(crate) function: TaggedValue,
    pub(crate) plist: TaggedValue,
}

/// Per-heap reclamation state.
#[derive(Debug, Default)]
pub(super) struct SymbolReclaim {
    /// Registry birth sequence when the current cycle began.
    cycle_start: SymbolBirth,
    /// Unreached symbols the World has not released yet, paired with their
    /// birth sequence so post-activation census only subtracts post-activation
    /// releases.
    condemned: Vec<(SymId, SymbolBirth)>,
    /// Armed obarray cells of collectable uninterned symbols for the current GC
    /// cycle, drained by `mark_reached_collectable_symbol_cells` inside the
    /// stopped-world ephemeron/weak fixpoint loops.
    collectable_cell_ephemerons: Vec<CollectableSymbolCellEphemeron>,
    /// Obarray generations already armed during the current root-seeding pass,
    /// so multiple stopped mutators sharing one `Obarray` do not duplicate
    /// ephemeron entries while mutators with distinct `Obarray`s accumulate
    /// without overwriting one another.
    armed_collectable_obarray_gens: Vec<u64>,
    /// Symbols released so far, the reclaim side of this heap's
    /// `symbols-consed` count.
    released: u64,
    /// Registry birth watermark captured at World activation (for the
    /// `garbage-collect` runtime symbol census).
    activation_birth_watermark: Option<SymbolBirth>,
    /// Symbols born at or after `activation_birth_watermark` that this heap
    /// has released.
    released_after_activation: u64,
    /// True once `mark_reached_heap_only_symbol_names` has scanned this cycle's
    /// live `HeapOnly` symbols and pushed no interval children (so leaf strings
    /// cannot transitively mark any new symbols). Reset at cycle start and
    /// whenever ephemerons, doomed finalizers, or weak tables mark new objects.
    heap_only_scan_done: bool,
}

impl SymbolReclaim {
    /// Record the start-of-cycle birth sequence, with the symbol marks cleared.
    pub(super) fn begin_cycle(&mut self) {
        self.cycle_start = crate::intern::symbol_birth_watermark();
        self.collectable_cell_ephemerons.clear();
        self.armed_collectable_obarray_gens.clear();
        self.heap_only_scan_done = false;
    }

    /// Force a re-scan of live `HeapOnly` symbol names after additional marking
    /// (ephemerons, doomed finalizers, or weak hash tables) may have reached
    /// new uninterned symbols.
    #[inline]
    pub(super) fn invalidate_heap_only_scan(&mut self) {
        self.heap_only_scan_done = false;
    }
}

impl TaggedHeap {
    /// Clear armed collectable symbol cell ephemerons before a world-stopped
    /// root-seeding pass begins (start of cycle or concurrent-mark termination
    /// re-seed).
    #[doc(hidden)]
    pub fn clear_collectable_symbol_cell_ephemerons(&mut self) {
        self.symbol_reclaim.collectable_cell_ephemerons.clear();
        self.symbol_reclaim.armed_collectable_obarray_gens.clear();
    }

    /// Snapshot the obarray cells of all live collectable uninterned symbols
    /// as ephemerons for the current GC cycle. Appends without clearing so
    /// multiple stopped mutators with distinct obarrays accumulate cleanly
    /// within one root-seeding pass, deduplicating by `obarray.generation()`.
    /// O(1) no-op when `obarray` has no collectable uninterned symbol cells.
    #[doc(hidden)]
    pub fn arm_collectable_symbol_cell_ephemerons(&mut self, obarray: &crate::symbol::Obarray) {
        if !obarray.has_collectable_cells() {
            return;
        }
        let obarray_gen = obarray.generation();
        if self
            .symbol_reclaim
            .armed_collectable_obarray_gens
            .contains(&obarray_gen)
        {
            return;
        }
        self.symbol_reclaim
            .armed_collectable_obarray_gens
            .push(obarray_gen);
        let heap_id = self.tagged_heap_identity();
        obarray.collect_collectable_cell_ephemerons(
            heap_id,
            &self.symbol_reclaim.condemned,
            &mut self.symbol_reclaim.collectable_cell_ephemerons,
        );
    }

    /// Mark every collectable symbol born on this heap that was pinned
    /// permanent while this cycle may have been in flight
    /// (`BirthState::PinnedAwaitingBirthScan`).
    ///
    /// Runs once at the start of `finish_stopped_mark_adapters` under
    /// `reclaim_lock`, before the ephemeron and weak-table fixpoints run, so
    /// both `mark_reached_collectable_symbol_cells` and
    /// `mark_reached_heap_only_symbol_names` preserve the pinned symbol's
    /// cell and name through the single existing `marked_symbols` rule.
    pub(super) fn mark_pending_pinned_symbols_for_cycle(
        &mut self,
        reclaim_lock: &crate::intern::SymbolReclaimLock,
    ) {
        let heap_id = self.tagged_heap_identity();
        reclaim_lock.visit_pending_pinned_for_gc(heap_id, |id| {
            self.marked_symbols.insert(id);
        });
    }

    /// Trace `(value, function, plist)` of every armed collectable uninterned
    /// symbol cell whose `SymId` has been reached (or cannot be condemned on
    /// this cycle, including when symbol condemnation contended on the global
    /// registry lock). Removes traced entries so each reached cell is traced
    /// once and chains `s1 -> closure -> s2` converge in the joint ephemeron
    /// fixpoint before weak sweep, while unreachable self-referencing gensym
    /// cycles stay unmarked and are reclaimed in the same GC cycle
    /// (GNU `alloc.c:6997`).
    pub(super) fn mark_reached_collectable_symbol_cells(&mut self, keep_all: bool) -> bool {
        if self.symbol_reclaim.collectable_cell_ephemerons.is_empty() {
            return false;
        }
        let cycle_start = self.symbol_reclaim.cycle_start;
        let keep_all = keep_all || self.is_minor_collection() || self.is_partition_first_cycle();
        let mut remaining = std::mem::take(&mut self.symbol_reclaim.collectable_cell_ephemerons);
        let mut marked = false;
        remaining.retain(|entry| {
            let reached = keep_all
                || entry.birth.is_none_or(|birth| birth >= cycle_start)
                || self.marked_symbols.contains(entry.id);
            if reached {
                if entry.value != TaggedValue::UNBOUND {
                    self.mark_or_push_child(entry.value, "collectable-symbol-value");
                }
                if !entry.function.is_nil() {
                    self.mark_or_push_child(entry.function, "collectable-symbol-function");
                }
                if !entry.plist.is_nil() {
                    self.mark_or_push_child(entry.plist, "collectable-symbol-plist");
                }
                marked = true;
                false
            } else {
                true
            }
        });
        self.symbol_reclaim.collectable_cell_ephemerons = remaining;
        marked
    }

    /// Mark `StringObj` names of live `SymbolNameOrigin::HeapOnly` collectable
    /// uninterned symbols belonging to this heap.
    ///
    /// Runs inside the stopped-world ephemeron and weak-table fixpoint loops
    /// before sweep so reachable uninterned symbols keep their name strings
    /// (and any text-property intervals attached to those strings) alive,
    /// while unreachable uninterned symbols free their name strings in the
    /// same GC cycle. When `reclaim_lock.keep_all()` is true (minor, first
    /// partition, or contended registry lock), every live `HeapOnly` name of
    /// this heap is marked inside the ordinary fixpoint before weak sweep.
    ///
    /// Plain strings without text-property intervals are marked directly in
    /// place without gray-queue traffic; when zero interval children are
    /// pushed, `heap_only_scan_done` latches `true` so subsequent fixpoint
    /// checks in the same cycle skip the registry scan in O(1). Returns `true`
    /// only when new child work was pushed onto the gray queue.
    pub(super) fn mark_reached_heap_only_symbol_names(
        &mut self,
        reclaim_lock: &crate::intern::SymbolReclaimLock,
    ) -> bool {
        if self.symbol_reclaim.heap_only_scan_done
            || crate::intern::live_heap_only_symbol_count() == 0
        {
            return false;
        }
        let heap_id = self.tagged_heap_identity();
        let cycle_start = self.symbol_reclaim.cycle_start;
        let keep_all = reclaim_lock.keep_all()
            || self.is_minor_collection()
            || self.is_partition_first_cycle();
        let mut pushed_children = false;
        reclaim_lock.visit_heap_only_names(heap_id, |id, birth, name_val| {
            if keep_all || birth >= cycle_start || self.marked_symbols.contains(id) {
                self.debug_assert_heap_tag_matches_header(name_val, "heap-only-symbol-name");
                if self.mark_string_value(name_val) {
                    pushed_children = true;
                }
            }
        });
        if !pushed_children {
            self.symbol_reclaim.heap_only_scan_done = true;
        }
        pushed_children
    }

    /// Condemn the collectable uninterned symbols this cycle left unmarked
    /// through the `reclaim_lock` already acquired at the start of
    /// `finish_stopped_mark_adapters`.
    ///
    /// When `reclaim_lock` is `KeepAll` (minor, first partition cycle, or
    /// contended registry lock), this condemns nothing — every collectable
    /// symbol cell and `HeapOnly` name of this heap was already preserved in
    /// the ordinary ephemeron/weak fixpoint before weak sweep ran.
    pub(super) fn condemn_unreached_uninterned_symbols(
        &mut self,
        reclaim_lock: &mut crate::intern::SymbolReclaimLock,
    ) {
        if !reclaim_lock.keep_all()
            && !self.is_minor_collection()
            && !self.is_partition_first_cycle()
        {
            let marked = &self.marked_symbols;
            let condemned = reclaim_lock.condemn_unmarked(
                self.tagged_heap_identity(),
                self.symbol_reclaim.cycle_start,
                |id| marked.contains(id),
            );
            self.symbol_reclaim.condemned.extend(condemned);
        }
        self.clear_collectable_symbol_cell_ephemerons();
    }

    /// Release the symbols completed cycles condemned, returning how many.
    ///
    /// Delegates to [`Self::release_unreached_symbols_with_qsbr`] with no
    /// participant handle (single-owner inline fast path when zero participants
    /// are registered on [`Self::reclaim`], otherwise deferred via G6 QSBR
    /// orphan reclamation).
    #[doc(hidden)]
    pub fn release_unreached_symbols(&mut self, release_cell: impl FnMut(SymId) -> bool) -> usize {
        self.release_unreached_symbols_with_qsbr(None, release_cell)
    }

    /// Release the symbols completed cycles condemned, gating registry
    /// free-list reuse on G6 QSBR (`ReclaimRegistry`).
    ///
    /// RELEASE_CELL empties the World's obarray cell and side-table
    /// attachments of one symbol and says whether it could; a symbol it
    /// refuses is restored to `Live` + `Permanent` so its obarray cell never
    /// points at a `Condemned` slot. Does nothing while a concurrent mark runs:
    /// its collector thread reads the cells a release resets.
    ///
    /// With a participant handle (`participant.is_some()`), G6 R1a returns the
    /// released ids inline when `registered_count <= 1` and no concurrent mark
    /// is active; without a participant handle (`retire_detached_or_inline`),
    /// it frees inline when `registered_count == 0` and no concurrent mark is
    /// active, and otherwise defers return until every registered participant
    /// passes a quiescent epoch.
    #[doc(hidden)]
    pub fn release_unreached_symbols_with_qsbr(
        &mut self,
        participant: Option<&mut qsbr_reclaim::ReclaimParticipant>,
        mut release_cell: impl FnMut(SymId) -> bool,
    ) -> usize {
        if self.concurrent_mark_running() || self.symbol_reclaim.condemned.is_empty() {
            return 0;
        }
        let condemned = std::mem::take(&mut self.symbol_reclaim.condemned);
        let mut accepted = Vec::with_capacity(condemned.len());
        let mut refused = Vec::new();
        for (id, birth) in condemned {
            if release_cell(id) {
                accepted.push((id, birth));
            } else {
                refused.push(id);
            }
        }
        if !refused.is_empty() {
            crate::intern::restore_refused_condemned_symbols(&refused);
        }
        let ids: Vec<SymId> = accepted.iter().map(|&(id, _)| id).collect();
        let released = crate::intern::release_unreached_slots(self.tagged_heap_identity(), &ids);
        let count = released.len();
        if count > 0 {
            self.symbol_reclaim.released += count as u64;
            if let Some(wm) = self.symbol_reclaim.activation_birth_watermark {
                // `released` is an ordered subsequence of `accepted` (O(N)).
                let mut post_activation = 0u64;
                let mut ri = 0usize;
                for &(id, birth) in &accepted {
                    if ri < released.len() && released[ri] == id {
                        ri += 1;
                        if birth >= wm {
                            post_activation += 1;
                        }
                    }
                }
                self.symbol_reclaim.released_after_activation += post_activation;
            }
            retire_released_symbol_ids_via_qsbr(&self.reclaim, participant, released);
        }
        count
    }

    /// Record the current symbol birth watermark at World activation so later
    /// releases of pre-activation symbols do not distort post-activation
    /// runtime symbol counts in `garbage-collect`.
    #[doc(hidden)]
    pub fn mark_symbol_census_activation(&mut self) {
        self.symbol_reclaim.activation_birth_watermark =
            Some(crate::intern::symbol_birth_watermark());
        self.symbol_reclaim.released_after_activation = 0;
    }

    /// Symbols born at or after World activation that this heap has released.
    #[doc(hidden)]
    pub fn released_symbols_after_activation(&self) -> u64 {
        self.symbol_reclaim.released_after_activation
    }

    /// Symbols this heap has released, for the `garbage-collect` census.
    #[doc(hidden)]
    pub fn released_symbol_count(&self) -> u64 {
        self.symbol_reclaim.released
    }

    #[cfg(test)]
    pub(crate) fn is_value_marked_for_test(&self, value: TaggedValue) -> bool {
        self.is_value_marked(value)
    }

    #[cfg(test)]
    pub(crate) fn mark_all_for_test(&mut self) {
        self.mark_all();
    }

    #[cfg(test)]
    pub(crate) fn verify_marked_objects_owned_for_test(&self) -> usize {
        self.verify_marked_objects_owned()
    }
}

/// Drop callback invoked by G6 QSBR once all registered participants have
/// passed the retirement epoch (or inline under R1a single-owner fast path).
///
/// # Safety
/// `ptr` must have been produced by `Box::into_raw(Box::new(Vec::<SymId>::...))`.
unsafe fn return_symbol_ids_after_qsbr(ptr: *mut u8) {
    // SAFETY: allocated with `Box::into_raw(Box::new(released))` below.
    let ids = unsafe { Box::from_raw(ptr.cast::<Vec<SymId>>()) };
    crate::intern::return_released_ids_to_free_list(&ids);
}

fn retire_released_symbol_ids_via_qsbr(
    reclaim: &std::sync::Arc<qsbr_reclaim::ReclaimRegistry>,
    participant: Option<&mut qsbr_reclaim::ReclaimParticipant>,
    released: Vec<SymId>,
) {
    let bytes = released.len().saturating_mul(std::mem::size_of::<SymId>());
    let raw = Box::into_raw(Box::new(released)).cast::<u8>();
    if let Some(participant) = participant
        && let Ok(mut reservation) = participant.try_reserve_retire(1)
    {
        // SAFETY: `raw` transfers exclusive ownership of the boxed `Vec<SymId>`
        // batch; `return_symbol_ids_after_qsbr` touches only the process-global
        // symbol registry (no TLS or evaluator state) and contains no traced
        // heap `TaggedValue` pointers (`ByteOnly`, `TraceLease::None`).
        unsafe {
            let _ = reservation.finish_publish_retire(
                None,
                raw,
                return_symbol_ids_after_qsbr,
                bytes,
                qsbr_reclaim::BackingTraceKind::ByteOnly,
                qsbr_reclaim::TraceLease::None,
                true,
            );
        }
        return;
    }
    // SAFETY: same ownership and `Send`-safety invariants as above.
    unsafe {
        let _ = reclaim.retire_detached_or_inline(raw, return_symbol_ids_after_qsbr, bytes);
    }
}
