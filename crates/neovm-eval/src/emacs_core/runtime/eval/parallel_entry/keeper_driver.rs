//! L6.7a: the keeper driver over the product era (a3.1).
//!
//! The protocol is [`driver_core`]. This file binds it to the era
//! ([`KeeperEra`]) and to the keeper's custody between two lends of one stop
//! ([`Between`]), and holds the owner's side: [`ChannelPort`] and its lend
//! guard. The names the rows use (`Driver`, `KeeperMsg`, `GrantMsg`,
//! `Breach`, `DriverEnd`, `LendDrop`) are this binding's instances.
#![forbid(unsafe_code)]

use super::driver_core::{
    self, Attempt, Batch, BatchVisitor, CustodyRefused, Head, KeeperOps, ParkedOwner, Refusal,
    RingWaiter, Settle,
};
pub(crate) use super::driver_core::{CollectRefusal, LendDrop};
use super::keeper_custody::{
    KeeperReadyRequest, RestoredKeeper, ReturnedSerialTicket, StoppedKeeper,
};
use super::owned_source::KeeperEra;
use super::serial_park::{Grant, KeeperPort, LendGuard, PortRefusal};
use super::serial_ticket::{ReceiveReason, SerialLendHeld, StoppedSerialTicket};
use super::sync::{Arc, mpsc};
use super::world_turn::{WorldReturned, WorldTurn, WorldTurnIdentity};
use neovm_value::tagged::gc::heap_transfer::{PublishedOwner, with_stop_scope};
use neovm_value::tagged::gc::{
    AllStopped, CollectionReport, Mutator, MutatorKey, RendezvousError, RingClient, SerialGrant,
    StopAttempt, StopPending,
};
use neovm_value::tagged::transport::SharedRoot;
use std::num::NonZeroU64;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[cfg(test)]
static ALLOW_CONCURRENT_WORLD_TICKET_FOR_TEST: AtomicBool = AtomicBool::new(false);

/// Test-only out-of-stop World-ticket hook (`PARALLEL-IN-HOSTED-r6` §5 P1 row 3(a),
/// §7 A1/A7): when enabled, `Between::lend_world` completes the keeper stop
/// immediately after cutting Main's `WorldTurn` so detached parallel owners
/// execute turn-free reads truly concurrently with Main's World mutations.
/// GC collections still stop every owner via `stop_within` (A7).
#[cfg(test)]
pub(crate) fn set_allow_concurrent_world_ticket_for_test(allow: bool) -> bool {
    ALLOW_CONCURRENT_WORLD_TICKET_FOR_TEST.swap(allow, Ordering::AcqRel)
}

#[cfg(test)]
#[inline]
fn allow_concurrent_world_ticket_for_test() -> bool {
    ALLOW_CONCURRENT_WORLD_TICKET_FOR_TEST.load(Ordering::Acquire)
}

/// Owner or Baton group -> keeper.
pub(crate) type KeeperMsg = driver_core::KeeperMsg<
    PublishedOwner,
    ReturnedSerialTicket,
    StoppedSerialTicket,
    ReceiveReason,
    WorldReturned,
    CollectionReport,
>;
/// Keeper -> one owner.
pub(crate) type GrantMsg = driver_core::GrantMsg<StoppedSerialTicket>;
/// Where a collection's report goes: the caller of `garbage-collect`, or
/// nobody (allocation debt).
pub(crate) type CollectReply = Option<mpsc::SyncSender<Result<CollectionReport, CollectRefusal>>>;
/// Keeper -> the Baton group (L6.7b b3).
pub(crate) type GroupMsg = driver_core::GroupMsg<WorldTurn>;
/// The Baton group's enrollment, for its port.
pub(crate) type GroupLink = driver_core::GroupLink<WorldTurn>;
/// A proven invariant break.
pub(crate) type Breach = driver_core::Breach<ReceiveReason, RendezvousError>;
/// Why the driver stopped serving.
pub(crate) type DriverEnd = driver_core::DriverEnd<ReceiveReason, RendezvousError>;
/// The keeper side of L6.7a over the product era.
pub(crate) type Driver<'k, 'service, 'heap> =
    driver_core::Driver<'k, &'k KeeperEra<'service, 'heap>>;

impl<'k, 'service, 'heap> KeeperOps for &'k KeeperEra<'service, 'heap> {
    type Key = MutatorKey;
    type Receipt = PublishedOwner;
    type Ticket = StoppedSerialTicket;
    type Returned = ReturnedSerialTicket;
    type Reason = ReceiveReason;
    type WorldTurn = WorldTurn;
    type WorldReturned = WorldReturned;
    type Error = RendezvousError;
    type Stopped = AllStopped<'k>;
    type Pending = StopPending;
    type Report = CollectionReport;

    fn refusal(error: RendezvousError) -> Refusal {
        match error {
            RendezvousError::Busy => Refusal::Busy,
            // `PublishedOwner::validate_current`: a newer publication
            // superseded the receipt.
            RendezvousError::Generation => Refusal::Superseded,
            _ => Refusal::Other,
        }
    }

    fn owner(key: MutatorKey) -> u64 {
        key.owner()
    }

    fn generation(receipt: &PublishedOwner) -> NonZeroU64 {
        let (_, generation, _) = receipt.serial_facts();
        generation
    }

    fn enqueue(self, key: MutatorKey, generation: NonZeroU64) -> Result<(), RendezvousError> {
        self.enqueue_serial(key, generation)
    }

    fn cancel(self, key: MutatorKey) -> Result<(), RendezvousError> {
        self.cancel_serial(key)
    }

    fn enqueue_group(self) -> Result<(), RendezvousError> {
        self.enqueue_baton_group()
    }

    fn cancel_group(self) -> Result<(), RendezvousError> {
        self.cancel_baton_group()
    }

    fn requeue_group_at_head(self) -> Result<(), RendezvousError> {
        self.requeue_baton_group_at_head()
    }

    fn requeue_owner_at_head(
        self,
        key: MutatorKey,
        generation: NonZeroU64,
    ) -> Result<(), RendezvousError> {
        self.requeue_serial_at_head(key, generation)
    }

    fn stop_within(
        self,
        bound: Duration,
    ) -> Result<Attempt<AllStopped<'k>, StopPending>, RendezvousError> {
        Ok(match KeeperEra::stop_within(self, bound)? {
            StopAttempt::Stopped(stopped) => Attempt::Stopped(stopped),
            StopAttempt::Pending(pending) => Attempt::Pending(pending),
        })
    }

    fn gate_holder(self) -> Option<NonZeroU64> {
        KeeperEra::gate_holder(self)
    }

    fn poison(self) {
        let _ = self.poison_era();
    }

    fn epoch(stopped: &AllStopped<'k>) -> NonZeroU64 {
        stopped.epoch()
    }

    fn trace(stopped: &mut AllStopped<'k>) -> Result<(), RendezvousError> {
        stopped.trace_serial()
    }

    fn should_collect(self, stopped: &mut AllStopped<'k>) -> Result<bool, RendezvousError> {
        self.should_collect_stopped(stopped)
    }

    fn collect_stopped(
        self,
        stopped: &mut AllStopped<'k>,
    ) -> Result<CollectionReport, RendezvousError> {
        let report = self.collect_requested(stopped)?;
        self.reclaim_grace_stopped(stopped);
        self.service_owner_reserves_stopped(stopped, true);
        #[cfg(test)]
        self.grant_test_owner_reserves(stopped);
        Ok(report)
    }

    #[inline(always)]
    fn before_complete_empty(self, stopped: &mut AllStopped<'k>) {
        if self.has_pending_owner_reserve_work() {
            self.service_owner_reserves_stopped(stopped, false);
        }
    }

    fn complete_empty(stopped: AllStopped<'k>) -> Result<(), RendezvousError> {
        stopped.complete().map_err(|failure| failure.reason)
    }

    fn ring_len(stopped: &AllStopped<'k>) -> Result<usize, RendezvousError> {
        stopped.serial_ring_len()
    }

    fn with_batch<V: BatchVisitor<Self>>(
        self,
        mut stopped: AllStopped<'k>,
        visitor: V,
    ) -> Result<V::Output, Breach> {
        if self.has_pending_grace_work() {
            self.reclaim_grace_stopped(&mut stopped);
        }
        if self.has_pending_owner_reserve_work() {
            self.service_owner_reserves_stopped(&stopped, false);
        }
        with_stop_scope(|scope| {
            let keeper = StoppedKeeper::from_scope(scope, stopped)
                .map_err(|(_scope, _stopped, reason)| Breach::Rendezvous(reason))?;
            #[cfg(test)]
            if allow_concurrent_world_ticket_for_test() {
                return visitor.visit(ConcurrentWorldBatch::Live(Between::Fresh(keeper)));
            }
            visitor.visit(Between::Fresh(keeper))
        })
    }
}

/// The keeper between two lends of one stop: nothing is out.
enum Between<'s, 'era> {
    Fresh(StoppedKeeper<'s, 'era>),
    Restored(RestoredKeeper<'s, 'era>),
}

// A `Batch` lends once because `lend`/`lend_world` move it; the
// custody_batch_* compile-fail fixtures pin that only for a batch that is not
// Copy, so the product batch must stay neither Copy nor Clone (lead #14111).
static_assertions::assert_not_impl_any!(Between<'static, 'static>: Copy, Clone);

/// The keeper while the Baton group's World turn is out: the stop stays
/// here (nothing is exported), with the identity of the one turn it cut.
struct WorldLendHeld<'s, 'era> {
    keeper: Between<'s, 'era>,
    cut: WorldTurnIdentity,
}

impl<'s, 'k, 'service, 'heap> Batch<&'k KeeperEra<'service, 'heap>> for Between<'s, 'k> {
    type Ready = KeeperReadyRequest<'s>;
    type Grant = SerialGrant;
    type Held = SerialLendHeld<'s, 'k>;
    type WorldHeld = WorldLendHeld<'s, 'k>;

    fn head(&self) -> Result<Option<Head<MutatorKey>>, RendezvousError> {
        let head = match self {
            Between::Fresh(keeper) => keeper.serial_head()?,
            Between::Restored(keeper) => keeper.serial_head()?,
        };
        Ok(head.map(|client| match client {
            RingClient::Owner { key, .. } => Head::Owner(key),
            RingClient::BatonGroup => Head::BatonGroup,
        }))
    }

    fn ready(&self, receipt: PublishedOwner) -> Result<KeeperReadyRequest<'s>, RendezvousError> {
        match self {
            Between::Fresh(keeper) => keeper.ready_request(receipt),
            Between::Restored(keeper) => keeper.ready_request(receipt),
        }
    }

    fn grant_for(
        &mut self,
        ready: &KeeperReadyRequest<'s>,
    ) -> Result<Option<SerialGrant>, RendezvousError> {
        match self {
            Between::Fresh(keeper) => keeper.grant_for(ready),
            Between::Restored(keeper) => keeper.grant_for(ready),
        }
    }

    fn grant_group(&mut self) -> Result<Option<SerialGrant>, RendezvousError> {
        match self {
            Between::Fresh(keeper) => keeper.grant_group(),
            Between::Restored(keeper) => keeper.grant_group(),
        }
    }

    fn lend(
        self,
        ready: KeeperReadyRequest<'s>,
    ) -> Result<(StoppedSerialTicket, SerialLendHeld<'s, 'k>), CustodyRefused> {
        let lent = match self {
            Between::Fresh(keeper) => keeper.lend_serial(ready),
            Between::Restored(keeper) => keeper.lend_next(ready),
        };
        lent.map(StoppedSerialTicket::from_lend).map_err(|failure| {
            // The failure still holds the stop; finishing it here keeps the
            // epoch from being dropped twice. The era is poisoned anyway.
            let _ = failure.complete_traced();
            CustodyRefused
        })
    }

    fn settle(
        held: SerialLendHeld<'s, 'k>,
        returned: ReturnedSerialTicket,
        grant: SerialGrant,
    ) -> Result<Self, Settle<RendezvousError>> {
        let mut restored = held
            .accept_return(returned)
            .map_err(|_| Settle::NotTheTicketCut)?;
        restored.retire(grant).map_err(Settle::Retire)?;
        Ok(Between::Restored(restored))
    }

    fn lend_world(mut self) -> Result<(WorldTurn, WorldLendHeld<'s, 'k>), CustodyRefused> {
        let (turn, cut) = match &mut self {
            Between::Fresh(keeper) => (keeper.cut_world_turn(), keeper.world_identity()),
            Between::Restored(keeper) => (keeper.cut_world_turn(), keeper.world_identity()),
        };
        Ok((turn, WorldLendHeld { keeper: self, cut }))
    }

    fn settle_world(
        held: WorldLendHeld<'s, 'k>,
        returned: WorldReturned,
        grant: SerialGrant,
    ) -> Result<Self, Settle<RendezvousError>> {
        if returned.identity() != held.cut {
            // `held` drops the stop with the breach the driver reports.
            return Err(Settle::NotTheTicketCut);
        }
        let mut keeper = held.keeper;
        match &mut keeper {
            Between::Fresh(stopped) => stopped.retire(grant),
            Between::Restored(restored) => restored.retire(grant),
        }
        .map_err(Settle::Retire)?;
        Ok(keeper)
    }

    fn complete(self) -> Result<(), RendezvousError> {
        match self {
            Between::Fresh(keeper) => keeper.complete_traced(),
            Between::Restored(keeper) => keeper.complete_traced(),
        }
        .map_err(|failure| failure.reason)
    }
}

/// Test-only `Batch` policy wrapper injected once in `KeeperOps::with_batch`
/// when `allow_concurrent_world_ticket_for_test()` is armed: keeps the
/// production `Between` state machine free of `#[cfg(test)]` variants while
/// letting P1 atomicity rows run detached parallel readers concurrently with
/// Main's World mutations. GC collections still stop every owner via
/// `stop_within` on the next batch (A7).
#[cfg(test)]
enum ConcurrentWorldBatch<'s, 'era> {
    Live(Between<'s, 'era>),
    Completed,
}

#[cfg(test)]
enum ConcurrentWorldGrant {
    Live(SerialGrant),
    RetiredEarly,
}

#[cfg(test)]
struct ConcurrentWorldHeld<'s, 'era> {
    keeper: ConcurrentWorldBatch<'s, 'era>,
    cut: WorldTurnIdentity,
}

#[cfg(test)]
impl<'s, 'k, 'service, 'heap> Batch<&'k KeeperEra<'service, 'heap>>
    for ConcurrentWorldBatch<'s, 'k>
{
    type Ready = KeeperReadyRequest<'s>;
    type Grant = ConcurrentWorldGrant;
    type Held = SerialLendHeld<'s, 'k>;
    type WorldHeld = ConcurrentWorldHeld<'s, 'k>;

    fn head(&self) -> Result<Option<Head<MutatorKey>>, RendezvousError> {
        match self {
            Self::Live(inner) => inner.head(),
            Self::Completed => Ok(None),
        }
    }

    fn ready(&self, receipt: PublishedOwner) -> Result<KeeperReadyRequest<'s>, RendezvousError> {
        match self {
            Self::Live(inner) => inner.ready(receipt),
            Self::Completed => Err(RendezvousError::Publication),
        }
    }

    fn grant_for(
        &mut self,
        ready: &KeeperReadyRequest<'s>,
    ) -> Result<Option<ConcurrentWorldGrant>, RendezvousError> {
        match self {
            Self::Live(inner) => Ok(inner.grant_for(ready)?.map(ConcurrentWorldGrant::Live)),
            Self::Completed => Ok(None),
        }
    }

    fn grant_group(&mut self) -> Result<Option<ConcurrentWorldGrant>, RendezvousError> {
        let Self::Live(inner) = self else {
            return Ok(None);
        };
        let Some(grant) = inner.grant_group()? else {
            return Ok(None);
        };
        match inner {
            Between::Fresh(keeper) => keeper.retire(grant)?,
            Between::Restored(keeper) => keeper.retire(grant)?,
        }
        Ok(Some(ConcurrentWorldGrant::RetiredEarly))
    }

    fn lend(
        self,
        ready: KeeperReadyRequest<'s>,
    ) -> Result<(StoppedSerialTicket, SerialLendHeld<'s, 'k>), CustodyRefused> {
        match self {
            Self::Live(inner) => inner.lend(ready),
            Self::Completed => Err(CustodyRefused),
        }
    }

    fn settle(
        held: SerialLendHeld<'s, 'k>,
        returned: ReturnedSerialTicket,
        grant: ConcurrentWorldGrant,
    ) -> Result<Self, Settle<RendezvousError>> {
        let ConcurrentWorldGrant::Live(grant) = grant else {
            return Err(Settle::Retire(RendezvousError::Publication));
        };
        Between::settle(held, returned, grant).map(Self::Live)
    }

    fn lend_world(self) -> Result<(WorldTurn, ConcurrentWorldHeld<'s, 'k>), CustodyRefused> {
        let Self::Live(mut inner) = self else {
            return Err(CustodyRefused);
        };
        let (turn, cut) = match &mut inner {
            Between::Fresh(keeper) => (keeper.cut_world_turn(), keeper.world_identity()),
            Between::Restored(keeper) => (keeper.cut_world_turn(), keeper.world_identity()),
        };
        // Complete the stop right after cutting Main's WorldTurn so detached
        // parallel owners resume and execute turn-free reads concurrently with
        // Main's World mutations.
        inner.complete().map_err(|_| CustodyRefused)?;
        Ok((
            turn,
            ConcurrentWorldHeld {
                keeper: Self::Completed,
                cut,
            },
        ))
    }

    fn settle_world(
        held: ConcurrentWorldHeld<'s, 'k>,
        returned: WorldReturned,
        grant: ConcurrentWorldGrant,
    ) -> Result<Self, Settle<RendezvousError>> {
        if returned.identity() != held.cut {
            return Err(Settle::NotTheTicketCut);
        }
        match (held.keeper, grant) {
            (Self::Completed, ConcurrentWorldGrant::RetiredEarly) => Ok(Self::Completed),
            (Self::Live(inner), ConcurrentWorldGrant::Live(grant)) => Between::settle_world(
                WorldLendHeld {
                    keeper: inner,
                    cut: held.cut,
                },
                returned,
                grant,
            )
            .map(Self::Live),
            _ => Err(Settle::Retire(RendezvousError::Publication)),
        }
    }

    fn complete(self) -> Result<(), RendezvousError> {
        match self {
            Self::Live(inner) => inner.complete(),
            Self::Completed => Ok(()),
        }
    }
}

/// A contended gate, for the owner's own retries.
fn busy(error: RendezvousError) -> bool {
    error == RendezvousError::Busy
}

/// The owner's guard over one lent ticket (K7). Armed from the grant until
/// the ticket goes back.
pub(crate) struct ChannelLend {
    owner: u64,
    inbox: mpsc::Sender<KeeperMsg>,
    armed: bool,
}

impl LendGuard for ChannelLend {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for ChannelLend {
    fn drop(&mut self) {
        if self.armed {
            let cause = if std::thread::panicking() {
                LendDrop::Unwound
            } else {
                LendDrop::Leaked
            };
            let _ = self.inbox.send(KeeperMsg::Abandon {
                owner: self.owner,
                cause,
            });
        }
    }
}

/// The product [`KeeperPort`]: the owner's era mutator, the keeper's inbox,
/// this owner's grant channel, and the driver's level-triggered
/// `publishing_owners` counter (`E6-P.4`). Each request publishes again: a
/// receipt is single-use, and the request is committed under the new
/// publication.
pub(crate) struct ChannelPort<'era> {
    owner: u64,
    mutator: Mutator<'era>,
    native: bool,
    exited: bool,
    inbox: mpsc::Sender<KeeperMsg>,
    grants: mpsc::Receiver<GrantMsg>,
    publishing_owners: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The era's ring waiter, where a safepoint park is counted
    /// ([`ParkSignal`]). `None` for a port a row builds without an era.
    park_waiter: Option<std::sync::Arc<RingWaiter>>,
}

struct PublishingGuard<'a> {
    counter: &'a std::sync::atomic::AtomicUsize,
}

impl<'a> PublishingGuard<'a> {
    fn enter(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for PublishingGuard<'_> {
    fn drop(&mut self) {
        self.counter
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// What an owner raises while a safepoint poll has it parked on a stop
/// (`Mutator::poll` published for the stop and waits in `restore_wait`),
/// lent with the running Mutator by [`ChannelPort::running_mutator_with_park`].
///
/// A stop the keeper holds for a Baton-group interval (`Driver::serve_group`)
/// ends only when the group gives its turn back, and an owner parked on it
/// cannot request anything. The park is counted on the era's
/// [`RingWaiter`] (`RingWaiter::park_owner`), which Main's explicit switch
/// points read: a Main `thread-yield` then ends its interval and the stop is
/// released, as GNU's `thread-yield` lets another thread run (thread.c
/// `thread_yield_callback`). Main's quit polls do not read it.
pub(crate) struct ParkSignal<'p> {
    waiter: Option<&'p RingWaiter>,
}

impl<'p> ParkSignal<'p> {
    /// The owner is about to park for a stop. The returned guard keeps the
    /// count until it drops, on the owner's return from the park or on
    /// unwind. A port with no era waiter (a row that builds its own port)
    /// counts nothing.
    pub(crate) fn parking(&self) -> ParkingGuard<'p> {
        ParkingGuard {
            _parked: self.waiter.map(RingWaiter::park_owner),
        }
    }

    /// Run one safepoint poll on TARGET with this signal raised from the
    /// first call of the poll's batch (the stop path: the gate confirmed a
    /// targeting epoch, the owner is about to acknowledge and park) until
    /// the poll returns or unwinds. A poll that never calls its batch (the
    /// fast path, or a non-targeting stop) counts nothing.
    pub(crate) fn poll<T, R>(
        &self,
        target: T,
        poll: impl FnOnce(T, &mut dyn FnMut() -> Result<Vec<SharedRoot>, RendezvousError>) -> R,
        mut roots: impl FnMut() -> Result<Vec<SharedRoot>, RendezvousError>,
    ) -> R {
        let mut parked = None;
        let mut publish = || {
            if parked.is_none() {
                parked = Some(self.parking());
            }
            roots()
        };
        let outcome = poll(target, &mut publish);
        drop(parked);
        outcome
    }

    /// A signal over WAITER, for rows that drive it without an era.
    #[cfg(test)]
    pub(crate) fn for_test(waiter: &'p RingWaiter) -> Self {
        Self {
            waiter: Some(waiter),
        }
    }
}

/// An owner parked for a stop, counted on the era's [`RingWaiter`] (see
/// [`ParkSignal::parking`]). Dropping it ends the count.
pub(crate) struct ParkingGuard<'p> {
    _parked: Option<ParkedOwner<'p>>,
}

/// How many times one request republishes before it refuses with `Retry`.
const REPUBLISH_LIMIT: usize = 2;

impl<'era> ChannelPort<'era> {
    pub(crate) fn new(
        owner: u64,
        mutator: Mutator<'era>,
        inbox: mpsc::Sender<KeeperMsg>,
        grants: mpsc::Receiver<GrantMsg>,
        publishing_owners: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self {
            owner,
            mutator,
            native: false,
            exited: false,
            inbox,
            grants,
            publishing_owners,
            park_waiter: None,
        }
    }

    /// Count this owner's safepoint parks on the era's ring waiter
    /// ([`ParkSignal`]).
    pub(crate) fn with_park_waiter(mut self, waiter: Option<std::sync::Arc<RingWaiter>>) -> Self {
        self.park_waiter = waiter;
        self
    }

    /// Lend this parallel owner OS thread's single `ReclaimParticipant` from
    /// `self.mutator` to its attached serial `Context` and pin it (Item 4 / N3).
    pub(crate) fn lend_reclaim_to_context(&mut self, ctx: &mut crate::emacs_core::eval::Context) {
        if let Some(mut participant) = self.mutator.take_reclaim_for_serial_turn() {
            participant.set_attached_to_context(true);
            participant.ensure_pinned();
            if participant.has_nudge() {
                neovm_value::quit::ASYNC_ATTENTION
                    .raise(neovm_value::quit::AsyncSource::EpochAdvance);
            }
            ctx.install_reclaim_participant(participant);
        }
    }

    /// Return this parallel owner OS thread's single `ReclaimParticipant` from
    /// its serial `Context` back to `self.mutator`, leaving it `EPOCH_INACTIVE`
    /// and detached from `Context` while `NativeStopped` (Item 4 / N3).
    /// Returns `true` iff `ctx` held a lent participant.
    pub(crate) fn reclaim_from_context(
        &mut self,
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> bool {
        if !self.mutator.reclaim_is_lent() {
            return false;
        }
        if let Some(mut participant) = ctx.take_reclaim_participant() {
            participant.set_attached_to_context(false);
            let _ = participant.suspend_for_park();
            self.mutator.restore_reclaim_from_serial_turn(participant);
            true
        } else {
            false
        }
    }

    /// The owner is done: tell the keeper and hand the mutator back for its
    /// retire.
    pub(crate) fn exit(mut self) -> Mutator<'era> {
        if !self.exited {
            self.exited = true;
            let _ = self.inbox.send(KeeperMsg::Exit { owner: self.owner });
        }
        self.mutator
    }

    /// Publish and stay NativeStopped without asking for a turn, so a stop
    /// does not wait on this owner while it waits for something else.
    ///
    /// Runs under [`PublishingGuard`] via [`Self::with_published_receipt_roots`]
    /// so `publish_idle()` can never bypass the Dekker guard (`E6-P.4-FU1`).
    #[cfg(test)]
    pub(crate) fn publish_idle(&mut self) -> Result<(), PortRefusal> {
        self.with_published_receipt_roots(&[], |_, _| ())
    }

    /// Test-only helper: publish and stay `NativeStopped` while returning the
    /// `PublishedOwner` receipt so a test can later enqueue `KeeperMsg::Request`
    /// while a keeper stop is already held (exercising `await_world`'s live
    /// `RingWaiter` raise during an active Baton-group interval).
    #[cfg(test)]
    pub(crate) fn publish_idle_receipt_for_test(&mut self) -> Result<PublishedOwner, PortRefusal> {
        self.with_published_receipt_roots(&[], |_, receipt| receipt)
    }

    /// Test-only helper: send `KeeperMsg::Request` using a pre-published
    /// `PublishedOwner` receipt (falling back to normal Dekker-guarded publish
    /// if the keeper asks for `Republish`), then wait for `GrantMsg::Grant`.
    #[cfg(test)]
    pub(crate) fn request_turn_with_receipt_for_test(
        &mut self,
        initial_receipt: PublishedOwner,
    ) -> Result<(Grant, ChannelLend), PortRefusal> {
        let mut pending = Some(initial_receipt);
        for _ in 0..=REPUBLISH_LIMIT {
            let (generation, sent) = match pending.take() {
                Some(receipt) => {
                    let (_, generation, _) = receipt.serial_facts();
                    let sent = self
                        .inbox
                        .send(KeeperMsg::Request {
                            owner: self.owner,
                            receipt,
                        })
                        .is_ok();
                    (generation, sent)
                }
                None => self.with_published_receipt_roots(&[], |this, receipt| {
                    let (_, generation, _) = receipt.serial_facts();
                    let sent = this
                        .inbox
                        .send(KeeperMsg::Request {
                            owner: this.owner,
                            receipt,
                        })
                        .is_ok();
                    (generation, sent)
                })?,
            };
            if !sent {
                return Err(PortRefusal::Poisoned);
            }
            match self.grants.recv() {
                Ok(GrantMsg::Grant { ticket, epoch }) => {
                    return Ok((
                        Grant {
                            ticket,
                            generation,
                            epoch,
                        },
                        ChannelLend {
                            owner: self.owner,
                            inbox: self.inbox.clone(),
                            armed: true,
                        },
                    ));
                }
                Ok(GrantMsg::Republish) => continue,
                Ok(GrantMsg::Poisoned) | Err(mpsc::RecvError) => {
                    return Err(PortRefusal::Poisoned);
                }
            }
        }
        Err(PortRefusal::Retry)
    }

    /// Map a `RendezvousError` from `leave_native` / `publish_native_owner`
    /// into a `PortRefusal`: only `Busy` is transient (`Retry`), `Poisoned`
    /// maps to `Poisoned`, and every permanent non-`Poisoned` error maps to
    /// `Failed` so `resume_ticket_for_collect` fails closed instead of
    /// spinning while `Driver::head_hold` stands (L6.7c (c) F2).
    pub(crate) fn map_publish_error(error: RendezvousError) -> PortRefusal {
        match error {
            RendezvousError::Poisoned => PortRefusal::Poisoned,
            RendezvousError::Busy => PortRefusal::Retry,
            _ => PortRefusal::Failed,
        }
    }

    /// Sole publish path on [`ChannelPort`]: holds [`PublishingGuard`] (SeqCst
    /// increment of `publishing_owners`, Dekker pair with `Driver::serve_group`
    /// and `Driver::serve_owner`) across `leave_native()`,
    /// `publish_native_owner()`, and `after(self, receipt)` so no entry point
    /// (`publish_idle`, `request_turn`, or test helpers) can bypass the guard.
    ///
    /// `roots` is the owner's native-stopped root set. An owner that runs
    /// owner-local code between tickets (phase 4) keeps its live Values in its
    /// detached `Context`; it passes their scan (`OwnerRoots`) here so a stop
    /// that lends a ticket traces them. The slice is reused by the Republish retry; the
    /// ticket path publishes an empty set.
    fn with_published_receipt_roots<R>(
        &mut self,
        roots: &[SharedRoot],
        after: impl FnOnce(&mut Self, PublishedOwner) -> R,
    ) -> Result<R, PortRefusal> {
        let counter = std::sync::Arc::clone(&self.publishing_owners);
        let _publishing = PublishingGuard::enter(&counter);
        let receipt = {
            let mutator = &mut self.mutator;
            let inbox = &self.inbox;
            if self.native {
                // Wake the keeper BEFORE calling `leave_native()` (E6-P.4):
                // `leave_native()` blocks inside `prepare_restore()`'s condvar
                // while a Baton-group `WorldTurn` stop is open rather than
                // returning `Busy`, so without an upfront `Wake` + `publishing_owners`
                // Dekker pair to raise `ring_waiter`, a Baton thread polling
                // `(thread-yield)` would never release its stop and
                // `leave_native()` would deadlock.
                let _ = inbox.send(KeeperMsg::Wake);
                match driver_core::retry_contended(busy, || {
                    let res = mutator.leave_native().map(|_| ());
                    if matches!(res, Err(RendezvousError::Busy)) {
                        let _ = inbox.send(KeeperMsg::Wake);
                    }
                    res
                }) {
                    Ok(()) => {}
                    Err(err) => return Err(Self::map_publish_error(err)),
                }
                self.native = false;
            }
            match driver_core::retry_contended(busy, || {
                let res = mutator.publish_native_owner(roots);
                if matches!(res, Err(RendezvousError::Busy)) {
                    let _ = inbox.send(KeeperMsg::Wake);
                }
                res
            }) {
                Ok(receipt) => {
                    self.native = true;
                    receipt
                }
                Err(err) => return Err(Self::map_publish_error(err)),
            }
        };
        Ok(after(self, receipt))
    }

    /// Leave the native-stopped state and lend the Mutator in `Mode::Running`
    /// for owner-local execution between tickets (phase 4). From here the
    /// owner must poll at its safepoints and must never block: a wait goes
    /// through [`Self::request_turn_with_roots`] (or back to native) first.
    /// Holds [`PublishingGuard`] around `leave_native`, as the publish path
    /// does, because `leave_native` blocks while a Baton-group `WorldTurn`
    /// stop is open.
    pub(crate) fn enter_running(&mut self) -> Result<&mut Mutator<'era>, PortRefusal> {
        if self.native {
            let counter = std::sync::Arc::clone(&self.publishing_owners);
            let _publishing = PublishingGuard::enter(&counter);
            let mutator = &mut self.mutator;
            let inbox = &self.inbox;
            let _ = inbox.send(KeeperMsg::Wake);
            match driver_core::retry_contended(busy, || {
                let res = mutator.leave_native().map(|_| ());
                if matches!(res, Err(RendezvousError::Busy)) {
                    let _ = inbox.send(KeeperMsg::Wake);
                }
                res
            }) {
                Ok(()) => {}
                Err(err) => return Err(Self::map_publish_error(err)),
            }
            self.native = false;
        }
        Ok(&mut self.mutator)
    }

    /// The Mutator for owner-local polls while the owner is `Mode::Running`
    /// (after [`Self::enter_running`]). `None` while native-stopped.
    pub(crate) fn running_mutator(&mut self) -> Option<&mut Mutator<'era>> {
        (!self.native).then_some(&mut self.mutator)
    }

    /// A read-only view of this owner's Mutator, valid in any mode,
    /// including native-stopped under a ticket. The closed-book verify
    /// (ALLOCATION A1) reads only the Mutator's key and its atomically
    /// published active book id.
    pub(crate) fn mutator_view(&self) -> &Mutator<'era> {
        &self.mutator
    }

    /// [`Self::running_mutator`] with the owner's [`ParkSignal`], for a
    /// safepoint poll that may park on a stop.
    pub(crate) fn running_mutator_with_park(
        &mut self,
    ) -> Option<(&mut Mutator<'era>, ParkSignal<'_>)> {
        if self.native {
            return None;
        }
        Some((
            &mut self.mutator,
            ParkSignal {
                waiter: self.park_waiter.as_deref(),
            },
        ))
    }

    /// [`KeeperPort::request_turn`] publishing `roots` (the owner's root
    /// scan) as the native-stopped root set for the stop that
    /// lends the ticket.
    pub(crate) fn request_turn_with_roots(
        &mut self,
        roots: &[SharedRoot],
    ) -> Result<(Grant, ChannelLend), PortRefusal> {
        for _ in 0..=REPUBLISH_LIMIT {
            let (generation, sent) =
                self.with_published_receipt_roots(roots, |this, receipt| {
                    let (_, generation, _) = receipt.serial_facts();
                    let sent = this
                        .inbox
                        .send(KeeperMsg::Request {
                            owner: this.owner,
                            receipt,
                        })
                        .is_ok();
                    (generation, sent)
                })?;
            if !sent {
                return Err(PortRefusal::Poisoned);
            }
            match self.grants.recv() {
                Ok(GrantMsg::Grant { ticket, epoch }) => {
                    return Ok((
                        Grant {
                            ticket,
                            generation,
                            epoch,
                        },
                        ChannelLend {
                            owner: self.owner,
                            inbox: self.inbox.clone(),
                            armed: true,
                        },
                    ));
                }
                Ok(GrantMsg::Republish) => continue,
                Ok(GrantMsg::Poisoned) | Err(mpsc::RecvError) => {
                    return Err(PortRefusal::Poisoned);
                }
            }
        }
        Err(PortRefusal::Retry)
    }
}

impl KeeperPort for ChannelPort<'_> {
    type LendGuard = ChannelLend;
    type CollectReply = CollectReply;

    fn give_back(&mut self, returned: ReturnedSerialTicket) {
        let _ = self.inbox.send(KeeperMsg::GiveBack {
            owner: self.owner,
            returned,
            end: driver_core::IntervalEnd::Done,
        });
    }

    fn give_back_to_collect(&mut self, returned: ReturnedSerialTicket, reply: CollectReply) {
        let _ = self.inbox.send(KeeperMsg::GiveBack {
            owner: self.owner,
            returned,
            end: driver_core::IntervalEnd::Collect { reply },
        });
    }

    fn reclaim_from_context(&mut self, ctx: &mut crate::emacs_core::eval::Context) -> bool {
        ChannelPort::reclaim_from_context(self, ctx)
    }

    fn lend_reclaim_to_context(&mut self, ctx: &mut crate::emacs_core::eval::Context) {
        ChannelPort::lend_reclaim_to_context(self, ctx);
    }

    fn request_turn_rootless(
        &mut self,
        _witness: &super::serial_park::RootlessTurnWitness,
    ) -> Result<(Grant, ChannelLend), PortRefusal> {
        // `with_published_receipt_roots` holds `PublishingGuard` across
        // `leave_native()`, `publish_native_owner()`, and enqueuing
        // `KeeperMsg::Request` in `inbox`. The typed `RootlessTurnWitness`
        // proves no unrooted Lisp `Value` is held outside `TransportRootTable`
        // (PARALLEL-IN-HOSTED-r6 §2.2 X1, §7 A6).
        self.request_turn_with_roots(&[])
    }

    fn refuse(&mut self, ticket: StoppedSerialTicket, reason: ReceiveReason) {
        let _ = self.inbox.send(KeeperMsg::Refuse {
            owner: self.owner,
            ticket,
            reason,
        });
    }

    fn abandon_head_hold(&mut self) {
        if !self.exited {
            self.exited = true;
            let _ = self.inbox.send(KeeperMsg::Exit { owner: self.owner });
        }
    }

    fn collect_root_epoch(&self) -> Option<neovm_value::tagged::gc::FacadeEpochRetention> {
        self.mutator.parallel_epoch_retention().ok()
    }

    fn idle_status_for_deadlock(
        &self,
        bound: Duration,
    ) -> Result<driver_core::IdleStatus, PortRefusal> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.inbox
            .send(KeeperMsg::IdleQuery { reply })
            .map_err(|_| PortRefusal::Poisoned)?;
        match answer.recv_timeout(bound) {
            Ok(status) => Ok(status),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(driver_core::IdleStatus::Busy),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PortRefusal::Poisoned),
        }
    }
}

/// The Baton group's guard over its World turn (K7 for the group). Armed
/// from the lend until the turn goes back. `Send`: it travels with the turn
/// between Baton threads, so an unwind on any of them reports the lost turn
/// instead of leaving the keeper waiting.
#[derive(Debug)]
#[must_use = "give the World turn back through the group port"]
pub(crate) struct WorldLend {
    inbox: mpsc::Sender<KeeperMsg>,
    armed: bool,
}

static_assertions::assert_impl_all!(WorldLend: Send);

impl WorldLend {
    #[cfg(test)]
    pub(crate) fn for_test(inbox: mpsc::Sender<KeeperMsg>) -> Self {
        Self { inbox, armed: true }
    }

    /// End the group's interval from whichever Baton OS thread currently holds
    /// the turn: disarms the abandon guard and sends `WorldReturn`.
    pub(crate) fn give_back(self, returned: WorldReturned) {
        self.give_back_as(returned, GroupGiveBack::Done);
    }

    /// [`Self::give_back`], saying why the interval ended.
    pub(crate) fn give_back_as(mut self, returned: WorldReturned, how: GroupGiveBack) {
        self.armed = false;
        let end = match how {
            GroupGiveBack::Done => driver_core::IntervalEnd::Done,
            GroupGiveBack::ForParkedOwner => driver_core::IntervalEnd::YieldedToParked,
        };
        let _ = self.inbox.send(KeeperMsg::WorldReturn { returned, end });
    }
}

/// Why the Baton group gives its World turn back ([`WorldLend::give_back_as`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupGiveBack {
    /// The interval is over: a ring client waits behind it, the group blocks
    /// or leaves. The keeper serves the rest of the stop's bound.
    Done,
    /// An explicit `thread-yield` gave the interval back for a parallel owner
    /// parked on the stop (`IntervalEnd::YieldedToParked`): the keeper ends
    /// the stop.
    ForParkedOwner,
}

impl Drop for WorldLend {
    fn drop(&mut self) {
        if self.armed {
            let cause = if std::thread::panicking() {
                LendDrop::Unwound
            } else {
                LendDrop::Leaked
            };
            let _ = self.inbox.send(KeeperMsg::GroupAbandon { cause });
        }
    }
}

/// Non-blocking Baton-group request handle (L6.7b r1 §3, QD3).
///
/// Sends `KeeperMsg::BatonRequest` at the ring TAIL, visibly distinct from
/// `GroupPort::collect` (b5's synchronous-GC ring HEAD re-insert).
#[derive(Clone, Debug)]
pub(crate) struct GroupRequestSender {
    inbox: mpsc::Sender<KeeperMsg>,
}

impl GroupRequestSender {
    /// Enqueue the group's coalesced request at the ring tail (QD3).
    pub(crate) fn request_tail(&self) -> Result<(), PortRefusal> {
        self.inbox
            .send(KeeperMsg::BatonRequest)
            .map_err(|_| PortRefusal::Poisoned)
    }

    /// D8 / QD2 ring-idleness query (`KeeperMsg::IdleQuery`): answers
    /// [`driver_core::IdleStatus::Idle`] with the keeper's `enrolled_owners`
    /// count when between stops with an empty ring and no collect/head-hold,
    /// or [`driver_core::IdleStatus::Busy`] conservatively on timeout or activity.
    pub(crate) fn idle_status_for_deadlock(
        &self,
        bound: Duration,
    ) -> Result<driver_core::IdleStatus, PortRefusal> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.inbox
            .send(KeeperMsg::IdleQuery { reply })
            .map_err(|_| PortRefusal::Poisoned)?;
        match answer.recv_timeout(bound) {
            Ok(status) => Ok(status),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(driver_core::IdleStatus::Busy),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PortRefusal::Poisoned),
        }
    }
}

/// The Baton group's side of the keeper protocol (L6.7b b3): one request
/// for the whole group, the World turn it is lent, and the guard over it.
/// The group's runner (pentry's seat) activates the World host under the
/// turn.
pub(crate) struct GroupPort {
    inbox: mpsc::Sender<KeeperMsg>,
    world: mpsc::Receiver<GroupMsg>,
    waiter: Arc<driver_core::RingWaiter>,
}

impl std::fmt::Debug for GroupPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupPort")
            .field("ring_waiter", &self.waiter.raised())
            .finish_non_exhaustive()
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "L6.7b b4 (Green switch points) is the caller")
)]
impl GroupPort {
    /// LINK is what `Driver::enroll_group` returned for this group.
    pub(crate) fn new(inbox: mpsc::Sender<KeeperMsg>, link: GroupLink) -> Self {
        let (world, waiter) = link.into_parts();
        Self {
            inbox,
            world,
            waiter,
        }
    }

    /// Test-only constructor for synthetic channel unit tests (without a live
    /// `Driver`). Production callers use [`Self::new`] with `Driver::enroll_group()`.
    #[cfg(test)]
    pub(crate) fn from_raw_parts_for_test(
        inbox: mpsc::Sender<KeeperMsg>,
        world: mpsc::Receiver<GroupMsg>,
        waiter: Arc<driver_core::RingWaiter>,
    ) -> Self {
        Self {
            inbox,
            world,
            waiter,
        }
    }

    /// Clone the lock-free waiter word so Green switch points can read it with
    /// one Acquire load even while another thread holds `&mut GroupPort` in
    /// `await_world()`.
    pub(crate) fn waiter_handle(&self) -> Arc<driver_core::RingWaiter> {
        Arc::clone(&self.waiter)
    }

    /// Clone the non-blocking ring-tail request sender for coalesced wakes and
    /// Case-(ii) re-requests (r1 §3, QD3).
    pub(crate) fn request_sender(&self) -> GroupRequestSender {
        GroupRequestSender {
            inbox: self.inbox.clone(),
        }
    }

    /// Whether another client waits behind this group's interval (L6.7b
    /// b4.1, QB2): one Acquire load, for the Green switch points.
    pub(crate) fn ring_waiter(&self) -> bool {
        self.waiter.raised()
    }

    /// Ask for the World and wait for it. The era being poisoned, or the
    /// keeper being gone, refuses with `Poisoned`.
    #[cfg(test)]
    pub(crate) fn request_world(
        &mut self,
    ) -> Result<(WorldTurn, NonZeroU64, WorldLend), PortRefusal> {
        self.request()?;
        self.await_world()
    }

    /// Ask for the World without waiting. The group's coalesced request
    /// (b4.3): the Baton thread that asks need not be the one that receives
    /// the World.
    pub(crate) fn request(&self) -> Result<(), PortRefusal> {
        self.inbox
            .send(KeeperMsg::BatonRequest)
            .map_err(|_| PortRefusal::Poisoned)
    }

    /// The next World turn the keeper lends this group.
    pub(crate) fn await_world(
        &mut self,
    ) -> Result<(WorldTurn, NonZeroU64, WorldLend), PortRefusal> {
        match self.world.recv() {
            Ok(driver_core::GroupMsg::World { turn, epoch }) => Ok((
                turn,
                epoch,
                WorldLend {
                    inbox: self.inbox.clone(),
                    armed: true,
                },
            )),
            Ok(driver_core::GroupMsg::Poisoned) | Err(mpsc::RecvError) => {
                Err(PortRefusal::Poisoned)
            }
        }
    }

    /// End the group's interval: the turn goes back and its guard disarms.
    pub(crate) fn give_back(&mut self, lend: WorldLend, returned: WorldReturned) {
        lend.give_back(returned);
    }

    /// A Baton thread collects (L6.7b b5): end the interval so the keeper
    /// collects first in its next stop, then wait for the World it lends
    /// this group again at the ring HEAD. No new request: the keeper keeps
    /// the group's place. REPLY, if any, gets the collection's report.
    pub(crate) fn collect(
        &mut self,
        mut lend: WorldLend,
        returned: WorldReturned,
        reply: CollectReply,
    ) -> Result<(WorldTurn, NonZeroU64, WorldLend), PortRefusal> {
        lend.armed = false;
        if self
            .inbox
            .send(KeeperMsg::WorldReturn {
                returned,
                end: driver_core::IntervalEnd::Collect { reply },
            })
            .is_err()
        {
            return Err(PortRefusal::Poisoned);
        }
        self.await_world()
    }

    /// Whether the group may report a deadlock (L6.7b b4, lead #14147 QD2):
    /// asked when no Baton thread is runnable and the group holds no World.
    /// `Ok(true)` only when the keeper, between stops, has no live parallel
    /// owner, nothing queued and no collection asked for. Conservative: any
    /// doubt answers `false`, and so does a keeper that has not answered
    /// within BOUND (lead #14206: a caller may hold scheduler state, so
    /// the wait is bounded). The era being gone refuses.
    ///
    /// On the group's port, not `KeeperEra` (ratified, lead #14206 R1):
    /// `KeeperEra` is keeper-confined, and this port is Green's handle on
    /// the keeper.
    #[cfg(test)]
    pub(crate) fn idle_for_deadlock(&self, bound: Duration) -> Result<bool, PortRefusal> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.inbox
            .send(KeeperMsg::IdleQuery { reply })
            .map_err(|_| PortRefusal::Poisoned)?;
        match answer.recv_timeout(bound) {
            Ok(driver_core::IdleStatus::Idle { enrolled_owners: 0 }) => Ok(true),
            Ok(driver_core::IdleStatus::Idle { .. } | driver_core::IdleStatus::Busy) => Ok(false),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PortRefusal::Poisoned),
        }
    }

    /// The group leaves the era.
    pub(crate) fn exit(self) {
        let _ = self.inbox.send(KeeperMsg::GroupExit);
    }
}

// The driver's rows live with E5.2's live rows (C3): tests/serial_park_live_test.rs.
