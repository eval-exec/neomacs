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
    /// Unreached symbols the World has not released yet.
    condemned: Vec<SymId>,
    /// Symbols released so far, the reclaim side of this heap's
    /// `symbols-consed` count.
    released: u64,
}

impl SymbolReclaim {
    /// Record the start-of-cycle birth sequence, with the symbol marks cleared.
    pub(super) fn begin_cycle(&mut self) {
        self.cycle_start = crate::intern::symbol_birth_watermark();
    }
}

impl TaggedHeap {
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
    /// RELEASE_CELL empties the World's obarray cell of one symbol and says
    /// whether it could; a symbol it refuses stays allocated for the process.
    /// The released ids return to the registry's free list, so the cells
    /// must be empty before this returns. Does nothing while a concurrent
    /// mark runs: its collector thread reads the cells a release resets.
    #[doc(hidden)]
    pub fn release_unreached_symbols(
        &mut self,
        mut release_cell: impl FnMut(SymId) -> bool,
    ) -> usize {
        if self.concurrent_mark_running() || self.symbol_reclaim.condemned.is_empty() {
            return 0;
        }
        let mut released = std::mem::take(&mut self.symbol_reclaim.condemned);
        released.retain(|&id| release_cell(id));
        crate::intern::release_unreached_symbols(self.tagged_heap_identity(), &released);
        self.symbol_reclaim.released += released.len() as u64;
        released.len()
    }

    /// Symbols this heap has released, for the `garbage-collect` census.
    #[doc(hidden)]
    pub fn released_symbol_count(&self) -> u64 {
        self.symbol_reclaim.released
    }
}
