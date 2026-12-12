//! Era slot, the private turn cell, and the parked-set signal.
//!
//! `TurnCell::store_published_turn` is the only store of `GroupTurn`.
//! `EraSlot::publish_turn` is its only caller, and `ControlState::set_era_turn`
//! is the only caller of `publish_turn`. `EraSlot::install_signaled` is the
//! only whole-era replacement. Both signal threads that have published
//! themselves in the parked set before the caller drops `Control.state`.
//!
//! The futex that wakes one target is not this module's job. `WakeSlot::queue`
//! enqueues the payload only for a [`WakeQueueRight`] minted by
//! [`EraSlot::wake_plan`] for that target. The right is not `Copy`: `queue`
//! consumes it and aborts when the slot key differs. `Control::deliver_era_wake`
//! drops the scheduler mutex before every signal send. A target that was not
//! parked is queued after the unlock; the relock only reads whether it
//! published parked, and the send runs after that guard drops.
//!
//! [`EraSignalRx`] lives here, with private fields. `scheduler.rs` can take
//! one through [`EraSignalRx::take`] and cannot write the literal.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::sync::mpsc;
use super::{
    EraLink, EraState, EraWorldHandle, GroupPort, GroupRequestSender, GroupTurn, RingWaiter,
    ThreadKey,
};

/// `GroupTurn` storage. Not `Copy`. The only cell is built by [`idle_era_link`].
#[derive(Debug)]
pub(super) struct TurnCell {
    turn: GroupTurn,
}

impl TurnCell {
    fn new(turn: GroupTurn) -> Self {
        Self { turn }
    }

    pub(super) fn get(&self) -> GroupTurn {
        self.turn
    }

    fn store_published_turn(&mut self, turn: GroupTurn) {
        self.turn = turn;
    }
}

/// The open-era link. `TurnCell` is built here, so callers cannot mint a second cell.
pub(super) fn idle_era_link(
    world: EraWorldHandle,
    waiter: Arc<RingWaiter>,
    requester: Option<GroupRequestSender>,
    port: Option<GroupPort>,
) -> EraLink {
    EraLink {
        world,
        waiter,
        idle_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        requester,
        port,
        turn: TurnCell::new(GroupTurn::Idle),
    }
}

/// The era, the set of threads parked on their signal, and those signals.
///
/// The parked set and the senders live beside the era so a turn publish and a
/// whole-era replacement signal before they return. Callers cannot swap the
/// era without going through [`EraSlot::install_signaled`].
pub(super) struct EraSlot {
    state: EraState,
    parked: BTreeSet<ThreadKey>,
    signals: BTreeMap<ThreadKey, mpsc::Sender<()>>,
}

impl Default for EraSlot {
    fn default() -> Self {
        Self {
            state: EraState::default(),
            parked: BTreeSet::new(),
            signals: BTreeMap::new(),
        }
    }
}

impl std::ops::Deref for EraSlot {
    type Target = EraState;

    fn deref(&self) -> &EraState {
        &self.state
    }
}

impl EraSlot {
    pub(super) fn get(&self) -> &EraState {
        &self.state
    }

    /// Mutable era link. Does not publish a turn and does not signal.
    /// Port and requester edits use this; turn stores do not.
    pub(super) fn link_mut(&mut self) -> Option<&mut EraLink> {
        match &mut self.state {
            EraState::EraOpen(link) => Some(link),
            EraState::SoloActive | EraState::SoloSurrendered => None,
        }
    }

    pub(super) fn open_turn(&self) -> Option<GroupTurn> {
        match &self.state {
            EraState::EraOpen(era) => Some(era.turn.get()),
            EraState::SoloActive | EraState::SoloSurrendered => None,
        }
    }

    /// Store `turn` and signal every parked waiter. The idle epoch moves only
    /// on entry to `Idle`, matching the previous `set_era_turn` contract.
    pub(super) fn publish_turn(&mut self, turn: GroupTurn) {
        let EraState::EraOpen(era) = &mut self.state else {
            std::process::abort();
        };
        era.turn.store_published_turn(turn);
        if turn == GroupTurn::Idle {
            era.idle_epoch
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.signal_parked();
    }

    /// Replace the era value and signal anyone still parked on the old one.
    /// The parked set and the signal senders stay with the slot.
    pub(super) fn install_signaled(&mut self, next: EraState) -> EraState {
        let prev = std::mem::replace(&mut self.state, next);
        self.signal_parked();
        prev
    }

    pub(super) fn insert_signal(&mut self, key: ThreadKey, sender: mpsc::Sender<()>) {
        self.signals.insert(key, sender);
    }

    /// Drop the parked membership and the signal sender together.
    /// The receiver is dropped by [`super::EraReceiverDrop`] after the mutex.
    pub(super) fn detach_thread(&mut self, key: ThreadKey) {
        self.parked.remove(&key);
        self.signals.remove(&key);
    }

    /// Publish `key` as parked. The signal sender was registered with the thread.
    pub(super) fn park(&mut self, key: ThreadKey) -> ParkedSeat {
        if !self.signals.contains_key(&key) {
            std::process::abort();
        }
        self.parked.insert(key);
        ParkedSeat { key }
    }

    /// Leave the parked set and drain the signal that `seat` was waiting on.
    /// `signal` is the waiter's own receiver. A seat for a different thread
    /// aborts, so a producer cannot drop someone else's park.
    pub(super) fn leave(&mut self, seat: ParkedSeat, signal: &EraSignalRx<'_>) {
        if seat.key != signal.key {
            std::process::abort();
        }
        self.parked.remove(&seat.key);
        while signal.recv().try_recv().is_ok() {}
    }

    /// QD1: `EraOpen` takes an era right, `SoloActive` takes a solo right.
    pub(super) fn check_authority(
        &self,
        right: &super::TurnRight,
    ) -> Result<(), super::WakeAuthorityError> {
        match (self.get(), right.is_solo()) {
            (EraState::SoloActive, true) | (EraState::EraOpen(_), false) => Ok(()),
            (EraState::EraOpen(_), true) => Err(super::WakeAuthorityError::SoloWakeInOpenEra),
            (EraState::SoloActive, false) => Err(super::WakeAuthorityError::EraWakeOutsideEra),
            (EraState::SoloSurrendered, _) => Err(super::WakeAuthorityError::SoloSurrendered),
        }
    }

    /// The plan for one wake of `target`. The authority check is part of
    /// building the plan, so a plan is proof the check passed. Fields stay
    /// private to this module.
    pub(super) fn wake_plan(
        &self,
        target: ThreadKey,
        right: &super::TurnRight,
    ) -> Result<WakePlan, super::WakeAuthorityError> {
        self.check_authority(right)?;
        let parked = self.parked.contains(&target);
        Ok(WakePlan {
            parked,
            signal: if parked {
                self.signals.get(&target).cloned()
            } else {
                None
            },
            right: WakeQueueRight::mint(target.id()),
        })
    }

    /// Signal handle if `target` has published parked. Used after the relock.
    pub(super) fn signal_if_parked(&self, target: ThreadKey) -> Option<mpsc::Sender<()>> {
        if self.parked.contains(&target) {
            self.signals.get(&target).cloned()
        } else {
            None
        }
    }

    fn signal_parked(&self) {
        for key in &self.parked {
            if let Some(signal) = self.signals.get(key) {
                let _ = signal.send(());
            }
        }
    }
}

/// Proof that `key` was inserted into the parked set by [`EraSlot::park`].
pub(super) struct ParkedSeat {
    key: ThreadKey,
}

/// One target's wake decision. Only [`EraSlot::wake_plan`] builds it.
pub(super) struct WakePlan {
    parked: bool,
    signal: Option<mpsc::Sender<()>>,
    right: WakeQueueRight,
}

impl WakePlan {
    pub(super) fn is_parked(&self) -> bool {
        self.parked
    }

    /// Consume the plan. The right queues one wake to the plan's target.
    /// The sender is the clone taken while the target was parked.
    pub(super) fn into_parts(self) -> (WakeQueueRight, Option<mpsc::Sender<()>>) {
        (self.right, self.signal)
    }
}

/// Proof that [`EraSlot::wake_plan`] built this wake for one target.
/// The field is private and [`Self::mint`] is private to this module, so
/// `scheduler.rs` cannot construct a right. The right is not `Copy`:
/// [`super::wait_core::WakeSlot::queue`] consumes it.
pub(super) struct WakeQueueRight {
    key: u64,
}

impl WakeQueueRight {
    fn mint(key: u64) -> Self {
        Self { key }
    }

    /// Abort unless this right was minted for `slot_key`.
    pub(super) fn accept_for(self, slot_key: u64) {
        if self.key != slot_key {
            std::process::abort();
        }
    }
}

/// The era-idle wait object for one baton thread, taken out of
/// [`super::Control::era_signal_rx`] for the duration of `wait_while_era_idle`.
///
/// Fields stay private to this module. The only constructor is [`Self::take`].
pub(super) struct EraSignalRx<'a> {
    control: &'a super::Control,
    key: ThreadKey,
    rx: Option<mpsc::Receiver<()>>,
}

impl<'a> EraSignalRx<'a> {
    pub(super) fn take(control: &'a super::Control, key: ThreadKey) -> Self {
        let rx = control
            .era_signal_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
        let Some(rx) = rx else {
            std::process::abort();
        };
        Self {
            control,
            key,
            rx: Some(rx),
        }
    }

    pub(super) fn recv(&self) -> &mpsc::Receiver<()> {
        self.rx.as_ref().unwrap_or_else(|| std::process::abort())
    }
}

impl Drop for EraSignalRx<'_> {
    fn drop(&mut self) {
        if let Some(rx) = self.rx.take() {
            self.control
                .era_signal_rx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(self.key, rx);
        }
    }
}
