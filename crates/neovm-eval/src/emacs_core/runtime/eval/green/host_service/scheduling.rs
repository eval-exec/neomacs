//! Cold native service turns. No Context/World view crosses a native callback.

use super::super::super::world::TurnRight;
use super::super::scheduler::{
    Control, EndedServiceOwner, NativeRelease, OwnerResumePlan, ReservedServiceSlice,
    ServiceRefusal, ServiceReturn, ServiceTransfer, ServiceTransferPlan, ThreadKey, Wake,
};
use super::owner_steps::StepKey;
use super::transport::{
    self, Acknowledgement, CancelReason, CloseProgress, CompletionDisposition, DeliveryStatus,
    DispatchPoll, DispatchTicket, HostClient, HostWaiter, NativeDispatch, NativeOutcome,
    NativeSettlement, Publication, ServiceTransport, TerminalRead, TerminalReceipt,
};
use super::{
    CompletionTarget, HostRequestKey, HostRequester, HostRootError, PreparedHostCall, RootsRetired,
    SettledHostCall,
};
use crate::host_effect::contracts::OwnedNativeData;
use crate::host_effect::native_pending::{NativeAdapterStep, PendingNativeOperation};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::mpsc::Receiver;

use crate::host_effect::wake::native_wait::NativeWaitHandoff;
pub(in crate::emacs_core::eval::green) use crate::host_effect::wake::native_wait::RealWaitPermit;

impl super::pending::ContinuationReservation for ReservedServiceSlice {
    fn continuation_request(&self) -> HostRequestKey {
        self.key()
    }
}

#[derive(Default)]
pub(in crate::emacs_core::eval::green) enum ServiceRuntime {
    #[default]
    Dormant,
    Open(Box<ServiceSession>),
}

pub(in crate::emacs_core::eval::green) struct ServiceSession {
    client: HostClient,
    transport: ServiceTransport,
    waiters: BTreeMap<HostRequestKey, HostWaiter>,
    reservations: BTreeMap<HostRequestKey, ReservedServiceSlice>,
    deferred_terminals: BTreeMap<HostRequestKey, HostTerminal>,
    /// Linear actor-issued obligations; no derived host state is cached.
    dispatched: BTreeMap<HostRequestKey, NativeDispatch>,
    /// Saved linear service authority while its original owner executes.
    /// Native affine attempt storage remains in main's receive-owned pump.
    owner_continuations: BTreeMap<HostRequestKey, OwnerContinuation>,
    #[cfg(test)]
    driver: FixtureDriver,
    #[cfg(any(test, feature = "test-support"))]
    completion: FixtureCompletion,
    /// Test-only: the terminal the next served host request settles with
    /// instead of running its host half (an interruption delivered during a
    /// live hop). Upper-crate rows reach it through test-support.
    #[cfg(any(test, feature = "test-support"))]
    next_interruption: Option<NativeOutcome>,
    /// Test-only: host requests main has started to serve, for rows that
    /// wait until a worker is parked at a served call's return.
    #[cfg(any(test, feature = "test-support"))]
    served_host_calls: u64,
}

impl std::fmt::Debug for ServiceRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match self {
            Self::Dormant => "dormant",
            Self::Open(_) => "open",
        };
        f.debug_struct("ServiceRuntime")
            .field("state", &state)
            .finish_non_exhaustive()
    }
}

pub(in crate::emacs_core::eval::green) struct HostTerminal {
    pub(in crate::emacs_core::eval::green) key: HostRequestKey,
    pub(in crate::emacs_core::eval::green) settlement: NativeSettlement,
    receipt: TerminalReceipt,
}

pub(super) struct OwnerContinuation {
    pub(super) step: StepKey,
    pub(super) slice: ReservedServiceSlice,
    pub(super) ticket: DispatchTicket,
}

/// Issued only after consuming the actor's actual dispatch completion. A key
/// or cancellation hint cannot authorize revoking a live root obligation.
#[must_use]
pub(super) struct NativeCleanupSettled {
    key: HostRequestKey,
}

impl NativeCleanupSettled {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }
}

/// Linear proof that admission/transport reached a terminal before any native
/// callback ran. Construction stays private to those authoritative outcomes.
#[must_use]
pub(super) struct UnstartedHostCall {
    key: HostRequestKey,
}

impl UnstartedHostCall {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }
}

/// Local publication refusal retains the unconsumed scheduler obligation.
pub(in crate::emacs_core::eval::green) struct PublishRefusal {
    pub(in crate::emacs_core::eval::green) reservation: ReservedServiceSlice,
    pub(in crate::emacs_core::eval::green) error: HostRootError,
}

/// Neither the roots-retired receipt nor the observed terminal may disappear
/// when transport metadata retirement refuses its transition.
pub(in crate::emacs_core::eval::green) struct RetirementRefusal {
    pub(in crate::emacs_core::eval::green) roots: RootsRetired,
    pub(in crate::emacs_core::eval::green) terminal: HostTerminal,
    pub(in crate::emacs_core::eval::green) error: HostRootError,
}

pub(in crate::emacs_core::eval::green) enum HostResume {
    Actor(HostRequestKey),
    Refused {
        key: HostRequestKey,
        settlement: NativeSettlement,
    },
    NestedMainJob {
        key: HostRequestKey,
    },
}

impl HostResume {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        match self {
            Self::Actor(key) | Self::Refused { key, .. } | Self::NestedMainJob { key } => *key,
        }
    }
}

impl ServiceRuntime {
    #[doc(hidden)]
    pub fn session(&mut self) -> &mut ServiceSession {
        if matches!(self, Self::Dormant) {
            let (client, transport) = transport::channel();
            *self = Self::Open(Box::new(ServiceSession {
                client,
                transport,
                waiters: BTreeMap::new(),
                reservations: BTreeMap::new(),
                deferred_terminals: BTreeMap::new(),
                dispatched: BTreeMap::new(),
                owner_continuations: BTreeMap::new(),
                #[cfg(test)]
                driver: FixtureDriver::Unavailable,
                #[cfg(any(test, feature = "test-support"))]
                completion: FixtureCompletion::Unavailable,
                #[cfg(any(test, feature = "test-support"))]
                next_interruption: None,
                #[cfg(any(test, feature = "test-support"))]
                served_host_calls: 0,
            }));
        }
        match self {
            Self::Open(session) => session,
            Self::Dormant => unreachable_service(),
        }
    }

    #[doc(hidden)]
    pub fn publish(
        &mut self,
        key: HostRequestKey,
        native: OwnedNativeData,
        reservation: ReservedServiceSlice,
    ) -> Result<(), PublishRefusal> {
        let session = self.session();
        if key != reservation.key() || session.reservations.contains_key(&key) {
            return Err(PublishRefusal {
                reservation,
                error: HostRootError::WrongStage,
            });
        }
        match session.client.publish(key, native) {
            Publication::Delivered(waiter) => {
                session.reservations.insert(key, reservation);
                session.waiters.insert(key, waiter);
                Ok(())
            }
            Publication::ReceiverClosed { .. } => Err(PublishRefusal {
                reservation,
                error: HostRootError::Closed,
            }),
        }
    }

    #[doc(hidden)]
    pub fn cancel(
        &mut self,
        key: HostRequestKey,
        reason: CancelReason,
    ) -> Result<(), HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(HostRootError::UnknownRequest),
        };
        match session.client.cancel(key, reason) {
            DeliveryStatus::Delivered => Ok(()),
            DeliveryStatus::ReceiverClosed => Err(HostRootError::Closed),
        }
    }

    #[doc(hidden)]
    pub fn close(&mut self) -> Result<(), HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Ok(()),
        };
        match session.client.close() {
            DeliveryStatus::Delivered => Ok(()),
            DeliveryStatus::ReceiverClosed => Err(HostRootError::Closed),
        }
    }

    /// Close admission before the quiescent root drain. Undispatched owned
    /// tickets settle without invoking native code; active native work retains
    /// every registry lease until its callback has completed.
    pub(crate) fn prepare_shutdown(&mut self) -> Result<(), HostRootError> {
        let session = match self {
            Self::Dormant => return Ok(()),
            Self::Open(session) => session,
        };
        session.client.close();
        session.transport.drain_commands();
        let preserved = std::mem::take(&mut session.dispatched);
        for (_, dispatch) in preserved {
            let (ticket, native) = dispatch.into_parts();
            drop(native);
            match session
                .transport
                .complete(ticket.settle(NativeOutcome::HostClosed))
            {
                CompletionDisposition::Settled(_) => {}
                CompletionDisposition::Rejected { .. } => return Err(HostRootError::WrongStage),
            }
        }
        match session.transport.close_and_drain() {
            CloseProgress::Drained => Ok(()),
            CloseProgress::AwaitingNativeSettlement(_) => Err(HostRootError::WrongStage),
        }
    }

    /// The caller has successfully drained every host RootBatch under full
    /// collector quiescence. Drop-only native metadata has no callbacks/waits.
    pub(crate) fn finish_shutdown(&mut self) {
        if let Self::Open(session) = self {
            for (_, waiter) in std::mem::take(&mut session.waiters) {
                waiter.finish();
            }
        }
        *self = Self::Dormant;
    }

    pub(crate) fn transfer_plan(
        &self,
        key: HostRequestKey,
        control: &Control,
    ) -> Result<ServiceTransferPlan, HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(HostRootError::UnknownRequest),
        };
        let slice = session
            .reservations
            .get(&key)
            .ok_or(HostRootError::UnknownRequest)?;
        control
            .prepare_service_transfer(slice)
            .map_err(|_| HostRootError::WrongStage)
    }

    pub(crate) fn take_turn(&mut self, key: HostRequestKey) -> Result<NativeTurn, HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(HostRootError::UnknownRequest),
        };
        if !session.reservations.contains_key(&key) {
            return Err(HostRootError::UnknownRequest);
        }
        if session.deferred_terminals.contains_key(&key) {
            let slice = session
                .reservations
                .remove(&key)
                .ok_or(HostRootError::UnknownRequest)?;
            return Ok(NativeTurn::AlreadySettled {
                slice,
                unstarted: UnstartedHostCall { key },
            });
        }
        let dispatch = match session.dispatched.remove(&key) {
            Some(dispatch) => Some(dispatch),
            None => loop {
                match session.transport.dispatch_next() {
                    DispatchPoll::Ready(dispatch) if dispatch.key() == key => break Some(dispatch),
                    DispatchPoll::Ready(dispatch) => {
                        // Preserve another request's linear ticket. No native
                        // callback runs until its own reserved service turn.
                        session.dispatched.insert(dispatch.key(), dispatch);
                    }
                    DispatchPoll::Idle => break None,
                }
            },
        };
        let turn = match dispatch {
            Some(dispatch) => {
                let (ticket, native) = dispatch.into_parts();
                let slice = session
                    .reservations
                    .remove(&key)
                    .ok_or(HostRootError::UnknownRequest)?;
                NativeTurn::Dispatch {
                    slice,
                    ticket,
                    native,
                }
            }
            None => {
                // Cancellation/close may have committed a terminal without a
                // dispatch. It must return the reserved slice without running
                // the native callback or manufacturing a dispatch ticket.
                let terminal = match session.transport.take_terminal(key) {
                    TerminalRead::Ready {
                        receipt,
                        settlement,
                    } => HostTerminal {
                        key,
                        receipt,
                        settlement,
                    },
                    TerminalRead::Pending | TerminalRead::AlreadyObserved => {
                        return Err(HostRootError::WrongStage);
                    }
                    TerminalRead::UnknownRequest => return Err(HostRootError::UnknownRequest),
                };
                session.deferred_terminals.insert(key, terminal);
                let slice = session
                    .reservations
                    .remove(&key)
                    .ok_or(HostRootError::UnknownRequest)?;
                NativeTurn::AlreadySettled {
                    slice,
                    unstarted: UnstartedHostCall { key },
                }
            }
        };
        Ok(turn)
    }

    #[doc(hidden)]
    pub fn complete(
        &mut self,
        ticket: DispatchTicket,
        outcome: NativeOutcome,
    ) -> Result<NativeCleanupSettled, HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(HostRootError::UnknownRequest),
        };
        match session.transport.complete(ticket.settle(outcome)) {
            CompletionDisposition::Settled(key) => Ok(NativeCleanupSettled { key }),
            CompletionDisposition::Rejected { .. } => Err(HostRootError::WrongStage),
        }
    }

    pub(crate) fn save_owner_continuation(
        &mut self,
        continuation: OwnerContinuation,
    ) -> Result<(), OwnerContinuation> {
        let Self::Open(session) = self else {
            return Err(continuation);
        };
        let key = continuation.step.parent();
        if key != continuation.slice.key() || session.owner_continuations.contains_key(&key) {
            return Err(continuation);
        }
        session.owner_continuations.insert(key, continuation);
        Ok(())
    }

    pub(crate) fn take_owner_continuation(
        &mut self,
        parent: HostRequestKey,
    ) -> Result<OwnerContinuation, HostRootError> {
        let Self::Open(session) = self else {
            return Err(HostRootError::UnknownRequest);
        };
        session
            .owner_continuations
            .remove(&parent)
            .ok_or(HostRootError::UnknownRequest)
    }

    pub(crate) fn owner_continuation_keys(&self) -> Vec<HostRequestKey> {
        match self {
            Self::Dormant => Vec::new(),
            Self::Open(session) => session.owner_continuations.keys().copied().collect(),
        }
    }

    /// Consume a saved continuation only with its owning scheduler's explicit
    /// exit proof. An unknown/live requester retains all linear obligations.
    pub(crate) fn take_ended_owner_continuation(
        &mut self,
        control: &Control,
        baton: &TurnRight,
    ) -> Option<(OwnerContinuation, EndedServiceOwner)> {
        let Self::Open(session) = self else {
            return None;
        };
        let (key, ended) = session
            .owner_continuations
            .iter()
            .find_map(|(key, saved)| {
                control
                    .ended_service_owner(&saved.slice, baton)
                    .ok()
                    .map(|ended| (*key, ended))
            })?;
        let saved = session.owner_continuations.remove(&key)?;
        Some((saved, ended))
    }

    pub(crate) fn native_observations(&mut self) -> Vec<transport::ControlObservation> {
        let session = match self {
            Self::Dormant => return Vec::new(),
            Self::Open(session) => session,
        };
        session.transport.drain_commands();
        let mut observations = Vec::new();
        while let Some(observation) = session.transport.next_observation() {
            observations.push(observation);
        }
        observations
    }

    pub(crate) fn settle_aborted_local_actor(
        &mut self,
        key: HostRequestKey,
        ticket: DispatchTicket,
    ) -> Result<HostTerminal, HostRootError> {
        let Self::Open(session) = self else {
            return Err(HostRootError::UnknownRequest);
        };
        match session
            .transport
            .complete(ticket.settle(NativeOutcome::HostClosed))
        {
            CompletionDisposition::Settled(_) => {}
            CompletionDisposition::Rejected { .. } => return Err(HostRootError::WrongStage),
        }
        if let Some(terminal) = session.deferred_terminals.remove(&key) {
            return Ok(terminal);
        }
        match session.transport.take_terminal(key) {
            TerminalRead::Ready {
                receipt,
                settlement,
            } => Ok(HostTerminal {
                key,
                receipt,
                settlement,
            }),
            TerminalRead::Pending | TerminalRead::AlreadyObserved => Err(HostRootError::WrongStage),
            TerminalRead::UnknownRequest => Err(HostRootError::UnknownRequest),
        }
    }

    pub(crate) fn take_terminal(
        &mut self,
        key: HostRequestKey,
    ) -> Result<HostTerminal, HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(HostRootError::UnknownRequest),
        };
        if let Some(terminal) = session.deferred_terminals.remove(&key) {
            return Ok(terminal);
        }
        match session.transport.take_terminal(key) {
            TerminalRead::Ready {
                receipt,
                settlement,
            } => Ok(HostTerminal {
                key,
                receipt,
                settlement,
            }),
            TerminalRead::Pending | TerminalRead::AlreadyObserved => Err(HostRootError::WrongStage),
            TerminalRead::UnknownRequest => Err(HostRootError::UnknownRequest),
        }
    }

    pub(crate) fn defer_terminal(&mut self, terminal: HostTerminal) -> Result<(), HostTerminal> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(terminal),
        };
        if session.deferred_terminals.contains_key(&terminal.key) {
            return Err(terminal);
        }
        session.deferred_terminals.insert(terminal.key, terminal);
        Ok(())
    }

    #[doc(hidden)]
    pub fn retire(
        &mut self,
        roots: RootsRetired,
        terminal: HostTerminal,
    ) -> Result<NativeSettlement, RetirementRefusal> {
        let error = if roots.key() != terminal.key {
            Some(HostRootError::ForeignRecord)
        } else if matches!(self, Self::Dormant) {
            Some(HostRootError::UnknownRequest)
        } else {
            None
        };
        if let Some(error) = error {
            return Err(RetirementRefusal {
                roots,
                terminal,
                error,
            });
        }
        let Self::Open(session) = self else {
            unreachable_service()
        };
        let HostTerminal {
            key,
            settlement,
            receipt,
        } = terminal;
        match session.transport.acknowledge(receipt) {
            Acknowledgement::Retired(_) => {
                if let Some(waiter) = session.waiters.remove(&key) {
                    waiter.finish();
                }
                Ok(settlement)
            }
            Acknowledgement::Rejected(receipt) => Err(RetirementRefusal {
                roots,
                terminal: HostTerminal {
                    key,
                    settlement,
                    receipt,
                },
                error: HostRootError::WrongStage,
            }),
        }
    }

    pub(crate) fn suppress_before_transfer(
        &mut self,
        key: HostRequestKey,
    ) -> Result<ReservedServiceSlice, HostRootError> {
        let session = match self {
            Self::Open(session) => session,
            Self::Dormant => return Err(HostRootError::UnknownRequest),
        };
        session.client.cancel(key, CancelReason::SessionClosing);
        session.transport.drain_commands();
        if let Some(dispatch) = session.dispatched.remove(&key) {
            // A ticket preserved from actor ordering has not run native code.
            // Complete that owned obligation explicitly before observing it.
            let (ticket, native) = dispatch.into_parts();
            drop(native);
            match session
                .transport
                .complete(ticket.settle(NativeOutcome::HostClosed))
            {
                CompletionDisposition::Settled(_) => {}
                CompletionDisposition::Rejected { .. } => return Err(HostRootError::WrongStage),
            }
        }
        if session.deferred_terminals.contains_key(&key) {
            return session
                .reservations
                .remove(&key)
                .ok_or(HostRootError::UnknownRequest);
        }
        let terminal = match session.transport.take_terminal(key) {
            TerminalRead::Ready {
                receipt,
                settlement,
            } => HostTerminal {
                key,
                receipt,
                settlement,
            },
            TerminalRead::Pending | TerminalRead::AlreadyObserved => {
                return Err(HostRootError::WrongStage);
            }
            TerminalRead::UnknownRequest => return Err(HostRootError::UnknownRequest),
        };
        session.deferred_terminals.insert(key, terminal);
        session
            .reservations
            .remove(&key)
            .ok_or(HostRootError::UnknownRequest)
    }

    /// Production `thread-signal` cancellation for a worker parked in
    /// `Wait::HostRequest(key)` (S3b.3 F8 + B1).
    ///
    /// - If `key` is still `ServicePhase::Reserved` (queued, not yet dispatched
    ///   to main's executor) AND its request is cancellable
    ///   (`!native.defers_cancellation()`), suppresses it before dispatch —
    ///   handling both `EntryState::Queued` and any request pre-drained into
    ///   `session.dispatched` by an earlier out-of-order `take_turn` — stores
    ///   its `HostTerminal` in `deferred_terminals`, and returns its
    ///   `ReservedServiceSlice` so the caller can settle `HostRegistry` and
    ///   call `Control::cancel_before_service`.
    /// - If `key` is `ServicePhase::Reserved` with an uncancellable request
    ///   (`native.defers_cancellation()`, e.g. `delete-frame` native releases,
    ///   `DestroyWebkit`, or any `MainJobRequest`), holds `TargetSignal` on the
    ///   transport actor and returns `InFlight` so main still executes the
    ///   request once and settles `CompletedAfterCancellation { TargetSignal }`.
    /// - If `key` is already dispatched (`Serving`, `PendingNative`,
    ///   `RealWait`, `Continuing`, `Resuming`, etc.), records
    ///   `CancelReason::TargetSignal` on the transport actor so in-flight
    ///   native work finishes cleanly (`CompletedAfterCancellation`) or
    ///   `MainNativePump::observe_controls` forwards cancellation to
    ///   `PendingNativeOperation::request_cancel`.
    pub(super) fn cancel_for_target_signal(
        &mut self,
        key: HostRequestKey,
        control: &Control,
    ) -> TargetSignalCancel {
        let Self::Open(session) = self else {
            return TargetSignalCancel::Ignored;
        };
        if session.reservations.contains_key(&key) && control.is_service_reserved(key) {
            if let Some(dispatch) = session.dispatched.get(&key) {
                if dispatch.native().defers_cancellation()
                    && CancelReason::TargetSignal.is_deferred_by_uncancellable_request()
                {
                    let _ = session.client.cancel(key, CancelReason::TargetSignal);
                    session.transport.drain_commands();
                    return TargetSignalCancel::InFlight;
                }
                let dispatch = session
                    .dispatched
                    .remove(&key)
                    .expect("checked dispatched entry present");
                let (ticket, native) = dispatch.into_parts();
                drop(native);
                match session
                    .transport
                    .complete(ticket.settle(NativeOutcome::Interrupted(CancelReason::TargetSignal)))
                {
                    CompletionDisposition::Settled(_) => {}
                    CompletionDisposition::Rejected { .. } => {
                        fatal_service(HostRootError::WrongStage)
                    }
                }
                if !session.deferred_terminals.contains_key(&key) {
                    match session.transport.take_terminal(key) {
                        TerminalRead::Ready {
                            receipt,
                            settlement,
                        } => {
                            session.deferred_terminals.insert(
                                key,
                                HostTerminal {
                                    key,
                                    receipt,
                                    settlement,
                                },
                            );
                        }
                        // N2: the pre-drained dispatch was just removed and
                        // settled; its terminal must be immediately ready.
                        TerminalRead::Pending
                        | TerminalRead::AlreadyObserved
                        | TerminalRead::UnknownRequest => {
                            fatal_service(HostRootError::WrongStage);
                        }
                    }
                }
            } else {
                let _ = session.client.cancel(key, CancelReason::TargetSignal);
                session.transport.drain_commands();
                if !session.deferred_terminals.contains_key(&key) {
                    match session.transport.take_terminal(key) {
                        TerminalRead::Ready {
                            receipt,
                            settlement,
                        } => {
                            session.deferred_terminals.insert(
                                key,
                                HostTerminal {
                                    key,
                                    receipt,
                                    settlement,
                                },
                            );
                        }
                        // Uncancellable `EntryState::Queued` request held the
                        // cancellation in `deferred_cancellation`: keep its
                        // reservation intact so main still runs it once.
                        TerminalRead::Pending => return TargetSignalCancel::InFlight,
                        TerminalRead::AlreadyObserved => {
                            fatal_service(HostRootError::WrongStage);
                        }
                        TerminalRead::UnknownRequest => return TargetSignalCancel::Ignored,
                    }
                }
            }
            let Some(slice) = session.reservations.remove(&key) else {
                fatal_service(HostRootError::UnknownRequest);
            };
            return TargetSignalCancel::SuppressedBeforeDispatch(slice);
        }

        match session.client.cancel(key, CancelReason::TargetSignal) {
            DeliveryStatus::Delivered => TargetSignalCancel::InFlight,
            DeliveryStatus::ReceiverClosed => TargetSignalCancel::Ignored,
        }
    }
}

pub(super) enum TargetSignalCancel {
    SuppressedBeforeDispatch(ReservedServiceSlice),
    InFlight,
    Ignored,
}

pub(super) enum NativeTurn {
    Dispatch {
        slice: ReservedServiceSlice,
        ticket: DispatchTicket,
        native: OwnedNativeData,
    },
    AlreadySettled {
        slice: ReservedServiceSlice,
        unstarted: UnstartedHostCall,
    },
}

/// Only the parked-main receive path constructs this service capability.
/// The owned Baton is never exposed to the native operation.
pub(in crate::emacs_core::eval::green) struct MainServiceTurn<'receive> {
    key: HostRequestKey,
    baton: TurnRight,
    control: &'receive Control,
    receiver: &'receive Receiver<Wake>,
    turn: NativeTurn,
}

impl<'receive> MainServiceTurn<'receive> {
    pub(crate) fn from_main_wake(
        key: HostRequestKey,
        baton: TurnRight,
        control: &'receive Control,
        receiver: &'receive Receiver<Wake>,
    ) -> Self {
        baton.enter();
        let turn = {
            let runtime = baton.green_runtime();
            let Some(runtime) = runtime.as_ref() else {
                unreachable_service()
            };
            let result = runtime.parked.borrow_mut().services.take_turn(key);
            match result {
                Ok(turn) => turn,
                Err(error) => fatal_service(error),
            }
        };
        Self {
            key,
            baton,
            control,
            receiver,
            turn,
        }
    }

    pub(crate) fn serve(
        self,
        serve: impl FnOnce(&mut NativeServiceScope<'_>) -> NativeOutcome,
    ) -> ServedSlice {
        let Self {
            key: _,
            baton,
            control,
            receiver,
            turn,
        } = self;
        match turn {
            NativeTurn::AlreadySettled { slice, unstarted } => {
                finish_unstarted_native_turn(baton, slice, unstarted)
            }
            NativeTurn::Dispatch {
                slice,
                ticket,
                native,
            } => {
                let mut scope = NativeServiceScope {
                    arguments: NativeArguments::Available(native),
                    authority: ServiceAuthority::Held { baton, slice },
                    control,
                    receiver,
                };
                let outcome = serve(&mut scope);
                let (baton, slice) = scope.into_authority();
                complete_native_turn(baton, slice, ticket, outcome)
            }
        }
    }

    /// The owned path returns a pending native record, never a borrowed scope.
    pub(crate) fn serve_step(
        self,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
        start: impl FnOnce(
            HostRequestKey,
            OwnedNativeData,
            Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
        ) -> NativeAdapterStep<StepKey>,
    ) -> ServiceStep {
        let Self {
            key,
            baton,
            control: _,
            receiver: _,
            turn,
        } = self;
        match turn {
            NativeTurn::AlreadySettled { slice, unstarted } => {
                ServiceStep::Complete(finish_unstarted_native_turn(baton, slice, unstarted))
            }
            NativeTurn::Dispatch {
                slice,
                ticket,
                native,
            } => advance_native_step(baton, slice, ticket, start(key, native, host)),
        }
    }
}

pub(super) enum ServiceStep {
    Complete(ServedSlice),
    Pending {
        baton: TurnRight,
        slice: ReservedServiceSlice,
        ticket: DispatchTicket,
        operation: PendingNativeOperation,
    },
    Owner {
        baton: TurnRight,
        continuation: OwnerContinuation,
    },
}

/// One classification for initial dispatch and every physical/owner resume.
/// Only the Complete arm consumes the dispatch ticket and settles the parent.
pub(super) fn advance_native_step(
    baton: TurnRight,
    slice: ReservedServiceSlice,
    ticket: DispatchTicket,
    step: NativeAdapterStep<StepKey>,
) -> ServiceStep {
    match step {
        NativeAdapterStep::Complete(outcome) => {
            ServiceStep::Complete(complete_native_turn(baton, slice, ticket, outcome))
        }
        NativeAdapterStep::Pending(operation) => ServiceStep::Pending {
            baton,
            slice,
            ticket,
            operation,
        },
        NativeAdapterStep::RequiresOwner(step) => {
            if step.parent() != slice.key() || step.owner() != slice.requester() {
                unreachable_service();
            }
            ServiceStep::Owner {
                baton,
                continuation: OwnerContinuation {
                    step,
                    slice,
                    ticket,
                },
            }
        }
    }
}

pub(super) fn complete_native_turn(
    baton: TurnRight,
    slice: ReservedServiceSlice,
    ticket: DispatchTicket,
    outcome: NativeOutcome,
) -> ServedSlice {
    drop(settle_native_dispatch(&baton, &slice, ticket, outcome));
    ServedSlice { baton, slice }
}

/// One settlement rule for live and ended continuations. The consuming receipt
/// chooses the scheduler return path; neither path can bypass actor completion.
fn settle_native_dispatch(
    baton: &TurnRight,
    slice: &ReservedServiceSlice,
    ticket: DispatchTicket,
    outcome: NativeOutcome,
) -> SettledHostCall {
    let runtime = baton.green_runtime();
    let Some(runtime) = runtime.as_ref() else {
        unreachable_service()
    };
    let mut registry = runtime.parked.borrow_mut();
    let settled = match registry.services.complete(ticket, outcome) {
        Ok(settled) => settled,
        Err(error) => fatal_service(error),
    };
    if settled.key() != slice.key()
        || registry
            .hosts()
            .finish_native_owner_step(baton, settled)
            .is_err()
    {
        unreachable_service();
    }
    match registry.hosts().settle(slice.key()) {
        Ok(settled) => settled,
        Err(error) => fatal_service(error),
    }
}

/// Dead-owner cleanup has no requester return or acknowledgement. The actual
/// actor settlement consumes revocation first; roots remain for quiescent drain.
pub(super) fn complete_ended_native_turn(
    baton: TurnRight,
    slice: ReservedServiceSlice,
    ticket: DispatchTicket,
    ended: EndedServiceOwner,
    outcome: NativeOutcome,
    control: &Control,
) -> TurnRight {
    if ended.key() != slice.key() || ended.requester() != slice.requester() {
        unreachable_service();
    }
    let settled = settle_native_dispatch(&baton, &slice, ticket, outcome);
    if control
        .finish_ended_continuation(slice, settled, &baton)
        .is_err()
    {
        unreachable_service();
    }
    baton
}

/// Called only after the requester has canonically republished its newest
/// owner image. Validation borrows end before the scheduler can wait or send.
pub(in crate::emacs_core::eval::green) fn resume_owner_step(
    parent: HostRequestKey,
    baton: TurnRight,
    control: &Control,
    receiver: &Receiver<Wake>,
) -> Wake {
    enum Route {
        Local(OwnerResumePlan),
        Routed(OwnerResumePlan),
    }
    let route = {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            unreachable_service()
        };
        let registry = runtime.parked.borrow();
        let ServiceRuntime::Open(session) = &registry.services else {
            unreachable_service()
        };
        let Some(saved) = session.owner_continuations.get(&parent) else {
            unreachable_service()
        };
        if registry
            .hosts
            .validate_owner_completion(&baton, saved.step)
            .is_err()
        {
            unreachable_service();
        }
        let plan = match control.prepare_owner_resume(&saved.slice) {
            Ok(plan) => plan,
            Err(_) => unreachable_service(),
        };
        match saved.slice.requester() {
            super::super::scheduler::ThreadKey::Main => Route::Local(plan),
            super::super::scheduler::ThreadKey::Worker(_) => Route::Routed(plan),
        }
    };
    match route {
        Route::Local(plan) => match control.resume_prepared_local_owner_step(plan, baton) {
            Ok(wake) => wake,
            Err(_) => unreachable_service(),
        },
        Route::Routed(plan) => {
            match control.resume_prepared_owner_step(plan, baton) {
                Ok(ServiceTransfer::Dispatched) => {}
                Ok(ServiceTransfer::Queued(_) | ServiceTransfer::Deferred(_)) | Err(_) => {
                    unreachable_service()
                }
            }
            match receiver.recv() {
                Ok(wake) => wake,
                Err(_) => unreachable_service(),
            }
        }
    }
}

fn settle_unstarted_host_call(
    registry: &mut super::WorldRootRegistry,
    baton: &TurnRight,
    unstarted: UnstartedHostCall,
) -> SettledHostCall {
    let key = unstarted.key();
    if registry
        .hosts()
        .finish_unstarted_owner_step(baton, unstarted)
        .is_err()
    {
        unreachable_service();
    }
    match registry.hosts().settle(key) {
        Ok(settled) => settled,
        Err(error) => fatal_service(error),
    }
}

fn finish_unstarted_native_turn(
    baton: TurnRight,
    slice: ReservedServiceSlice,
    unstarted: UnstartedHostCall,
) -> ServedSlice {
    if slice.key() != unstarted.key() {
        unreachable_service();
    }
    {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            unreachable_service()
        };
        drop(settle_unstarted_host_call(
            &mut runtime.parked.borrow_mut(),
            &baton,
            unstarted,
        ));
    }
    ServedSlice { baton, slice }
}

pub(in crate::emacs_core::eval::green) struct ServedSlice {
    baton: TurnRight,
    slice: ReservedServiceSlice,
}

impl ServedSlice {
    pub(crate) fn return_to_requester(self, control: &Control) -> ServiceReturn {
        let returned = if self.slice.requester() == super::super::scheduler::ThreadKey::Main {
            control.return_from_local_service(self.slice, self.baton)
        } else {
            control.return_from_service(self.slice, self.baton)
        };
        match returned {
            Ok(returned) => returned,
            Err(refusal) => {
                tracing::error!(?refusal.reason, "host service lost its scheduler reservation");
                unreachable_service()
            }
        }
    }
}

enum NativeArguments {
    Available(OwnedNativeData),
    Taken,
}
enum ServiceAuthority {
    Held {
        baton: TurnRight,
        slice: ReservedServiceSlice,
    },
    Released {
        release: NativeRelease,
        slice: ReservedServiceSlice,
    },
    Transition,
}

/// Native data and scheduler-owned channel handles only: no evaluator borrow,
/// Lisp continuation, World view, root reader, or native host TLS recovery.
pub(in crate::emacs_core::eval::green) struct NativeServiceScope<'receive> {
    arguments: NativeArguments,
    authority: ServiceAuthority,
    control: &'receive Control,
    receiver: &'receive Receiver<Wake>,
}

impl NativeServiceScope<'_> {
    pub(crate) fn take_arguments(&mut self) -> Result<OwnedNativeData, HostRootError> {
        match std::mem::replace(&mut self.arguments, NativeArguments::Taken) {
            NativeArguments::Available(data) => Ok(data),
            NativeArguments::Taken => Err(HostRootError::WrongStage),
        }
    }

    pub(crate) fn into_authority(self) -> (TurnRight, ReservedServiceSlice) {
        match self.authority {
            ServiceAuthority::Held { baton, slice } => (baton, slice),
            ServiceAuthority::Released { .. } | ServiceAuthority::Transition => {
                unreachable_service()
            }
        }
    }

    pub(crate) fn begin_native_release(
        &mut self,
        permit: RealWaitPermit,
    ) -> crate::host_effect::wake::native_wait::ReleaseWaitBound {
        let authority = std::mem::replace(&mut self.authority, ServiceAuthority::Transition);
        let (baton, slice) = match authority {
            ServiceAuthority::Held { baton, slice } => (baton, slice),
            ServiceAuthority::Released { .. } | ServiceAuthority::Transition => {
                unreachable_service()
            }
        };
        let released = match self.control.release_service(&slice, permit, baton) {
            Ok(released) => released,
            Err(refusal) => {
                self.authority = ServiceAuthority::Held {
                    baton: refusal.baton,
                    slice,
                };
                unreachable_service()
            }
        };
        self.authority = ServiceAuthority::Released {
            release: released.release,
            slice,
        };
        released.wait_bound
    }

    pub(crate) fn finish_native_release(&mut self) {
        let authority = std::mem::replace(&mut self.authority, ServiceAuthority::Transition);
        let (release, slice) = match authority {
            ServiceAuthority::Released { release, slice } => (release, slice),
            ServiceAuthority::Held { .. } | ServiceAuthority::Transition => unreachable_service(),
        };
        let baton = match self
            .control
            .reacquire_service(&slice, release, self.receiver)
        {
            Ok(baton) => baton,
            Err(refusal) => {
                tracing::error!(?refusal.reason, "native service cannot reacquire its Baton");
                unreachable_service()
            }
        };
        self.authority = ServiceAuthority::Held { baton, slice };
    }

    /// Fixtures use the same private physical executor as production. The
    /// forwarding thread owns only native data; no second permit mint exists.
    #[cfg(test)]
    pub(crate) fn receive_native<T: Send + 'static>(
        &mut self,
        receiver: Receiver<T>,
    ) -> Result<T, std::sync::mpsc::RecvError> {
        use crate::host_effect::contracts::ReadDeadline;
        use crate::host_effect::wake::native_wait::PreparedNativeWait;
        use crate::host_effect::wake::{
            ControlDestination, ControlNudge, ControlWake, NativePollOwner,
        };
        let poller = std::sync::Arc::new(polling::Poller::new().unwrap());
        let (wake, publisher) = ControlWake::paired_native(poller).unwrap();
        let mut wait =
            PreparedNativeWait::new(&wake, NativePollOwner::NativeMain, ReadDeadline::Unbounded)
                .unwrap();
        let (completed, completion) = std::sync::mpsc::sync_channel(1);
        let forwarder = std::thread::spawn(move || {
            let result = receiver.recv();
            completed.send(result).unwrap();
            let _ = publisher.nudge(
                ControlDestination::NativeMain,
                ControlNudge::HostServiceReady,
            );
        });
        wait.wait_with(self).unwrap();
        let result = completion
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        forwarder.join().unwrap();
        result
    }
}

impl NativeWaitHandoff for NativeServiceScope<'_> {
    fn release(
        &mut self,
        permit: RealWaitPermit,
    ) -> crate::host_effect::wake::native_wait::ReleaseWaitBound {
        self.begin_native_release(permit)
    }

    fn reacquire(&mut self) {
        self.finish_native_release();
    }

    fn on_peer_deadline_elapsed(
        &self,
    ) -> crate::host_effect::wake::native_wait::PeerDeadlineBehavior {
        crate::host_effect::wake::native_wait::PeerDeadlineBehavior::RecheckInWait
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(in crate::emacs_core::eval::green) struct FixtureGcCompleted {
    pub(in crate::emacs_core::eval::green) worker: std::thread::ThreadId,
}

#[cfg(any(test, feature = "test-support"))]
enum FixtureCompletion {
    Unavailable,
    Pending {
        sender: std::sync::mpsc::Sender<FixtureGcCompleted>,
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    },
    Completed,
}

#[cfg(test)]
pub(in crate::emacs_core::eval::green) enum FixtureDriver {
    Unavailable,
    Installed(Box<dyn FnOnce(&mut NativeServiceScope<'_>) -> NativeOutcome + Send>),
    Owned(super::pump::FixtureNativeDriver),
    Semantic(super::pump::FixtureSemanticDriver),
    SemanticCleanup {
        driver: super::pump::FixtureSemanticDriver,
        cleanup: super::pump::FixtureCleanupDriver,
    },
}

#[cfg(any(test, feature = "test-support"))]
impl ServiceRuntime {
    pub(crate) fn install_fixture_completion(
        &mut self,
        sender: std::sync::mpsc::Sender<FixtureGcCompleted>,
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        self.session().completion = FixtureCompletion::Pending { sender, count };
    }

    /// The next served host request settles with OUTCOME (test-only).
    pub(crate) fn interrupt_next_host_call(&mut self, outcome: NativeOutcome) {
        self.session().next_interruption = Some(outcome);
    }

    pub(super) fn take_next_interruption(&mut self) -> Option<NativeOutcome> {
        self.session().next_interruption.take()
    }

    /// Count one host request main starts to serve (test-only).
    pub(super) fn note_served_host_call(&mut self) {
        self.session().served_host_calls += 1;
    }

    /// Host requests main has started to serve (test-only).
    pub(crate) fn served_host_calls(&mut self) -> u64 {
        self.session().served_host_calls
    }

    /// Called only by the test primitive after a completed exact collection.
    pub(crate) fn finish_fixture_gc(&mut self) -> Result<(), HostRootError> {
        let slot = std::mem::replace(&mut self.session().completion, FixtureCompletion::Completed);
        match slot {
            FixtureCompletion::Pending { sender, count } => {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                sender
                    .send(FixtureGcCompleted {
                        worker: std::thread::current().id(),
                    })
                    .map_err(|_| HostRootError::Closed)
            }
            FixtureCompletion::Unavailable | FixtureCompletion::Completed => {
                Err(HostRootError::WrongStage)
            }
        }
    }
}

#[cfg(test)]
impl ServiceRuntime {
    /// Preserve an actual actor-issued dispatch and waiter for lifecycle controls.
    pub(crate) fn native_dispatch_for_test(
        &mut self,
        key: HostRequestKey,
    ) -> (DispatchTicket, HostWaiter) {
        let session = self.session();
        let Publication::Delivered(waiter) = session.client.publish(key, OwnedNativeData::None)
        else {
            panic!("test actor publication was closed")
        };
        session.transport.drain_commands();
        let DispatchPoll::Ready(dispatch) = session.transport.dispatch_next() else {
            panic!("test actor did not dispatch its publication")
        };
        let (ticket, native) = dispatch.into_parts();
        drop(native);
        (ticket, waiter)
    }

    pub(crate) fn complete_native_dispatch_for_test(
        &mut self,
        ticket: DispatchTicket,
        outcome: NativeOutcome,
    ) -> NativeCleanupSettled {
        self.complete(ticket, outcome).unwrap()
    }

    /// Exercise actual actor publication, dispatch and completion rather than
    /// constructing the native-settlement proof from a correlation key.
    pub(crate) fn native_cleanup_settled_for_test(
        &mut self,
        key: HostRequestKey,
    ) -> NativeCleanupSettled {
        let (ticket, waiter) = self.native_dispatch_for_test(key);
        let settled = self.complete_native_dispatch_for_test(ticket, NativeOutcome::HostClosed);
        waiter.finish();
        settled
    }

    pub(crate) fn install_fixture_driver(
        &mut self,
        driver: impl FnOnce(&mut NativeServiceScope<'_>) -> NativeOutcome + Send + 'static,
    ) {
        self.session().driver = FixtureDriver::Installed(Box::new(driver));
    }

    pub(crate) fn install_native_fixture_driver(
        &mut self,
        driver: super::pump::FixtureNativeDriver,
    ) {
        self.session().driver = FixtureDriver::Owned(driver);
    }

    pub(crate) fn install_semantic_fixture_driver(
        &mut self,
        driver: super::pump::FixtureSemanticDriver,
    ) {
        self.session().driver = FixtureDriver::Semantic(driver);
    }

    pub(crate) fn install_cleanup_fixture_driver(
        &mut self,
        driver: super::pump::FixtureSemanticDriver,
        cleanup: super::pump::FixtureCleanupDriver,
    ) {
        self.session().driver = FixtureDriver::SemanticCleanup { driver, cleanup };
    }

    /// Fault injection retires the actual publication receiver before any
    /// request exists. The stored client then reports ReceiverClosed naturally.
    pub(crate) fn retire_publication_receiver_for_test(&mut self) {
        let session = self.session();
        assert!(session.reservations.is_empty());
        assert!(session.waiters.is_empty());
        assert!(session.deferred_terminals.is_empty());
        assert!(session.dispatched.is_empty());
        assert!(session.owner_continuations.is_empty());
        let (_, replacement) = transport::channel();
        session.transport = replacement;
    }

    pub(crate) fn take_fixture_driver(&mut self) -> FixtureDriver {
        std::mem::replace(&mut self.session().driver, FixtureDriver::Unavailable)
    }
}

pub(in crate::emacs_core::eval::green) fn serve_main_wake(
    key: HostRequestKey,
    tier: super::super::scheduler::ServiceTier,
    baton: TurnRight,
    control: &Control,
    receiver: &Receiver<Wake>,
    pump: &mut super::pump::MainNativePump,
    host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
) -> ServiceReturn {
    baton.enter();
    match tier {
        super::super::scheduler::ServiceTier::Parallel => {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(runtime) = baton.green_runtime().as_ref() {
                runtime.parked.borrow_mut().services.note_served_host_call();
            }
            return pump.serve(key, tier, baton, control, receiver, host);
        }
        super::super::scheduler::ServiceTier::Baton => {}
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        let interruption = {
            let runtime = baton.green_runtime();
            let Some(runtime) = runtime.as_ref() else {
                unreachable_service()
            };
            let mut parked = runtime.parked.borrow_mut();
            parked.services.note_served_host_call();
            parked.services.take_next_interruption()
        };
        match interruption {
            // A quit is the production cancellation (a C-g reaching the
            // waiting owner before main serves it): the transport decides
            // whether it suppresses the request or is held for a request
            // that defers quit.
            Some(NativeOutcome::Interrupted(reason @ CancelReason::TargetQuit)) => {
                let runtime = baton.green_runtime();
                let Some(runtime) = runtime.as_ref() else {
                    unreachable_service()
                };
                let _ = runtime.parked.borrow_mut().services.cancel(key, reason);
            }
            Some(outcome) => {
                let turn = MainServiceTurn::from_main_wake(key, baton, control, receiver);
                return turn.serve(move |_| outcome).return_to_requester(control);
            }
            None => {}
        }
    }
    #[cfg(test)]
    {
        let driver = {
            let runtime = baton.green_runtime();
            let Some(runtime) = runtime.as_ref() else {
                unreachable_service()
            };
            runtime.parked.borrow_mut().services.take_fixture_driver()
        };
        match driver {
            FixtureDriver::Installed(driver) => {
                let turn = MainServiceTurn::from_main_wake(key, baton, control, receiver);
                return turn.serve(driver).return_to_requester(control);
            }
            FixtureDriver::Owned(driver) => pump.install_fixture_driver(driver),
            FixtureDriver::Semantic(driver) => pump.install_semantic_fixture_driver(driver),
            FixtureDriver::SemanticCleanup { driver, cleanup } => {
                pump.install_cleanup_fixture_driver(driver, cleanup)
            }
            FixtureDriver::Unavailable => {}
        }
    }
    pump.serve(key, tier, baton, control, receiver, host)
}

/// Called only after switch.rs publishes the ordinary parked census. All
/// registry/actor borrows end before a Baton hand-off or channel wait.
pub(in crate::emacs_core::eval::green) fn dispatch_host(
    prepared: PreparedHostCall,
    native: OwnedNativeData,
    baton: TurnRight,
    control: &Control,
    receiver: &Receiver<Wake>,
) -> (Wake, HostResume) {
    let key = prepared.key();
    let preparation = {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            unreachable_service()
        };
        let mut registry = runtime.parked.borrow_mut();
        if let Err(error) = registry.publish_host(prepared) {
            fatal_service(error);
        }
        let reservation = match registry.hosts().registration(key) {
            Ok(registration) => match registration.completion_target() {
                CompletionTarget::Green(ThreadKey::Main) => {
                    if native.is_main_job() {
                        Err(ServiceRefusal::MainIsRequester)
                    } else {
                        control.reserve_local_service(registration)
                    }
                }
                CompletionTarget::Green(ThreadKey::Worker(_)) => {
                    if native.is_main_job() {
                        control.reserve_main_job(registration)
                    } else {
                        control.reserve_service(registration)
                    }
                }
                CompletionTarget::Parallel(_) => Err(ServiceRefusal::RequesterUnavailable),
            },
            Err(error) => fatal_service(error),
        };
        match reservation {
            Err(ServiceRefusal::DuplicateRequest) => unreachable_service(),
            Err(ServiceRefusal::MainJobNestedInHostCall) => {
                drop(settle_unstarted_host_call(
                    &mut registry,
                    &baton,
                    UnstartedHostCall { key },
                ));
                Err(HostResume::NestedMainJob { key })
            }
            Err(
                ServiceRefusal::Closing
                | ServiceRefusal::MainUnavailable
                | ServiceRefusal::MainIsRequester
                | ServiceRefusal::RequesterUnavailable
                | ServiceRefusal::WrongServiceState
                | ServiceRefusal::WrongMainThread,
            ) => {
                // No scheduler reservation or actor admission exists. Roots
                // still receive a durable terminal before the owner restores.
                drop(settle_unstarted_host_call(
                    &mut registry,
                    &baton,
                    UnstartedHostCall { key },
                ));
                Err(HostResume::Refused {
                    key,
                    settlement: NativeSettlement::Completed(NativeOutcome::HostClosed),
                })
            }
            Ok(reservation) => match registry.services.publish(key, native, reservation) {
                Err(refusal) => {
                    if !matches!(refusal.error, HostRootError::Closed) {
                        fatal_service(refusal.error);
                    }
                    let settled = settle_unstarted_host_call(
                        &mut registry,
                        &baton,
                        UnstartedHostCall { key },
                    );
                    if let Err(refusal) =
                        control.cancel_current_service(refusal.reservation, settled, &baton)
                    {
                        tracing::error!(?refusal.reason, "host publication refusal cannot restore requester");
                        unreachable_service();
                    }
                    Err(HostResume::Refused {
                        key,
                        settlement: NativeSettlement::Completed(NativeOutcome::HostClosed),
                    })
                }
                Ok(()) => match registry.services.transfer_plan(key, control) {
                    Ok(plan) => Ok(plan),
                    Err(_) => {
                        suppress_reserved(&mut registry, key, control, &baton);
                        Err(HostResume::Actor(key))
                    }
                },
            },
        }
    };
    let plan = match preparation {
        Ok(plan) => plan,
        Err(resume) => return (Wake::Resume(baton), resume),
    };
    // The typed plan is consumed after the registry borrow has ended. Main's
    // local route enters the same native receive driver without a self-send.
    match plan.requester() {
        HostRequester::Green(ThreadKey::Main) => {
            return match control.transfer_prepared_local_service(plan, baton) {
                Ok(wake) => (wake, HostResume::Actor(key)),
                Err(refusal) => {
                    tracing::debug!(?refusal.reason, "local host transfer refused before native dispatch");
                    suppress_with_baton(&refusal.baton, key, control);
                    (Wake::Resume(refusal.baton), HostResume::Actor(key))
                }
            };
        }
        HostRequester::Green(ThreadKey::Worker(_)) => {}
        HostRequester::Parallel(_) => unreachable_service(),
    }
    let requester = plan.requester().green_owner();
    let transfer = match control.transfer_prepared_service(plan, baton) {
        Ok(ServiceTransfer::Queued(baton)) => {
            // Main may still be inside a real native release. R2 queues until
            // its acquire point; R3 supplies the value-free host-wait nudge.
            let plan = {
                let runtime = baton.green_runtime();
                let Some(runtime) = runtime.as_ref() else {
                    unreachable_service()
                };
                runtime.parked.borrow().services.transfer_plan(key, control)
            };
            match plan {
                Ok(plan) => control.wait_queued_prepared(plan, baton),
                Err(_) => {
                    suppress_with_baton(&baton, key, control);
                    return (Wake::Resume(baton), HostResume::Actor(key));
                }
            }
        }
        other => other,
    };
    match transfer {
        Ok(ServiceTransfer::Dispatched) => {
            let wake = match receiver.recv() {
                Ok(wake) => wake,
                Err(_) => unreachable_service(),
            };
            (wake, HostResume::Actor(key))
        }
        Ok(ServiceTransfer::Deferred(baton)) => {
            match control.handoff_deferred_service(requester, baton, receiver) {
                Ok(wake) => (wake, HostResume::Actor(key)),
                Err(baton) => {
                    suppress_with_baton(&baton, key, control);
                    (Wake::Resume(baton), HostResume::Actor(key))
                }
            }
        }
        Ok(ServiceTransfer::Queued(baton)) => {
            // wait_queued_prepared returns only dispatched or a refusal.
            // Keep a defensive path that preserves roots and the owned Baton.
            suppress_with_baton(&baton, key, control);
            (Wake::Resume(baton), HostResume::Actor(key))
        }
        Err(refusal) => {
            tracing::debug!(?refusal.reason, "host transfer refused before native dispatch");
            suppress_with_baton(&refusal.baton, key, control);
            (Wake::Resume(refusal.baton), HostResume::Actor(key))
        }
    }
}

/// Claim one queued `MainJob` turn for the restored main owner without
/// referencing the evaluator inside the native service scheduler layer.
pub(super) enum MainJobTurn {
    AlreadySettled {
        slice: ReservedServiceSlice,
        unstarted: UnstartedHostCall,
    },
    ForcedOutcome {
        slice: ReservedServiceSlice,
        ticket: DispatchTicket,
        outcome: NativeOutcome,
    },
    Run {
        slice: ReservedServiceSlice,
        ticket: DispatchTicket,
        request: crate::host_effect::contracts::MainJobRequest,
    },
}

pub(super) fn take_main_job_turn(baton: &TurnRight, key: HostRequestKey) -> MainJobTurn {
    let runtime = baton.green_runtime();
    let Some(runtime) = runtime.as_ref() else {
        unreachable_service()
    };
    #[cfg(any(test, feature = "test-support"))]
    let forced_outcome = {
        let interruption = {
            let mut parked = runtime.parked.borrow_mut();
            parked.services.note_served_host_call();
            parked.services.take_next_interruption()
        };
        match interruption {
            Some(NativeOutcome::Interrupted(reason @ CancelReason::TargetQuit)) => {
                let _ = runtime.parked.borrow_mut().services.cancel(key, reason);
                None
            }
            other => other,
        }
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let forced_outcome: Option<NativeOutcome> = None;

    let turn = match runtime.parked.borrow_mut().services.take_turn(key) {
        Ok(turn) => turn,
        Err(error) => fatal_service(error),
    };
    match turn {
        NativeTurn::AlreadySettled { slice, unstarted } => {
            MainJobTurn::AlreadySettled { slice, unstarted }
        }
        NativeTurn::Dispatch {
            slice,
            ticket,
            native,
        } => {
            let outcome = if runtime.control.is_closing() {
                Some(NativeOutcome::Interrupted(CancelReason::SessionClosing))
            } else {
                forced_outcome
            };
            if let Some(outcome) = outcome {
                drop(native);
                MainJobTurn::ForcedOutcome {
                    slice,
                    ticket,
                    outcome,
                }
            } else {
                let OwnedNativeData::MainJobRequest(request) = native else {
                    unreachable_service();
                };
                MainJobTurn::Run {
                    slice,
                    ticket,
                    request,
                }
            }
        }
    }
}

/// Consume and settle a claimed `MainJob` without running its body when main
/// cannot execute it after restoring (e.g. shutdown `exit` or parked-root
/// `retirement` failure).
pub(super) fn settle_aborted_main_job(
    baton: &TurnRight,
    key: HostRequestKey,
    outcome: NativeOutcome,
) -> ReservedServiceSlice {
    let runtime = baton.green_runtime();
    let Some(runtime) = runtime.as_ref() else {
        unreachable_service()
    };
    let turn = match runtime.parked.borrow_mut().services.take_turn(key) {
        Ok(turn) => turn,
        Err(error) => fatal_service(error),
    };
    match turn {
        NativeTurn::AlreadySettled { slice, unstarted } => {
            settle_main_job_unstarted(baton, &slice, unstarted);
            slice
        }
        NativeTurn::Dispatch {
            slice,
            ticket,
            native,
        } => {
            drop(native);
            settle_main_job_dispatch(baton, &slice, ticket, outcome);
            slice
        }
    }
}

pub(super) fn settle_main_job_dispatch(
    baton: &TurnRight,
    slice: &ReservedServiceSlice,
    ticket: DispatchTicket,
    outcome: NativeOutcome,
) {
    drop(settle_native_dispatch(baton, slice, ticket, outcome));
}

pub(super) fn settle_main_job_unstarted(
    baton: &TurnRight,
    slice: &ReservedServiceSlice,
    unstarted: UnstartedHostCall,
) {
    if slice.key() != unstarted.key() {
        unreachable_service();
    }
    let runtime = baton.green_runtime();
    let Some(runtime) = runtime.as_ref() else {
        unreachable_service()
    };
    drop(settle_unstarted_host_call(
        &mut runtime.parked.borrow_mut(),
        baton,
        unstarted,
    ));
}

fn suppress_with_baton(baton: &TurnRight, key: HostRequestKey, control: &Control) {
    let runtime = baton.green_runtime();
    let Some(runtime) = runtime.as_ref() else {
        unreachable_service()
    };
    suppress_reserved(&mut runtime.parked.borrow_mut(), key, control, baton);
}

fn suppress_reserved(
    registry: &mut super::WorldRootRegistry,
    key: HostRequestKey,
    control: &Control,
    baton: &TurnRight,
) {
    let slice = match registry.services.suppress_before_transfer(key) {
        Ok(slice) => slice,
        Err(error) => fatal_service(error),
    };
    let settled = settle_unstarted_host_call(registry, baton, UnstartedHostCall { key });
    if let Err(refusal) = control.cancel_current_service(slice, settled, baton) {
        tracing::error!(?refusal.reason, "host transfer refusal cannot restore requester");
        unreachable_service();
    }
}

fn fatal_service(error: HostRootError) -> ! {
    tracing::error!(%error, "host service scheduler/root invariant failed");
    unreachable_service()
}

fn unreachable_service() -> ! {
    std::process::abort()
}

static_assertions::assert_not_impl_any!(UnstartedHostCall: Clone, Copy);
static_assertions::assert_not_impl_any!(PublishRefusal: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(RetirementRefusal: Clone, Copy);
static_assertions::assert_not_impl_any!(HostTerminal: Clone, Copy);
static_assertions::assert_not_impl_any!(RealWaitPermit: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(MainServiceTurn<'static>: Send, Sync, Clone, Copy);

static_assertions::assert_not_impl_any!(ServedSlice: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(NativeServiceScope<'static>: Send, Sync, Clone, Copy);

#[cfg(test)]
#[path = "tests/unstarted.rs"]
mod unstarted_tests;

#[cfg(test)]
#[path = "tests/local_main.rs"]
mod local_main_tests;
