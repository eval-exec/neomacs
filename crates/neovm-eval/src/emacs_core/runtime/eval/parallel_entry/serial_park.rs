//! E5.2: a serial turn parks over the L6 ring and resumes on a later grant
//! (E5-DESIGN §2; E5.2-PARK-RESUME r0).
//!
//! A serial turn runs inside a stop: the keeper lends the World to one owner
//! while every other owner is stopped. A turn that reaches a GNU release
//! point must not hold that stop while it waits (DESIGN §4), so it parks:
//! the host leaves the OS thread (E5.1 `park`, the L6.4 detach), the ticket
//! goes back to the keeper, and the owner waits with its image still
//! published. On wake it asks for a new turn at the ring tail and, on the
//! grant, receives the new ticket and resumes the SAME turn on its own stack.
//!
//! The owner side never holds a ticket across the wait: [`LiveSerial::park`]
//! returns the ticket to the keeper itself, and a [`ParkedSerial`] holds only
//! the parked turn and the owner's fixed facts. The return and the later
//! request travel through one [`KeeperPort`], in order, because the ring
//! holds one entry per owner.
//!
//! A publication receipt is single-use (`ready_request` consumes it) and only
//! a native publication mints one, so every request publishes afresh: the
//! generation is per grant, like the stop epoch. The owner is NativeStopped
//! for the whole wait; it leaves native only inside `request_turn`, after
//! the wake, and publishes again before the request is committed.
//!
//! The keeper side is L6.7's service; the rows drive it with a test keeper.

use super::keeper_custody::{CarriedRoots, ReturnedSerialTicket};
use super::serial_ticket::{
    LocalSerialOwner, ReceiveReason, SerialDestination, StoppedSerialTicket, TicketIdentity,
};
#[cfg(test)]
use super::serial_turn::ParkedTurn;
use super::serial_turn::{OwnerSerialState, SerialHost, SerialTurn, TicketOwner, TurnRefusal};
use neovm_value::tagged::gc::HeapIdentity;
use std::num::NonZeroU64;

/// The owner key of a received ticket is the owner id alone (#12338); the
/// generation and the stop epoch are checked by `receive_serial`.
impl TicketOwner for LocalSerialOwner {
    type Owner = u64;
    fn owner(&self) -> u64 {
        self.identity().owner
    }
}

/// What a serial owner is across all its turns: its owner id and the era
/// heap it is registered on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SerialHome {
    pub owner: u64,
    pub heap: HeapIdentity,
}

/// One grant: the lent ticket, the publication its request was committed
/// under, and the epoch of the stop that cut it. The generation is the
/// owner's own fact (the port reads it from the receipt it published); the
/// epoch is the keeper's.
#[derive(Debug)]
pub(crate) struct Grant {
    pub ticket: StoppedSerialTicket,
    pub generation: NonZeroU64,
    pub epoch: NonZeroU64,
}

impl Grant {
    /// The identity a seat for this grant expects.
    fn expected(&self, home: SerialHome) -> TicketIdentity {
        TicketIdentity {
            owner: home.owner,
            generation: self.generation,
            heap: home.heap,
            epoch: self.epoch,
        }
    }
}

/// Why the keeper did not grant a requested turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortRefusal {
    /// The era was poisoned; no further grant will come.
    Poisoned,
    /// A transient owner-side refusal (K8 r2): this owner could not publish
    /// within the `Busy` contention bound, or its request was sent back to
    /// publish more often than the republish limit. Nothing was lent and
    /// nothing is poisoned: request again. A slow keeper stop never answers
    /// this; the requester just waits for its grant.
    Retry,
    /// A permanent non-`Poisoned` owner-side publish or protocol error
    /// (`WrongThread`, `Identity`, `Loan`, `Publication`, `Generation`,
    /// `Capacity`). Retrying would spin forever; fail closed and release any
    /// held ring HEAD (L6.7c (c) F2).
    Failed,
}

/// The owner's hold on one lent ticket (L6.7 K7). It is armed while the
/// ticket is out and disarmed right after the ticket goes back. A guard that
/// drops armed means the ticket was lost: the port's guard reports that to
/// the keeper, which poisons, because only a Rust unwind or a leaked turn
/// can drop it armed. A Lisp signal ends the turn normally.
pub(crate) trait LendGuard {
    /// The ticket went back to the keeper.
    fn disarm(self);
}

/// The unit-test ports lend with no keeper to tell.
impl LendGuard for () {
    fn disarm(self) {}
}

/// The owner's side of the serial ring.
///
/// One port per owner, and its calls are ordered: a ticket given back is
/// processed by the keeper before a later request from the same owner, so
/// the request never meets the owner's previous ring entry.
pub(crate) trait KeeperPort {
    /// The guard over one lent ticket.
    type LendGuard: LendGuard;
    /// Where a collection's report goes (L6.7c (c)).
    type CollectReply;
    /// Give a finished turn's ticket back to the keeper.
    fn give_back(&mut self, returned: ReturnedSerialTicket);
    /// Give a parked turn's ticket back asking for a collection (L6.7c (c)).
    /// The keeper holds the ring's HEAD for this owner's next request and
    /// collects first in the stop that grants it; REPLY gets the report.
    fn give_back_to_collect(&mut self, returned: ReturnedSerialTicket, reply: Self::CollectReply);
    /// Return the owner OS thread's single `ReclaimParticipant` from its
    /// detached serial `Context` back to the port's `Mutator` before
    /// `request_turn_rootless` / `leave_native` transitions `Mutator` through
    /// `Mode::Running` (G6 / N6). Returns `true` iff `ctx` held a lent
    /// participant.
    fn reclaim_from_context(&mut self, _ctx: &mut super::super::Context) -> bool {
        false
    }

    /// Re-lend the owner OS thread's single `ReclaimParticipant` from the
    /// port's `Mutator` back to its serial `Context` before reattaching (G6 / N6).
    fn lend_reclaim_to_context(&mut self, _ctx: &mut super::super::Context) {}

    /// Publish an empty root list (`&[]`), commit a request at the ring tail,
    /// and wait `NativeStopped` for the grant, backed by a typed
    /// [`RootlessTurnWitness`] proving no unrooted Lisp `Value` is held
    /// outside `TransportRootTable` (PARALLEL-IN-HOSTED-r6 §2.2 X1, §7 A6).
    /// The guard is armed: the ticket is out from here until it goes back.
    fn request_turn_rootless(
        &mut self,
        witness: &RootlessTurnWitness,
    ) -> Result<(Grant, Self::LendGuard), PortRefusal>;
    /// A granted ticket this owner could not receive goes back unopened.
    fn refuse(&mut self, ticket: StoppedSerialTicket, reason: ReceiveReason);
    /// Abandon an active `Driver::head_hold` if this owner unwinds or fails
    /// before its follow-up `Request` arrives (L6.7c (c) D1).
    fn abandon_head_hold(&mut self) {}
    /// Retain the era's facade-mark exclusion epoch for publishing parked
    /// serial-turn roots into the heap's `TransportRootTable` (L6.7c (c)).
    fn collect_root_epoch(&self) -> Option<neovm_value::tagged::gc::FacadeEpochRetention> {
        None
    }
    /// Query the keeper's ring/stop/collect idleness for E5.3 D8 deadlock
    /// detection. Defaults conservatively to [`IdleStatus::Busy`] for test
    /// ports that do not talk to a real keeper driver.
    fn idle_status_for_deadlock(
        &self,
        _bound: std::time::Duration,
    ) -> Result<super::driver_core::IdleStatus, PortRefusal> {
        Ok(super::driver_core::IdleStatus::Busy)
    }
}

/// A turn in progress: the E5.1 turn, the seat that received its ticket,
/// and the armed guard over that ticket.
#[must_use = "a serial turn must end or park"]
pub(crate) struct LiveSerial<'t, C: SerialHost, G: LendGuard = ()> {
    pub(super) turn: SerialTurn<'t, C, LocalSerialOwner>,
    pub(super) active: Option<(SerialDestination, G)>,
    pub(super) home: SerialHome,
}

/// What a turn parked for a collection waits on (L6.7c (c)): the grant the
/// keeper lends it at the ring's HEAD, after the collection.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Collecting;

/// Private proof token witnessing that this owner's parked `Context` has
/// published its private roots into `TransportRootTable` (via
/// `TurnHostOps::detach_owner_for_collect` or `LiveSerial::park` /
/// `LiveSerial::park_to_collect`), so requesting a follow-up serial turn with
/// empty `e.roots` is sound (PARALLEL-IN-HOSTED-r6 §2.2 X1, §7 A6).
#[derive(Debug)]
pub(crate) struct ParkRootToken {
    _priv: (),
}

impl ParkRootToken {
    /// Module-private constructor for test-only `LiveSerial::park` and
    /// `LiveSerial::park_to_collect` after detaching parked roots into
    /// `TransportRootTable`.
    #[cfg(test)]
    const fn mint() -> Self {
        Self { _priv: () }
    }

    /// Minted strictly by `serial_detach::detach_owner_for_collect` using its
    /// module-private [`super::serial_detach::SerialDetachRootSeal`].
    pub(super) const fn mint_from_detach(
        _seal: super::serial_detach::SerialDetachRootSeal,
    ) -> Self {
        Self { _priv: () }
    }
}

#[derive(Debug)]
enum RootlessTurnWitnessKind {
    BootstrapBeforeContext,
    ParkedInTransportTable(ParkRootToken),
    #[cfg(test)]
    ForTest,
}

/// Typed proof required to call [`KeeperPort::request_turn_rootless`]
/// (replacing the deleted unguarded `KeeperPort::request_turn`).
///
/// Every production caller proves at the type level why no unrooted Lisp
/// `Value` is held outside `TransportRootTable` across the `NativeStopped`
/// grant window (PARALLEL-IN-HOSTED-r6 §2.2 X1, §7 A6).
#[derive(Debug)]
pub(crate) struct RootlessTurnWitness(
    #[cfg_attr(not(test), allow(dead_code))] RootlessTurnWitnessKind,
);

impl RootlessTurnWitness {
    /// Minted strictly at parallel-owner OS-thread bootstrap
    /// (`live_admission.rs`) BEFORE any `Context` or Lisp `Value` exists on
    /// this OS thread, enforced by
    /// [`super::live_admission::LiveAdmissionBootstrapSeal`].
    pub(super) const fn bootstrap_before_context(
        _seal: super::live_admission::LiveAdmissionBootstrapSeal,
    ) -> Self {
        Self(RootlessTurnWitnessKind::BootstrapBeforeContext)
    }

    /// Minted strictly from a [`ParkRootToken`] returned by
    /// `detach_owner_for_collect` or stored inside [`ParkedSerial`].
    pub(super) const fn parked_in_transport_table(token: ParkRootToken) -> Self {
        Self(RootlessTurnWitnessKind::ParkedInTransportTable(token))
    }

    #[cfg(test)]
    fn into_park_token(self) -> ParkRootToken {
        match self.0 {
            RootlessTurnWitnessKind::ParkedInTransportTable(token) => token,
            _ => unreachable!("into_park_token called on non-park witness"),
        }
    }

    /// Test-only witness for unit harnesses and `#[cfg(test)]` retirement
    /// helpers (`retire_parallel_owner`, `retire_dormant_state_under_ticket_for_test`).
    #[cfg(test)]
    pub(crate) const fn for_test() -> Self {
        Self(RootlessTurnWitnessKind::ForTest)
    }
}

/// A parked turn (test-only harness API; production owners park via
/// `with_rebind_frame` / `with_collect_scope` / `parallel_park_in_turn` /
/// `owner_local`, all of which pair `reclaim_from_context` and
/// `lend_reclaim_to_context`).
#[cfg(test)]
#[must_use = "a parked serial turn must resume"]
pub(crate) struct ParkedSerial<'t, C: SerialHost, W> {
    parked: ParkedTurn<'t, C, LocalSerialOwner, W>,
    home: SerialHome,
    root_token: ParkRootToken,
}

/// Why a turn did not begin or resume. The ticket already went back.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TurnStartRefusal<R, A> {
    Port(PortRefusal),
    Receive(ReceiveReason),
    /// The caller's activation refused the received owner.
    Activate(A),
    Turn(TurnRefusal<R>),
}

/// Receive a granted ticket into a fresh seat armed for `home` at the grant's
/// generation and epoch, then run the caller's activation on the received
/// owner. A receive
/// refusal sends the ticket back unopened; an activation refusal gives the
/// received owner back through its seat. Activation owns its own undo:
/// nothing is half-activated when it refuses.
pub(super) fn receive<P: KeeperPort, R, A>(
    home: SerialHome,
    grant: Grant,
    guard: P::LendGuard,
    port: &mut P,
    activate: impl FnOnce(&mut LocalSerialOwner) -> Result<(), A>,
) -> Result<(SerialDestination, LocalSerialOwner, P::LendGuard), TurnStartRefusal<R, A>> {
    let mut seat = SerialDestination::new(grant.expected(home));
    let mut local = match seat.receive_serial(grant.ticket) {
        Ok(received) => received.guard(),
        Err(refusal) => {
            let reason = refusal.reason;
            port.refuse(refusal.ticket, reason);
            guard.disarm();
            return Err(TurnStartRefusal::Receive(reason));
        }
    };
    // An unwind out of `activate` drops `guard` armed: the keeper learns the
    // ticket is lost instead of waiting for it.
    match activate(&mut local) {
        Ok(()) => Ok((seat, local, guard)),
        Err(refusal) => {
            give_back(seat, local, port, CarriedRoots::TurnRefused);
            guard.disarm();
            Err(TurnStartRefusal::Activate(refusal))
        }
    }
}

/// Finish a local owner on the seat that received it, for its ticket's
/// return. The pairing is structural: a `LiveSerial` holds the seat beside
/// the turn whose owner that seat received, and E5.1 hands back the same
/// owner. A mismatch would leave the keeper's stop open forever, so it fails
/// loudly.
fn returned(
    mut seat: SerialDestination,
    local: LocalSerialOwner,
    carried: CarriedRoots,
) -> ReturnedSerialTicket {
    match local.finish(&mut seat) {
        Ok(returnable) => returnable.return_ticket(carried),
        Err(local) => panic!(
            "a serial seat refused the owner it received: {:?}",
            local.identity()
        ),
    }
}

/// Finish a local owner and give its ticket back.
/// Finish a local owner and give its ticket back, saying what the ticket
/// carries for the owner's root set at the give-back ([`CarriedRoots`]).
pub(super) fn give_back(
    seat: SerialDestination,
    local: LocalSerialOwner,
    port: &mut impl KeeperPort,
    carried: CarriedRoots,
) {
    port.give_back(returned(seat, local, carried));
}

/// Give a collecting turn's ticket back asking for a keeper collection and
/// disarm its lend guard (shared between `LiveSerial::park_to_collect` and
/// `LiveSerial::with_world_collectible`, L6.7c (c)).
#[allow(dead_code)]
fn park_ticket_to_collect<P: KeeperPort>(
    seat: SerialDestination,
    local: LocalSerialOwner,
    guard: P::LendGuard,
    reply: P::CollectReply,
    port: &mut P,
) {
    port.give_back_to_collect(returned(seat, local, CarriedRoots::ContextPublished), reply);
    guard.disarm();
}

/// RAII guard armed while `Driver::head_hold` stands for this owner (after
/// `park_ticket_to_collect` disarms `LendGuard` and before the follow-up
/// `Request` is granted). If this owner unwinds or fails during that window,
/// `Drop` calls `KeeperPort::abandon_head_hold` (`KeeperMsg::Exit`), so the
/// driver clears `head_hold` and still runs the requested collection (L6.7c (c)
/// D1, Loom L16).
#[allow(dead_code)]
struct HeadHoldExitGuard<'p, P: KeeperPort> {
    port: &'p mut P,
    armed: bool,
}

#[allow(dead_code)]
impl<'p, P: KeeperPort> HeadHoldExitGuard<'p, P> {
    fn new(port: &'p mut P) -> Self {
        Self { port, armed: true }
    }

    fn port_mut(&mut self) -> &mut P {
        self.port
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl<P: KeeperPort> Drop for HeadHoldExitGuard<'_, P> {
    fn drop(&mut self) {
        if self.armed {
            self.armed = false;
            self.port.abandon_head_hold();
        }
    }
}

/// Re-request and validate a turn while `Driver::head_hold` stands for this
/// owner (L6.7c (c)): wraps ONLY `port.request_turn()` in `HeadHoldExitGuard`
/// (F5: once `request_turn()` returns `Ok`, `Driver::commit` has already
/// cleared `head_hold` before granting), retries transient `PortRefusal::Retry`
/// with `yield_now()` (D1 fix (a)), fails closed on permanent
/// `PortRefusal::Failed` leaving `HeadHoldExitGuard` armed to release HEAD
/// (F2), disarms on `PortRefusal::Poisoned`, and then validates the grant via
/// `receive(...)`.
#[allow(dead_code)]
fn resume_ticket_for_collect<P: KeeperPort, A>(
    home: SerialHome,
    park_token: ParkRootToken,
    port: &mut P,
    activate: &mut impl FnMut(&mut LocalSerialOwner) -> Result<(), A>,
) -> Result<
    (SerialDestination, LocalSerialOwner, P::LendGuard),
    TurnStartRefusal<std::convert::Infallible, A>,
> {
    let witness = RootlessTurnWitness::parked_in_transport_table(park_token);
    let (grant, guard) = {
        let mut head_guard = HeadHoldExitGuard::new(port);
        loop {
            match head_guard.port_mut().request_turn_rootless(&witness) {
                Ok(granted) => {
                    head_guard.disarm();
                    break granted;
                }
                Err(PortRefusal::Retry) => std::thread::yield_now(),
                Err(PortRefusal::Poisoned) => {
                    head_guard.disarm();
                    return Err(TurnStartRefusal::Port(PortRefusal::Poisoned));
                }
                Err(PortRefusal::Failed) => {
                    // `head_guard` drops armed -> `abandon_head_hold()` sends
                    // `KeeperMsg::Exit` so `Driver::head_hold` is released (F2).
                    return Err(TurnStartRefusal::Port(PortRefusal::Failed));
                }
            }
        }
    };
    receive(home, grant, guard, port, |local| activate(local))
}

/// Step (a) of SERIAL-TURN-CONTEXT r1 point 2: verify that the received
/// ticket's local serial heap loan matches the dormant host's heap identity
/// before `OwnerSerialState::begin` / `ParkedTurn::resume` runs steps (b)-(d)
/// (reattach: heap TLS install, frame/slab/buffer, and carried/warm World
/// restore). Refuses a mismatch with [`ReceiveReason::WrongHeap`] without
/// touching TLS.
#[cold]
#[inline(never)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "E5.3, E5.4 and E6-P pass this closure to begin_turn and ParkedSerial::resume; the rows call it now"
    )
)]
pub(crate) fn verify_serial_host_heap(
    host_heap: HeapIdentity,
) -> impl FnOnce(&mut LocalSerialOwner) -> Result<(), ReceiveReason> {
    move |local| local.verify_host_heap(host_heap)
}

/// Begin a turn on a grant. `home` names the owner and the era heap; the
/// grant supplies the publication generation and the stop epoch.
/// ACTIVATE is the heap loan check on the received owner
/// ([`verify_serial_host_heap`] in production; the standalone rows pass a
/// no-op).
#[cold]
#[inline(never)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "E5.3, E5.4 and E6-P call it; the rows do now")
)]
pub(crate) fn begin_turn<'t, C: SerialHost, P: KeeperPort, A>(
    state: &'t mut OwnerSerialState<C, LocalSerialOwner>,
    home: SerialHome,
    (grant, guard): (Grant, P::LendGuard),
    port: &mut P,
    activate: impl FnOnce(&mut LocalSerialOwner) -> Result<(), A>,
) -> Result<LiveSerial<'t, C, P::LendGuard>, TurnStartRefusal<C::Refusal, A>> {
    let (seat, local, guard) = receive(home, grant, guard, port, activate)?;
    match state.begin(local) {
        Ok(turn) => Ok(LiveSerial {
            turn,
            active: Some((seat, guard)),
            home,
        }),
        Err((local, refusal)) => {
            give_back(seat, local, port, CarriedRoots::TurnRefused);
            guard.disarm();
            Err(TurnStartRefusal::Turn(refusal))
        }
    }
}

/// Receive a keeper-granted ticket and validate it without yet requiring an
/// existing `OwnerSerialState` (used by E6-P.4 opt-in owner bootstrap so the
/// owner's `Context` is constructed only while holding its first `SerialSeat`).
pub(crate) fn receive_initial_seat<P: KeeperPort, A>(
    home: SerialHome,
    (grant, guard): (Grant, P::LendGuard),
    port: &mut P,
    activate: impl FnOnce(&mut LocalSerialOwner) -> Result<(), A>,
) -> Result<
    (SerialDestination, LocalSerialOwner, P::LendGuard),
    TurnStartRefusal<std::convert::Infallible, A>,
> {
    receive(home, grant, guard, port, activate)
}

/// Drop a shared-World `OwnerSerialState` (or refused `Context`) strictly
/// while holding the exclusive serial ticket witness `&LocalSerialOwner`.
/// Authorizes `DetachedOwner`'s `SharedOwnerDropGuard` for the duration of the
/// drop, matching [`clear_thread_observations_under_ticket`]: because
/// `give_back` consumes `LocalSerialOwner`, a drop written after `give_back`
/// does not compile.
#[cold]
#[inline(never)]
pub(crate) fn drop_under_ticket<T>(_held: &LocalSerialOwner, dying: T) {
    super::serial_detach::with_authorized_shared_owner_drop(|| drop(dying));
}

/// Drop this OS thread's clone of the World's observations while the ticket
/// is still held. `local` is the witness: `give_back` consumes it, so a
/// clear written after the give-back does not compile. The clone's `Rc`
/// strong count and `observe_scopes` are non-atomic and shared by every
/// owner's Context; the next ticket holder's `reattach_serial_owner ->
/// unstow_serial_world_state -> swap_carried` touches the same block, so the
/// drop must be inside this owner's exclusive interval (ThreadSanitizer,
/// 2026-12-02: `complete_parallel_owner_retirement` cleared after its
/// give-back and raced the next owner's reattach).
#[cold]
#[inline(never)]
pub(crate) fn clear_thread_observations_under_ticket(_held: &LocalSerialOwner) {
    super::super::green::clear_current_thread_observations_without_ticket();
}

/// Return an initially received `SerialDestination` cleanly when opt-in owner
/// bootstrap fails before entering [`LiveSerial`], after everything
/// World-shared this OS thread still holds has died under the ticket:
/// `dying` (the `Context` or `OwnerSerialState` the failed step left behind,
/// which owns an `ObservationWorld` clone) is dropped first, then the
/// thread's observation carrier is cleared, then the ticket goes back. The
/// value must be moved in: a binding that outlives the give-back is the shape
/// the sanitizer caught twice.
pub(crate) fn give_back_initial_seat_releasing<P: KeeperPort, T>(
    seat: SerialDestination,
    local: LocalSerialOwner,
    guard: P::LendGuard,
    port: &mut P,
    dying: T,
) {
    drop_under_ticket(&local, dying);
    clear_thread_observations_under_ticket(&local);
    give_back(seat, local, port, CarriedRoots::ContextRetired);
    guard.disarm();
}

/// Held final serial ticket returned by [`LiveSerial::finish_for_release_for_test`]
/// once the live turn has detached and released its borrow on `OwnerSerialState`.
/// Consumed by [`Self::give_back_releasing`], which moves the dying
/// `OwnerSerialState` in, drops it and clears TLS observations under `&local`,
/// and returns the ticket — giving test harnesses the same typed releasing
/// give-back production enforces.
#[cfg(test)]
#[must_use = "a held release ticket must be returned via `give_back_releasing`"]
pub(crate) struct HeldReleaseTicket<G: LendGuard> {
    seat: SerialDestination,
    local: LocalSerialOwner,
    guard: G,
}

#[cfg(test)]
impl<G: LendGuard> HeldReleaseTicket<G> {
    /// Drop `dying` (`OwnerSerialState<Context, LocalSerialOwner>`), clear this
    /// OS thread's `ObservationWorld` clone under `&local`, and return the
    /// serial ticket.
    pub(crate) fn give_back_releasing<P: KeeperPort<LendGuard = G>, T>(
        self,
        port: &mut P,
        dying: T,
    ) {
        give_back_initial_seat_releasing(self.seat, self.local, self.guard, port, dying);
    }
}

/// Retire a dormant shared-World `OwnerSerialState` in a test harness by
/// requesting a final serial ticket on `port`, dropping `state` and clearing
/// TLS observations strictly under `&local`, and returning the ticket.
///
/// Retries transient `PortRefusal::Retry` up to `budget`. Returns
/// `Err((state, refusal))` if the era is already poisoned or the port refuses
/// to grant (so callers handling poison/panic rows can fall back explicitly
/// after the era drains).
#[cfg(test)]
pub(crate) fn retire_dormant_state_under_ticket_for_test<P: KeeperPort, A>(
    state: OwnerSerialState<super::super::Context, LocalSerialOwner>,
    home: SerialHome,
    port: &mut P,
    budget: std::time::Duration,
    activate: impl FnOnce(&mut LocalSerialOwner) -> Result<(), A>,
) -> Result<
    (),
    (
        OwnerSerialState<super::super::Context, LocalSerialOwner>,
        TurnStartRefusal<std::convert::Infallible, A>,
    ),
> {
    let start = std::time::Instant::now();
    let witness = RootlessTurnWitness::for_test();
    let grant = loop {
        match port.request_turn_rootless(&witness) {
            Ok(grant) => break grant,
            Err(PortRefusal::Retry) if start.elapsed() < budget => {
                std::thread::yield_now();
            }
            Err(refusal) => return Err((state, TurnStartRefusal::Port(refusal))),
        }
    };
    let (seat, local, guard) = match receive_initial_seat(home, grant, port, activate) {
        Ok(parts) => parts,
        Err(refusal) => return Err((state, refusal)),
    };
    give_back_initial_seat_releasing(seat, local, guard, port, state);
    Ok(())
}

/// Explicit opt-out for single-threaded shared-World unit tests (no concurrent
/// era owners) or post-drain poisoned-era teardown where no serial ticket can
/// be requested. Mirrors `clear_current_thread_observations_without_ticket`.
#[cfg(test)]
pub(crate) fn drop_shared_owner_state_without_ticket_for_test<T>(dying: T) {
    super::serial_detach::with_authorized_shared_owner_drop(|| drop(dying));
}

impl<'t, C: SerialHost, G: LendGuard> LiveSerial<'t, C, G> {
    /// Pair an already-begun `SerialTurn` with its received `SerialDestination`
    /// and `LendGuard` (E6-P.4 opt-in owner bootstrap after initial `Context` creation).
    pub(crate) fn from_parts(
        turn: SerialTurn<'t, C, LocalSerialOwner>,
        seat: SerialDestination,
        guard: G,
        home: SerialHome,
    ) -> Self {
        Self {
            turn,
            active: Some((seat, guard)),
            home,
        }
    }

    /// Consume a live turn into its underlying `SerialTurn`, received
    /// `SerialDestination`, and armed `LendGuard` for single-turn G5 parallel
    /// owner retirement (`finish_live_turn_for_retire`).
    pub(super) fn into_parts_for_retire(
        self,
    ) -> (SerialTurn<'t, C, LocalSerialOwner>, SerialDestination, G) {
        let LiveSerial {
            turn,
            active,
            home: _,
        } = self;
        let (seat, guard) = active.expect("live serial turn holds active seat and guard");
        (turn, seat, guard)
    }

    /// Lend the owner's Context to BODY (E5.1 `with_world`).
    #[cfg(test)]
    pub(crate) fn with_world<R>(&mut self, body: impl for<'g> FnOnce(&'g mut C) -> R) -> R {
        self.turn.with_world(body)
    }

    #[cfg(test)]
    pub(crate) fn enter_turn_saw_occupied_for_test(&self) -> bool {
        self.turn.enter_turn_saw_occupied_for_test()
    }

    /// Detach this live turn (releasing the borrow on `OwnerSerialState`)
    /// while retaining the active serial ticket so the caller can move
    /// `OwnerSerialState` into [`HeldReleaseTicket::give_back_releasing`] and
    /// drop it + clear TLS observations strictly under the ticket.
    #[cfg(test)]
    pub(crate) fn finish_for_release_for_test(
        self,
    ) -> Result<HeldReleaseTicket<G>, (Self, C::Refusal)> {
        let LiveSerial { turn, active, home } = self;
        let (seat, guard) = active.expect("live serial turn holds active seat and guard");
        match turn.end() {
            Ok(local) => Ok(HeldReleaseTicket { seat, local, guard }),
            Err((turn, refusal)) => Err((
                LiveSerial {
                    turn,
                    active: Some((seat, guard)),
                    home,
                },
                refusal,
            )),
        }
    }

    /// End the turn: the host leaves the thread and the ticket goes back.
    /// A host that refuses to detach keeps the turn live.
    #[cfg(test)]
    #[cold]
    #[inline(never)]
    pub(crate) fn end<P: KeeperPort<LendGuard = G>>(
        self,
        port: &mut P,
    ) -> Result<(), (Self, C::Refusal)> {
        let LiveSerial { turn, active, home } = self;
        let (seat, guard) = active.expect("live serial turn holds active seat and guard");
        match turn.end() {
            Ok(local) => {
                give_back(seat, local, port, CarriedRoots::ContextPublished);
                guard.disarm();
                Ok(())
            }
            Err((turn, refusal)) => Err((
                LiveSerial {
                    turn,
                    active: Some((seat, guard)),
                    home,
                },
                refusal,
            )),
        }
    }

    /// Test-only helper: park on WAIT (production owners use
    /// `parallel_park_in_turn` / `with_collect_scope` / `owner_local`, which
    /// pair `reclaim_from_context` and `lend_reclaim_to_context`).
    #[cfg(test)]
    #[cold]
    #[inline(never)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn park<W, P: KeeperPort<LendGuard = G>>(
        self,
        wait: W,
        port: &mut P,
    ) -> Result<ParkedSerial<'t, C, W>, (Self, W, C::Refusal)> {
        let LiveSerial { turn, active, home } = self;
        let (seat, guard) = active.expect("live serial turn holds active seat and guard");
        match turn.park(wait) {
            Ok((parked, local)) => {
                give_back(seat, local, port, CarriedRoots::ContextPublished);
                guard.disarm();
                Ok(ParkedSerial {
                    parked,
                    home,
                    root_token: ParkRootToken::mint(),
                })
            }
            Err((turn, wait, refusal)) => Err((
                LiveSerial {
                    turn,
                    active: Some((seat, guard)),
                    home,
                },
                wait,
                refusal,
            )),
        }
    }

    /// Test-only helper: park for a collection (production owners use
    /// `with_collect_scope`, which pairs `reclaim_from_context` and
    /// `lend_reclaim_to_context`).
    #[cfg(test)]
    #[cold]
    #[inline(never)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn park_to_collect<P: KeeperPort<LendGuard = G>>(
        self,
        reply: P::CollectReply,
        port: &mut P,
    ) -> Result<ParkedSerial<'t, C, Collecting>, (Self, P::CollectReply, C::Refusal)> {
        let LiveSerial { turn, active, home } = self;
        let (seat, guard) = active.expect("live serial turn holds active seat and guard");
        match turn.park(Collecting) {
            Ok((parked, local)) => {
                park_ticket_to_collect(seat, local, guard, reply, port);
                Ok(ParkedSerial {
                    parked,
                    home,
                    root_token: ParkRootToken::mint(),
                })
            }
            Err((turn, Collecting, refusal)) => Err((
                LiveSerial {
                    turn,
                    active: Some((seat, guard)),
                    home,
                },
                reply,
                refusal,
            )),
        }
    }
}

/// Failure modes of an in-stack `SerialTurn` keeper collection (L6.7c (c)).
#[allow(dead_code)]
#[derive(Debug)]
enum SerialCollectError {
    RebindBusy,
    MissingEpoch,
    Detach(super::serial_detach::HostRefusal),
    Poisoned,
    Failed,
    Receive(ReceiveReason),
    Activate,
    ReportRefused(super::keeper_driver::CollectRefusal),
    ReportChannelClosed,
    Reattach(super::serial_detach::HostRefusal),
}

/// Shared cold rebind state held by [`SerialRebindFrame`] so independent
/// mid-turn TLS bridges (`SERIAL_TURN_COLLECT_SCOPE` and
/// `SERIAL_TURN_PARK_SCOPE`) can compose explicitly over one
/// [`SerialTurn::with_world_rebind`] frame without merging their TLS scopes or
/// using a `RefCell` (`#16127` Option A).
pub(super) struct SerialRebindState<'g, 'p, G: LendGuard, P: KeeperPort<LendGuard = G>, A> {
    pub(super) home: SerialHome,
    pub(super) local_slot: &'g mut Option<LocalSerialOwner>,
    pub(super) active_slot: &'g mut Option<(SerialDestination, G)>,
    pub(super) ops: super::serial_turn::TurnHostOps<'g, super::super::Context>,
    pub(super) port: &'p mut P,
    pub(super) activate: &'p mut dyn FnMut(&mut LocalSerialOwner) -> Result<(), A>,
}

/// `Cell<Option<...>>` take/put owner for [`SerialRebindState`]. Each bridge
/// takes exclusive ownership of the state for its synchronous park/resume
/// cycle and puts it back on return; a nested/re-entrant take observes `None`
/// as a typed `Option` instead of a `RefCell` borrow panic.
pub(super) struct SerialRebindFrame<'g, 'p, G: LendGuard, P: KeeperPort<LendGuard = G>, A> {
    state: std::cell::Cell<Option<SerialRebindState<'g, 'p, G, P, A>>>,
    /// Monotonic nanoseconds spent detached inside nested `ParkWait` cycles
    /// (`HostRoute`, `Mutex`, `Condition`, `Join`, `Select`, `Yield`, `Native`)
    /// on this frame. Enclosing escape timers subtract deltas of this counter
    /// so detached park/wait time (and nested `:host-route` time) is never
    /// double-counted in the enclosing escape's `:escape-class-hold-ns-total`.
    detached_park_ns: std::cell::Cell<u64>,
}

impl<'g, 'p, G: LendGuard, P: KeeperPort<LendGuard = G>, A> SerialRebindFrame<'g, 'p, G, P, A> {
    #[inline]
    pub(super) fn take_state(&self) -> Option<SerialRebindState<'g, 'p, G, P, A>> {
        self.state.take()
    }

    #[inline]
    pub(super) fn put_state(&self, state: SerialRebindState<'g, 'p, G, P, A>) {
        let prev = self.state.replace(Some(state));
        debug_assert!(prev.is_none(), "SerialRebindFrame state put twice");
    }

    #[inline]
    pub(super) fn detached_park_ns(&self) -> u64 {
        self.detached_park_ns.get()
    }

    #[inline]
    pub(super) fn add_detached_park_ns(&self, ns: u64) {
        self.detached_park_ns
            .set(self.detached_park_ns.get().saturating_add(ns));
    }
}

type SerialCollectBridgeFn = dyn FnMut(
        &mut super::super::Context,
    ) -> Result<neovm_value::tagged::gc::CollectionReport, SerialCollectError>
    + 'static;

/// Thread-local RAII hook for in-stack explicit GC inside
/// [`LiveSerial::with_world_collectible`] / [`SerialRebindFrame::with_collect_scope`].
/// Stores zero heap `Value`s and zero `TaggedHeap` pointers (Q2), so
/// `park_carrier_tls()` never interacts with it. Keyed by closed exact
/// [`super::serial_detach::ActiveSerialTurn`] (`ctx_addr`, `heap`, monotonic
/// `context_id`, NIT-1) so a distinct `Context` on the same World at a reused
/// or swapped address cannot falsely match.
struct ActiveSerialCollectScope {
    owner: super::serial_detach::ActiveSerialTurn,
    inhibit_base: usize,
    bridge: *mut SerialCollectBridgeFn,
}

std::thread_local! {
    static SERIAL_TURN_COLLECT_SCOPE: std::cell::Cell<Option<ActiveSerialCollectScope>> =
        const { std::cell::Cell::new(None) };
}

struct SerialCollectScopeGuard {
    previous: Option<ActiveSerialCollectScope>,
}

impl SerialCollectScopeGuard {
    fn install(scope: ActiveSerialCollectScope) -> Self {
        let previous = SERIAL_TURN_COLLECT_SCOPE.with(|slot| slot.replace(Some(scope)));
        Self { previous }
    }
}

impl Drop for SerialCollectScopeGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SERIAL_TURN_COLLECT_SCOPE.with(|slot| slot.set(previous));
    }
}

impl<'g, 'p, G, P, A> SerialRebindFrame<'g, 'p, G, P, A>
where
    G: LendGuard,
    P: KeeperPort<LendGuard = G, CollectReply = super::keeper_driver::CollectReply>,
{
    /// Install ONLY `SERIAL_TURN_COLLECT_SCOPE` over this rebind frame,
    /// routing explicit Lisp `(garbage-collect)` / `(garbage-collect-maybe)`
    /// through the keeper's HEAD-hold collect protocol (L6.7c (c), Option B).
    ///
    /// Keeps `SERIAL_TURN_COLLECT_SCOPE` completely independent of
    /// `SERIAL_TURN_PARK_SCOPE` (`#16127` Option A): callers that also need
    /// wait parking compose `with_park_scope_on_frame` explicitly inside
    /// `body`.
    #[cold]
    #[inline(never)]
    pub(super) fn with_collect_scope<R>(
        &self,
        ctx: &mut super::super::Context,
        body: impl FnOnce(&mut super::super::Context) -> R,
    ) -> R {
        let owner = super::serial_detach::ActiveSerialTurn::for_context(ctx);
        // Under `#14342` Q4-(b), `SerialHost::enter_turn` no longer bumps
        // `gc_inhibit_depth`, so `inhibit_base = 0` ensures any genuine
        // `gc_inhibit_depth > 0` (outer OR nested) inhibits explicit GC while
        // normal turns (`gc_inhibit_depth == 0`) route through the keeper's
        // HEAD-hold collect protocol.
        let inhibit_base = 0;
        let mut bridge_fn = |ev: &mut super::super::Context| -> Result<
            neovm_value::tagged::gc::CollectionReport,
            SerialCollectError,
        > {
            let mut state = self.take_state().ok_or(SerialCollectError::RebindBusy)?;
            let epoch = match state.port.collect_root_epoch() {
                Some(epoch) => epoch,
                None => {
                    self.put_state(state);
                    return Err(SerialCollectError::MissingEpoch);
                }
            };
            let (_snapshot, park_token) = match state.ops.detach_owner_for_collect(ev, epoch) {
                Ok(parts) => parts,
                Err(refusal) => {
                    self.put_state(state);
                    return Err(SerialCollectError::Detach(refusal));
                }
            };
            // Return the owner's single ReclaimParticipant to Mutator before
            // `resume_ticket_for_collect` calls `leave_native()` (G6 / N6).
            let reclaimed_from_ctx = state.port.reclaim_from_context(ev);
            let local = state
                .local_slot
                .take()
                .expect("live serial turn holds its local owner before collect park");
            let (seat, guard) = state
                .active_slot
                .take()
                .expect("live serial turn holds its seat and guard before collect park");
            let (report_tx, report_rx) = super::sync::mpsc::sync_channel(1);
            park_ticket_to_collect(seat, local, guard, Some(report_tx), state.port);
            let (seat2, local2, guard2) = match resume_ticket_for_collect(
                state.home,
                park_token,
                state.port,
                &mut state.activate,
            ) {
                Ok(resumed) => resumed,
                Err(TurnStartRefusal::Port(PortRefusal::Poisoned)) => {
                    return Err(SerialCollectError::Poisoned);
                }
                Err(TurnStartRefusal::Port(PortRefusal::Failed)) => {
                    return Err(SerialCollectError::Failed);
                }
                Err(TurnStartRefusal::Port(PortRefusal::Retry)) => {
                    unreachable!("resume_ticket_for_collect retries PortRefusal::Retry")
                }
                Err(TurnStartRefusal::Receive(reason)) => {
                    return Err(SerialCollectError::Receive(reason));
                }
                Err(TurnStartRefusal::Activate(_)) => {
                    return Err(SerialCollectError::Activate);
                }
                Err(TurnStartRefusal::Turn(_)) => {
                    unreachable!("resume_ticket_for_collect does not call Turn::resume")
                }
            };
            *state.local_slot = Some(local2);
            *state.active_slot = Some((seat2, guard2));
            let report = match report_rx.recv() {
                Ok(Ok(report)) => report,
                Ok(Err(refusal)) => return Err(SerialCollectError::ReportRefused(refusal)),
                Err(_) => return Err(SerialCollectError::ReportChannelClosed),
            };
            // Re-lend and pin the owner's ReclaimParticipant onto `ev` BEFORE
            // reattaching iff it was lent before collect park (G6 / N6 / N10).
            if reclaimed_from_ctx {
                state.port.lend_reclaim_to_context(ev);
            }
            // `reattach_serial_owner` restores `DetachedOwner::saved_thread_id`
            // directly (E5.4a R3), and HEAD-hold collect runs no interleaved
            // Lisp on its own.
            state
                .ops
                .reattach_with(|d, t| ev.reattach_mid_turn(d, t))
                .map_err(SerialCollectError::Reattach)?;
            self.put_state(state);
            Ok(report)
        };
        let bridge_ref: &mut (
                 dyn FnMut(
            &mut super::super::Context,
        )
            -> Result<neovm_value::tagged::gc::CollectionReport, SerialCollectError>
                     + '_
             ) = &mut bridge_fn;
        // SAFETY: `SerialCollectScopeGuard` removes this pointer from
        // `SERIAL_TURN_COLLECT_SCOPE` before `bridge_fn` leaves the stack
        // frame (both on normal return and panic unwind), and
        // `gc_collect_serial_turn` takes the scope out of TLS for the
        // duration of the bridge call, ensuring at most one `&mut`
        // invocation is active at a time.
        let bridge_ptr: *mut SerialCollectBridgeFn = unsafe { std::mem::transmute(bridge_ref) };
        let _scope_guard = SerialCollectScopeGuard::install(ActiveSerialCollectScope {
            owner,
            inhibit_base,
            bridge: bridge_ptr,
        });
        body(ctx)
    }
}

impl<'t, G: LendGuard> LiveSerial<'t, super::super::Context, G> {
    /// Open one [`SerialRebindFrame`] over this live serial turn so callers
    /// can compose independent TLS bridges (`with_collect_scope`,
    /// `with_park_scope_on_frame`) explicitly at the call site (`#16127`
    /// Option A).
    #[cold]
    #[inline(never)]
    pub(super) fn with_rebind_frame<P, A, R>(
        &mut self,
        port: &mut P,
        mut activate: impl FnMut(&mut LocalSerialOwner) -> Result<(), A>,
        body: impl for<'g> FnOnce(
            &'g mut super::super::Context,
            &SerialRebindFrame<'g, '_, G, P, A>,
        ) -> R,
    ) -> R
    where
        P: KeeperPort<LendGuard = G>,
    {
        let home = self.home;
        let active_slot = &mut self.active;
        self.turn.with_world_rebind(|ctx, local_slot, ops| {
            let frame = SerialRebindFrame {
                state: std::cell::Cell::new(Some(SerialRebindState {
                    home,
                    local_slot,
                    active_slot,
                    ops,
                    port,
                    activate: &mut activate,
                })),
                detached_park_ns: std::cell::Cell::new(0),
            };
            body(ctx, &frame)
        })
    }

    /// Lend the owner's `Context` to BODY while routing explicit Lisp
    /// `(garbage-collect)` / `(garbage-collect-maybe FACTOR)` through the
    /// keeper's HEAD-hold collect protocol (L6.7c (c), Option B).
    #[cold]
    #[inline(never)]
    #[allow(dead_code)]
    pub(crate) fn with_world_collectible<P, A, R>(
        &mut self,
        port: &mut P,
        activate: impl FnMut(&mut LocalSerialOwner) -> Result<(), A>,
        body: impl for<'g> FnOnce(&'g mut super::super::Context) -> R,
    ) -> R
    where
        P: KeeperPort<LendGuard = G, CollectReply = super::keeper_driver::CollectReply>,
    {
        self.with_rebind_frame(port, activate, |ctx, frame| {
            frame.with_collect_scope(ctx, body)
        })
    }
}

impl super::super::Context {
    /// Returns the baseline `gc_inhibit_depth` recorded at entry to an active
    /// [`LiveSerial::with_world_collectible`] scope on this OS thread when
    /// `self`'s closed [`super::serial_detach::ActiveSerialTurn`] identity
    /// (`ctx_addr`, `HeapIdentity`, monotonic `context_instance_id`) matches;
    /// deny-by-default `None` otherwise (zero bytes on `Context`, Q2 + NIT-1).
    #[inline]
    pub(crate) fn active_serial_collect_inhibit_base(&self) -> Option<usize> {
        SERIAL_TURN_COLLECT_SCOPE.with(|slot| {
            let scope = slot.take()?;
            let matched = scope.owner.matches(self).then_some(scope.inhibit_base);
            slot.set(Some(scope));
            matched
        })
    }

    /// Whether explicit Lisp `(garbage-collect)` / `(garbage-collect-maybe)` is
    /// currently inhibited on this `Context` (L6.7c (c) §3.2 + F3).
    #[inline]
    pub(crate) fn is_explicit_gc_inhibited(&self) -> bool {
        // Another thread's quit dispatch. This Context's depth is not that inhibit.
        if super::super::quit_dispatch_gc_inhibited() {
            return true;
        }
        if let Some(inhibit_base) = self.active_serial_collect_inhibit_base() {
            return self.gc_inhibit_depth > inhibit_base;
        }
        if self.in_active_serial_turn() {
            // Unbridged SerialTurn (`LiveSerial::with_world` / raw
            // `SerialTurn::with_world`): stay unconditionally inhibited
            // (L6.7c (a) + F3).
            return true;
        }
        self.gc_inhibit_depth > 0
    }

    /// Route an explicit Lisp `(garbage-collect)` or firing
    /// `(garbage-collect-maybe FACTOR)` inside a `SerialTurn` through the
    /// keeper's HEAD-hold collection protocol (L6.7c (c) §3.3).
    #[cold]
    #[inline(never)]
    pub(crate) fn gc_collect_serial_turn(&mut self) -> Result<(), super::super::Flow> {
        debug_assert!(
            !self.gc_driver_active,
            "L6.7c (c) Q2: gc_driver_active must remain false across serial-turn collection"
        );
        // 1. Pre-stop World prep while heap TLS is installed (GNU alloc.c:5793-5794).
        neovm_edit::emacs_core::undo::compact_buffers_for_gc(self);
        let start = std::time::Instant::now();
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();

        // 2. Take the active scope out of TLS for the bridge call (leaving TLS
        //    empty while carrier TLS is parked and preventing re-entrant `&mut`
        //    aliasing). Restore it ONLY on `Ok(report)` so an unwinding or
        //    failing bridge never re-exposes a broken/detached scope to
        //    intermediate destructors inside `body(ctx)` (F6.1).
        let actual = super::serial_detach::ActiveSerialTurn::for_context(self);
        let taken = SERIAL_TURN_COLLECT_SCOPE.with(|slot| slot.take());
        let Some(scope) = taken else {
            panic!("gc_collect_serial_turn called without an active SerialTurn collect scope");
        };
        if scope.owner != actual {
            let expected = scope.owner;
            SERIAL_TURN_COLLECT_SCOPE.with(|slot| slot.set(Some(scope)));
            panic!("gc_collect_serial_turn scope mismatch (expected {expected:?}, got {actual:?})");
        }
        let bridge_ptr = scope.bridge;
        // SAFETY: `bridge_ptr` points to the live stack closure installed by
        // our enclosing `LiveSerial::with_world_collectible`, and taking the
        // scope out of TLS guarantees unique `&mut` access for this call.
        let bridge = unsafe { &mut *bridge_ptr };
        let report = match bridge(self) {
            Ok(report) => {
                SERIAL_TURN_COLLECT_SCOPE.with(|slot| slot.set(Some(scope)));
                report
            }
            Err(error) => {
                // Fail closed without returning to Lisp or running direct
                // `TaggedHeap` collection: pre-detach errors (`MissingEpoch` /
                // `Detach`) leave `ChannelLend` armed to unwind K7 `Abandon`;
                // post-detach errors leave `DormantContext::detached == Some(...)`
                // (Catch 1) with carrier TLS parked (pentry NIT-1).
                panic!("serial-turn keeper collection failed closed: {error:?}");
            }
        };

        // 3. Shared post-collection bookkeeping on the resumed owner thread
        //    sourced from the keeper's completed cycle (no second local scan).
        self.finish_keeper_collection(&report, start)
    }
}

#[cfg(test)]
impl<'t, C: SerialHost, W> ParkedSerial<'t, C, W> {
    /// What this turn waits on.
    pub(crate) fn wait(&self) -> &W {
        self.parked.wait()
    }

    /// Ask for a new turn at the ring tail and resume this one on the grant,
    /// activating the received owner as [`begin_turn`] does. Any refusal
    /// keeps the turn parked; a received ticket that cannot be used goes back
    /// to the keeper first.
    #[cold]
    #[inline(never)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn resume<P: KeeperPort, A>(
        self,
        port: &mut P,
        activate: impl FnOnce(&mut LocalSerialOwner) -> Result<(), A>,
    ) -> Result<LiveSerial<'t, C, P::LendGuard>, (Self, TurnStartRefusal<C::Refusal, A>)> {
        let ParkedSerial {
            parked,
            home,
            root_token,
        } = self;
        let witness = RootlessTurnWitness::parked_in_transport_table(root_token);
        let (grant, guard) = match port.request_turn_rootless(&witness) {
            Ok(granted) => granted,
            Err(refusal) => {
                return Err((
                    ParkedSerial {
                        parked,
                        home,
                        root_token: witness.into_park_token(),
                    },
                    TurnStartRefusal::Port(refusal),
                ));
            }
        };
        let (seat, local, guard) = match receive(home, grant, guard, port, activate) {
            Ok(received) => received,
            Err(refusal) => {
                return Err((
                    ParkedSerial {
                        parked,
                        home,
                        root_token: witness.into_park_token(),
                    },
                    refusal,
                ));
            }
        };
        match parked.resume(local) {
            Ok(turn) => Ok(LiveSerial {
                turn,
                active: Some((seat, guard)),
                home,
            }),
            Err((parked, local, refusal)) => {
                give_back(seat, local, port, CarriedRoots::TurnRefused);
                guard.disarm();
                Err((
                    ParkedSerial {
                        parked,
                        home,
                        root_token: witness.into_park_token(),
                    },
                    TurnStartRefusal::Turn(refusal),
                ))
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/serial_park_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/serial_park_live_test.rs"]
mod live_tests;
