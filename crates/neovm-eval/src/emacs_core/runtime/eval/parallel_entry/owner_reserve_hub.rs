//! Per-era production coordinator for parallel owner cons reserves (ALLOCATION A2b).
//!
//! Replaces A1's `NoGrants` stub with a per-era [`OwnerReserveHub`] owned by
//! [`KeeperEra`]:
//! - Zero global statics: every hub belongs to one admitted parallel era and
//!   drains cleanly into `ParallelHeapEra::drain_owner_cons_reserves_for_finish`
//!   before `ParallelHeapEra::finish_drained`.
//! - Demand-driven: owners register a mailbox without marking work pending;
//!   only an actual miss (`demand_cons_reserve`) or book retirement
//!   (`retire_cons_reserve`) sets `has_pending_work`.
//! - Main pays zero extra work when idle: `with_batch` and
//!   `before_complete_empty` check a single `Relaxed` `AtomicBool` and skip
//!   locking when `false`.
//! - Bounded, traced refusal escalation: non-`Busy` grant refusals are logged
//!   via `tracing::warn!` and counted per owner; after
//!   [`MAX_CONSECUTIVE_REFUSALS`] consecutive refusals, that owner escalates to
//!   `ticket_only = true` so it stops retrying at every stop forever.

use super::super::world::Baton;
use super::owner_book::{OwnerConsReserveChannel, Rejoined};
use neovm_value::tagged::gc::{
    AllStopped, ClosedConsReserve, CollectionError, MeasuredInterval, MutatorKey, ParallelHeapEra,
    RegistrationError, ReserveError,
};
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Consecutive non-`Busy` reserve grant refusals before an owner escalates to
/// `ticket_only = true` and stops requesting reserves at future stops.
pub(crate) const MAX_CONSECUTIVE_REFUSALS: u32 = 4;

/// Point-in-time snapshot of per-era production owner cons reserve activity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OwnerReserveStatsSnapshot {
    pub(crate) grants_issued: u64,
    pub(crate) stop_free_grants: u64,
    pub(crate) non_collecting_grants: u64,
    pub(crate) collecting_grants: u64,
    pub(crate) refill_reclaims: u64,
    pub(crate) retired_reclaimed: u64,
    pub(crate) refusals_recorded: u64,
    pub(crate) ticket_only_escalations: u64,
    pub(crate) busy_deferrals: u64,
    pub(crate) infrastructure_errors: u64,
}

/// Era-scoped cold counters for [`OwnerReserveHub`]. Updated strictly with
/// `Relaxed` atomics; read from Main/diagnostics without locking.
#[derive(Debug, Default)]
pub(crate) struct OwnerReserveStats {
    pub(crate) grants_issued: AtomicU64,
    pub(crate) stop_free_grants: AtomicU64,
    pub(crate) non_collecting_grants: AtomicU64,
    pub(crate) collecting_grants: AtomicU64,
    pub(crate) refill_reclaims: AtomicU64,
    pub(crate) retired_reclaimed: AtomicU64,
    pub(crate) refusals_recorded: AtomicU64,
    pub(crate) ticket_only_escalations: AtomicU64,
    pub(crate) busy_deferrals: AtomicU64,
    pub(crate) infrastructure_errors: AtomicU64,
}

impl OwnerReserveStats {
    pub(crate) fn snapshot(&self) -> OwnerReserveStatsSnapshot {
        OwnerReserveStatsSnapshot {
            grants_issued: self.grants_issued.load(Ordering::Relaxed),
            stop_free_grants: self.stop_free_grants.load(Ordering::Relaxed),
            non_collecting_grants: self.non_collecting_grants.load(Ordering::Relaxed),
            collecting_grants: self.collecting_grants.load(Ordering::Relaxed),
            refill_reclaims: self.refill_reclaims.load(Ordering::Relaxed),
            retired_reclaimed: self.retired_reclaimed.load(Ordering::Relaxed),
            refusals_recorded: self.refusals_recorded.load(Ordering::Relaxed),
            ticket_only_escalations: self.ticket_only_escalations.load(Ordering::Relaxed),
            busy_deferrals: self.busy_deferrals.load(Ordering::Relaxed),
            infrastructure_errors: self.infrastructure_errors.load(Ordering::Relaxed),
        }
    }
}

static_assertions::assert_impl_all!(OwnerReserveStats: Send, Sync);

struct OwnerMailbox {
    key: MutatorKey,
    /// `Some(conses_since_grant)` while the owner waits for a grant.
    pending_demand: Option<u64>,
    /// Granted closed book waiting for the owner's next rejoin take.
    granted: Option<ClosedConsReserve>,
    /// True while this owner holds a live bound lease in the registry since
    /// the last collection or reclaim, so a non-collecting refill must reclaim
    /// its spent lease before calling `grant_owner_cons_reserves_stopped`.
    has_live_lease: bool,
    /// Consecutive non-`Busy` refusals on grant attempts for this owner.
    consecutive_refusals: u32,
    /// Escalated after `MAX_CONSECUTIVE_REFUSALS`: ignore further demands.
    ticket_only: bool,
    /// Test-only: true once this owner has received at least one grant in this
    /// era (not reset across collections), so `DeferNonCollectingRefillsUntilCollectionForTest`
    /// lets every owner get its initial detached grant immediately and holds
    /// only subsequent non-collecting grants until a collecting stop grants.
    #[cfg(test)]
    had_grant_for_test: bool,
}

#[derive(Default)]
struct HubState {
    mailboxes: HashMap<NonZeroU64, OwnerMailbox>,
    /// Retired closed reserves awaiting keeper lease reclaim so `Drop` never
    /// sees a non-empty book.
    retired: Vec<ClosedConsReserve>,
}

/// Per-era hub coordinating demand-driven owner cons reserve grants,
/// non-collecting refills, stopped retirement reclaim, and teardown drain.
pub(crate) struct OwnerReserveHub {
    /// Checked with a single `Relaxed` load on non-collecting stops so idle
    /// stops and Main-only workloads take zero locks and pay zero extra work.
    has_pending_work: AtomicBool,
    state: Mutex<HubState>,
    stats: Arc<OwnerReserveStats>,
}

static_assertions::assert_impl_all!(OwnerReserveHub: Send, Sync);

#[cfg(test)]
static FORCE_REFUSAL_FOR_TEST: AtomicBool = AtomicBool::new(false);

/// Test-only RAII guard injecting `ReserveError::Capacity` on every production
/// `OwnerReserveHub` grant attempt to verify bounded per-owner refusal
/// escalation to `ticket_only = true`.
#[cfg(test)]
pub(crate) struct ForceReserveRefusalForTest(());

#[cfg(test)]
impl ForceReserveRefusalForTest {
    pub(crate) fn arm() -> Self {
        FORCE_REFUSAL_FOR_TEST.store(true, Ordering::SeqCst);
        Self(())
    }
}

#[cfg(test)]
impl Drop for ForceReserveRefusalForTest {
    fn drop(&mut self) {
        FORCE_REFUSAL_FOR_TEST.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
static DEFER_NON_COLLECTING_REFILLS_UNTIL_COLLECTION_FOR_TEST: AtomicBool = AtomicBool::new(false);

/// Test-only RAII guard deferring subsequent non-collecting grants for owners
/// that have already received their initial grant (`!after_collection &&
/// mailbox.had_grant_for_test`) until at least one real collecting stop
/// (`after_collection == true`) has granted to a live owner, then automatically
/// disarming so subsequent refills exercise the normal concurrent
/// non-collecting and collecting path. Initial grants remain ungated so owners
/// immediately run detached without a serial-ticket storm.
#[cfg(test)]
pub(crate) struct DeferNonCollectingRefillsUntilCollectionForTest(());

#[cfg(test)]
impl DeferNonCollectingRefillsUntilCollectionForTest {
    pub(crate) fn arm() -> Self {
        DEFER_NON_COLLECTING_REFILLS_UNTIL_COLLECTION_FOR_TEST.store(true, Ordering::SeqCst);
        Self(())
    }
}

#[cfg(test)]
impl Drop for DeferNonCollectingRefillsUntilCollectionForTest {
    fn drop(&mut self) {
        DEFER_NON_COLLECTING_REFILLS_UNTIL_COLLECTION_FOR_TEST.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
static FORCE_STOP_FREE_DISABLED_FOR_TEST: AtomicBool = AtomicBool::new(false);

/// Test-only RAII guard disabling stop-free cons refills so regression tests
/// can deterministically exercise the stopped `OwnerReserveHub` non-collecting
/// refill and `refill_reclaims` fallback path.
#[cfg(test)]
pub(crate) struct ForceStopFreeDisabledForTest(());

#[cfg(test)]
impl ForceStopFreeDisabledForTest {
    pub(crate) fn arm() -> Self {
        FORCE_STOP_FREE_DISABLED_FOR_TEST.store(true, Ordering::SeqCst);
        Self(())
    }
}

#[cfg(test)]
impl Drop for ForceStopFreeDisabledForTest {
    fn drop(&mut self) {
        FORCE_STOP_FREE_DISABLED_FOR_TEST.store(false, Ordering::SeqCst);
    }
}

impl OwnerReserveHub {
    pub(crate) fn new() -> Self {
        Self {
            has_pending_work: AtomicBool::new(false),
            state: Mutex::new(HubState::default()),
            stats: Arc::new(OwnerReserveStats::default()),
        }
    }

    pub(crate) fn stats(&self) -> &Arc<OwnerReserveStats> {
        &self.stats
    }

    /// Fast-path idle check for non-collecting stops (`with_batch` and
    /// `before_complete_empty`). Single `Relaxed` load when idle.
    #[inline(always)]
    pub(crate) fn has_pending_work(&self) -> bool {
        self.has_pending_work.load(Ordering::Relaxed)
    }

    /// Create an owner's channel endpoint registered in this era's hub.
    /// Does not mark pending work: grants stay strictly demand-driven.
    pub(crate) fn endpoint_for(
        self: &Arc<Self>,
        key: MutatorKey,
    ) -> Box<dyn OwnerConsReserveChannel> {
        let reg = key.registration();
        {
            let mut state = self.lock_state();
            let previous = state.mailboxes.insert(
                reg,
                OwnerMailbox {
                    key,
                    pending_demand: None,
                    granted: None,
                    has_live_lease: false,
                    consecutive_refusals: 0,
                    ticket_only: false,
                    #[cfg(test)]
                    had_grant_for_test: false,
                },
            );
            if let Some(unclaimed) = previous.and_then(|mailbox| mailbox.granted) {
                state.retired.push(unclaimed);
                self.has_pending_work.store(true, Ordering::Release);
            }
        }
        Box::new(OwnerReserveEndpoint {
            hub: Arc::clone(self),
            reg,
        })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn refresh_pending_flag(&self, state: &HubState) {
        let still_pending = !state.retired.is_empty()
            || state.mailboxes.values().any(|mailbox| {
                !mailbox.ticket_only
                    && mailbox.pending_demand.is_some()
                    && mailbox.granted.is_none()
            });
        self.has_pending_work
            .store(still_pending, Ordering::Release);
    }

    /// Service retired books and pending owner demands during an [`AllStopped`]
    /// stop on the keeper thread.
    ///
    /// When `after_collection` is `true`, `collect_requested` has already
    /// returned every live owner cons lease and cleared every registry book
    /// binding on this stop.
    #[cold]
    pub(crate) fn service_stopped(
        &self,
        era: &ParallelHeapEra<'_, Baton>,
        stopped: &AllStopped<'_>,
        after_collection: bool,
    ) {
        let (retired, requests) = {
            let mut state = self.lock_state();
            let mut retired = std::mem::take(&mut state.retired);
            if after_collection {
                // A completed STW collection returned all leases, cleared all
                // registry book bindings, and reclaimed memory: reset
                // `has_live_lease`, `consecutive_refusals`, and `ticket_only`
                // so previously degraded owners get a clean slate.
                for mailbox in state.mailboxes.values_mut() {
                    mailbox.has_live_lease = false;
                    mailbox.consecutive_refusals = 0;
                    mailbox.ticket_only = false;
                    if let Some(stale) = mailbox.granted.take() {
                        retired.push(stale);
                        mailbox.pending_demand.get_or_insert(0);
                    }
                }
            }
            #[cfg(test)]
            let defer_non_collecting_refills = !after_collection
                && DEFER_NON_COLLECTING_REFILLS_UNTIL_COLLECTION_FOR_TEST.load(Ordering::Acquire);
            #[cfg(not(test))]
            let defer_non_collecting_refills = false;
            let mut requests = Vec::new();
            for mailbox in state.mailboxes.values() {
                if mailbox.ticket_only || mailbox.granted.is_some() {
                    continue;
                }
                if let Some(conses_since_grant) = mailbox.pending_demand {
                    let needs_refill_reclaim = !after_collection && mailbox.has_live_lease;
                    #[cfg(test)]
                    if defer_non_collecting_refills && mailbox.had_grant_for_test {
                        continue;
                    }
                    #[cfg(not(test))]
                    let _ = defer_non_collecting_refills;
                    requests.push((mailbox.key, conses_since_grant, needs_refill_reclaim));
                }
            }
            (retired, requests)
        };

        // Step 1: Reclaim retired books so their unused block tails return to
        // the heap promptly and `ClosedConsReserve::drop` sees empty leases.
        let mut deferred_retired = Vec::new();
        if !retired.is_empty() {
            if after_collection {
                // `collect_requested` already returned every lease on this stop.
                let count = retired.len() as u64;
                drop(retired);
                self.stats
                    .retired_reclaimed
                    .fetch_add(count, Ordering::Relaxed);
            } else {
                let mut regs = Vec::with_capacity(retired.len());
                for book in &retired {
                    if let Some(reg) = book.registration()
                        && !regs.contains(&reg)
                    {
                        regs.push(reg);
                    }
                }
                match era.reclaim_owner_cons_registrations_stopped(stopped, &regs) {
                    Ok(_) => {
                        let _ = era.reclaim_retired_owner_cons();
                        let count = retired.len() as u64;
                        drop(retired);
                        self.stats
                            .retired_reclaimed
                            .fetch_add(count, Ordering::Relaxed);
                    }
                    Err(RegistrationError::Busy) => {
                        self.stats.busy_deferrals.fetch_add(1, Ordering::Relaxed);
                        deferred_retired = retired;
                    }
                    Err(err) => {
                        tracing::warn!(
                            ?err,
                            retired_count = retired.len(),
                            "stopped reclaim of retired owner cons reserves refused; retaining for teardown"
                        );
                        deferred_retired = retired;
                    }
                }
            }
        }

        // Step 2: For non-collecting refills where an owner exhausted a prior
        // grant, reclaim its spent lease before issuing the replacement grant.
        let mut refill_regs = Vec::new();
        for &(key, _, needs_refill_reclaim) in &requests {
            if needs_refill_reclaim {
                refill_regs.push(key.registration());
            }
        }
        let mut refill_reclaimed = false;
        if !refill_regs.is_empty() {
            match era.reclaim_owner_cons_registrations_stopped(stopped, &refill_regs) {
                Ok(reclaimed) => {
                    refill_reclaimed = true;
                    if reclaimed > 0 {
                        self.stats
                            .refill_reclaims
                            .fetch_add(reclaimed as u64, Ordering::Relaxed);
                    }
                }
                Err(RegistrationError::Busy) => {
                    self.stats.busy_deferrals.fetch_add(1, Ordering::Relaxed);
                    let mut state = self.lock_state();
                    state.retired.extend(deferred_retired);
                    self.refresh_pending_flag(&state);
                    return;
                }
                Err(err) => {
                    // Infrastructure / protocol error (e.g. `OpenRegion`,
                    // `Poisoned`): trace and surface in `infrastructure_errors`
                    // without charging individual owners toward `ticket_only`.
                    tracing::warn!(
                        ?err,
                        owners = refill_regs.len(),
                        "non-collecting refill reclaim of owner cons leases refused"
                    );
                    self.stats
                        .infrastructure_errors
                        .fetch_add(1, Ordering::Relaxed);
                    let mut state = self.lock_state();
                    state.retired.extend(deferred_retired);
                    for &(key, _, needs_refill) in &requests {
                        if needs_refill
                            && let Some(mailbox) = state.mailboxes.get_mut(&key.registration())
                            && mailbox.key == key
                        {
                            mailbox.pending_demand = None;
                        }
                    }
                    self.refresh_pending_flag(&state);
                    return;
                }
            }
        }

        // Step 3: Batch-grant reserves for all pending demands.
        let batch_result = if requests.is_empty() {
            None
        } else {
            #[cfg(test)]
            let injected = FORCE_REFUSAL_FOR_TEST.load(Ordering::Acquire);
            #[cfg(not(test))]
            let injected = false;
            if injected {
                Some(Ok(requests
                    .iter()
                    .map(|&(key, _, _)| (key, Err(ReserveError::Capacity)))
                    .collect()))
            } else {
                let batch_reqs: Vec<(MutatorKey, MeasuredInterval)> = requests
                    .iter()
                    .map(|&(key, conses, _)| (key, MeasuredInterval { conses }))
                    .collect();
                Some(era.grant_owner_cons_reserves_stopped(stopped, &batch_reqs))
            }
        };

        // Step 4: Commit outcomes under `hub.state` lock and refresh the idle
        // fast-path flag atomically with respect to concurrent owner demands.
        let mut state = self.lock_state();
        state.retired.extend(deferred_retired);
        if refill_reclaimed {
            for reg in &refill_regs {
                if let Some(mailbox) = state.mailboxes.get_mut(reg) {
                    mailbox.has_live_lease = false;
                }
            }
        }
        if let Some(result) = batch_result {
            match result {
                Ok(outcomes) => {
                    for (key, outcome) in outcomes {
                        match outcome {
                            Ok(closed) => {
                                let HubState { mailboxes, retired } = &mut *state;
                                if let Some(mailbox) = mailboxes.get_mut(&key.registration())
                                    && mailbox.key == key
                                {
                                    if let Some(prev) = mailbox.granted.replace(closed) {
                                        retired.push(prev);
                                    }
                                    mailbox.has_live_lease = true;
                                    #[cfg(test)]
                                    {
                                        mailbox.had_grant_for_test = true;
                                    }
                                    mailbox.pending_demand = None;
                                    mailbox.consecutive_refusals = 0;
                                    self.stats.grants_issued.fetch_add(1, Ordering::Relaxed);
                                    if after_collection {
                                        self.stats
                                            .collecting_grants
                                            .fetch_add(1, Ordering::Relaxed);
                                        #[cfg(test)]
                                        DEFER_NON_COLLECTING_REFILLS_UNTIL_COLLECTION_FOR_TEST
                                            .store(false, Ordering::Release);
                                    } else {
                                        self.stats
                                            .non_collecting_grants
                                            .fetch_add(1, Ordering::Relaxed);
                                    }
                                } else {
                                    // Owner retired before install: retain closed book so
                                    // `Drop` never sees a non-empty reserve.
                                    retired.push(closed);
                                }
                            }
                            Err(ReserveError::CollectorBusy) => {
                                // CollectorBusy is transient: defer without
                                // charging this owner toward `ticket_only`.
                                self.stats.busy_deferrals.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(
                                err @ (ReserveError::Capacity
                                | ReserveError::NotOwnersBook
                                | ReserveError::ForeignOwner
                                | ReserveError::ForeignBook
                                | ReserveError::ReserveHeld
                                | ReserveError::RegionOpen
                                | ReserveError::SerialRegionOpen
                                | ReserveError::InvalidReserve
                                | ReserveError::WrongHeap
                                | ReserveError::InvalidStop
                                | ReserveError::ReserveMiss
                                | ReserveError::StaleClosedBook),
                            ) => {
                                tracing::warn!(
                                    owner = key.owner(),
                                    registration = key.registration().get(),
                                    ?err,
                                    "owner cons reserve grant refused"
                                );
                                self.record_owner_refusal_locked(
                                    &mut state,
                                    key,
                                    "per_owner_grant",
                                );
                            }
                        }
                    }
                }
                Err(
                    CollectionError::Busy | CollectionError::Registration(RegistrationError::Busy),
                ) => {
                    self.stats.busy_deferrals.fetch_add(1, Ordering::Relaxed);
                }
                Err(err) => {
                    // Batch-level infrastructure error (e.g. `Publication`,
                    // `Identity`, `OutstandingLoan`, `ResidualSatb`,
                    // `Poisoned`): trace and surface without degrading
                    // requesting owners to `ticket_only`.
                    tracing::warn!(
                        ?err,
                        owners = requests.len(),
                        "owner cons reserve batch grant refused"
                    );
                    self.stats
                        .infrastructure_errors
                        .fetch_add(1, Ordering::Relaxed);
                    for &(key, _, _) in &requests {
                        if let Some(mailbox) = state.mailboxes.get_mut(&key.registration())
                            && mailbox.key == key
                        {
                            mailbox.pending_demand = None;
                        }
                    }
                }
            }
        }
        self.refresh_pending_flag(&state);
    }

    fn record_owner_refusal_locked(&self, state: &mut HubState, key: MutatorKey, stage: &str) {
        self.stats.refusals_recorded.fetch_add(1, Ordering::Relaxed);
        let Some(mailbox) = state.mailboxes.get_mut(&key.registration()) else {
            return;
        };
        if mailbox.key != key || mailbox.ticket_only {
            return;
        }
        mailbox.consecutive_refusals = mailbox.consecutive_refusals.saturating_add(1);
        if mailbox.consecutive_refusals >= MAX_CONSECUTIVE_REFUSALS {
            mailbox.ticket_only = true;
            mailbox.pending_demand = None;
            self.stats
                .ticket_only_escalations
                .fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                owner = key.owner(),
                registration = key.registration().get(),
                stage,
                refusals = mailbox.consecutive_refusals,
                "escalating parallel owner to ticket-only cons allocation after repeated reserve refusals"
            );
        }
    }

    /// Drain every retired and unclaimed [`ClosedConsReserve`] for era teardown.
    ///
    /// Called on the keeper thread after all scoped owner threads have joined,
    /// immediately before `ParallelHeapEra::drain_owner_cons_reserves_for_finish`.
    #[cold]
    pub(crate) fn drain_all_for_finish(&self) -> Vec<ClosedConsReserve> {
        let mut state = self.lock_state();
        let mut out = std::mem::take(&mut state.retired);
        for (_, mailbox) in state.mailboxes.drain() {
            if let Some(unclaimed) = mailbox.granted {
                out.push(unclaimed);
            }
        }
        self.has_pending_work.store(false, Ordering::Release);
        out
    }
}

struct OwnerReserveEndpoint {
    hub: Arc<OwnerReserveHub>,
    reg: NonZeroU64,
}

impl OwnerConsReserveChannel for OwnerReserveEndpoint {
    fn allows_stop_free_refill(&self) -> bool {
        #[cfg(test)]
        if FORCE_STOP_FREE_DISABLED_FOR_TEST.load(Ordering::Acquire)
            || FORCE_REFUSAL_FOR_TEST.load(Ordering::Acquire)
            || DEFER_NON_COLLECTING_REFILLS_UNTIL_COLLECTION_FOR_TEST.load(Ordering::Acquire)
        {
            return false;
        }
        true
    }

    fn note_stop_free_grant(&self) {
        self.hub.stats.grants_issued.fetch_add(1, Ordering::Relaxed);
        self.hub
            .stats
            .stop_free_grants
            .fetch_add(1, Ordering::Relaxed);
    }

    fn demand_cons_reserve(&self, conses_since_grant: u64) {
        self.demand_cons_reserve_with_lease(conses_since_grant, false);
    }

    fn demand_cons_reserve_with_lease(&self, conses_since_grant: u64, holds_live_lease: bool) {
        let mut state = self.hub.lock_state();
        let Some(mailbox) = state.mailboxes.get_mut(&self.reg) else {
            return;
        };
        if holds_live_lease {
            mailbox.has_live_lease = true;
        }
        if mailbox.ticket_only || mailbox.granted.is_some() {
            return;
        }
        mailbox.pending_demand = Some(conses_since_grant);
        self.hub.has_pending_work.store(true, Ordering::Release);
    }

    fn take_granted_cons_reserve(&self, _rejoined: &Rejoined) -> Option<ClosedConsReserve> {
        let mut state = self.hub.lock_state();
        state
            .mailboxes
            .get_mut(&self.reg)
            .and_then(|mailbox| mailbox.granted.take())
    }

    fn retire_cons_reserve(&self, closed: ClosedConsReserve) {
        let mut state = self.hub.lock_state();
        if let Some(unclaimed) = state
            .mailboxes
            .remove(&self.reg)
            .and_then(|mailbox| mailbox.granted)
        {
            state.retired.push(unclaimed);
        }
        state.retired.push(closed);
        self.hub.has_pending_work.store(true, Ordering::Release);
    }
}
