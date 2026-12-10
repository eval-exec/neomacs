//! L6.1: the dedicated keeper service entry.
//!
//! The keeper owns no Lisp Context. It validates the prepared era start on its
//! own OS thread, admits its local GEN1 era through the existing scoped-era
//! adapter, and runs one service body over that admitted era. The body is the
//! keeper's control for the era, including a real stop. The collector surface
//! lands in L6.5. The serial ring is L6.7. No production spawner exists yet.

use super::super::super::world::{Baton, PreparedHeapTransferProductionEra};
use super::super::owner_reserve_hub::{OwnerReserveHub, OwnerReserveStats};
use super::bootstrap::{PreparedEraStart, ReturnedEraEnd};
use neovm_value::tagged::gc::heap_transfer::{
    HeapTransferCompletion, RetainedTransferFailure, ScopedEraError, ScopedEraFailure,
    TransferError,
};
use std::num::NonZeroU64;

use crate::emacs_core::jit::parallel::{NmjitCodeRegistry, NmjitRegistryError};
use neovm_value::tagged::gc::{
    AllStopped, CollectionError, CollectionReport, HeapIdentity, MutatorKey, MutatorPermit,
    OwnerReservesDrained, ParallelHeapEra, RegistrationError, RendezvousError, StopAttempt,
};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

/// Point-in-time snapshot of production stop-bound grace reclamation (`B18`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EraGraceStatsSnapshot {
    pub(crate) receipts_minted: u64,
    pub(crate) symbol_tables_reclaimed: u64,
    pub(crate) symbol_table_bytes_freed: u64,
    pub(crate) nmjit_leaves_reclaimed: u64,
    pub(crate) busy_deferrals: u64,
}

/// Era-scoped production counters for `EraGraceReceipt` reclamation (`B18`).
/// Updated strictly on the keeper thread during `AllStopped` with cold
/// `Relaxed` atomics; read from Main/diagnostics without locking.
#[derive(Debug, Default)]
pub(crate) struct EraGraceStats {
    pub(crate) receipts_minted: AtomicU64,
    pub(crate) symbol_tables_reclaimed: AtomicU64,
    pub(crate) symbol_table_bytes_freed: AtomicU64,
    pub(crate) nmjit_leaves_reclaimed: AtomicU64,
    pub(crate) busy_deferrals: AtomicU64,
}

impl EraGraceStats {
    pub(crate) fn snapshot(&self) -> EraGraceStatsSnapshot {
        EraGraceStatsSnapshot {
            receipts_minted: self.receipts_minted.load(Ordering::Relaxed),
            symbol_tables_reclaimed: self.symbol_tables_reclaimed.load(Ordering::Relaxed),
            symbol_table_bytes_freed: self.symbol_table_bytes_freed.load(Ordering::Relaxed),
            nmjit_leaves_reclaimed: self.nmjit_leaves_reclaimed.load(Ordering::Relaxed),
            busy_deferrals: self.busy_deferrals.load(Ordering::Relaxed),
        }
    }
}

static_assertions::assert_impl_all!(EraGraceStats: Send, Sync);

/// Private proof that the current thread is the keeper's service thread.
#[must_use]
pub(crate) struct KeeperThreadToken {
    // Recorded for L6.2 diagnostics; the proof itself is minting on the
    // service thread plus `!Send`.
    _thread: ThreadId,
    _local: PhantomData<Rc<()>>,
}

impl KeeperThreadToken {
    fn mint() -> Self {
        Self {
            _thread: std::thread::current().id(),
            _local: PhantomData,
        }
    }
}

static_assertions::assert_not_impl_any!(KeeperThreadToken: Send, Sync, Clone, Copy);

/// The keeper-local era state for one service step. It borrows the era that
/// `with_production_era` admits and finishes around the body, so it never
/// crosses the thread or outlives that era.
pub(crate) struct KeeperEra<'service, 'heap> {
    _token: KeeperThreadToken,
    // `stop` reads this field, so a non-test `expect(dead_code)` on it is
    // unfulfilled. The expectation stays on `stop`, which the empty body
    // does not call.
    era: &'service ParallelHeapEra<'heap, Baton>,
    nmjit_registry: Arc<NmjitCodeRegistry>,
    grace_stats: Arc<EraGraceStats>,
    /// Per-era production coordinator for owner cons reserve grants and
    /// retired-book reclamation (ALLOCATION A2b).
    owner_reserves: Arc<OwnerReserveHub>,
    /// Last `AllStopped` epoch on which `reclaim_grace_stopped` already minted
    /// a receipt and ran reclamation, preventing a single stop (e.g.
    /// `collect_stopped` followed by `with_batch` on the same `AllStopped`)
    /// from running a duplicate grace pass that would clear one-shot
    /// `live_on_stopped_stacks` and double-count deferrals.
    last_grace_reclaim_epoch: std::cell::Cell<Option<std::num::NonZeroU64>>,
    /// Last `(AllStopped::epoch, after_collection)` serviced by
    /// `service_owner_reserves_stopped`, preventing a single stop
    /// (`collect_stopped` followed by `with_batch`) from servicing reserves
    /// twice on the same stop. Note: in-ticket `(garbage-collect)` returns
    /// `IntervalEnd::Collect` -> `Step::End(batch)` (`driver_core.rs:1389,1455`)
    /// and collects in a fresh `AllStopped` epoch; storing the `after_collection`
    /// flag ensures that even if a collection ever ran after a non-collecting
    /// service in the same epoch, post-collection bookkeeping would still run.
    last_reserve_service_epoch: std::cell::Cell<Option<(std::num::NonZeroU64, bool)>>,
}

impl<'service, 'heap> KeeperEra<'service, 'heap> {
    fn new(era: &'service ParallelHeapEra<'heap, Baton>) -> Self {
        Self {
            _token: KeeperThreadToken::mint(),
            era,
            nmjit_registry: Arc::new(NmjitCodeRegistry::for_era_heap(era.heap_identity())),
            grace_stats: Arc::new(EraGraceStats::default()),
            owner_reserves: Arc::new(OwnerReserveHub::new()),
            last_grace_reclaim_epoch: std::cell::Cell::new(None),
            last_reserve_service_epoch: std::cell::Cell::new(None),
        }
    }

    /// Reclaim retired owner cons reserves (draining `OwnerReserveHub` after
    /// all scoped owner threads have joined) and mint the
    /// [`OwnerReservesDrained`] proof required by `with_production_era` ->
    /// `era.finish_drained`.
    pub(crate) fn drain_owner_reserves_for_finish(
        &self,
    ) -> Result<OwnerReservesDrained, RegistrationError> {
        let retired = self.owner_reserves.drain_all_for_finish();
        self.era.drain_owner_cons_reserves_for_finish(retired)
    }

    pub(crate) fn owner_reserves(&self) -> &Arc<OwnerReserveHub> {
        &self.owner_reserves
    }

    pub(crate) fn owner_reserve_stats(&self) -> &Arc<OwnerReserveStats> {
        self.owner_reserves.stats()
    }

    /// Single `Relaxed` load checking whether any owner cons reserve demand or
    /// retired book awaits keeper work at this stop.
    #[inline(always)]
    pub(crate) fn has_pending_owner_reserve_work(&self) -> bool {
        self.owner_reserves.has_pending_work()
    }

    /// Service pending owner cons reserve demands and retired books once per
    /// `AllStopped` epoch (and never skipping post-collection bookkeeping if
    /// `after_collection` escalates from `false` to `true` in the same epoch).
    #[cold]
    pub(crate) fn service_owner_reserves_stopped(
        &self,
        stopped: &AllStopped<'_>,
        after_collection: bool,
    ) {
        let epoch = stopped.epoch();
        if let Some((prev_epoch, prev_after_collection)) = self.last_reserve_service_epoch.get()
            && prev_epoch == epoch
            && (prev_after_collection || !after_collection)
        {
            return;
        }
        self.last_reserve_service_epoch
            .set(Some((epoch, after_collection)));
        self.owner_reserves
            .service_stopped(self.era, stopped, after_collection);
    }

    pub(crate) fn nmjit_registry(&self) -> &Arc<NmjitCodeRegistry> {
        &self.nmjit_registry
    }

    pub(crate) fn grace_stats(&self) -> &Arc<EraGraceStats> {
        &self.grace_stats
    }

    /// Whether retired symbol tables or retired `nmjit` leaves await a
    /// stop-bound `EraGraceReceipt` pass (`B18`).
    pub(crate) fn has_pending_grace_work(&self) -> bool {
        self.era.has_retired_symbol_tables() || self.nmjit_registry.has_retired()
    }

    /// Mint one stop-bound [`neovm_value::tagged::gc::EraGraceReceipt`] on the
    /// keeper thread and reclaim retired `PublishedSymbolTables` predecessors
    /// and retired `NmjitCodeRegistry` executable mappings (`B18`).
    ///
    /// Never fails the surrounding stop or poisons the era:
    /// - `Busy` (e.g. `nmjit` `active_calls > 0` or contended metadata)
    ///   records a deferral in `grace_stats` and leaves retired entries
    ///   retained for a later stop;
    /// - `Poisoned` fails closed and retains all retired tables and mappings.
    pub(crate) fn reclaim_grace_stopped(&self, stopped: &mut AllStopped<'_>) {
        let epoch = stopped.epoch();
        if self.last_grace_reclaim_epoch.get() == Some(epoch) {
            return;
        }
        let mut receipt = match stopped.mint_grace_receipt() {
            Ok(receipt) => receipt,
            Err(RendezvousError::Busy) => {
                self.grace_stats
                    .busy_deferrals
                    .fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(RendezvousError::Poisoned) => return,
            Err(
                err @ (RendezvousError::Identity
                | RendezvousError::Loan
                | RendezvousError::Publication
                | RendezvousError::Generation
                | RendezvousError::Readers
                | RendezvousError::Capacity
                | RendezvousError::Root
                | RendezvousError::Registration(_)
                | RendezvousError::TelemetryStoppedGcUnavailable),
            ) => {
                tracing::warn!(?err, "B18 keeper grace receipt mint refused");
                return;
            }
        };
        self.last_grace_reclaim_epoch.set(Some(epoch));
        // Non-GC L0 stop (R1d / §5.5): let stopped non-export-pinned mutators
        // advance the global QSBR epoch and reclaim any grace-eligible,
        // GC-discharged orphan backings without discharging active concurrent-
        // mark work or overriding live marker/export pins.
        let _ = self
            .era
            .reclaim_registry()
            .try_advance_and_reclaim_orphans();
        self.grace_stats
            .receipts_minted
            .fetch_add(1, Ordering::Relaxed);

        match receipt.reclaim_symbol_tables() {
            Ok(sym) => {
                if sym.reclaimed > 0 {
                    self.grace_stats
                        .symbol_tables_reclaimed
                        .fetch_add(sym.reclaimed as u64, Ordering::Relaxed);
                }
                if sym.freed_bytes > 0 {
                    self.grace_stats
                        .symbol_table_bytes_freed
                        .fetch_add(sym.freed_bytes as u64, Ordering::Relaxed);
                }
            }
            Err(RegistrationError::Busy) => {
                self.grace_stats
                    .busy_deferrals
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(RegistrationError::Poisoned) => {}
            Err(
                err @ (RegistrationError::WrongHeap
                | RegistrationError::WrongOwner
                | RegistrationError::StaleRegistration
                | RegistrationError::DuplicateOwner
                | RegistrationError::WrongThread
                | RegistrationError::OwnerReserveHeld
                | RegistrationError::Exhausted
                | RegistrationError::Capacity
                | RegistrationError::OutstandingLoan
                | RegistrationError::OpenRegion
                | RegistrationError::ResidualSatb
                | RegistrationError::Publication
                | RegistrationError::PendingRoots
                | RegistrationError::PendingYoung),
            ) => {
                tracing::warn!(?err, "B18 symbol-table grace reclamation refused");
            }
        }

        match self.nmjit_registry.reclaim_with_grace(&mut receipt) {
            Ok(jit) => {
                if jit.reclaimed > 0 {
                    self.grace_stats
                        .nmjit_leaves_reclaimed
                        .fetch_add(jit.reclaimed as u64, Ordering::Relaxed);
                }
            }
            Err(NmjitRegistryError::Busy) => {
                self.grace_stats
                    .busy_deferrals
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(NmjitRegistryError::Poisoned) => {}
            Err(
                err @ (NmjitRegistryError::Compile(_)
                | NmjitRegistryError::Entry(_)
                | NmjitRegistryError::Rendezvous(_)
                | NmjitRegistryError::WrongHeap
                | NmjitRegistryError::RetiredOrMissing
                | NmjitRegistryError::Exhausted),
            ) => {
                tracing::warn!(?err, "B18 nmjit grace reclamation refused");
            }
        }
    }

    /// The real value-side stop requested on the keeper's own service thread.
    ///
    /// `AllStopped` proves every mutator is stopped. The keeper completes the
    /// epoch before this borrow ends; a dropped proof poisons it.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "keeper tests call the real stop; the empty L6.1 body does not"
        )
    )]
    pub(crate) fn stop(&self) -> Result<AllStopped<'_>, RendezvousError> {
        self.era.stop()
    }

    // The L6.7 driver's methods below carry no `expect(dead_code)`: rustc
    // counts what an item under that expectation calls as used, so the
    // driver's own expectation keeps them live in non-test builds.

    /// L6.7 K8: one stop attempt bounded by BUDGET. A pending attempt leaves
    /// the request standing; the next attempt continues the same epoch.
    pub(crate) fn stop_within(&self, budget: Duration) -> Result<StopAttempt<'_>, RendezvousError> {
        self.era.stop_within(budget)
    }

    /// The registry gate's current holder, for the driver's contention
    /// warning.
    pub(crate) fn gate_holder(&self) -> Option<NonZeroU64> {
        self.era.gate_holder()
    }

    /// L6.7 K4: commit one serial request at the ring's tail.
    pub(crate) fn enqueue_serial(
        &self,
        owner: MutatorKey,
        generation: NonZeroU64,
    ) -> Result<(), RendezvousError> {
        self.era.enqueue_serial(owner, generation)
    }

    /// L6.7 K6: cancel `owner`'s queued request.
    pub(crate) fn cancel_serial(&self, owner: MutatorKey) -> Result<(), RendezvousError> {
        self.era.cancel_serial(owner)
    }

    /// L6.7b b3: commit the Baton group's one request at the ring's tail.
    pub(crate) fn enqueue_baton_group(&self) -> Result<(), RendezvousError> {
        self.era.enqueue_baton_group()
    }

    /// L6.7b b5: put the Baton group's request back at the ring's HEAD.
    pub(crate) fn requeue_baton_group_at_head(&self) -> Result<(), RendezvousError> {
        self.era.requeue_baton_group_at_head()
    }

    /// L6.7c (c): commit a collecting owner's next request at the ring's
    /// HEAD.
    pub(crate) fn requeue_serial_at_head(
        &self,
        owner: MutatorKey,
        generation: NonZeroU64,
    ) -> Result<(), RendezvousError> {
        self.era.requeue_serial_at_head(owner, generation)
    }

    /// L6.7b b3: cancel the Baton group's queued request.
    pub(crate) fn cancel_baton_group(&self) -> Result<(), RendezvousError> {
        self.era.cancel_baton_group()
    }

    /// L6.7 K7: poison the era on a proven invariant break.
    pub(crate) fn poison_era(&self) -> Result<(), RendezvousError> {
        self.era.poison_era()
    }

    /// L6.7 K5: whether aggregate stopped allocation debt meets the heap's GC
    /// threshold (`published + keeper bytes_since_gc >= gc_threshold`).
    pub(crate) fn should_collect_stopped(
        &self,
        stopped: &mut AllStopped<'_>,
    ) -> Result<bool, RendezvousError> {
        self.era.should_collect_stopped(stopped)
    }

    /// L6.7 K5: run one stopped major collection on `stopped`, supplying the
    /// sole canonical Baton World-root walk plus `NmjitCodeRegistry::trace_reloc_roots`
    /// (`JIT-MODERN-r1` D2) so all compiled code relocation roots are traced.
    pub(crate) fn collect_requested(
        &self,
        stopped: &mut AllStopped<'_>,
    ) -> Result<CollectionReport, CollectionError> {
        let nmjit_registry = Arc::clone(&self.nmjit_registry);
        // SAFETY: `self.era` is bound to `Baton` and
        // `Baton::collect_parallel_world_roots` is the canonical complete
        // CURRENT World root walk for this stopped era; `trace_reloc_roots`
        // appends all GC values referenced by active and retired `nmjit` code.
        unsafe {
            self.era
                .collect_requested(stopped, |baton, stopped, roots| {
                    let heads = Baton::collect_parallel_world_roots(baton, stopped, roots)?;
                    nmjit_registry.trace_reloc_roots(roots)?;
                    Ok(heads)
                })
        }
    }

    #[cfg(test)]
    pub(crate) fn charge_serial_bytes_for_test(
        &self,
        stopped: &AllStopped<'_>,
        bytes: usize,
    ) -> Result<(), CollectionError> {
        self.era.charge_serial_bytes_for_test(stopped, bytes)
    }

    #[cfg(test)]
    pub(crate) fn set_gc_threshold_for_test(
        &self,
        stopped: &AllStopped<'_>,
        threshold: usize,
    ) -> Result<(), CollectionError> {
        self.era.set_gc_threshold_for_test(stopped, threshold)
    }

    #[cfg(test)]
    pub(crate) fn gc_threshold_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<usize, CollectionError> {
        self.era.gc_threshold_for_test(stopped)
    }

    #[cfg(test)]
    pub(crate) fn gc_collections_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<usize, CollectionError> {
        self.era.gc_collections_for_test(stopped)
    }

    #[cfg(test)]
    pub(crate) fn inner_era_for_test(&self) -> &'service ParallelHeapEra<'heap, Baton> {
        self.era
    }

    #[cfg(test)]
    pub(crate) fn keeper_baton_for_test(&self) -> &Baton {
        self.era
            .keeper_for_test()
            .expect("keeper era retains its Baton")
    }

    #[cfg(test)]
    pub(crate) fn owns_heap_word_for_test(
        &self,
        stopped: &AllStopped<'_>,
        proof: neovm_value::tagged::gc::HeapWord,
    ) -> Result<bool, CollectionError> {
        self.era.owns_heap_word_for_test(stopped, proof)
    }

    /// ALLOCATION A1 test grants: fill armed owners' test mailboxes at this
    /// stop (`owner_book::test_grants`).
    #[cfg(test)]
    pub(crate) fn grant_test_owner_reserves(&self, stopped: &AllStopped<'_>) {
        super::super::owner_book::test_grants::grant_pending(self.era, stopped);
    }

    #[cfg(test)]
    pub(crate) fn grant_closed_owner_cons_lease_for_test(
        &self,
        stopped: &AllStopped<'_>,
        key: MutatorKey,
    ) -> Result<(), CollectionError> {
        self.era
            .grant_closed_owner_cons_lease_for_test(stopped, key)
    }

    #[cfg(test)]
    pub(crate) fn poison_cons_allocator_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<(), CollectionError> {
        self.era.poison_cons_allocator_for_test(stopped)
    }

    #[cfg(test)]
    pub(crate) fn has_owner_cons_reserves_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<bool, CollectionError> {
        self.era.has_owner_cons_reserves_for_test(stopped)
    }

    #[cfg(test)]
    pub(crate) fn retired_owner_cons_len_for_test(&self) -> usize {
        self.era.retired_owner_cons_len_for_test()
    }

    /// Heap the service thread registers a mutator permit against.
    pub(crate) fn heap_identity(&self) -> HeapIdentity {
        self.era.heap_identity()
    }

    /// Register one mutator on this service thread. Activation and publication
    /// stay on the owner thread; the permit is what crosses.
    pub(crate) fn register(
        &self,
        owner: u64,
        root_capacity: usize,
    ) -> Result<MutatorPermit<'_>, RegistrationError> {
        self.era.register(owner, root_capacity)
    }

    /// Wake parked owners with `Poisoned`. A panicking keeper drop guard
    /// calls this so `thread::scope` joins instead of waiting out the
    /// nextest kill. A dropped `AllStopped` publishes the same word.
    #[cfg(test)]
    pub(crate) fn poison_for_test(&self) {
        self.era.poison_for_test();
    }

    /// Queue one serial request on this era. The product ring is L6.7.
    #[cfg(test)]
    pub(crate) fn enqueue_serial_for_test(
        &self,
        owner: MutatorKey,
        generation: NonZeroU64,
    ) -> Result<u64, RendezvousError> {
        self.era.enqueue_serial_for_test(owner, generation)
    }

    /// Head of the queued ring. Does not grant it.
    #[cfg(test)]
    pub(crate) fn serial_ring_head_for_test(
        &self,
    ) -> Result<(usize, Option<u64>), RendezvousError> {
        self.era.serial_ring_head_for_test()
    }

    /// Drop the probe's head request once the stop has kept it.
    #[cfg(test)]
    pub(crate) fn retire_serial_head_for_test(&self, id: u64) -> Result<(), RendezvousError> {
        self.era.retire_serial_head_for_test(id)
    }
}

static_assertions::assert_not_impl_any!(KeeperEra<'static, 'static>: Send, Sync, Clone, Copy);

/// Why the keeper service could not start or finish. The confined failure
/// stays on the service thread; only [`KeeperStartNotice`] crosses to main.
#[must_use]
pub(crate) enum KeeperStartFailure {
    Scoped(ScopedEraFailure),
    Return(RetainedTransferFailure),
}

impl KeeperStartFailure {
    /// Send metadata for main; this is not a recovery capability.
    pub(crate) fn notice(&self) -> KeeperStartNotice {
        match self {
            Self::Scoped(failure) => KeeperStartNotice::Scoped(failure.reason()),
            Self::Return(failure) => KeeperStartNotice::Return(failure.reason()),
        }
    }
}

impl std::fmt::Debug for KeeperStartFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KeeperStartFailure")
            .field("notice", &self.notice())
            .finish()
    }
}

static_assertions::assert_not_impl_any!(KeeperStartFailure: Send, Sync, Clone, Copy);

/// Send metadata about a refused keeper start. It is not a recovery capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeeperStartNotice {
    Scoped(ScopedEraError),
    Return(TransferError),
}

static_assertions::assert_impl_all!(KeeperStartNotice: Send);

/// Run one keeper service body on this thread's admitted era.
///
/// The body owns the keeper's collector/control for the whole admitted era,
/// including a real stop and its completion. The completion bound keeps a
/// Lisp word, a collector loan, or a local borrow from leaving the era.
pub(crate) fn keeper_serve<R: HeapTransferCompletion>(
    prepared: PreparedEraStart,
    body: impl for<'service, 'heap> FnOnce(&KeeperEra<'service, 'heap>) -> R,
) -> Result<(ReturnedEraEnd, R), KeeperStartFailure> {
    let transfer = prepared.into_heap_transfer();
    let (transfer, result) = transfer
        .with_production_era(|era| {
            let keeper = KeeperEra::new(era);
            let result = body(&keeper);
            let drained = keeper.drain_owner_reserves_for_finish()?;
            Ok((result, drained))
        })
        .map_err(KeeperStartFailure::Scoped)?;
    let end = ReturnedEraEnd::from_transfer(transfer).map_err(KeeperStartFailure::Return)?;
    Ok((end, result))
}

/// Admit and finish one era on this thread with an empty service body.
///
/// L6.1's entry. Stops and lends belong to [`keeper_serve`]'s body. No
/// production spawner exists yet.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "L6.1 keeper service has no production spawner; the keeper tests are the caller"
    )
)]
pub(crate) fn keeper_start(
    prepared: PreparedEraStart,
) -> Result<ReturnedEraEnd, KeeperStartFailure> {
    keeper_serve(prepared, |_| ()).map(|(end, ())| end)
}
