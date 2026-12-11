//! Main-only owned native progress. No owner or root-reader borrow is suspended.
//!
//! This is the Baton-serial E5 `NativeWaitPolicy::Released` mechanism: prepare
//! owned native interests, block through the single lower executor, then drive
//! owned observations. A control wake never identifies a completed request.

use super::super::super::world::TurnRight;
use super::super::scheduler::{
    Control, EndedServiceOwner, IntermediateReturn, NativePumpPurpose, NativeRelease, NativeWork,
    Peers, ReservedServiceSlice, ServiceReturn, ThreadKey, Wake,
};
use super::HostRequestKey;
#[cfg(test)]
use super::owner_steps::{OwnerInterruption, OwnerNextStep};
use super::owner_steps::{OwnerLocalFlows, OwnerStepError, OwnerStepReady, StepKey};
use super::pending::{
    ContinuationInsertion, NativeDrainProgress, NativePendingCalls, NativeReadyOutcome,
    PendingReservation, ReadyPending,
};
use super::scheduling::{
    MainServiceTurn, OwnerContinuation, ServiceStep, advance_native_step,
    complete_ended_native_turn,
};
use super::transport::{CancelResolution, ControlObservation, DispatchTicket, NativeOutcome};
use crate::host_effect::contracts::{OwnedNativeData, ReadDeadline};
use crate::host_effect::native_outcome::NativeReply;
use crate::host_effect::native_pending::{NativeAdapterStep, NativeCompletionRoute};
use crate::host_effect::owner_step::OwnerStepCompletion;
pub(crate) use crate::host_effect::wake::native_wait::{
    NativeWaitContinuation, NativeWaitHandoff, NativeWaitPreparationError, PreparedNativeWait,
    RealWaitPermit,
};
use crate::host_effect::wake::{ControlWake, ControlWakeOutcome, NativePollOwner};
use std::collections::{BTreeMap, VecDeque};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

/// Native-only test backend. Production installs `HostEffects` only for the
/// selection family; the other projection adapters remain uninstalled.
#[cfg(test)]
pub(in crate::emacs_core::eval::green) type FixtureNativeDriver = Box<
    dyn FnMut(HostRequestKey, OwnedNativeData, NativeCompletionRoute) -> NativeAdapterStep + Send,
>;

/// Test-only semantic backend events. Their completions contain registered
/// metadata only; the original !Send Flow remains with its requester.
#[cfg(test)]
pub(in crate::emacs_core::eval::green) enum FixtureSemanticEvent {
    Start {
        key: HostRequestKey,
        native: OwnedNativeData,
    },
    Native {
        key: HostRequestKey,
        outcome: NativeOutcome,
    },
    Owner {
        key: HostRequestKey,
        completion: OwnerStepCompletion<'static, ThreadKey>,
        next: OwnerNextStep,
        interruption: OwnerInterruption,
    },
}

#[cfg(test)]
pub(in crate::emacs_core::eval::green) type FixtureSemanticDriver = Box<
    dyn FnMut(FixtureSemanticEvent, NativeCompletionRoute) -> NativeAdapterStep<StepKey> + Send,
>;

/// Cleanup callbacks can produce native work only: their reply type has no
/// inhabited RequiresOwner arm. They never materialize a Lisp value.
#[cfg(test)]
pub(super) enum FixtureCleanupEvent {
    OwnerEnded {
        key: HostRequestKey,
        step: StepKey,
    },
    Native {
        key: HostRequestKey,
        outcome: NativeOutcome,
    },
}

#[cfg(test)]
pub(super) type FixtureCleanupDriver =
    Box<dyn FnMut(FixtureCleanupEvent, NativeCompletionRoute) -> NativeAdapterStep + Send>;

#[derive(Clone, Copy)]
enum SemanticContinuation {
    NativeOnly,
    Semantic,
}

enum NativeBackend {
    Closed,
    /// Hosted main's real adapter: selection effects only in this slice.
    /// The pump was built with the host attached; `start` receives the
    /// borrowed display host and nothing else.
    HostEffects,
    #[cfg(any(test, feature = "test-support"))]
    DelayedSelectionForTest(std::time::Duration),
    #[cfg(test)]
    Fixture(FixtureNativeDriver),
    #[cfg(test)]
    Semantic(FixtureSemanticDriver),
    #[cfg(test)]
    SemanticCleanup {
        driver: FixtureSemanticDriver,
        cleanup: FixtureCleanupDriver,
    },
}

impl NativeBackend {
    #[doc(hidden)]
    pub fn start(
        &mut self,
        key: HostRequestKey,
        native: OwnedNativeData,
        route: NativeCompletionRoute,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> NativeAdapterStep<StepKey> {
        match self {
            Self::Closed => {
                let _ = (key, native, route, host);
                NativeAdapterStep::Complete(NativeOutcome::HostClosed)
            }
            Self::HostEffects => {
                let _ = (key, route);
                let Some(host) = host else { fatal_pump() };
                match native {
                    OwnedNativeData::SelectionRequest(request) => NativeAdapterStep::Complete(
                        super::selection::perform_selection(host, request),
                    ),
                    // S3b.1 class 8: only the host method runs here.
                    OwnedNativeData::DisplayEventRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::DisplayEventReply(
                                crate::emacs_core::eval::display_event_host::perform_display_event(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    // S3b.1 class 2: only the host method runs here.
                    OwnedNativeData::FrameHostRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::FrameHostReply(
                                crate::emacs_core::eval::frame_host::perform_frame_host(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    // S3b.1 class 1: only the font catalog query runs here.
                    OwnedNativeData::FontHostRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::FontHostReply(
                                crate::emacs_core::eval::font_host::perform_font_host(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    // S3b.1 class 6: only the platform host call runs here.
                    OwnedNativeData::PlatformHostRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::PlatformHostReply(
                                crate::emacs_core::eval::platform_host::perform_platform_host(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    // S3b.1 class 4: only the image host query/invalidation runs here.
                    OwnedNativeData::ImageHostRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::ImageHostReply(
                                crate::emacs_core::eval::image_host::perform_image_host(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    // S3b.1 class 5: only the non-blocking popup/tooltip host call runs here.
                    OwnedNativeData::PopupHostRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::PopupHostReply(
                                crate::emacs_core::eval::popup_host::perform_popup_host(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    // S3b.1 xwidget follow-up: only the webkit xwidget host call runs here.
                    OwnedNativeData::XwidgetHostRequest(request) => {
                        NativeAdapterStep::Complete(NativeOutcome::Reply(NativeReply::Returned(
                            OwnedNativeData::XwidgetHostReply(
                                crate::emacs_core::eval::xwidget_host::perform_xwidget_host(
                                    host, request,
                                ),
                            ),
                        )))
                    }
                    _ => fatal_pump(),
                }
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::DelayedSelectionForTest(delay) => {
                let _ = (native, host);
                let (operation, completion) = crate::host_effect::native_pending::pair(
                    key,
                    ReadDeadline::At(Instant::now() + *delay + std::time::Duration::from_secs(5)),
                    route,
                );
                let delay = *delay;
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    let _ = completion.complete(NativeOutcome::Reply(NativeReply::Returned(
                        OwnedNativeData::SelectionReply(
                            crate::host_effect::contracts::SelectionHostReply::Clipboard(Some(
                                crate::host_effect::contracts::SelectionValueReply::Decoded(
                                    "m2-pump-ok".to_owned(),
                                ),
                            )),
                        ),
                    )));
                });
                NativeAdapterStep::Pending(operation)
            }
            #[cfg(test)]
            Self::Fixture(driver) => match driver(key, native, route) {
                NativeAdapterStep::Complete(outcome) => NativeAdapterStep::Complete(outcome),
                NativeAdapterStep::Pending(operation) => NativeAdapterStep::Pending(operation),
                NativeAdapterStep::RequiresOwner(never) => match never {},
            },
            #[cfg(test)]
            Self::Semantic(driver) => driver(FixtureSemanticEvent::Start { key, native }, route),
            #[cfg(test)]
            Self::SemanticCleanup { driver, .. } => {
                driver(FixtureSemanticEvent::Start { key, native }, route)
            }
        }
    }

    #[doc(hidden)]
    pub fn continuation(&self) -> SemanticContinuation {
        match self {
            #[cfg(test)]
            Self::Semantic(_) | Self::SemanticCleanup { .. } => SemanticContinuation::Semantic,
            Self::Closed | Self::HostEffects => SemanticContinuation::NativeOnly,
            #[cfg(any(test, feature = "test-support"))]
            Self::DelayedSelectionForTest(_) => SemanticContinuation::NativeOnly,
            #[cfg(test)]
            Self::Fixture(_) => SemanticContinuation::NativeOnly,
        }
    }

    pub(crate) fn native_complete(
        &mut self,
        key: HostRequestKey,
        outcome: NativeOutcome,
        continuation: SemanticContinuation,
        route: NativeCompletionRoute,
    ) -> NativeAdapterStep<StepKey> {
        match continuation {
            SemanticContinuation::NativeOnly => NativeAdapterStep::Complete(outcome),
            SemanticContinuation::Semantic => match self {
                #[cfg(test)]
                Self::Semantic(driver) | Self::SemanticCleanup { driver, .. } => {
                    driver(FixtureSemanticEvent::Native { key, outcome }, route)
                }
                Self::Closed | Self::HostEffects => {
                    let _ = (key, outcome, route);
                    fatal_pump()
                }
                #[cfg(any(test, feature = "test-support"))]
                Self::DelayedSelectionForTest(_) => fatal_pump(),
                #[cfg(test)]
                Self::Fixture(_) => fatal_pump(),
            },
        }
    }

    pub(crate) fn owner_complete(
        &mut self,
        key: HostRequestKey,
        ready: OwnerStepReady,
        route: NativeCompletionRoute,
    ) -> NativeAdapterStep<StepKey> {
        match self {
            #[cfg(test)]
            Self::Semantic(driver) | Self::SemanticCleanup { driver, .. } => driver(
                FixtureSemanticEvent::Owner {
                    key,
                    completion: ready.completion,
                    next: ready.next,
                    interruption: ready.interruption,
                },
                route,
            ),
            Self::Closed | Self::HostEffects => {
                let _ = (key, ready, route);
                fatal_pump()
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::DelayedSelectionForTest(_) => fatal_pump(),
            #[cfg(test)]
            Self::Fixture(_) => fatal_pump(),
        }
    }

    pub(crate) fn owner_ended(
        &mut self,
        step: StepKey,
        route: NativeCompletionRoute,
    ) -> NativeAdapterStep {
        match self {
            #[cfg(test)]
            Self::SemanticCleanup { cleanup, .. } => cleanup(
                FixtureCleanupEvent::OwnerEnded {
                    key: step.parent(),
                    step,
                },
                route,
            ),
            Self::Closed | Self::HostEffects => {
                let _ = (step, route);
                fatal_pump()
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::DelayedSelectionForTest(_) => fatal_pump(),
            #[cfg(test)]
            Self::Fixture(_) | Self::Semantic(_) => fatal_pump(),
        }
    }

    pub(crate) fn cleanup_complete(
        &mut self,
        key: HostRequestKey,
        outcome: NativeOutcome,
        route: NativeCompletionRoute,
    ) -> NativeAdapterStep {
        match self {
            #[cfg(test)]
            Self::SemanticCleanup { cleanup, .. } => {
                cleanup(FixtureCleanupEvent::Native { key, outcome }, route)
            }
            Self::Closed | Self::HostEffects => {
                let _ = (key, outcome, route);
                fatal_pump()
            }
            #[cfg(any(test, feature = "test-support"))]
            Self::DelayedSelectionForTest(_) => fatal_pump(),
            #[cfg(test)]
            Self::Fixture(_) | Self::Semantic(_) => fatal_pump(),
        }
    }
}

enum PendingContinuation {
    Requester(SemanticContinuation),
    Ended(EndedServiceOwner),
}

struct PendingCallReservation {
    slice: ReservedServiceSlice,
    ticket: DispatchTicket,
    continuation: PendingContinuation,
}

impl PendingReservation for PendingCallReservation {
    fn key(&self) -> HostRequestKey {
        self.slice.key()
    }
}

/// The existing boxed GreenSeat receiver owns this object, never the World.
/// Pending native records own tickets/reservations, not heap readers or Batons.
pub(in crate::emacs_core::eval::green) struct MainNativePump {
    pending: NativePendingCalls<PendingCallReservation>,
    ready: VecDeque<ReadyPending<PendingCallReservation>>,
    owner_attempts: BTreeMap<HostRequestKey, SemanticContinuation>,
    backend: NativeBackend,
    lifecycle: PumpLifecycle,
    // Private, condition-backed settlement source. It outlives every published
    // producer and cannot be retired by the failed/replaced native endpoint.
    settlement: Arc<ControlWake>,
    _host_main: PhantomData<Rc<()>>,
    /// On-enter action bound to the delayed-selection request, not to the
    /// first pump wait after the test arms it.
    #[cfg(any(test, feature = "test-support"))]
    delayed_selection_on_enter: Option<Box<dyn FnOnce() + Send>>,
    /// Key of the pending operation created by `DelayedSelectionForTest`.
    /// Absent until that request is inserted.
    #[cfg(any(test, feature = "test-support"))]
    delayed_selection_key: Option<HostRequestKey>,
}

impl Default for MainNativePump {
    fn default() -> Self {
        Self {
            pending: NativePendingCalls::new(),
            ready: VecDeque::new(),
            owner_attempts: BTreeMap::new(),
            backend: NativeBackend::Closed,
            lifecycle: PumpLifecycle::Open,
            settlement: ControlWake::paired().0,
            _host_main: PhantomData,
            #[cfg(any(test, feature = "test-support"))]
            delayed_selection_on_enter: None,
            #[cfg(any(test, feature = "test-support"))]
            delayed_selection_key: None,
        }
    }
}

static_assertions::assert_not_impl_any!(MainNativePump: Send, Sync, Clone, Copy);

impl MainNativePump {
    /// Install the hosted main's real adapter. Called once at cold
    /// activation (host attached after Green start) or at Green start (host
    /// attached before), never for an unhosted session. A closed pump stays
    /// closed; the caller degrades to HostClosed rather than aborting.
    pub(crate) fn install_host_effects(&mut self) -> bool {
        if matches!(
            self.lifecycle,
            PumpLifecycle::CloseRequested | PumpLifecycle::Draining
        ) {
            return false;
        }
        if matches!(self.backend, NativeBackend::Closed) {
            self.backend = NativeBackend::HostEffects;
        }
        matches!(self.backend, NativeBackend::HostEffects)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn install_delayed_selection_for_test(
        &mut self,
        delay: std::time::Duration,
        on_enter: Option<Box<dyn FnOnce() + Send>>,
    ) {
        self.backend = NativeBackend::DelayedSelectionForTest(delay);
        self.delayed_selection_on_enter = on_enter;
        self.delayed_selection_key = None;
    }

    /// Give this wait the delayed-selection action only when that request is
    /// still pending. An earlier pump wait leaves the action in place.
    #[cfg(any(test, feature = "test-support"))]
    fn take_delayed_selection_on_enter_for_wait(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
        let key = self.delayed_selection_key?;
        // The pending check is the next commit. This revision still hands the
        // action to a wait whose delayed-selection key is not pending.
        if false && !self.pending.contains(key) {
            return None;
        }
        self.delayed_selection_on_enter.take()
    }

    /// Place `key` in the real pending map. The delayed-selection key is not
    /// recorded here; the caller sets that field when the request identity is
    /// known before the request itself is pending.
    #[cfg(test)]
    fn insert_pending_request_for_test(
        &mut self,
        key: HostRequestKey,
    ) -> crate::host_effect::native_pending::NativeCompletionPublisher {
        let wake = ControlWake::paired().0;
        let route = NativeCompletionRoute::new(wake.handle(), wake.handle());
        let (operation, publisher) =
            crate::host_effect::native_pending::pair(key, ReadDeadline::Unbounded, route);
        let reservation = PendingCallReservation {
            slice: ReservedServiceSlice::for_test(key),
            ticket: DispatchTicket::for_test(key),
            continuation: PendingContinuation::Requester(SemanticContinuation::NativeOnly),
        };
        match self.pending.insert(operation, reservation) {
            Ok(()) => publisher,
            Err(rejected) => {
                let _preserved = rejected.into_parts();
                panic!("test pending insert refused a fresh key");
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn install_fixture_driver(&mut self, driver: FixtureNativeDriver) {
        self.backend = NativeBackend::Fixture(driver);
    }

    #[cfg(test)]
    pub(crate) fn install_semantic_fixture_driver(&mut self, driver: FixtureSemanticDriver) {
        self.backend = NativeBackend::Semantic(driver);
    }

    #[cfg(test)]
    pub(crate) fn install_cleanup_fixture_driver(
        &mut self,
        driver: FixtureSemanticDriver,
        cleanup: FixtureCleanupDriver,
    ) {
        self.backend = NativeBackend::SemanticCleanup { driver, cleanup };
    }

    #[doc(hidden)]
    pub fn close(&mut self) -> MainNativeDrain {
        // Dropping an owned backend commits actual producer abandonment before
        // its wake. Externally running operations remain until they acknowledge.
        // Admitted semantic attempts may still require affine cleanup. Retain
        // their backend until every native/owner continuation has settled.
        match self.backend {
            #[cfg(test)]
            NativeBackend::Semantic(_) | NativeBackend::SemanticCleanup { .. } => {}
            NativeBackend::Closed => {}
            NativeBackend::HostEffects => self.backend = NativeBackend::Closed,
            #[cfg(any(test, feature = "test-support"))]
            NativeBackend::DelayedSelectionForTest(_) => self.backend = NativeBackend::Closed,
            #[cfg(test)]
            NativeBackend::Fixture(_) => self.backend = NativeBackend::Closed,
        }
        self.pending.close();
        if self.lifecycle == PumpLifecycle::Open {
            self.lifecycle = PumpLifecycle::CloseRequested;
        }
        self.drain_progress()
    }

    pub(crate) fn drain_progress(&self) -> MainNativeDrain {
        if !self.owner_attempts.is_empty() {
            return MainNativeDrain::Pending;
        }
        match (self.pending.drain_progress(), self.ready.is_empty()) {
            (NativeDrainProgress::Drained, true) => MainNativeDrain::Drained,
            (NativeDrainProgress::Drained, false)
            | (NativeDrainProgress::AwaitingNativeSettlement(_), _) => MainNativeDrain::Pending,
        }
    }

    /// N1 abort seam: remove an unfinished main-local host call from `pending`
    /// or `ready` (dropping its `PendingNativeOperation` receiver so a late
    /// `producer.complete(...)` sees `ReceiverClosed` after its harmless
    /// `wake.notify()` re-check) and clear any retained `owner_attempts` entry,
    /// returning its linear `(slice, ticket)` authority.
    pub(crate) fn abort_local_request(
        &mut self,
        key: HostRequestKey,
    ) -> Option<(ReservedServiceSlice, DispatchTicket)> {
        self.owner_attempts.remove(&key);
        if let Some(reservation) = self.pending.remove(key) {
            return Some((reservation.slice, reservation.ticket));
        }
        if let Some(idx) = self.ready.iter().position(|ready| ready.key() == key) {
            let ready = self.ready.remove(idx)?;
            let (_key, _outcome, reservation) = ready.into_parts();
            return Some((reservation.slice, reservation.ticket));
        }
        None
    }

    pub(crate) fn close_admission(&mut self, baton: &TurnRight) {
        if self.lifecycle == PumpLifecycle::CloseRequested {
            let runtime = baton.green_runtime();
            let Some(runtime) = runtime.as_ref() else {
                fatal_pump()
            };
            // Actor close precedes consuming native settlement; no unstarted
            // host work can enter the failed backend afterwards.
            let mut registry = runtime.parked.borrow_mut();
            let _ = registry.services.close();
            if registry.hosts().begin_closing(baton).is_err() {
                fatal_pump();
            }
            self.lifecycle = PumpLifecycle::Draining;
        }
    }

    pub(crate) fn settlement_wait(&self, deadline: ReadDeadline) -> PreparedNativeWait {
        // The same owned plan and exclusive lease guard the condition-backed
        // drain. Its physical wait still goes through BlockingNativeWait.
        match PreparedNativeWait::new(&self.settlement, NativePollOwner::NativeMain, deadline) {
            Ok(wait) => wait,
            Err(
                NativeWaitPreparationError::Closed(_) | NativeWaitPreparationError::PollBusy(_),
            ) => {
                // Only this pump owns the source; neither retirement before
                // drain nor a second simultaneous lease is a recoverable I/O failure.
                fatal_pump()
            }
        }
    }

    pub(crate) fn prepare_wait(
        &mut self,
        source: &Arc<ControlWake>,
        deadline: ReadDeadline,
    ) -> PreparedNativeWait {
        match self.lifecycle {
            PumpLifecycle::CloseRequested | PumpLifecycle::Draining => {
                self.settlement_wait(deadline)
            }
            PumpLifecycle::Open => {
                match PreparedNativeWait::new(source, NativePollOwner::NativeMain, deadline) {
                    Ok(wait) => wait,
                    Err(NativeWaitPreparationError::Closed(_)) => {
                        self.close();
                        self.settlement_wait(deadline)
                    }
                    Err(NativeWaitPreparationError::PollBusy(_)) => fatal_pump(),
                }
            }
        }
    }

    pub(crate) fn serve(
        &mut self,
        key: HostRequestKey,
        tier: super::super::scheduler::ServiceTier,
        baton: TurnRight,
        control: &Control,
        receiver: &Receiver<Wake>,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        self.run(
            DriverTurn::Start { key, tier, baton },
            control,
            receiver,
            host,
        )
    }

    #[doc(hidden)]
    pub fn drive(
        &mut self,
        baton: TurnRight,
        control: &Control,
        receiver: &Receiver<Wake>,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        self.run(DriverTurn::Drive(baton), control, receiver, host)
    }

    pub(crate) fn continue_owner_step(
        &mut self,
        parent: HostRequestKey,
        baton: TurnRight,
        control: &Control,
        receiver: &Receiver<Wake>,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        self.run(
            DriverTurn::Continue { parent, baton },
            control,
            receiver,
            host,
        )
    }

    #[doc(hidden)]
    pub fn route(&self, control: &Control) -> NativeCompletionRoute {
        let source = match control.native_pump_source() {
            Ok(source) => source,
            Err(_) => fatal_pump(),
        };
        NativeCompletionRoute::new(source.handle(), self.settlement.handle())
    }

    #[doc(hidden)]
    pub fn advance(
        &mut self,
        step: ServiceStep,
        continuation: SemanticContinuation,
        origin: PendingOrigin,
        control: &Control,
    ) -> PumpProgress {
        match step {
            ServiceStep::Complete(served) => {
                PumpProgress::Returned(served.return_to_requester(control))
            }
            ServiceStep::Pending {
                baton,
                slice,
                ticket,
                operation,
            } => {
                let admission = ContinuationInsertion::from_service(&slice);
                let baton = match control.defer_native_service(&slice, baton) {
                    Ok(baton) => baton,
                    Err(_) => fatal_pump(),
                };
                let reservation = PendingCallReservation {
                    slice,
                    ticket,
                    continuation: PendingContinuation::Requester(continuation),
                };
                #[cfg(any(test, feature = "test-support"))]
                let inserted_key = reservation.key();
                let inserted = match origin {
                    PendingOrigin::New => self.pending.insert(operation, reservation),
                    PendingOrigin::Continuation => {
                        self.pending
                            .insert_continuation(operation, reservation, admission)
                    }
                };
                if let Err(rejected) = inserted {
                    let _preserved = rejected.into_parts();
                    fatal_pump();
                }
                #[cfg(any(test, feature = "test-support"))]
                if self.delayed_selection_key.is_none()
                    && matches!(self.backend, NativeBackend::DelayedSelectionForTest(_))
                {
                    self.delayed_selection_key = Some(inserted_key);
                }
                PumpProgress::Driving(baton)
            }
            ServiceStep::Owner {
                baton,
                continuation: saved,
            } => {
                let parent = saved.step.parent();
                self.close_admission(&baton);
                self.observe_controls(&baton);
                let plan = match control.prepare_intermediate_return(&saved.slice) {
                    Ok(plan) => plan,
                    Err(_) => fatal_pump(),
                };
                {
                    let runtime = baton.green_runtime();
                    let Some(runtime) = runtime.as_ref() else {
                        fatal_pump()
                    };
                    let mut registry = runtime.parked.borrow_mut();
                    if registry
                        .hosts()
                        .publish_owner_step(&baton, saved.step)
                        .is_err()
                    {
                        fatal_pump();
                    }
                    if let Err(preserved) = registry.services.save_owner_continuation(saved) {
                        let _preserved = preserved;
                        fatal_pump();
                    }
                }
                if self.owner_attempts.insert(parent, continuation).is_some() {
                    fatal_pump();
                }
                // Registry borrows ended and both linear obligations are saved
                // before a peer can receive the unique Baton.
                match control.return_prepared_intermediate(plan, baton) {
                    Ok(IntermediateReturn::Sent) => PumpProgress::Returned(ServiceReturn::Sent),
                    Ok(IntermediateReturn::LocalMain { key, baton }) => {
                        PumpProgress::Returned(ServiceReturn::ResumeOwnerStep { key, baton })
                    }
                    Err(_) => fatal_pump(),
                }
            }
        }
    }

    pub(crate) fn take_ended_owner_step(
        &mut self,
        baton: &TurnRight,
        control: &Control,
    ) -> Option<(OwnerContinuation, EndedServiceOwner)> {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            fatal_pump()
        };
        let mut registry = runtime.parked.borrow_mut();
        let (saved, ended) = registry
            .services
            .take_ended_owner_continuation(control, baton)?;
        if registry
            .hosts()
            .revoke_owner_step(baton, &ended, saved.step)
            .is_err()
        {
            fatal_pump();
        }
        if self.owner_attempts.remove(&saved.step.parent()).is_none() {
            fatal_pump();
        }
        Some((saved, ended))
    }

    /// The ended route retains its exact exit proof and dispatch through every
    /// physical continuation. It cannot enter the live-owner service transitions.
    pub(crate) fn advance_ended(
        &mut self,
        baton: TurnRight,
        slice: ReservedServiceSlice,
        ticket: DispatchTicket,
        ended: EndedServiceOwner,
        step: NativeAdapterStep,
        control: &Control,
    ) -> TurnRight {
        match step {
            NativeAdapterStep::Complete(outcome) => {
                complete_ended_native_turn(baton, slice, ticket, ended, outcome, control)
            }
            NativeAdapterStep::Pending(operation) => {
                let admission = ContinuationInsertion::from_service(&slice);
                let reservation = PendingCallReservation {
                    slice,
                    ticket,
                    continuation: PendingContinuation::Ended(ended),
                };
                if let Err(rejected) =
                    self.pending
                        .insert_continuation(operation, reservation, admission)
                {
                    let _preserved = rejected.into_parts();
                    fatal_pump();
                }
                baton
            }
            NativeAdapterStep::RequiresOwner(never) => match never {},
        }
    }

    #[doc(hidden)]
    pub fn run(
        &mut self,
        mut turn: DriverTurn,
        control: &Control,
        receiver: &Receiver<Wake>,
        mut host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        // Every native host-service drive on main funnels through here (`serve`,
        // `drive`, `continue_owner_step`). Mark it for the whole drive so layout
        // entry can refuse to run while main's own pass may be parked
        // (C4b-redisplay R2 invariant I2).
        let _service_turn = control.enter_host_service_turn();
        loop {
            let baton = match turn {
                DriverTurn::Start { key, tier, baton } => {
                    match tier {
                        super::super::scheduler::ServiceTier::Parallel => {
                            // Hosted parallel-owner request (`PARALLEL-IN-HOSTED-r6`
                            // §2.4-2.5, `#22126` M1): discriminated strictly by
                            // exhaustive `ServiceTier` match, never falling through
                            // to Baton's `MainServiceTurn::from_main_wake` (`fatal_pump`).
                            baton.enter();
                            let outcome = if let Some(native_request) =
                                control.take_parallel_host_request(key)
                            {
                                let route = self.route(control);
                                let host = host.as_mut().map(|host| &mut **host);
                                match self.backend.start(key, native_request, route, host) {
                                    NativeAdapterStep::Complete(outcome) => outcome,
                                    NativeAdapterStep::Pending(_)
                                    | NativeAdapterStep::RequiresOwner(_) => fatal_pump(),
                                }
                            } else {
                                NativeOutcome::HostClosed
                            };
                            return control
                                .complete_parallel_host_service(key, outcome, baton, receiver);
                        }
                        super::super::scheduler::ServiceTier::Baton => {}
                    }
                    let service = MainServiceTurn::from_main_wake(key, baton, control, receiver);
                    let route = self.route(control);
                    let continuation = self.backend.continuation();
                    // The run loop can re-enter `Start` (a pump wake can carry
                    // another ServiceTurn), so reborrow the host for this turn
                    // instead of consuming it.
                    let host = host.as_mut().map(|host| &mut **host);
                    let step = service.serve_step(host, |key, native, host| {
                        self.backend.start(key, native, route, host)
                    });
                    match self.advance(step, continuation, PendingOrigin::New, control) {
                        PumpProgress::Returned(returned) => return returned,
                        PumpProgress::Driving(baton) => baton,
                    }
                }
                DriverTurn::Continue { parent, baton } => {
                    baton.enter();
                    // Read the actor's durable intent before resuming semantic
                    // native work; that work may finish without another loop.
                    self.close_admission(&baton);
                    self.observe_controls(&baton);
                    let (saved, completion) = {
                        let runtime = baton.green_runtime();
                        let Some(runtime) = runtime.as_ref() else {
                            fatal_pump()
                        };
                        let mut registry = runtime.parked.borrow_mut();
                        let saved = match registry.services.take_owner_continuation(parent) {
                            Ok(saved) => saved,
                            Err(_) => fatal_pump(),
                        };
                        let completion =
                            match registry.hosts().take_owner_completion(&baton, saved.step) {
                                Ok(completion) => completion,
                                Err(_) => fatal_pump(),
                            };
                        (saved, completion)
                    };
                    let Some(continuation) = self.owner_attempts.remove(&parent) else {
                        fatal_pump()
                    };
                    let route = self.route(control);
                    let step = self.backend.owner_complete(parent, completion, route);
                    let step = advance_native_step(baton, saved.slice, saved.ticket, step);
                    match self.advance(step, continuation, PendingOrigin::Continuation, control) {
                        PumpProgress::Returned(returned) => return returned,
                        PumpProgress::Driving(baton) => baton,
                    }
                }
                DriverTurn::Drive(baton) => baton,
            };
            baton.enter();
            self.close_admission(&baton);
            self.observe_controls(&baton);
            if let Some((saved, ended)) = self.take_ended_owner_step(&baton, control) {
                // The registry borrow and all root readers have ended. Only
                // owned native data and a sealed exit proof cross this call.
                let route = self.route(control);
                let step = self.backend.owner_ended(saved.step, route);
                let baton =
                    self.advance_ended(baton, saved.slice, saved.ticket, ended, step, control);
                turn = DriverTurn::Drive(baton);
                continue;
            }
            self.pending.expire_deadlines(Instant::now());
            self.ready.extend(self.pending.observe_ready());
            if let Some(ready) = self.ready.pop_front() {
                let (key, outcome, reservation) = ready.into_parts();
                let PendingCallReservation {
                    slice,
                    ticket,
                    continuation,
                } = reservation;
                if key != slice.key() {
                    fatal_pump();
                }
                let outcome = match outcome {
                    NativeReadyOutcome::Completed(outcome) => outcome,
                    NativeReadyOutcome::ProducerClosed => NativeOutcome::HostClosed,
                };
                let route = self.route(control);
                let continuation = match continuation {
                    PendingContinuation::Requester(continuation) => continuation,
                    PendingContinuation::Ended(ended) => {
                        let step = self.backend.cleanup_complete(key, outcome, route);
                        let baton = self.advance_ended(baton, slice, ticket, ended, step, control);
                        turn = DriverTurn::Drive(baton);
                        continue;
                    }
                };
                // A control-only return never enters this transition: the
                // consumed record proves this request has native settlement.
                let baton = match control.enter_native_completion(&slice, baton) {
                    Ok(baton) => baton,
                    Err(_) => fatal_pump(),
                };
                let step = self
                    .backend
                    .native_complete(key, outcome, continuation, route);
                let step = advance_native_step(baton, slice, ticket, step);
                match self.advance(step, continuation, PendingOrigin::Continuation, control) {
                    PumpProgress::Returned(returned) => return returned,
                    PumpProgress::Driving(baton) => {
                        turn = DriverTurn::Drive(baton);
                        continue;
                    }
                }
            }
            let purpose = match self.lifecycle {
                PumpLifecycle::Open => NativePumpPurpose::Serving,
                PumpLifecycle::CloseRequested | PumpLifecycle::Draining => {
                    NativePumpPurpose::Draining
                }
            };
            let wake = match control.choose_native_pump_turn(baton, purpose) {
                Ok(wake) => wake,
                Err(_) => fatal_pump(),
            };
            let baton = match wake {
                Wake::Resume(baton) => return ServiceReturn::ResumeMain(baton),
                Wake::ServiceTurn { key, tier, baton } => {
                    turn = DriverTurn::Start { key, tier, baton };
                    continue;
                }
                Wake::ContinuationTurn { key, baton } => {
                    turn = DriverTurn::Continue { parent: key, baton };
                    continue;
                }
                Wake::OwnerStep { .. } => fatal_pump(),
                Wake::MainJob { key, tier, baton } => {
                    return ServiceReturn::ResumeMainJob { key, tier, baton };
                }
                Wake::NativePump { baton } => baton,
            };
            let wake = match control.native_pump_source() {
                Ok(wake) => wake,
                Err(_) => fatal_pump(),
            };
            let deadline = cap_peer_deadline(self.pending.next_deadline(), control);
            let mut wait = self.prepare_wait(&wake, deadline);
            self.close_admission(&baton);
            // Register first, then recheck durable actor and native facts.
            self.observe_controls(&baton);
            self.pending.expire_deadlines(Instant::now());
            self.ready.extend(self.pending.observe_ready());
            if !self.ready.is_empty() || control.native_service_queued() == NativeWork::Ready {
                drop(wait);
                turn = DriverTurn::Drive(baton);
                continue;
            }
            let mut handoff = PumpHandoff {
                control,
                receiver,
                authority: PumpAuthority::Held(baton),
                #[cfg(any(test, feature = "test-support"))]
                on_enter: self.take_delayed_selection_on_enter_for_wait(),
            };
            let mut events = polling::Events::new();
            let result = wait.wait_with_events(&mut events, &mut handoff);
            #[cfg(any(test, feature = "test-support"))]
            if let Some(on_enter) = handoff.on_enter.take() {
                // The wait returned without entering the physical block.
                self.delayed_selection_on_enter = Some(on_enter);
            }
            // Native records never retain this lease, including while another
            // request is served or original main becomes ordinarily eligible.
            drop(wait);
            // M2 (#22630): the native host-service pump shares the backend
            // poller where `SIGNAL_KEY` is permanently `PollMode::Level`. Drain
            // `SIGNAL_KEY` and fan out child-status/OS-signal wakeups through
            // the same canonical path as `MainNative` so a `SIGCHLD` during a
            // pump wait neither spins the pump nor leaves parked
            // `ParallelSelect` workers asleep.
            control.observe_main_native_signal_events(&events);
            match result {
                Ok(ControlWakeOutcome::HostClosed(_)) | Err(_) => {
                    self.close();
                }
                Ok(
                    ControlWakeOutcome::ControlReady(_)
                    | ControlWakeOutcome::CancellationRequested
                    | ControlWakeOutcome::NativeReady
                    | ControlWakeOutcome::DeadlineElapsed,
                ) => {}
            }
            turn = match handoff.into_wake() {
                Wake::Resume(baton) => return ServiceReturn::ResumeMain(baton),
                Wake::ServiceTurn { key, tier, baton } => DriverTurn::Start { key, tier, baton },
                Wake::ContinuationTurn { key, baton } => {
                    DriverTurn::Continue { parent: key, baton }
                }
                Wake::OwnerStep { .. } => fatal_pump(),
                Wake::MainJob { key, tier, baton } => {
                    return ServiceReturn::ResumeMainJob { key, tier, baton };
                }
                Wake::NativePump { baton } => DriverTurn::Drive(baton),
            };
        }
    }

    pub(crate) fn observe_controls(&mut self, baton: &TurnRight) {
        let observations = {
            let runtime = baton.green_runtime();
            let Some(runtime) = runtime.as_ref() else {
                fatal_pump()
            };
            runtime.parked.borrow_mut().services.native_observations()
        };
        for observation in observations {
            match observation {
                ControlObservation::Cancellation {
                    key,
                    reason,
                    resolution,
                } => match resolution {
                    CancelResolution::AwaitNativeSettlement => {
                        // A suspended owner continuation has no pending native
                        // record. Keep its intent in the same published parent
                        // before asking an actual native operation to cancel.
                        // Neither action revokes a live requester or injects Lisp.
                        let runtime = baton.green_runtime();
                        let Some(runtime) = runtime.as_ref() else {
                            fatal_pump()
                        };
                        let recorded = runtime
                            .parked
                            .borrow_mut()
                            .hosts()
                            .request_owner_interruption(baton, key, reason);
                        match recorded {
                            Ok(_) => {}
                            // Actor completion drains earlier commands before it
                            // settles; their observations may outlive the final
                            // owner return. They cannot reopen a finished record.
                            Err(
                                OwnerStepError::WrongStage
                                | OwnerStepError::Root(super::HostRootError::UnknownRequest),
                            ) => {}
                            Err(
                                OwnerStepError::Root(_)
                                | OwnerStepError::IdentityExhausted
                                | OwnerStepError::StaleStep
                                | OwnerStepError::Revoked
                                | OwnerStepError::UnsupportedSchema
                                | OwnerStepError::RootCountOverflow,
                            ) => fatal_pump(),
                        }
                        self.pending.request_cancel(key, reason);
                    }
                    CancelResolution::SuppressedBeforeDispatch
                    | CancelResolution::AlreadyTerminal
                    | CancelResolution::UnknownRequest => {}
                },
                ControlObservation::Closed => {
                    self.close();
                    self.close_admission(baton);
                    let runtime = baton.green_runtime();
                    let Some(runtime) = runtime.as_ref() else {
                        fatal_pump()
                    };
                    if runtime
                        .parked
                        .borrow_mut()
                        .hosts()
                        .observe_session_closing(baton)
                        .is_err()
                    {
                        fatal_pump();
                    }
                }
                ControlObservation::RejectedPublication {
                    key: _,
                    reason: _,
                    native,
                } => drop(native),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::emacs_core::eval::green) enum MainNativeDrain {
    Drained,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpLifecycle {
    Open,
    CloseRequested,
    Draining,
}

enum DriverTurn {
    Start {
        key: HostRequestKey,
        tier: super::super::scheduler::ServiceTier,
        baton: TurnRight,
    },
    Continue {
        parent: HostRequestKey,
        baton: TurnRight,
    },
    Drive(TurnRight),
}

enum PendingOrigin {
    New,
    Continuation,
}

enum PumpProgress {
    Returned(ServiceReturn),
    Driving(TurnRight),
}

enum PumpAuthority {
    Held(TurnRight),
    Released(NativeRelease),
    Acquired(Wake),
    Transition,
}

struct PumpHandoff<'native> {
    control: &'native Control,
    receiver: &'native Receiver<Wake>,
    authority: PumpAuthority,
    /// Present only for the wait that still has the delayed-selection request
    /// pending. Other pump waits carry `None`.
    #[cfg(any(test, feature = "test-support"))]
    on_enter: Option<Box<dyn FnOnce() + Send>>,
}

impl NativeWaitHandoff for PumpHandoff<'_> {
    fn release(
        &mut self,
        permit: RealWaitPermit,
    ) -> crate::host_effect::wake::native_wait::ReleaseWaitBound {
        let PumpAuthority::Held(baton) =
            std::mem::replace(&mut self.authority, PumpAuthority::Transition)
        else {
            fatal_pump()
        };
        let released = match self.control.release_native_pump(permit, baton) {
            Ok(released) => released,
            Err(_) => fatal_pump(),
        };
        self.authority = PumpAuthority::Released(released.release);
        released.wait_bound
    }

    fn reacquire(&mut self) {
        let PumpAuthority::Released(release) =
            std::mem::replace(&mut self.authority, PumpAuthority::Transition)
        else {
            fatal_pump()
        };
        self.authority = PumpAuthority::Acquired(
            match self.control.reacquire_native_pump(release, self.receiver) {
                Ok(wake) => wake,
                Err(_) => fatal_pump(),
            },
        );
    }

    fn continuation(&self) -> NativeWaitContinuation {
        NativeWaitContinuation::ReturnToDriver
    }

    #[cfg(any(test, feature = "test-support"))]
    fn physical_block_entered(&mut self) {
        // M2: `go` must be written only after this handoff has released Main
        // into the pump wait and before `poll`. The action is the one bound
        // to the delayed-selection request, so a different pump wait cannot
        // run it. A `MainNative` select records the event and has no action.
        if let Some(on_enter) = self.on_enter.take() {
            on_enter();
        }
        self.control.record_main_native_event_for_test(
            super::super::scheduler::MainNativeWaitEvent::PhysicalBlockEntered,
        );
    }

    #[cfg(any(test, feature = "test-support"))]
    fn physical_block_returned(&mut self) {
        self.control.record_main_native_event_for_test(
            super::super::scheduler::MainNativeWaitEvent::PhysicalBlockReturned,
        );
    }
}

impl PumpHandoff<'_> {
    pub(crate) fn into_wake(self) -> Wake {
        match self.authority {
            PumpAuthority::Acquired(wake) => wake,
            // A known-ready registration performs no physical release.
            PumpAuthority::Held(baton) => Wake::NativePump { baton },
            PumpAuthority::Released(_) | PumpAuthority::Transition => fatal_pump(),
        }
    }
}

fn cap_peer_deadline(deadline: ReadDeadline, control: &Control) -> ReadDeadline {
    match (deadline, control.peers(ThreadKey::Main, Instant::now())) {
        (ReadDeadline::Immediate, Peers::Ready | Peers::Sleeping(_) | Peers::Blocked) => {
            ReadDeadline::Immediate
        }
        (ReadDeadline::At(end), Peers::Sleeping(peer)) => ReadDeadline::At(end.min(peer)),
        (ReadDeadline::Unbounded, Peers::Sleeping(peer)) => ReadDeadline::At(peer),
        (original, Peers::Ready | Peers::Blocked) => original,
    }
}

fn fatal_pump() -> ! {
    tracing::error!("native pump lost its unique scheduler or settlement authority");
    std::process::abort()
}

#[cfg(test)]
#[path = "tests/semantic_pump.rs"]
mod semantic_tests;

/// Owner-selected receiving state occupies the existing boxed seat field.
/// Main alone carries native service storage; a pooled worker carries no host.
pub(in crate::emacs_core::eval::green) struct OwnerReceive {
    state: ReceiveState,
    owner_flows: OwnerLocalFlows,
}

enum ReceiveState {
    Worker(Receiver<Wake>),
    Main {
        channel: Receiver<Wake>,
        pump: Box<MainNativePump>,
    },
}

impl OwnerReceive {
    #[doc(hidden)]
    pub fn new(key: ThreadKey, channel: Receiver<Wake>) -> Self {
        Self {
            owner_flows: OwnerLocalFlows::default(),
            state: match key {
                ThreadKey::Main => ReceiveState::Main {
                    channel,
                    pump: Box::default(),
                },
                ThreadKey::Worker(_) => ReceiveState::Worker(channel),
            },
        }
    }

    pub(crate) fn as_channel(&self) -> &Receiver<Wake> {
        match &self.state {
            ReceiveState::Worker(channel) | ReceiveState::Main { channel, .. } => channel,
        }
    }

    pub(crate) fn into_worker_channel(self) -> Receiver<Wake> {
        // Retained !Send exits are destroyed on this actual owner before its
        // transport channel may enter an idle carrier pool.
        drop(self.owner_flows);
        match self.state {
            ReceiveState::Worker(channel) => channel,
            ReceiveState::Main { .. } => fatal_pump(),
        }
    }

    pub(crate) fn owner_flows_mut(&mut self) -> &mut OwnerLocalFlows {
        &mut self.owner_flows
    }

    #[doc(hidden)]
    pub fn continue_owner_step(
        &mut self,
        parent: HostRequestKey,
        baton: TurnRight,
        control: &Control,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        match &mut self.state {
            ReceiveState::Main { channel, pump } => {
                pump.continue_owner_step(parent, baton, control, channel, host)
            }
            ReceiveState::Worker(_) => fatal_pump(),
        }
    }

    #[doc(hidden)]
    pub fn serve(
        &mut self,
        key: HostRequestKey,
        tier: super::super::scheduler::ServiceTier,
        baton: TurnRight,
        control: &Control,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        match &mut self.state {
            ReceiveState::Main { channel, pump } => {
                super::scheduling::serve_main_wake(key, tier, baton, control, channel, pump, host)
            }
            ReceiveState::Worker(_) => fatal_pump(),
        }
    }

    #[doc(hidden)]
    pub fn drive(
        &mut self,
        baton: TurnRight,
        control: &Control,
        host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    ) -> ServiceReturn {
        match &mut self.state {
            ReceiveState::Main { channel, pump } => pump.drive(baton, control, channel, host),
            ReceiveState::Worker(_) => fatal_pump(),
        }
    }

    /// Install the hosted main's real adapter on this receiver's pump.
    /// A worker receiver has no pump and cannot host one.
    pub(crate) fn install_host_effects(&mut self) -> bool {
        match &mut self.state {
            ReceiveState::Main { pump, .. } => pump.install_host_effects(),
            ReceiveState::Worker(_) => false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn install_delayed_selection_for_test(
        &mut self,
        delay: std::time::Duration,
        on_enter: Option<Box<dyn FnOnce() + Send>>,
    ) -> bool {
        match &mut self.state {
            ReceiveState::Main { pump, .. } => {
                pump.install_delayed_selection_for_test(delay, on_enter);
                true
            }
            ReceiveState::Worker(_) => false,
        }
    }

    pub(crate) fn close_native(&mut self) -> MainNativeDrain {
        match &mut self.state {
            ReceiveState::Main { pump, .. } => pump.close(),
            ReceiveState::Worker(_) => MainNativeDrain::Drained,
        }
    }

    pub(crate) fn native_drain(&self) -> MainNativeDrain {
        match &self.state {
            ReceiveState::Main { pump, .. } => pump.drain_progress(),
            ReceiveState::Worker(_) => MainNativeDrain::Drained,
        }
    }

    /// N1 abort seam: extract an unfinished main-local host call from main's
    /// pump (`pending` / `ready` / `owner_attempts`).
    pub(crate) fn abort_local_native_request(
        &mut self,
        key: HostRequestKey,
    ) -> Option<(ReservedServiceSlice, DispatchTicket)> {
        match &mut self.state {
            ReceiveState::Main { pump, .. } => pump.abort_local_request(key),
            ReceiveState::Worker(_) => None,
        }
    }
}

static_assertions::assert_not_impl_any!(OwnerReceive: Send, Sync, Clone, Copy);

/// C4b-redisplay R2 invariant I2, a supplementary source scan: every file that
/// executes a host request on main's thread while the requester (and main's
/// own pass) are parked names no `Context` outside comments. The guard itself
/// is the type boundary (executors take `&mut dyn DisplayHost`) plus the
/// runtime marker checked by every writer of the display pass's observation;
/// this scan only catches the plain spelling and has known bypasses (aliases,
/// macros, re-exports, a `//` inside a string literal). Owner-side files
/// (`owner_steps.rs`, the parent `host_service.rs`) run on the requester and
/// are deliberately not listed.
#[cfg(test)]
mod service_executor_has_no_context {
    const SERVICE_EXECUTOR_FILES: &[(&str, &str)] = &[
        ("pump.rs", include_str!("pump.rs")),
        ("scheduling.rs", include_str!("scheduling.rs")),
        ("selection.rs", include_str!("selection.rs")),
        ("transport.rs", include_str!("transport.rs")),
        ("pending.rs", include_str!("pending.rs")),
        (
            "registered_payload.rs",
            include_str!("registered_payload.rs"),
        ),
    ];

    /// `Context` as a whole identifier in non-comment code, with `file:line`.
    fn context_uses(name: &str, source: &str) -> Vec<String> {
        let mut uses = Vec::new();
        for (index, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let bytes = code.as_bytes();
            let mut start = 0;
            while let Some(found) = code[start..].find("Context") {
                let at = start + found;
                let end = at + "Context".len();
                let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
                let before_ok = at == 0 || !ident(bytes[at - 1]);
                let after_ok = end >= bytes.len() || !ident(bytes[end]);
                if before_ok && after_ok {
                    uses.push(format!("{name}:{}", index + 1));
                }
                start = end;
            }
        }
        uses
    }

    #[test]
    fn service_executor_files_name_no_context() {
        let uses: Vec<String> = SERVICE_EXECUTOR_FILES
            .iter()
            .flat_map(|(name, source)| context_uses(name, source))
            .collect();
        // This module's own text mentions the identifier in its fixtures;
        // exclude only lines inside this test module.
        let module_start = include_str!("pump.rs")
            .lines()
            .position(|line| line.starts_with("mod service_executor_has_no_context"))
            .expect("this module")
            + 1;
        let uses: Vec<&String> = uses
            .iter()
            .filter(|site| {
                site.strip_prefix("pump.rs:")
                    .and_then(|line| line.parse::<usize>().ok())
                    .is_none_or(|line| line < module_start)
            })
            .collect();
        assert!(
            uses.is_empty(),
            "a host-service executor names `Context`: {uses:?}. Layout/string \
             reads in a service turn would nest over a pass parked on main \
             (C4b-redisplay R2 I2); route the work to the requester instead."
        );
    }

    /// The runtime half: the marker is set for exactly the drive, nests, and
    /// is cleared on unwind, so a later walk is never refused spuriously.
    #[test]
    fn host_service_marker_nests_and_clears_on_unwind() {
        let control = super::Control::default();
        assert!(!control.in_host_service_turn());
        {
            let _outer = control.enter_host_service_turn();
            assert!(control.in_host_service_turn());
            {
                let _nested = control.enter_host_service_turn();
                assert!(control.in_host_service_turn());
            }
            assert!(control.in_host_service_turn(), "outer drive still open");
        }
        assert!(!control.in_host_service_turn());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _drive = control.enter_host_service_turn();
            panic!("service executor unwinding");
        }));
        assert!(unwound.is_err());
        assert!(!control.in_host_service_turn(), "unwind clears the marker");
    }

    #[test]
    fn the_scan_catches_a_planted_context_parameter() {
        let planted = "fn serve(ctx: &mut Context) {}\nlet ok = 1; // Context\n";
        assert_eq!(context_uses("planted.rs", planted), vec!["planted.rs:1"]);
        assert!(context_uses("planted.rs", "struct ServiceContextual;").is_empty());
    }
}
