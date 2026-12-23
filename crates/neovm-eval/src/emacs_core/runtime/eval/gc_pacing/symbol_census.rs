//! GNU's last-sweep symbol count, independent of the process interner span.
//!
//! GNU's fixed `lispsym` array comes from DEFSYM declarations; native function
//! and variable initialization interns ordinary symbols (make-docfile.c
//! 744-790, 880-895; lread.c 5225-5294). Neo's fixed equivalent is its constructor
//! seed prefix. Reconstruction/activation interns belong to the image baseline.
//!
//! GNU's `total_symbols` counts the symbols that survived `sweep_symbols`.
//! Neo counts runtime births minus the uninterned symbols its collections
//! released (`release_unreached_uninterned_symbols`).

use super::super::*;
use neovm_value::tagged::gc::MemoryUseCountSlot;

const SEED_SYMBOL_COUNT: usize =
    neovm_value::intern::FIRST_WELL_KNOWN_SYM_ID as usize + neovm_value::intern::WellKnown::COUNT;

/// Accessor-owned state in the boxed World, without moving Context/JIT fields.
#[derive(Debug)]
pub(crate) struct SymbolGcCensus {
    activation_births: Option<u64>,
    last_gc_symbols: usize,
}

impl Default for SymbolGcCensus {
    fn default() -> Self {
        Self {
            activation_births: None,
            last_gc_symbols: SEED_SYMBOL_COUNT,
        }
    }
}

impl Context {
    /// Total symbol births observed by this World so far.
    fn symbol_births(&self) -> u64 {
        Value::memory_use_counts_snapshot()[MemoryUseCountSlot::Symbols as usize] as u64
    }

    /// Release the uninterned symbols completed collections found
    /// unreachable: empty each one's obarray cell, evict World-side caches and
    /// attachments keyed by its `SymId`, then retire its id to the registry
    /// free list through G6 QSBR. A cell holding state outside the traced Lisp
    /// values keeps its symbol.
    pub(crate) fn release_unreached_uninterned_symbols(&mut self) {
        // Drain any previously QSBR-deferred symbol batches (or orphans) whose
        // grace period has now elapsed at this clean between-collections
        // safepoint before processing the current batch.
        if let Some(participant) = self.reclaim_participant.as_deref_mut()
            && (!participant.retire_bag().is_empty()
                || self.tagged_heap.reclaim_registry().orphan_count() > 0)
        {
            // SAFETY: called between collections outside L2-L6 locks with zero
            // raw backing pointers live in caller frames.
            let mut sp = unsafe {
                neovm_value::tagged::gc::QsbrSafepointScope::assume_no_live_backing_ptrs()
            };
            let _ = participant.try_advance_and_reclaim_at_safepoint(&mut sp);
        }
        let obarray = &mut self.obarray;
        let watchers = &mut self.watchers;
        let named_call_cache = &mut self.named_call_cache;
        let form_head_cache = &self.form_head_cache;
        let symbol_bytecode_call_cache = &mut self.symbol_bytecode_call_cache;
        let participant = self.reclaim_participant.as_deref_mut();
        self.tagged_heap
            .release_unreached_symbols_with_qsbr(participant, |id| {
                if !obarray.release_unreached_symbol(id) {
                    return false;
                }
                watchers.clear_watchers(id);
                // Evict every per-Context direct-mapped symbol dispatch cache
                // uniformly so stale entries (including void/nil entries where
                // clearing the symbol did not bump `function_epoch`) can never
                // survive `SymId` retirement or recycling.
                named_call_cache.evict(id);
                form_head_cache.evict(id);
                symbol_bytecode_call_cache.evict(id);
                #[cfg(feature = "jit")]
                crate::emacs_core::jit::cache::evict_released_symbol(id);
                neovm_value::symbol::SymbolPropertyRevision::evict(id);
                true
            });
    }

    /// Exclude image reconstruction and all native activation, including the
    /// late subr/fringe registrations after the fresh inner constructor.
    pub(crate) fn capture_gc_symbol_census_after_activation(&mut self) {
        let births = self.symbol_births();
        self.tagged_heap.mark_symbol_census_activation();
        let census = &mut self.global_state_mut().gc_symbol_census;
        census.activation_births = Some(births);
        census.last_gc_symbols = SEED_SYMBOL_COUNT;
        // An activated World can return a stats list before its first new
        // sweep. Seed a snapshot with the same image-exclusion definition.
        self.tagged_heap.request_gc_object_counts();
        self.tagged_heap
            .publish_gc_object_counts_if_requested(SEED_SYMBOL_COUNT);
    }

    /// Publish after sweep and before finalizers/post-gc-hook. Their symbol
    /// allocations belong to the next collection's gcstat, as in GNU.
    pub(crate) fn refresh_gc_symbol_census_after_collection(&mut self) {
        self.release_unreached_uninterned_symbols();
        let births = self.symbol_births();
        let released_after_activation = self.tagged_heap.released_symbols_after_activation();
        let census = &mut self.global_state_mut().gc_symbol_census;
        let Some(activation_births) = census.activation_births else {
            return;
        };
        // Only releases of symbols born at or after activation offset
        // post-activation runtime births; releasing a pre-activation symbol
        // cannot swallow subsequent runtime births. Use `saturating_sub`
        // because thread-local `MemoryUseCountSlot::Symbols` deltas can be
        // lower after a Context migrates across OS threads.
        let post_activation_births = births.saturating_sub(activation_births);
        let runtime =
            usize::try_from(post_activation_births.saturating_sub(released_after_activation))
                .unwrap_or(usize::MAX);
        census.last_gc_symbols = SEED_SYMBOL_COUNT.saturating_add(runtime);
    }

    /// GNU's percentage census includes its fixed symbol array and symbols
    /// outside the image. Use Neo's actual symbol representation size.
    #[inline]
    pub(crate) fn gc_cons_percentage_live_bytes(&self) -> usize {
        self.tagged_heap.live_bytes().saturating_add(
            self.gc_symbols_used()
                .saturating_mul(neovm_value::symbol::LISP_SYMBOL_SIZE),
        )
    }

    #[inline]
    pub(crate) fn gc_symbols_used(&self) -> usize {
        self.global_state().gc_symbol_census.last_gc_symbols
    }
}

#[cfg(test)]
#[path = "tests/symbol_census_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/percentage_census_test.rs"]
mod percentage_tests;
