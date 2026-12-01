//! Per-cycle collector time for one heap.
//!
//! GNU keeps one process-wide `gc_elapsed` and sets `gc-elapsed` to that
//! running total (`alloc.c`). This bank is the scratch for the cycle in
//! progress. Every Context of the heap adds its slice here. The call that
//! completes the cycle takes the sum and publishes it once. The next cycle
//! starts at zero.

use std::ptr::NonNull;

use super::super::header::FloatObj;
use super::super::value::TaggedValue;

/// Time banked for the collection that has not been published yet, plus the
/// context-root seed scratch for `NEOVM_GC_TRACE` and the pre-allocated
/// `gc-elapsed` float slot reserved when a split (concurrent/incremental)
/// cycle starts.
///
/// The seed words and reserved float ride this trailing bank so the facade
/// struct stays at its line ceiling and no pinned `TaggedHeap` offset moves.
/// `take` publishes only the elapsed duration. A later cycle's seed does not
/// rewrite the microseconds already frozen for a deferred sweep line.
#[derive(Default)]
pub(crate) struct GcCycleTimeBank {
    elapsed: std::time::Duration,
    context_seed_us: u64,
    sweep_context_seed_us: u64,
    /// Unexposed `FloatObj` reserved when a split GC cycle begins so its
    /// `memory-use-counts` float charge happens at cycle start (matching GNU's
    /// synchronous `garbage_collect` boundary) rather than at a timing-dependent
    /// later safepoint when the cycle finishes.
    pending_gc_elapsed_float: Option<NonNull<FloatObj>>,
}

impl GcCycleTimeBank {
    /// Add one Context's slice to the shared bank.
    pub(crate) fn bank(&mut self, slice: std::time::Duration) {
        self.elapsed += slice;
    }

    /// Take the bank. The caller publishes it. The next cycle starts at zero.
    pub(crate) fn take(&mut self) -> std::time::Duration {
        std::mem::take(&mut self.elapsed)
    }

    /// Time banked for the cycle in progress.
    pub(crate) fn peek(&self) -> std::time::Duration {
        self.elapsed
    }

    /// Store the unexposed `FloatObj` reserved at split-cycle start.
    pub(crate) fn set_pending_gc_elapsed_float(&mut self, ptr: NonNull<FloatObj>) {
        self.pending_gc_elapsed_float = Some(ptr);
    }

    /// Take the reserved `FloatObj` to fill and publish at cycle completion.
    pub(crate) fn take_pending_gc_elapsed_float(&mut self) -> Option<NonNull<FloatObj>> {
        self.pending_gc_elapsed_float.take()
    }

    /// Discard any reserved `FloatObj` (e.g. drained cycle replaced by explicit GC
    /// or `gc-elapsed` rebound to a non-float).
    pub(crate) fn discard_pending_gc_elapsed_float(&mut self) {
        self.pending_gc_elapsed_float = None;
    }

    /// Root view of the reserved `FloatObj` for `seed_internal_runtime_roots`.
    pub(crate) fn pending_gc_elapsed_float_value(&self) -> Option<TaggedValue> {
        self.pending_gc_elapsed_float.map(|ptr| {
            // SAFETY: `ptr` was allocated from this heap's non-moving `float_arena`
            // via `take_float_slot()` and remains live while held here.
            unsafe { TaggedValue::from_float_ptr(ptr.as_ptr()) }
        })
    }

    /// Record one context-root seed (`seed_all_context_roots` total).
    pub(crate) fn note_context_seed(&mut self, us: u64) {
        self.context_seed_us = us;
    }

    /// Freeze the seed for the incremental line before a later seed can land.
    pub(crate) fn snapshot_context_seed(&mut self) {
        self.sweep_context_seed_us = self.context_seed_us;
    }

    pub(crate) fn context_seed_us(&self) -> u64 {
        self.context_seed_us
    }

    pub(crate) fn sweep_context_seed_us(&self) -> u64 {
        self.sweep_context_seed_us
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_snapshot_keeps_the_seed_that_armed_it() {
        let mut bank = GcCycleTimeBank::default();
        bank.note_context_seed(528);
        bank.snapshot_context_seed();
        bank.note_context_seed(11);
        assert_eq!(bank.context_seed_us(), 11);
        assert_eq!(bank.sweep_context_seed_us(), 528);
        assert_eq!(bank.take(), std::time::Duration::ZERO);
        assert_eq!(bank.sweep_context_seed_us(), 528);
        assert_eq!(bank.peek(), std::time::Duration::ZERO);
    }
}
