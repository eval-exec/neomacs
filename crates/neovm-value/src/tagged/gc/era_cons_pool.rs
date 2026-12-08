//! Era-scoped stop-free cons block pool for parallel owners.
//!
//! Allows detached parallel owners to refill whole [`ConsBlock`]s without
//! requesting an `AllStopped` keeper stop while the current GC cycle's atomic
//! pacing budget has headroom. Blocks handed out stop-free remain unadopted
//! until the next `AllStopped` boundary (or era teardown), when the keeper
//! adopts them into `TaggedHeap` storage (`cons_blocks`,
//! `cons_block_index_by_base`, `card_slots`, `chunk_map`, `cons_allocator`,
//! `owner_cons_leases`, `owner_reserved_blocks`, and deferred `young_log`).

pub(crate) mod protocol;

pub(super) use self::protocol::EraPoolShared;
use self::protocol::{AdoptedBatch, EraConsPoolCore, HandoutOutcome};
use super::cons_allocator::{OwnerConsLease, OwnerConsRange};
use super::cons_block_trailer::{CONS_BLOCK_SIZE, CONS_CELLS_BYTES};
use super::cons_blocks::ConsBlock;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Sentinel `OwnerConsRange::block_index` for a cons block handed out
/// stop-free before keeper adoption into `TaggedHeap::cons_blocks`.
///
/// `return_cons_block` resolves this sentinel via
/// `heap.cons_block_index_by_base[&reserved.base]` after adoption.
pub(super) const UNADOPTED_BLOCK_INDEX: usize = usize::MAX;

/// High-bit tag separating stop-free minted [`OwnerConsLease::owner_key`]
/// values from serial `ConsAllocator::mint_owner_cons_key` values (which start
/// at `1` and increment monotonically).
const STOP_FREE_OWNER_KEY_TAG: u64 = 1u64 << 63;

/// Maximum whole cons blocks granted in a single stop-free refill batch
/// (`8 * 64 KiB = 512 KiB` max uncarved slack per owner).
pub const STOP_FREE_BATCH_CAP: usize = 8;

/// Descriptor captured for a freshly minted or recycled [`ConsBlock`] before
/// it is moved into `pending_adoption`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StopFreeBlockMeta {
    pub(super) base: usize,
    pub(super) origin: usize,
}

impl StopFreeBlockMeta {
    pub(super) fn into_range(self) -> OwnerConsRange {
        OwnerConsRange {
            block_index: UNADOPTED_BLOCK_INDEX,
            base: self.base,
            origin: self.origin,
            limit: CONS_BLOCK_SIZE,
            carve_at: 0,
        }
    }
}

/// Public result of a stop-free cons reserve refill attempt on [`super::Mutator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopFreeRefillOutcome {
    /// Granted `blocks` whole cons blocks into the owner's reserve without a
    /// keeper stop.
    Granted { blocks: usize },
    /// The era's atomic pacing budget for this GC cycle is exhausted; caller
    /// should fall back to the stopped refill / collection path.
    BudgetExhausted,
    /// The pool is frozen for an `AllStopped` boundary or era teardown; caller
    /// should fall back to the stopped path.
    Frozen,
}

/// Owned `ConsBlock` wrapper carrying `Send` across the era pool mutex.
///
/// # Safety
/// `ConsBlock` uniquely owns a global-allocator `alloc_zeroed` slab of
/// `CONS_BLOCK_BYTES` with no thread-local affinity. While held inside
/// `EraConsBlockPool` (`pending_adoption` or `recycled`), exclusive ownership
/// of the `ConsBlock` header/drop obligation is serialized by the pool mutex
/// until adopted into `TaggedHeap::cons_blocks` under `AllStopped` (or
/// dropped on `drain_for_finish` when unused).
struct SendConsBlock(ConsBlock);

// SAFETY: documented on `SendConsBlock`.
unsafe impl Send for SendConsBlock {}

/// Era-scoped stop-free cons block pool stored on `Registry`.
pub(super) struct EraConsBlockPool {
    core: EraConsPoolCore<SendConsBlock, Arc<OwnerConsLease>>,
    next_owner_key: AtomicU64,
}

static_assertions::assert_impl_all!(EraConsBlockPool: Send, Sync);

impl EraConsBlockPool {
    pub(super) fn new(initial_budget_bytes: usize) -> Self {
        Self {
            core: EraConsPoolCore::new(initial_budget_bytes, CONS_CELLS_BYTES),
            next_owner_key: AtomicU64::new(1),
        }
    }

    pub(super) fn shared(&self) -> Arc<EraPoolShared> {
        self.core.shared()
    }

    pub(super) fn mint_owner_cons_key(&self) -> u64 {
        let seq = self.next_owner_key.fetch_add(1, Ordering::Relaxed);
        assert!(
            seq < STOP_FREE_OWNER_KEY_TAG,
            "stop-free owner cons lease key counter exhausted"
        );
        STOP_FREE_OWNER_KEY_TAG | seq
    }

    pub(super) fn try_handout(
        &self,
        want_blocks: usize,
        commit_under_lock: impl FnOnce(&[StopFreeBlockMeta]) -> Result<Option<Arc<OwnerConsLease>>, ()>,
    ) -> HandoutOutcome<StopFreeBlockMeta> {
        let want = want_blocks.min(STOP_FREE_BATCH_CAP);
        self.core.try_handout(
            want,
            || SendConsBlock(ConsBlock::new()),
            |block| StopFreeBlockMeta {
                base: block.0.base_addr(),
                origin: block.0.cells_ptr() as usize,
            },
            commit_under_lock,
        )
    }

    pub(super) fn begin_stop_adoption(&self) -> AdoptedBatch<ConsBlock, Arc<OwnerConsLease>> {
        let batch = self.core.begin_stop_adoption();
        AdoptedBatch {
            blocks: batch.blocks.into_iter().map(|b| b.0).collect(),
            leases: batch.leases,
        }
    }

    pub(super) fn refresh_budget_while_frozen(&self, new_budget_bytes: usize) {
        self.core.refresh_budget_while_frozen(new_budget_bytes);
    }

    pub(super) fn unfreeze_after_stop(&self) {
        self.core.unfreeze_after_stop();
    }

    pub(super) fn drain_for_finish(&self) -> AdoptedBatch<ConsBlock, Arc<OwnerConsLease>> {
        let batch = self.core.drain_for_finish();
        AdoptedBatch {
            blocks: batch.blocks.into_iter().map(|b| b.0).collect(),
            leases: batch.leases,
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        self.core.has_pending()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn recycled_len(&self) -> usize {
        self.core.recycled_len()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn pacing_budget_remaining(&self) -> usize {
        self.core.pacing_budget_remaining()
    }
}

/// Whether `NEOVM_GC_STRESS=1` is active in the current process environment.
///
/// Under GC stress, stop-free pacing budget initializes/refreshes to `0` so
/// owner cons allocation falls back to the stopped collection path.
pub(super) fn gc_stress_env_enabled() -> bool {
    std::env::var("NEOVM_GC_STRESS").as_deref() == Ok("1")
}

/// Compute the initial or post-collection stop-free pacing budget for `heap`.
pub(super) fn compute_stop_free_budget_bytes(heap: &super::TaggedHeap) -> usize {
    if gc_stress_env_enabled()
        || heap.has_unfinished_concurrent_mark()
        || heap.mark_in_progress
        || heap.sweep_in_progress
        || heap.generational.major_in_progress
        || !heap.gray_queue.is_empty()
        || heap.pending_obarray_scan.is_some()
        || heap.staged_mapped_cons_scan.is_some()
        || heap.staged_mapped_veclikes.is_some()
        || heap.cons_allocator.is_poisoned()
    {
        return 0;
    }
    heap.gc_threshold().saturating_sub(heap.bytes_since_gc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagged::gc::TaggedHeap;
    use crate::tagged::gc::alloc_region::owner_era_reserve::OwnerEraReserve;
    use crate::tagged::gc::cons_allocator::OwnerConsLease;
    use crate::tagged::gc::owner_alloc_region::OwnerAllocRegion;
    use crate::tagged::value::TaggedValue;
    use std::num::NonZeroU64;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    #[test]
    fn stop_free_adoption_flushes_young_log_and_drain_retains_zero_recycled_blocks() {
        let mut heap = TaggedHeap::new();
        let pool = EraConsBlockPool::new(4 * CONS_CELLS_BYTES);

        // Hand out 2 blocks stop-free into a new lease.
        let mut created_lease: Option<Arc<OwnerConsLease>> = None;
        let reg = NonZeroU64::new(7).unwrap();
        let outcome = pool.try_handout(2, |metas| {
            let ranges = metas.iter().map(|m| m.into_range()).collect();
            let lease = Arc::new(OwnerConsLease {
                owner_key: pool.mint_owner_cons_key(),
                registration: Some(reg),
                open_run: AtomicBool::new(false),
                returned: AtomicBool::new(false),
                pending_pacing_conses: AtomicUsize::new(0),
                blocks: Mutex::new(ranges),
            });
            created_lease = Some(Arc::clone(&lease));
            Ok(Some(lease))
        });
        assert!(matches!(outcome, HandoutOutcome::Granted(ref metas) if metas.len() == 2));
        let lease = created_lease.expect("lease created");

        // Append 1 more block onto the same live lease.
        let append = pool.try_handout(1, |metas| {
            OwnerEraReserve::append_stop_free_ranges_to_lease(&lease, metas);
            Ok(None)
        });
        assert!(matches!(append, HandoutOutcome::Granted(ref metas) if metas.len() == 1));
        assert_eq!(lease.blocks.lock().unwrap().len(), 3);

        // Carve and allocate 1 live cons + 50 dead conses in the first
        // unadopted block without touching TaggedHeap.
        let mut book = OwnerEraReserve::for_registration_raw_for_test(reg);
        book.install_stop_free_lease(heap.heap_identity(), Arc::clone(&lease));
        let mut region = OwnerAllocRegion::new();
        book.carve_cons_detached(&mut region)
            .expect("carve detached");
        let live = region
            .alloc_cons(TaggedValue::fixnum(42), TaggedValue::fixnum(99))
            .expect("live cons");
        for i in 0..50i64 {
            let _ = region
                .alloc_cons(TaggedValue::fixnum(i), TaggedValue::NIL)
                .expect("dead cons");
        }
        let _closed = book
            .close_for_stop_detached(&mut region)
            .expect("close detached");

        // Drain for finish adopts all 3 blocks and leaves zero recycled blocks.
        let batch = pool.drain_for_finish();
        assert_eq!(batch.blocks.len(), 3);
        assert_eq!(batch.leases.len(), 1);
        assert_eq!(pool.recycled_len(), 0);
        assert_eq!(pool.pacing_budget_remaining(), 0);
        assert!(!pool.has_pending());

        heap.adopt_stop_free_cons_blocks(batch.blocks, batch.leases);
        assert!(heap.has_owner_cons_reserves());
        assert_eq!(heap.cons_allocator.owner_reserved_blocks(), 3);

        // Return all leased blocks and verify 1:1 owner_reserved_blocks conservation
        // (1 initial lease with 2 blocks + 1 appended block = 3).
        heap.return_leased_owner_cons_reserves();
        assert!(!heap.has_owner_cons_reserves());
        assert_eq!(heap.cons_allocator.owner_reserved_blocks(), 0);

        // Flush pending young cons bases into serial YoungBlockLog.
        heap.flush_pending_young_cons_bases()
            .expect("flush pending young cons bases");
        assert!(!heap.cons_allocator.has_pending_young_cons_bases());
        assert!(heap.cons_live_count_exact() >= 51);

        // Run a real serial minor GC: live cons survives & promotes to old,
        // all 50 dead conses from the adopted stop-free block are swept.
        heap.generational.verify = true;
        heap.begin_minor_collection_for_test().unwrap();
        heap.seed_root(live);
        heap.complete_minor_collection_for_test();
        heap.finish_incremental_sweep_now_for_test();
        let (trailer, idx) = heap
            .old_cons_trailer(live)
            .expect("adopted stop-free cons must be registered in TaggedHeap");
        assert!(trailer.is_live_generational(idx));
        assert!(trailer.is_old(idx));
        assert_eq!(live.cons_car(), TaggedValue::fixnum(42));
        assert_eq!(live.cons_cdr(), TaggedValue::fixnum(99));
        assert_eq!(heap.cons_live_count_exact(), 1);
        drop(book);
    }

    #[test]
    fn era_pool_shared_backstops_panic_refund_and_old_to_unadopted_minor_gc() {
        let mut heap = TaggedHeap::new();
        heap.set_gc_threshold(4 * CONS_CELLS_BYTES);
        heap.generational.verify = true;

        // 1. Promote an old cons cell via serial minor GC before attaching the
        //    stop-free era pool.
        let old_cons = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::NIL);
        heap.close_alloc_regions();
        for _ in 0..3 {
            heap.begin_minor_collection_for_test().unwrap();
            heap.seed_root(old_cons);
            heap.complete_minor_collection_for_test();
            heap.finish_incremental_sweep_now_for_test();
            if heap.cons_age_is_old_for_test(old_cons) {
                break;
            }
        }
        assert!(
            heap.cons_age_is_old_for_test(old_cons),
            "old_cons must be tenured before creating old -> unadopted edge"
        );

        // 2. Attach shared pacing bridge (single source of truth).
        let pool = EraConsBlockPool::new(heap.gc_threshold());
        heap.attach_era_pool_shared(pool.shared());
        assert!(!heap.has_owner_cons_reserves());

        // 3. Panic unwind between budget CAS and Phase-2 commit MUST refund
        //    budget and reset `in_flight_handouts` to 0 (Findings 3 & 8).
        let budget_before_panic = pool.pacing_budget_remaining();
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pool.core.try_handout(
                2,
                || -> SendConsBlock { panic!("simulated OOM/panic in Phase 1d") },
                |b| b.0.base_addr(),
                |_| Ok(None),
            );
        }));
        assert!(panic_res.is_err());
        assert_eq!(
            pool.pacing_budget_remaining(),
            budget_before_panic,
            "panic drop guard must refund reserved pacing budget"
        );
        assert_eq!(
            pool.core.in_flight_handouts(),
            0,
            "in_flight_handouts must return to 0 after unwind"
        );

        // 4. Hand out 1 unadopted stop-free block and verify heap-level
        //    `has_owner_cons_reserves()` backstop sees it BEFORE adoption
        //    (Finding 2).
        let reg = NonZeroU64::new(11).unwrap();
        let mut created_lease: Option<Arc<OwnerConsLease>> = None;
        let outcome = pool.try_handout(1, |metas| {
            let ranges = metas.iter().map(|m| m.into_range()).collect();
            let lease = Arc::new(OwnerConsLease {
                owner_key: pool.mint_owner_cons_key(),
                registration: Some(reg),
                open_run: AtomicBool::new(false),
                returned: AtomicBool::new(false),
                pending_pacing_conses: AtomicUsize::new(0),
                blocks: Mutex::new(ranges),
            });
            created_lease = Some(Arc::clone(&lease));
            Ok(Some(lease))
        });
        assert!(matches!(outcome, HandoutOutcome::Granted(ref metas) if metas.len() == 1));
        assert!(
            heap.has_owner_cons_reserves(),
            "heap-level has_owner_cons_reserves() backstop must see unadopted stop-free pool lease"
        );

        // 5. Carve an unadopted cons on the owner, then store an edge from the
        //    tenured `old_cons` -> `unadopted_cons` BEFORE adoption!
        let lease = created_lease.expect("lease created");
        let mut book = OwnerEraReserve::for_registration_raw_for_test(reg);
        book.install_stop_free_lease(heap.heap_identity(), Arc::clone(&lease));
        let mut region = OwnerAllocRegion::new();
        book.carve_cons_detached(&mut region)
            .expect("carve detached");
        let unadopted_cons = region
            .alloc_cons(TaggedValue::fixnum(777), TaggedValue::fixnum(888))
            .expect("unadopted cons");
        // Write barrier on tenured `old_cons` pointing at unadopted young cons:
        heap.remember_owner(old_cons);
        old_cons.set_car(unadopted_cons);
        let _closed = book
            .close_for_stop_detached(&mut region)
            .expect("close detached");

        // 6. Adopt, return leases, flush young log, and run a real MINOR GC
        //    rooting ONLY `old_cons` (NOT `unadopted_cons` directly!).
        let batch = pool.begin_stop_adoption();
        heap.adopt_stop_free_cons_blocks(batch.blocks, batch.leases);
        heap.return_leased_owner_cons_reserves();
        heap.flush_pending_young_cons_bases()
            .expect("flush pending young cons bases");
        assert!(!heap.has_owner_cons_reserves());

        heap.begin_minor_collection_for_test().unwrap();
        heap.seed_root(old_cons);
        heap.complete_minor_collection_for_test();
        heap.finish_incremental_sweep_now_for_test();

        let survived = old_cons.cons_car();
        assert_eq!(survived, unadopted_cons);
        assert_eq!(survived.cons_car(), TaggedValue::fixnum(777));
        assert_eq!(survived.cons_cdr(), TaggedValue::fixnum(888));

        // 7. Verify Main's threshold lowering & allocation debit share the same
        //    atomic pacing budget (Findings 1 & 5).
        pool.unfreeze_after_stop();
        heap.set_gc_threshold(CONS_CELLS_BYTES);
        assert_eq!(pool.pacing_budget_remaining(), CONS_CELLS_BYTES);
        heap.note_allocation_bytes(CONS_CELLS_BYTES);
        assert_eq!(pool.pacing_budget_remaining(), 0);
        assert!(heap.should_collect());

        heap.detach_era_pool_shared();
        drop(book);
    }
}
