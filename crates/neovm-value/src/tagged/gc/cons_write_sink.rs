//! Per-heap ITU cons-write binding, engagement, and cons ownership checks.
//!
//! Keep this domain implementation outside the `TaggedHeap` layout facade.

use super::{ChunkClass, ConsBlock, ConsCell, HeapIdentity, TaggedHeap, TaggedValue};
use std::sync::atomic::Ordering;

impl TaggedHeap {
    /// Bind the immutable per-heap ITU cons-write sink once in
    /// `WorldStorageBuilder::build` before any live watches exist (H2, N8).
    ///
    /// Re-installing the exact same binding returns `Ok(HookInstallStatus::AlreadyInstalled)`.
    /// A mismatched `HeapIdentity` or a different binding fails closed without replacing
    /// the existing sink.
    ///
    /// # Safety
    /// - `sink`'s context pointer must address a `Sync` World-scoped `WorldItuWriteState`
    ///   allocation whose watch tables and `Pending` words outlive this `TaggedHeap`.
    /// - Every callback in `sink`'s vtable (`unsafe extern "C" fn`) must obey the B5
    ///   no-alloc/no-poll/no-park/no-L1 contract and use shared provenance only.
    #[must_use = "handle a conflicting or mismatched per-heap cons-write sink installation"]
    pub unsafe fn install_cons_write_sink(
        &mut self,
        sink: crate::tagged::cons_cell::sink::ConsWriteSink,
    ) -> Result<
        crate::value::hook_publication::HookInstallStatus,
        crate::tagged::cons_cell::sink::ConsWriteSinkInstallError,
    > {
        use crate::tagged::cons_cell::sink::{BoundConsWriteSink, ConsWriteSinkInstallError};
        use crate::value::hook_publication::HookInstallStatus;
        if sink.heap_identity() != self.identity {
            return Err(ConsWriteSinkInstallError::HeapIdentityMismatch {
                heap: self.identity,
                sink: sink.heap_identity(),
            });
        }
        if let Some(&existing) = self.cons_write_sink.get() {
            if sink.same_binding(existing) {
                return Ok(HookInstallStatus::AlreadyInstalled);
            }
            return Err(ConsWriteSinkInstallError::AlreadyBoundDifferent);
        }
        let bound = BoundConsWriteSink::from_validated(sink);
        match self.cons_write_sink.set(bound) {
            Ok(()) => Ok(HookInstallStatus::Installed),
            Err(_) => {
                if self
                    .cons_write_sink
                    .get()
                    .is_some_and(|&existing| sink.same_binding(existing))
                {
                    Ok(HookInstallStatus::AlreadyInstalled)
                } else {
                    Err(ConsWriteSinkInstallError::AlreadyBoundDifferent)
                }
            }
        }
    }

    /// Engage or disengage ITU cons-write tracking on this heap (C1, C4, M1, M2).
    ///
    /// Idempotent when `engaged` matches the current state. Returns
    /// `Err(ConsEngageError::SinkNotInstalled)` if attempting to engage an
    /// unbound heap. On transition, updates `ENGAGED_ITU_HEAPS`, `self.itu_engaged`,
    /// `StoreWindows::itu_engaged`, and republishes the compiled-only barrier window
    /// before the first watch becomes observable.
    ///
    /// # Safety
    /// - Caller holds exclusive executing-mutator / World-turn authority over this
    ///   `TaggedHeap` (same contract as `publish_barrier_window`), with no concurrent
    ///   reader or writer of its compiled barrier window or `StoreWindows`.
    /// - When `engaged == true`, this heap's bound `WorldItuWriteState` and its
    ///   World-owned watch tables / `Pending` words are initialized and remain live
    ///   until `TaggedHeap` drops or `set_itu_cons_engaged(false)` completes.
    pub unsafe fn set_itu_cons_engaged(
        &mut self,
        engaged: bool,
    ) -> Result<(), crate::tagged::cons_cell::sink::ConsEngageError> {
        use crate::tagged::cons_cell::sink::{ConsEngageError, ENGAGED_ITU_HEAPS};
        if engaged && self.cons_write_sink.get().is_none() {
            return Err(ConsEngageError::SinkNotInstalled);
        }
        let prev = self.itu_engaged.get() != 0;
        if prev == engaged {
            return Ok(());
        }
        if engaged {
            ENGAGED_ITU_HEAPS.fetch_add(1, Ordering::AcqRel);
            self.itu_engaged.set(1);
        } else {
            self.itu_engaged.set(0);
            ENGAGED_ITU_HEAPS.fetch_sub(1, Ordering::AcqRel);
        }
        // SAFETY: caller upholds the executing-mutator contract above.
        unsafe { self.publish_barrier_window() };
        Ok(())
    }

    /// Whether ITU cons-write tracking is currently engaged on this heap.
    #[inline(always)]
    pub fn is_itu_cons_engaged(&self) -> bool {
        self.itu_engaged.get() != 0
    }

    /// Validate that `cell` is a live cons cell owned by this heap (owned cons
    /// block or mapped pdump cons range) and return its checked `HeapIdentity`.
    pub fn verify_cons_affinity(
        &self,
        cell: TaggedValue,
    ) -> Result<HeapIdentity, crate::tagged::cons_cell::sink::ConsAffinityError> {
        // SAFETY: `self` is a valid shared reference to a live `TaggedHeap`.
        unsafe { Self::verify_cons_affinity_from_raw(self as *const Self, cell) }
    }

    /// Raw-place lookup of the authoritative per-heap engaged flag (C1, L3, value-gc C4).
    ///
    /// # Safety
    /// `heap` must point to a live `TaggedHeap` installed on the calling mutator thread.
    #[inline(always)]
    pub(in crate::tagged) unsafe fn itu_cons_engaged_from_raw(heap: *const Self) -> bool {
        // SAFETY: projects only `itu_engaged` via `addr_of!` without materializing `&TaggedHeap`.
        unsafe { (*std::ptr::addr_of!((*heap).itu_engaged)).get() != 0 }
    }

    /// Raw-place lookup of this heap's bound cons-write sink (L3, value-gc C4).
    ///
    /// # Safety
    /// `heap` must point to a live `TaggedHeap` installed on the calling mutator thread.
    #[inline(always)]
    pub(in crate::tagged) unsafe fn cons_write_sink_from_raw(
        heap: *const Self,
    ) -> Option<crate::tagged::cons_cell::sink::BoundConsWriteSink> {
        // SAFETY: projects only `cons_write_sink` (`OnceLock`, interior-safe) via `addr_of!`.
        unsafe {
            (*std::ptr::addr_of!((*heap).cons_write_sink))
                .get()
                .copied()
        }
    }

    /// Raw-place cons affinity check (L3, value-gc C4): projects only the
    /// ownership-oracle fields via `addr_of!` without materializing `&TaggedHeap`.
    ///
    /// # Safety
    /// `heap` must point to a live `TaggedHeap` installed on the calling mutator thread.
    pub(in crate::tagged) unsafe fn verify_cons_affinity_from_raw(
        heap: *const Self,
        cell: TaggedValue,
    ) -> Result<HeapIdentity, crate::tagged::cons_cell::sink::ConsAffinityError> {
        use crate::tagged::cons_cell::sink::ConsAffinityError;
        if !cell.is_cons() {
            return Err(ConsAffinityError::NotACons);
        }
        let addr = cell.bits() & !crate::tagged::value::TAG_MASK;
        let ptr = addr as *const ConsCell;
        let identity = unsafe { std::ptr::read(std::ptr::addr_of!((*heap).identity)) };
        if ConsBlock::ptr_is_cell_aligned(ptr) {
            let owned = unsafe {
                let chunk_map = &*std::ptr::addr_of!((*heap).chunk_map);
                match chunk_map.as_ref() {
                    Some(map) => map.get(addr).is(ChunkClass::Cons),
                    None => {
                        let base = ConsBlock::block_base_for_ptr(ptr);
                        (*std::ptr::addr_of!((*heap).cons_block_index_by_base)).contains_key(&base)
                    }
                }
            };
            if owned {
                return Ok(identity);
            }
        }
        let mapped = unsafe {
            let lo = std::ptr::read(std::ptr::addr_of!((*heap).dump_addr_lo));
            let hi = std::ptr::read(std::ptr::addr_of!((*heap).dump_addr_hi));
            if addr >= lo
                && addr < hi
                && (*std::ptr::addr_of!((*heap).mapped_spans)).contains_in_bounds(addr)
            {
                true
            } else {
                (*std::ptr::addr_of!((*heap).mapped_cons_ranges))
                    .iter()
                    .any(|range| range.contains_ptr(ptr))
            }
        };
        if mapped {
            Ok(identity)
        } else {
            Err(ConsAffinityError::ForeignHeap { expected: identity })
        }
    }
}
