//! Shared stop-free era cons block pool concurrency protocol.
//!
//! Included by BOTH production `neovm-value` (`era_cons_pool.rs`, backed by
//! `std::sync`) and the standalone Loom verification crate
//! (`crates/neovm-core/tests/era-cons-pool-loom`, backed by `loom::sync`).
//!
//! Keeping the shared atomic pacing budget, the two-phase lock-outside-alloc
//! handout, the ABA stop-generation check, the panic refund drop guard, and
//! the `frozen_for_stop` / `drained_for_finish` handshake in this single
//! production file ensures Loom verifies the exact state transitions compiled
//! into shipping builds rather than a parallel copy.

#[cfg(era_cons_pool_loom_harness)]
use loom::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
#[cfg(not(era_cons_pool_loom_harness))]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

/// Shared atomic pacing & pending-lease bridge owned by both
/// [`EraConsPoolCore`] (on `Registry`) and `TaggedHeap` while a parallel era
/// is open.
///
/// Acts as the single source of truth for remaining GC pacing bytes across
/// Main and all parallel owners during an open era (matching GNU Emacs's
/// single `consing_until_gc` countdown), and exposes a lock-free pending-lease
/// predicate for `TaggedHeap::has_owner_cons_reserves()`.
pub(crate) struct EraPoolShared {
    /// Remaining bytes until GC in the current cycle. Debited atomically by
    /// both Main's allocation slow path (`TaggedHeap::note_allocation_bytes`)
    /// and parallel owners' stop-free block refills.
    pacing_budget_remaining: AtomicUsize,
    /// Count of unadopted stop-free blocks and leases currently queued in the
    /// pool awaiting keeper adoption. Read lock-free by
    /// `TaggedHeap::has_owner_cons_reserves()`.
    pending_entries_count: AtomicUsize,
    /// Monotonic budget-cycle generation incremented whenever the keeper
    /// overwrites `pacing_budget_remaining` via `refresh_budget_while_frozen`,
    /// `drain_for_finish`, or `TaggedHeap::reset_bytes_since_gc`. Prevents a
    /// stale-cycle abort or panic unwind from refunding old-cycle bytes into
    /// a newly refreshed cycle.
    budget_generation: AtomicU64,
}

impl EraPoolShared {
    pub(crate) fn new(initial_budget_bytes: usize) -> Self {
        Self {
            pacing_budget_remaining: AtomicUsize::new(initial_budget_bytes),
            pending_entries_count: AtomicUsize::new(0),
            budget_generation: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    pub(crate) fn pacing_budget_remaining(&self) -> usize {
        self.pacing_budget_remaining.load(Ordering::Acquire)
    }

    #[inline(always)]
    #[cfg_attr(era_cons_pool_loom_harness, allow(dead_code))]
    pub(crate) fn is_budget_exhausted(&self) -> bool {
        self.pacing_budget_remaining.load(Ordering::Acquire) == 0
    }

    #[inline(always)]
    #[cfg_attr(era_cons_pool_loom_harness, allow(dead_code))]
    pub(crate) fn has_pending_leases(&self) -> bool {
        self.pending_entries_count.load(Ordering::Acquire) != 0
    }

    /// Saturating atomic debit used by Main's allocation slow path and by
    /// lowering `gc-cons-threshold` / `gc-cons-percentage` on Main.
    ///
    /// Returns the actual number of bytes deducted before hitting `0`.
    #[inline]
    pub(crate) fn debit_bytes(&self, bytes: usize) -> usize {
        if bytes == 0 {
            return 0;
        }
        let mut current = self.pacing_budget_remaining.load(Ordering::Acquire);
        while current != 0 {
            let next = current.saturating_sub(bytes);
            match self.pacing_budget_remaining.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return current - next,
                Err(observed) => current = observed,
            }
        }
        0
    }

    /// Refund unused cells when Main closes an open allocation region.
    ///
    /// Never lifts an already-exhausted (`0`) budget back above zero, so a
    /// pending collection is never un-triggered by closing a region, and never
    /// exceeds `cap` (`gc_threshold`).
    #[inline]
    #[cfg_attr(era_cons_pool_loom_harness, allow(dead_code))]
    pub(crate) fn refund_unused_region_bytes(&self, bytes: usize, cap: usize) {
        if bytes == 0 {
            return;
        }
        let mut current = self.pacing_budget_remaining.load(Ordering::Acquire);
        while current != 0 {
            let next = current.saturating_add(bytes).min(cap);
            if next == current {
                return;
            }
            match self.pacing_budget_remaining.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    /// Credit a `gc-cons-threshold` / `gc-cons-percentage` increase on Main.
    ///
    /// Unlike `refund_unused_region_bytes`, raising the threshold may lift a
    /// `0` budget up to `delta.min(cap)`, matching GNU's runtime threshold
    /// raise semantics before the next owner stop-free refill.
    #[inline]
    #[cfg_attr(era_cons_pool_loom_harness, allow(dead_code))]
    pub(crate) fn credit_threshold_increase(&self, delta: usize, cap: usize) {
        if delta == 0 {
            return;
        }
        let mut current = self.pacing_budget_remaining.load(Ordering::Acquire);
        loop {
            let next = current.saturating_add(delta).min(cap);
            if next == current {
                return;
            }
            match self.pacing_budget_remaining.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    /// Overwrite the remaining pacing budget for a new cycle (collection,
    /// non-collecting stop reconciliation, or era finish) and advance
    /// `budget_generation` so stale-cycle refunds never inflate the new cycle.
    #[inline]
    pub(crate) fn store_budget_and_advance_generation(&self, new_budget_bytes: usize) {
        self.budget_generation.fetch_add(1, Ordering::AcqRel);
        self.pacing_budget_remaining
            .store(new_budget_bytes, Ordering::Release);
    }

    /// Refund `reserved_bytes` only if `budget_generation` has not advanced
    /// since the reservation was taken. Must be called under the pool mutex so
    /// the generation check is serialized with `refresh_budget_while_frozen`
    /// and `drain_for_finish`.
    #[inline]
    fn refund_reserved_if_same_generation(&self, reserved_bytes: usize, expected_budget_gen: u64) {
        if reserved_bytes == 0 {
            return;
        }
        if self.budget_generation.load(Ordering::Acquire) == expected_budget_gen {
            self.pacing_budget_remaining
                .fetch_add(reserved_bytes, Ordering::AcqRel);
        }
    }
}

/// Outcome of a single stop-free handout attempt from [`EraConsPoolCore`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HandoutOutcome<Meta> {
    /// Granted `Meta` descriptors for newly reserved whole blocks.
    Granted(Vec<Meta>),
    /// The current cycle's atomic pacing budget is exhausted; caller falls
    /// back to the stopped refill / collection path.
    BudgetExhausted,
    /// The keeper has frozen the pool for `AllStopped` adoption, a stop
    /// completed concurrently (ABA generation mismatch), or era teardown
    /// began; caller falls back to the stopped path.
    Frozen,
    /// Caller's commit closure rejected the handout (for example, a foreign
    /// or conflicting book binding); budget was refunded and blocks were
    /// returned/dropped.
    CommitRejected,
}

/// Blocks and newly created leases drained by the keeper at `AllStopped`
/// adoption or era teardown.
#[derive(Debug)]
pub(crate) struct AdoptedBatch<B, L> {
    pub(crate) blocks: Vec<B>,
    pub(crate) leases: Vec<L>,
}

impl<B, L> AdoptedBatch<B, L> {
    #[inline]
    #[cfg_attr(era_cons_pool_loom_harness, allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.leases.is_empty()
    }
}

struct PoolState<B, L> {
    /// Set `true` by `begin_stop_adoption` and `drain_for_finish`; cleared by
    /// `unfreeze_after_stop` unless `drained_for_finish` is set.
    frozen_for_stop: bool,
    /// Terminal teardown flag set by `drain_for_finish`. Once `true`, the pool
    /// never unfreezes and never retains blocks in `recycled`.
    drained_for_finish: bool,
    /// Monotonic stop generation incremented by every `begin_stop_adoption`
    /// and `drain_for_finish`. Checked in Phase 2 to reject a handout whose
    /// Phase 1d spanned a full freeze -> refresh -> unfreeze ABA cycle.
    stop_generation: u64,
    /// Whole blocks handed out stop-free, awaiting keeper adoption into
    /// `TaggedHeap::cons_blocks` / `cons_block_index_by_base` / `card_slots` /
    /// `chunk_map` / `cons_allocator` / `young_log`.
    pending_adoption: Vec<B>,
    /// Newly minted stop-free `OwnerConsLease` handles awaiting insertion into
    /// `TaggedHeap::cons_allocator.owner_cons_leases`.
    pending_leases: Vec<L>,
    /// Zeroed unused blocks returned by a Phase-2 abort on `frozen_for_stop` or
    /// ABA generation change. Always emptied and dropped by `drain_for_finish`
    /// so zero blocks are retained past the era.
    recycled: Vec<B>,
}

impl<B, L> Default for PoolState<B, L> {
    fn default() -> Self {
        Self {
            frozen_for_stop: false,
            drained_for_finish: false,
            stop_generation: 0,
            pending_adoption: Vec::new(),
            pending_leases: Vec::new(),
            recycled: Vec::new(),
        }
    }
}

/// RAII guard tracking an in-flight `try_handout` call so `begin_stop_adoption`
/// can `debug_assert!` zero overlapping handouts in production `AllStopped`.
struct InFlightHandoutGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> InFlightHandoutGuard<'a> {
    #[inline]
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for InFlightHandoutGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
    }
}

/// RAII drop guard refunding reserved pacing budget if `try_handout` unwinds
/// (for example, inside `alloc_block` or `commit_under_lock`) or exits early
/// between the budget CAS and Phase-2 commit.
struct ReservedBudgetGuard<'a, B, L> {
    pool: &'a EraConsPoolCore<B, L>,
    reserved_bytes: usize,
    start_budget_gen: u64,
    active: bool,
}

impl<'a, B, L> ReservedBudgetGuard<'a, B, L> {
    #[inline]
    fn new(pool: &'a EraConsPoolCore<B, L>, reserved_bytes: usize, start_budget_gen: u64) -> Self {
        Self {
            pool,
            reserved_bytes,
            start_budget_gen,
            active: reserved_bytes != 0,
        }
    }

    /// Disarm the drop guard without refunding (called on Phase-2 commit or
    /// after an explicit under-lock refund).
    #[inline]
    fn disarm(&mut self) {
        self.active = false;
    }

    /// Perform the generation-checked refund while the caller already holds
    /// `pool.state`, and disarm the guard so `Drop` does not re-lock.
    #[inline]
    fn refund_under_lock(&mut self) {
        if self.active {
            self.active = false;
            self.pool
                .shared
                .refund_reserved_if_same_generation(self.reserved_bytes, self.start_budget_gen);
        }
    }
}

impl<B, L> Drop for ReservedBudgetGuard<'_, B, L> {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let _state = self.pool.lock_state();
            self.pool
                .shared
                .refund_reserved_if_same_generation(self.reserved_bytes, self.start_budget_gen);
        }
    }
}

/// Era-scoped stop-free cons block pool core.
pub(crate) struct EraConsPoolCore<B, L> {
    /// Shared atomic pacing budget and pending-lease count observed by both
    /// parallel owners and `TaggedHeap`.
    shared: Arc<EraPoolShared>,
    /// Number of threads currently inside `try_handout`. Must be `0` when
    /// `begin_stop_adoption` runs under `AllStopped` in production.
    in_flight_handouts: AtomicUsize,
    /// Pacing charge per whole cons block in bytes (`CONS_CELLS_BYTES` in
    /// production).
    block_bytes: usize,
    state: Mutex<PoolState<B, L>>,
}

impl<B, L> EraConsPoolCore<B, L> {
    pub(crate) fn new(initial_budget_bytes: usize, block_bytes: usize) -> Self {
        Self {
            shared: Arc::new(EraPoolShared::new(initial_budget_bytes)),
            in_flight_handouts: AtomicUsize::new(0),
            block_bytes,
            state: Mutex::new(PoolState::default()),
        }
    }

    #[inline]
    pub(crate) fn shared(&self) -> Arc<EraPoolShared> {
        Arc::clone(&self.shared)
    }

    #[inline]
    #[cfg_attr(
        not(any(test, feature = "test-support", era_cons_pool_loom_harness)),
        allow(dead_code)
    )]
    pub(crate) fn pacing_budget_remaining(&self) -> usize {
        self.shared.pacing_budget_remaining()
    }

    #[inline]
    #[cfg(any(test, feature = "test-support", era_cons_pool_loom_harness))]
    pub(crate) fn in_flight_handouts(&self) -> usize {
        self.in_flight_handouts.load(Ordering::Acquire)
    }

    fn lock_state(&self) -> impl std::ops::DerefMut<Target = PoolState<B, L>> + '_ {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Atomically reserve pacing budget for `1..=want_blocks` whole blocks.
    ///
    /// Returns `(granted_blocks, reserved_bytes)`. When `0 < current <
    /// block_bytes`, grants one final block and drives the remaining budget to
    /// `0` so the next refill or Main safepoint triggers a real collection,
    /// while tracking the exact `reserved_bytes = current - next` so an abort
    /// or unwind never inflates the budget beyond what was actually deducted.
    fn try_reserve_budget(&self, want_blocks: usize) -> (usize, usize) {
        if want_blocks == 0 || self.block_bytes == 0 {
            return (0, 0);
        }

        #[cfg(all(era_cons_pool_loom_harness, loom_negative_non_atomic_budget_reserve))]
        {
            let current = self.shared.pacing_budget_remaining.load(Ordering::Acquire);
            if current == 0 {
                return (0, 0);
            }
            let grant = (current / self.block_bytes).max(1).min(want_blocks);
            let deduct = grant.saturating_mul(self.block_bytes);
            let next = current.saturating_sub(deduct);
            self.shared
                .pacing_budget_remaining
                .store(next, Ordering::Release);
            return (grant, current - next);
        }

        #[cfg(not(all(era_cons_pool_loom_harness, loom_negative_non_atomic_budget_reserve)))]
        {
            let mut current = self.shared.pacing_budget_remaining.load(Ordering::Acquire);
            loop {
                if current == 0 {
                    return (0, 0);
                }
                let grant = (current / self.block_bytes).max(1).min(want_blocks);
                let deduct = grant.saturating_mul(self.block_bytes);
                let next = current.saturating_sub(deduct);
                match self.shared.pacing_budget_remaining.compare_exchange_weak(
                    current,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return (grant, current - next),
                    Err(observed) => current = observed,
                }
            }
        }
    }

    /// Two-phase lock-outside-alloc stop-free handout.
    ///
    /// - Phase 1 (single lock): reject if `frozen_for_stop`; snapshot
    ///   `(start_stop_gen, start_budget_gen)`; reserve `1..=want_blocks` from
    ///   the shared atomic `pacing_budget_remaining` (CAS against Main's
    ///   lock-free `debit_bytes`); arm an RAII panic-safe refund guard; pop up
    ///   to `grant` recycled blocks.
    /// - Phase 1d (NO lock): allocate any remaining blocks via `alloc_block`.
    /// - Phase 2 (lock): re-check `frozen_for_stop`, `drained_for_finish`, and
    ///   `stop_generation == start_stop_gen`. On abort, refund exact
    ///   `reserved_bytes` if `budget_generation` did not advance and recycle
    ///   (or drop outside lock if `drained_for_finish`) the blocks. Otherwise
    ///   run `commit_under_lock`, push blocks/lease into pending adoption,
    ///   update `pending_entries_count`, disarm the refund guard, and return
    ///   `HandoutOutcome::Granted(metas)`.
    pub(crate) fn try_handout<Meta>(
        &self,
        want_blocks: usize,
        mut alloc_block: impl FnMut() -> B,
        mut describe: impl FnMut(&B) -> Meta,
        commit_under_lock: impl FnOnce(&[Meta]) -> Result<Option<L>, ()>,
    ) -> HandoutOutcome<Meta> {
        if want_blocks == 0 {
            return HandoutOutcome::BudgetExhausted;
        }

        let _in_flight = InFlightHandoutGuard::enter(&self.in_flight_handouts);

        // Phase 1 (single lock): check freeze, snapshot stop/budget
        // generations, reserve shared atomic budget (serialized with
        // `begin_stop_adoption` / `refresh_budget_while_frozen` /
        // `drain_for_finish`, CAS-synchronized with Main's lock-free
        // `debit_bytes`), and pop any recycled blocks.
        let (start_stop_gen, start_budget_gen, grant, reserved_bytes, mut blocks) = {
            let mut state = self.lock_state();
            if state.frozen_for_stop {
                return HandoutOutcome::Frozen;
            }
            let start_stop_gen = state.stop_generation;
            let start_budget_gen = self.shared.budget_generation.load(Ordering::Acquire);
            let (grant, reserved_bytes) = self.try_reserve_budget(want_blocks);
            if grant == 0 {
                return HandoutOutcome::BudgetExhausted;
            }
            let mut blocks = Vec::with_capacity(grant);
            while blocks.len() < grant {
                let Some(reused) = state.recycled.pop() else {
                    break;
                };
                blocks.push(reused);
            }
            (
                start_stop_gen,
                start_budget_gen,
                grant,
                reserved_bytes,
                blocks,
            )
        };
        let mut budget_guard = ReservedBudgetGuard::new(self, reserved_bytes, start_budget_gen);

        // Phase 1d: allocate missing blocks OUTSIDE the pool mutex so OS page
        // allocation never blocks peer owners or the keeper.
        while blocks.len() < grant {
            blocks.push(alloc_block());
        }

        let metas: Vec<Meta> = blocks.iter().map(&mut describe).collect();

        // Phase 2: re-lock, re-check `frozen_for_stop` and `stop_generation`,
        // and commit atomically.
        let mut blocks_to_drop_outside_lock: Vec<B> = Vec::new();
        let outcome = {
            let mut state = self.lock_state();

            #[cfg(all(era_cons_pool_loom_harness, loom_negative_skip_aba_generation_check))]
            let aba_changed = false;
            #[cfg(not(all(era_cons_pool_loom_harness, loom_negative_skip_aba_generation_check)))]
            let aba_changed = state.stop_generation != start_stop_gen;

            #[cfg(all(era_cons_pool_loom_harness, loom_negative_skip_frozen_recheck))]
            let must_abort = false;
            #[cfg(not(all(era_cons_pool_loom_harness, loom_negative_skip_frozen_recheck)))]
            let must_abort = state.frozen_for_stop || state.drained_for_finish || aba_changed;

            if must_abort {
                #[cfg(all(
                    era_cons_pool_loom_harness,
                    loom_negative_skip_budget_refund_on_freeze
                ))]
                budget_guard.disarm();
                #[cfg(not(all(
                    era_cons_pool_loom_harness,
                    loom_negative_skip_budget_refund_on_freeze
                )))]
                budget_guard.refund_under_lock();
                if state.drained_for_finish {
                    blocks_to_drop_outside_lock = blocks;
                } else {
                    state.recycled.extend(blocks);
                }
                HandoutOutcome::Frozen
            } else {
                match commit_under_lock(&metas) {
                    Ok(maybe_lease) => {
                        budget_guard.disarm();
                        state.pending_adoption.extend(blocks);
                        if let Some(lease) = maybe_lease {
                            state.pending_leases.push(lease);
                        }
                        self.shared.pending_entries_count.store(
                            state.pending_adoption.len() + state.pending_leases.len(),
                            Ordering::Release,
                        );
                        HandoutOutcome::Granted(metas)
                    }
                    Err(()) => {
                        budget_guard.refund_under_lock();
                        if state.drained_for_finish {
                            blocks_to_drop_outside_lock = blocks;
                        } else {
                            state.recycled.extend(blocks);
                        }
                        HandoutOutcome::CommitRejected
                    }
                }
            }
        };
        drop(blocks_to_drop_outside_lock);
        outcome
    }

    /// Freeze the pool for an `AllStopped` boundary and drain every unadopted
    /// block and lease committed so far. Idempotent if called multiple times
    /// within the same `AllStopped`.
    pub(crate) fn begin_stop_adoption(&self) -> AdoptedBatch<B, L> {
        #[cfg(not(era_cons_pool_loom_harness))]
        debug_assert_eq!(
            self.in_flight_handouts.load(Ordering::Acquire),
            0,
            "stop-free cons handout must not overlap AllStopped adoption"
        );
        let mut state = self.lock_state();
        state.frozen_for_stop = true;
        state.stop_generation = state.stop_generation.wrapping_add(1);
        let blocks = std::mem::take(&mut state.pending_adoption);
        let leases = std::mem::take(&mut state.pending_leases);
        self.shared
            .pending_entries_count
            .store(0, Ordering::Release);
        AdoptedBatch { blocks, leases }
    }

    /// Refresh the shared pacing budget while the pool remains frozen during
    /// an `AllStopped` (called after a collection finishes or a non-collecting
    /// stop reconciles actual allocation debt).
    pub(crate) fn refresh_budget_while_frozen(&self, new_budget_bytes: usize) {
        let state = self.lock_state();
        debug_assert!(state.frozen_for_stop);
        if !state.drained_for_finish {
            self.shared
                .store_budget_and_advance_generation(new_budget_bytes);
        }
    }

    /// Clear `frozen_for_stop` at the end of an `AllStopped` before waking
    /// parked owners. A pool that has entered `drain_for_finish` stays frozen.
    pub(crate) fn unfreeze_after_stop(&self) {
        let mut state = self.lock_state();
        if !state.drained_for_finish {
            state.frozen_for_stop = false;
        }
    }

    /// Terminal era teardown: freeze permanently, drain all unadopted blocks
    /// and leases for final adoption, zero the pacing budget, and drop every
    /// recycled block outside the lock so zero blocks are retained past the
    /// era.
    pub(crate) fn drain_for_finish(&self) -> AdoptedBatch<B, L> {
        #[cfg(not(era_cons_pool_loom_harness))]
        debug_assert_eq!(
            self.in_flight_handouts.load(Ordering::Acquire),
            0,
            "stop-free cons handout must not overlap era-finish drain"
        );
        let (batch, recycled) = {
            let mut state = self.lock_state();
            state.frozen_for_stop = true;
            state.drained_for_finish = true;
            state.stop_generation = state.stop_generation.wrapping_add(1);
            self.shared.store_budget_and_advance_generation(0);
            let blocks = std::mem::take(&mut state.pending_adoption);
            let leases = std::mem::take(&mut state.pending_leases);
            self.shared
                .pending_entries_count
                .store(0, Ordering::Release);
            let recycled = std::mem::take(&mut state.recycled);
            (AdoptedBatch { blocks, leases }, recycled)
        };
        drop(recycled);
        batch
    }

    /// Whether any unadopted stop-free blocks or leases are still pending
    /// adoption.
    #[cfg_attr(era_cons_pool_loom_harness, allow(dead_code))]
    pub(crate) fn has_pending(&self) -> bool {
        self.shared.has_pending_leases()
    }

    /// Number of recycled blocks currently held in the pool (for tests/Loom).
    #[cfg(any(test, feature = "test-support", era_cons_pool_loom_harness))]
    pub(crate) fn recycled_len(&self) -> usize {
        self.lock_state().recycled.len()
    }

    /// Number of pending unadopted blocks currently held in the pool (for
    /// tests/Loom).
    #[cfg(any(test, feature = "test-support", era_cons_pool_loom_harness))]
    pub(crate) fn pending_adoption_len(&self) -> usize {
        self.lock_state().pending_adoption.len()
    }

    /// Whether the pool is currently frozen (for tests/Loom).
    #[cfg(any(test, feature = "test-support", era_cons_pool_loom_harness))]
    pub(crate) fn is_frozen(&self) -> bool {
        self.lock_state().frozen_for_stop
    }
}
