//! Heap side of uninterned-symbol reclamation (`intern::reclaim`).
//!
//! GNU `sweep_symbols` frees every unmarked symbol that is not interned. A
//! full collection here condemns its unmarked collectable symbols; between
//! collections the World resets their obarray cells and the heap releases
//! their registry ids.

use super::*;
use crate::intern::{SymId, SymbolBirth};

/// Per-heap reclamation state.
#[derive(Debug, Default)]
pub(super) struct SymbolReclaim {
    /// Registry birth sequence when the current cycle began.
    cycle_start: SymbolBirth,
    /// Unreached symbols the World has not released yet, paired with their
    /// birth sequence so post-activation census only subtracts post-activation
    /// releases.
    condemned: Vec<(SymId, SymbolBirth)>,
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
    /// Mark `StringObj` names of live `SymbolNameOrigin::HeapOnly` collectable
    /// uninterned symbols belonging to this heap.
    ///
    /// Runs inside the stopped-world ephemeron and weak-table fixpoint loops
    /// before sweep so reachable uninterned symbols keep their name strings
    /// (and any text-property intervals attached to those strings) alive,
    /// while unreachable uninterned symbols free their name strings in the
    /// same GC cycle.
    ///
    /// Plain strings without text-property intervals are marked directly in
    /// place without gray-queue traffic; when zero interval children are
    /// pushed, `heap_only_scan_done` latches `true` so subsequent fixpoint
    /// checks in the same cycle skip the registry scan in O(1). Returns `true`
    /// only when new child work was pushed onto the gray queue.
    pub(super) fn mark_reached_heap_only_symbol_names(&mut self) -> bool {
        if self.symbol_reclaim.heap_only_scan_done
            || crate::intern::live_heap_only_symbol_count() == 0
        {
            return false;
        }
        let heap_id = self.tagged_heap_identity();
        let cycle_start = self.symbol_reclaim.cycle_start;
        let keep_all = self.is_minor_collection() || self.is_partition_first_cycle();
        let mut pushed_children = false;
        crate::intern::visit_heap_only_symbol_names(heap_id, |id, birth, name_val| {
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

    /// Condemn the collectable uninterned symbols this cycle left unmarked.
    ///
    /// Only a full collection marks every symbol reference (`is_value_marked`
    /// keeps all symbols on minors). The first partition cycle does not trace
    /// the image's interior the way later cycles rely on, so it reclaims
    /// nothing; later full cycles re-scan every mutated image owner.
    pub(super) fn condemn_unreached_uninterned_symbols(&mut self) {
        if self.is_minor_collection() || self.is_partition_first_cycle() {
            return;
        }
        let marked = &self.marked_symbols;
        let condemned = crate::intern::condemn_unmarked_symbols(
            self.tagged_heap_identity(),
            self.symbol_reclaim.cycle_start,
            |id| marked.contains(id),
        );
        self.symbol_reclaim.condemned.extend(condemned);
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
    /// refuses stays allocated for the process. Does nothing while a
    /// concurrent mark runs: its collector thread reads the cells a release
    /// resets.
    ///
    /// On the single-owner fast path (`registered_count <= 1` and no active
    /// concurrent mark), G6 R1a returns the released ids to the registry free
    /// list inline. When parallel owners or `ExportEpochPin` readers are
    /// active, G6 defers returning those ids to the free list until every
    /// registered participant has passed a quiescent epoch.
    #[doc(hidden)]
    pub fn release_unreached_symbols_with_qsbr(
        &mut self,
        participant: Option<&mut qsbr_reclaim::ReclaimParticipant>,
        mut release_cell: impl FnMut(SymId) -> bool,
    ) -> usize {
        if self.concurrent_mark_running() || self.symbol_reclaim.condemned.is_empty() {
            return 0;
        }
        let mut condemned = std::mem::take(&mut self.symbol_reclaim.condemned);
        condemned.retain(|&(id, _)| release_cell(id));
        let ids: Vec<SymId> = condemned.iter().map(|&(id, _)| id).collect();
        let released = crate::intern::release_unreached_slots(self.tagged_heap_identity(), &ids);
        let count = released.len();
        if count > 0 {
            self.symbol_reclaim.released += count as u64;
            if let Some(wm) = self.symbol_reclaim.activation_birth_watermark {
                // `released` is an ordered subsequence of `condemned` (O(N)).
                let mut post_activation = 0u64;
                let mut ri = 0usize;
                for &(id, birth) in &condemned {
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
