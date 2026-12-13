//! Thread switches (plan-3d §3): a Lisp thread gives the Baton up at a
//! switch point and runs again when it comes back.
//!
//! Parking publishes the owner's private roots into the World (§4): a
//! collection run by another owner traces them there, and never reads the
//! parked Context, which stays exclusively its own thread's.

use super::super::world::{Baton, TurnRight};
use super::super::{Context, Flow, Value};
use super::carrier::CarrierJob;
use super::host_service::{
    self, HostRequestKey, MainNativeDrain, NativeSettlement, OwnerReceive, PreparedHostCall,
    RestoredHostOwner, StepKey,
};
use super::scheduler::{
    Control, Handoff, Lifecycle, NativeRelease, ServiceReturn, ThreadKey, Wait, Wake,
};
use crate::host_effect::contracts::OwnedNativeData;
use crate::host_effect::native_outcome::{CancelReason, NativeOutcome, NativeReply};
use crate::host_effect::selection::{SelectionReply, SelectionRequest};
use crate::host_effect::wake::native_wait::{NativeWaitHandoff, RealWaitPermit};
use neovm_value::error::LispCondition;
use neovm_value::error::signal;
use neovm_value::intern::SymId;
use neovm_value::tagged::gc::MarkPhase;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[doc(hidden)]
pub use crate::host_effect::wake::SelectTurn;

/// RAII guard releasing per-fd `FdWaitTable` claims (and leaving native
/// Block-mode accounting) when a blocking wait finishes. When handed off to an
/// outer `WaitFdClaimReleaseGuard` scoped to `wait_reading_process_output_inner`,
/// `release_on_drop` is `false` so claims survive the post-select read pass.
#[doc(hidden)]
pub struct FdWaitBlockGuard {
    control: Arc<super::scheduler::Control>,
    key: ThreadKey,
    outcome: super::fd_wait_table::ClaimOutcome,
    in_block_mode: bool,
    release_on_drop: bool,
}

impl FdWaitBlockGuard {
    #[inline]
    pub fn outcome(&self) -> super::fd_wait_table::ClaimOutcome {
        self.outcome
    }
}

impl Drop for FdWaitBlockGuard {
    fn drop(&mut self) {
        if self.in_block_mode {
            self.control.leave_fd_wait_block_mode(self.key);
        }
        if self.release_on_drop {
            self.control.release_fd_wait(self.key);
        }
    }
}

/// Outer RAII guard scoped to `wait_reading_process_output_inner`, matching GNU
/// `wait_reading_process_output_unwind` -> `clear_waiting_thread_info`
/// (`src/process.c:5265-5269, 5372, 682-692`). Keeps this thread's
/// `FdWaitTable` claims alive across the post-select service/read pass and
/// clears ALL of this thread's claims on normal exit or unwind — including on
/// nested wait exit, letting any enclosing outer wait re-claim on its next
/// iteration.
#[doc(hidden)]
pub struct WaitFdClaimReleaseGuard {
    active: Option<(Arc<super::scheduler::Control>, ThreadKey)>,
}

impl WaitFdClaimReleaseGuard {
    #[inline]
    pub fn empty() -> Self {
        Self { active: None }
    }

    #[inline]
    pub(crate) fn arm(&mut self, control: Arc<super::scheduler::Control>, key: ThreadKey) {
        if let Some((_, existing_key)) = &self.active {
            debug_assert_eq!(
                *existing_key, key,
                "WaitFdClaimReleaseGuard::arm called with mismatched ThreadKey"
            );
        } else {
            self.active = Some((control, key));
        }
    }
}

impl Drop for WaitFdClaimReleaseGuard {
    fn drop(&mut self) {
        if let Some((control, key)) = self.active.take() {
            control.release_fd_wait(key);
        }
    }
}

/// Panic-safe RAII guard incrementing `Context::wait_reading_process_output_depth`
/// on entry and decrementing it on drop (normal return, `Flow`, or panic unwind;
/// N5 `#22368`). Zero heap allocation and preserves `Context` layout unchanged.
#[doc(hidden)]
pub struct WaitReadingDepthGuard<'a> {
    ctx: &'a mut Context,
}

impl<'a> WaitReadingDepthGuard<'a> {
    #[inline]
    pub fn context_mut(&mut self) -> &mut Context {
        self.ctx
    }
}

impl Drop for WaitReadingDepthGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        debug_assert!(
            self.ctx.wait_reading_process_output_depth > 0,
            "WaitReadingDepthGuard::drop called with wait_reading_process_output_depth == 0"
        );
        self.ctx.wait_reading_process_output_depth =
            self.ctx.wait_reading_process_output_depth.saturating_sub(1);
    }
}

#[cfg(test)]
static REPARK_PINNED_READER_FOR_TEST: std::sync::Mutex<
    Option<neovm_value::tagged::transport::HeldRootBatchReaderForTest>,
> = std::sync::Mutex::new(None);

#[cfg(test)]
static PIN_RETIRE_PREFLIGHT_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(any(test, feature = "test-support"))]
static FAIL_RETIRE_PARKED_ROOTS_FOR_KEY: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// A selection request's terminal, decoded on the requesting owner.
enum SelectionTerminal {
    Reply(SelectionReply),
    Interrupted(CancelReason),
    HostClosed,
}

/// Decode the native settlement of a selection host request. The service's
/// executor sends exactly one `SelectionReply`; any other payload at this
/// point is a service invariant violation, not a Lisp condition.
///
/// Signal raise-point note (N4): if a cancellable selection call is
/// interrupted (`NativeOutcome::Interrupted(CancelReason::TargetSignal)`),
/// `green_host_selection` raises the pending signal immediately on return via
/// `green_raise_pending_signal`. If native work already completed after a
/// concurrent cancellation (`CompletedAfterCancellation`), the reply stands
/// and any pending `thread-signal` stays armed for the next yield/wait
/// (`green_wait` -> `green_raise_pending_signal`).
fn decode_selection_settlement(
    _owner: &RestoredHostOwner<'_>,
    settlement: &NativeSettlement,
) -> Result<SelectionTerminal, Flow> {
    decode_selection_settlement_raw(settlement)
}

fn decode_selection_settlement_raw(
    settlement: &NativeSettlement,
) -> Result<SelectionTerminal, Flow> {
    let outcome = match settlement {
        NativeSettlement::Completed(outcome) => outcome,
        NativeSettlement::CompletedAfterCancellation {
            outcome,
            cancellation,
        } => {
            match cancellation {
                CancelReason::TargetQuit
                | CancelReason::TargetSignal
                | CancelReason::OwnerEnded
                | CancelReason::SessionClosing => {}
            }
            outcome
        }
    };
    match outcome {
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::SelectionReply(reply))) => {
            Ok(SelectionTerminal::Reply(reply.clone()))
        }
        NativeOutcome::Reply(NativeReply::LispError(OwnedNativeData::SelectionReply(
            SelectionReply::HostError(message),
        ))) => Ok(SelectionTerminal::Reply(SelectionReply::HostError(
            message.clone(),
        ))),
        NativeOutcome::Interrupted(reason) => Ok(SelectionTerminal::Interrupted(*reason)),
        NativeOutcome::HostClosed => Ok(SelectionTerminal::HostClosed),
        other => {
            tracing::error!(
                ?other,
                "selection settlement carried a foreign native payload"
            );
            Err(selection_internal_error(
                "selection settlement payload does not match the request",
            ))
        }
    }
}

/// A typed host request's terminal (S3b.1 classes 8 and 2), decoded on the
/// requesting owner. `Reply` carries the family's reply payload; the family
/// entry checks its variant.
///
/// Signal raise-point note (N4):
/// - An interrupted cancellable call (`Interrupted(CancelReason::TargetSignal)`)
///   raises the requester's pending signal immediately on return via
///   `green_raise_pending_signal`.
/// - A request that ran to completion after a held/concurrent cancellation
///   (`CompletedAfterCancellation`) preserves its reply: `TargetQuit` arms
///   `quit-flag = t` (`ReplyThenQuit`), while `TargetSignal` leaves the
///   requester's pending signal slot armed in `self.threads` so multi-step
///   uncancellable native release sequences (e.g. `RetireAlpha` followed by
///   `Destroy` in `delete_frame_owned`) finish before the requester raises the
///   signal at its next yield/wait (`green_wait`, matching GNU
///   `post_acquire_global_lock`).
pub(super) enum TypedHostTerminal {
    Reply(OwnedNativeData),
    /// The host half ran although a quit arrived (after dispatch, or held
    /// for a request that defers cancellation): the reply stands and the quit
    /// is delivered at the requester's next QUIT check, as GNU's `quit-flag`.
    ReplyThenQuit(OwnedNativeData),
    Interrupted(CancelReason),
    HostClosed,
}

fn decode_typed_host_settlement(
    _owner: &RestoredHostOwner<'_>,
    settlement: &NativeSettlement,
) -> Result<TypedHostTerminal, Flow> {
    decode_typed_host_settlement_raw(settlement)
}

pub(super) fn decode_typed_host_settlement_raw(
    settlement: &NativeSettlement,
) -> Result<TypedHostTerminal, Flow> {
    let (outcome, quit_after) = match settlement {
        NativeSettlement::Completed(outcome) => (outcome, false),
        NativeSettlement::CompletedAfterCancellation {
            outcome,
            cancellation,
        } => {
            let quit_after = match cancellation {
                CancelReason::TargetQuit => true,
                CancelReason::TargetSignal
                | CancelReason::OwnerEnded
                | CancelReason::SessionClosing => false,
            };
            (outcome, quit_after)
        }
    };
    Ok(match decode_typed_host_outcome_raw(outcome)? {
        TypedHostTerminal::Reply(reply) if quit_after => TypedHostTerminal::ReplyThenQuit(reply),
        terminal => terminal,
    })
}

fn decode_typed_host_outcome_raw(outcome: &NativeOutcome) -> Result<TypedHostTerminal, Flow> {
    match outcome {
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::DisplayEventReply(reply))) => {
            Ok(TypedHostTerminal::Reply(
                OwnedNativeData::DisplayEventReply(*reply),
            ))
        }
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::FrameHostReply(reply))) => Ok(
            TypedHostTerminal::Reply(OwnedNativeData::FrameHostReply(reply.clone())),
        ),
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::FontHostReply(reply))) => Ok(
            TypedHostTerminal::Reply(OwnedNativeData::FontHostReply(reply.clone())),
        ),
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::PlatformHostReply(reply))) => {
            Ok(TypedHostTerminal::Reply(
                OwnedNativeData::PlatformHostReply(reply.clone()),
            ))
        }
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::ImageHostReply(reply))) => Ok(
            TypedHostTerminal::Reply(OwnedNativeData::ImageHostReply(reply.clone())),
        ),
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::PopupHostReply(reply))) => Ok(
            TypedHostTerminal::Reply(OwnedNativeData::PopupHostReply(reply.clone())),
        ),
        NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::XwidgetHostReply(reply))) => {
            Ok(TypedHostTerminal::Reply(OwnedNativeData::XwidgetHostReply(
                reply.clone(),
            )))
        }
        NativeOutcome::Interrupted(reason) => Ok(TypedHostTerminal::Interrupted(*reason)),
        NativeOutcome::HostClosed => Ok(TypedHostTerminal::HostClosed),
        other => {
            tracing::error!(
                ?other,
                "typed host settlement carried a foreign native payload"
            );
            Err(selection_internal_error(
                "typed host settlement payload does not match the request",
            ))
        }
    }
}

/// The existing invariant-violation shape: a debug assertion, an error log,
/// and a signal that names itself internal, so it cannot be read as GNU
/// behavior.
fn selection_internal_error(message: &str) -> Flow {
    debug_assert!(false, "selection host invariant: {message}");
    tracing::error!(message, "selection host invariant violated");
    signal(
        LispCondition::Error,
        vec![Value::string(format!("neovm internal error: {message}"))],
    )
}

use super::scheduler::DeadlockVerdict;

/// Waits that gave the Baton up (tests read it).
#[cfg(any(test, feature = "test-support"))]
pub(crate) static SELECT_PARKS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// A failed GNU binding exchange, kept as allocation-free metadata until delivery.
#[derive(Clone, Copy, Debug)]
enum BindingResumeError {
    Constant(SymId),
    Forward(neovm_value::forward::ForwardStoreError, Value),
}

/// Ordinary waits and host service share the exact owner publication/restore path.
enum ParkRequest {
    Ordinary(Wait),
    MainNative {
        wait: crate::emacs_core::eval::process_hooks::NativeWaitGuard,
        wait_end: Instant,
    },
    Host {
        call: PreparedHostCall,
        native: OwnedNativeData,
    },
    /// The already-admitted parent's next closed semantic turn.
    HostContinue(HostRequestKey),
    /// Leave `GroupTurn::Idle` open for parallel owners: the cooperative
    /// `BetweenCommands` fairness release (E7-P.2 §1.7 Q-B) or a
    /// `thread-yield`'s hand-back to a parked owner.
    IdleWindow(super::scheduler::IdleWindow),
}

/// The consumer runs only on its restored requesting owner. It cannot borrow
/// a mutable evaluator or run Lisp while registered reply roots are retired.
enum ParkCompletion<'owner> {
    Ordinary,
    /// Published parent roots remain live; there is no terminal acknowledgement.
    Intermediate(StepKey),
    MainNative(std::io::Result<crate::host_effect::wake::ControlWakeOutcome>),
    Host {
        owner: &'owner RestoredHostOwner<'owner>,
        settlement: &'owner NativeSettlement,
    },
}

/// One canonical park may finish the parent or return its next owner step.
/// The terminal decoder is never invoked for an intermediate return.
#[allow(
    dead_code,
    reason = "owned host adapters are installed in a later range"
)]
pub(super) enum HostOwnerTurn<R> {
    Final(R),
    NeedOwner(StepKey),
}

#[cfg_attr(not(test), allow(dead_code))]
enum MainJobResultReaderKind<'owner> {
    Baton(&'owner host_service::RestoredHostOwner<'owner>),
    Parallel {
        heap: &'owner neovm_value::tagged::gc::TaggedHeap,
        roots: &'owner [neovm_value::tagged::transport::RootBatchLease],
        registered: &'owner std::collections::BTreeMap<
            crate::host_effect::contracts::RootRecordId,
            host_service::ParallelRegisteredSlot,
        >,
    },
}

/// Scoped reader handed to `green_main_job_with`'s decoder while the
/// requesting worker's or parallel owner's host-call root slot is still live
/// (before retirement).
pub(crate) struct MainJobResultReader<'owner> {
    #[cfg_attr(not(test), allow(dead_code))]
    kind: MainJobResultReaderKind<'owner>,
    #[cfg_attr(not(test), allow(dead_code))]
    key: HostRequestKey,
}

impl MainJobResultReader<'_> {
    #[cfg(test)]
    pub(crate) fn read(
        &self,
        result: &crate::host_effect::contracts::RootedMainJobResult,
    ) -> Result<Vec<Value>, Flow> {
        let res = match &self.kind {
            MainJobResultReaderKind::Baton(owner) => owner.read_main_job_result(self.key, result),
            MainJobResultReaderKind::Parallel {
                heap,
                roots,
                registered,
            } => host_service::read_parallel_registered_roots(
                heap, self.key, roots, registered, result,
            ),
        };
        res.map_err(|error| signal(LispCondition::Error, vec![Value::string(error.to_string())]))
    }
}

/// Native service selects this disposition before any owner state is restored.
/// It contains only metadata; materialization waits for the canonical restore.
enum OwnerRestore {
    Ordinary,
    Intermediate(StepKey),
    MainJob {
        key: HostRequestKey,
        tier: super::scheduler::ServiceTier,
    },
}

struct RestoringTurn {
    baton: TurnRight,
    disposition: OwnerRestore,
}

impl RestoringTurn {
    #[doc(hidden)]
    pub fn ordinary(baton: TurnRight) -> Self {
        Self {
            baton,
            disposition: OwnerRestore::Ordinary,
        }
    }

    pub(crate) fn main_job(
        key: HostRequestKey,
        tier: super::scheduler::ServiceTier,
        baton: TurnRight,
    ) -> Self {
        Self {
            baton,
            disposition: OwnerRestore::MainJob { key, tier },
        }
    }

    /// Initial carrier entry and an ordinary native input wait cannot consume
    /// another invocation's intermediate owner continuation or main-Context job.
    pub(crate) fn into_ordinary_baton(self) -> TurnRight {
        match self.disposition {
            OwnerRestore::Ordinary => self.baton,
            OwnerRestore::Intermediate(_) | OwnerRestore::MainJob { .. } => std::process::abort(),
        }
    }
}

/// Holds native/scheduler ownership only while main's Context is published.
enum MainWaitAuthority {
    Held(TurnRight),
    Released(NativeRelease),
    Transition,
}

#[doc(hidden)]
pub struct MainNativeHandoff<'native> {
    control: &'native Control,
    receiver: &'native mut OwnerReceive,
    wait_end: Instant,
    authority: MainWaitAuthority,
    /// The display host main attached, if any. Native waits run unhosted too
    /// (batch select/sleep), so this is optional; a hosted session keeps it
    /// available across the wait so a worker's service turn can be served.
    host: Option<&'native mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
    /// A main-Context job captured when `reacquire` saw `Wake::MainJob`.
    /// Deferred until the `MainNative` wait guard exits so the job never runs
    /// nested inside the native wait (S3b.3 §2.7).
    pending_main_job: Option<(HostRequestKey, super::scheduler::ServiceTier)>,
}

impl NativeWaitHandoff for MainNativeHandoff<'_> {
    fn release(
        &mut self,
        permit: RealWaitPermit,
    ) -> crate::host_effect::wake::native_wait::ReleaseWaitBound {
        let MainWaitAuthority::Held(baton) =
            std::mem::replace(&mut self.authority, MainWaitAuthority::Transition)
        else {
            std::process::abort()
        };
        let released = self.control.release_main_wait(permit, baton, self.wait_end);
        self.authority = MainWaitAuthority::Released(released.release);
        released.wait_bound
    }

    fn reacquire(&mut self) {
        let MainWaitAuthority::Released(release) =
            std::mem::replace(&mut self.authority, MainWaitAuthority::Transition)
        else {
            std::process::abort()
        };
        let wake = self
            .control
            .reacquire_main_wait(release, self.receiver.as_channel());
        let MainNativeHandoff {
            control,
            receiver,
            host,
            pending_main_job,
            ..
        } = self;
        let restored = receive_owner_turn(ThreadKey::Main, wake, control, receiver, host);
        match restored.disposition {
            OwnerRestore::Ordinary => {
                self.authority = MainWaitAuthority::Held(restored.baton);
            }
            OwnerRestore::MainJob { key: job_key, tier } => {
                *pending_main_job = Some((job_key, tier));
                self.authority = MainWaitAuthority::Held(restored.baton);
            }
            OwnerRestore::Intermediate(_) => std::process::abort(),
        }
    }

    fn continuation(&self) -> crate::host_effect::wake::native_wait::NativeWaitContinuation {
        if self.pending_main_job.is_some() {
            crate::host_effect::wake::native_wait::NativeWaitContinuation::ReturnToDriver
        } else {
            crate::host_effect::wake::native_wait::NativeWaitContinuation::RecheckPredicate
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    fn physical_block_entered(&mut self) {
        self.control.record_main_native_event_for_test(
            super::scheduler::MainNativeWaitEvent::PhysicalBlockEntered,
        );
    }
    #[cfg(any(test, feature = "test-support"))]
    fn physical_block_returned(&mut self) {
        self.control.record_main_native_event_for_test(
            super::scheduler::MainNativeWaitEvent::PhysicalBlockReturned,
        );
    }
}

impl MainNativeHandoff<'_> {
    pub(crate) fn wake_selects_for_os_signal(&self) {
        self.control.wake_selects_for_os_signal();
    }

    pub(crate) fn into_baton_and_main_job(
        self,
    ) -> (
        TurnRight,
        Option<(HostRequestKey, super::scheduler::ServiceTier)>,
    ) {
        match self.authority {
            MainWaitAuthority::Held(baton) => (baton, self.pending_main_job),
            MainWaitAuthority::Released(_) | MainWaitAuthority::Transition => std::process::abort(),
        }
    }
}

/// Proof that a seated Green `Context` has parked its host bindings, JIT pins,
/// and private-root `RootBatchLease` into `GreenRuntime::parked`.
#[derive(Debug)]
pub(crate) struct WorldSeatParkedRoots {
    parked: super::super::ParkedOwner,
    #[cfg(feature = "jit")]
    jit: crate::emacs_core::jit::green_owner::ParkedJit,
    pub(crate) key: ThreadKey,
}

static_assertions::assert_not_impl_any!(WorldSeatParkedRoots: Send, Sync, Clone, Copy);

/// Why `Context::park_world_seat_with_roots` refused before stowing World
/// carriers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorldSeatRootError {
    Unseated,
    MainJobActive,
    Retention,
    #[cfg(feature = "jit")]
    JitPrepare,
    BatchPrepare,
    BatchFinalize,
    BatchPublish,
}

/// Mutually exclusive turn authority held by a seated [`GreenSeat`].
///
/// Representing the seat's turn authority as an enum rather than
/// `Option<TurnRight>` plus a side-channel `bool` makes it unrepresentable at
/// compile time for a seat to hold both a bridged [`TurnRight`] (`Solo` or
/// `Era`) and an unbridged [`ActiveWorldSeat`].
#[derive(Default)]
pub(crate) enum SeatTurnState {
    /// Parked or outside any World turn.
    #[default]
    Parked,
    /// Holding a bridged [`TurnRight`] (`Solo` or `Era`).
    Baton(TurnRight),
    /// Holding an unbridged `ActiveWorldSeat` (`WorldTurn`) entered via
    /// `ParkedWorldSeat::enter` without a `TurnRight::Era` installed yet.
    /// Mirrors `in_active_serial_turn()` so direct single-mutator `TaggedHeap`
    /// STW collection is inhibited while entry 0 is frozen in the active
    /// parallel era (#22275 (c)4), and is consumed by
    /// `ActiveWorldSeat::into_active_green_parts` or
    /// `ActiveWorldSeat::try_switch_out_inner`.
    ///
    /// `saved_baton` is always `None` in production era GC (step 2 took
    /// `TurnRight::Era` before `try_exit_for_era_gc`); unit-test fixtures that
    /// call `ParkedWorldSeat::park_seated` without taking `TurnRight::Solo`
    /// stash it here while unbridged and restore it on exit.
    UnbridgedWorldSeat { saved_baton: Option<TurnRight> },
}

/// A Lisp thread's place in its Green runtime, kept in its owner slab.
#[doc(hidden)]
pub struct GreenSeat {
    pub(crate) key: ThreadKey,
    pub(super) control: Arc<Control>,
    receiver: Option<OwnerReceive>,
    /// The seat's mutually exclusive turn authority (`Parked`, bridged
    /// `Baton(TurnRight)`, or `UnbridgedWorldSeat`).
    turn_state: SeatTurnState,
    /// A constant or native forwarder refused a rebind. Deliver this after
    /// condition-wait retakes its mutex. The owner slab traces a forwarded
    /// error's offending Lisp value, including while this owner is running.
    binding_resume_error: Option<BindingResumeError>,
    /// Native continuation only: the existing subr argument/image retains the
    /// condition and its canonical child schema retains the associated mutex.
    pub(super) condition_wait: super::condition_wait::ConditionWait,
    /// Empty census scratch retained on this owner. Publication copies its
    /// words into the typed root batch before this buffer is cleared.
    pub(super) parked_roots_buffer: Vec<Value>,
    /// Reusable empty typed storage while running. Its live lease belongs to
    /// the World's parked map until this owner has completely resumed.
    pub(super) parked_root_batch: Option<neovm_value::tagged::transport::PreparedRootBatch>,
    #[cfg(feature = "jit")]
    pub(super) parked_jit_scratch: crate::emacs_core::jit::green_owner::ParkedJitScratch,
    /// Active non-reentrant `MainJob` metadata while main is executing a
    /// `MainJob` body (S3b.3 F7, `#22126` M2).
    pub(super) active_main_job: Option<ActiveMainJob>,
}

/// Active `MainJob` metadata stored in `GreenSeat` while Main executes a
/// non-reentrant `MainJob` body (S3b.3 F7, `#22126` M2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActiveMainJob {
    pub(super) key: HostRequestKey,
    pub(super) forbid_lisp: bool,
}

impl GreenSeat {
    pub(crate) fn control(&self) -> &Arc<Control> {
        &self.control
    }

    pub(crate) fn baton_ref(&self) -> Option<&TurnRight> {
        match &self.turn_state {
            SeatTurnState::Baton(right) => Some(right),
            SeatTurnState::Parked | SeatTurnState::UnbridgedWorldSeat { .. } => None,
        }
    }

    pub(crate) fn take_baton(&mut self) -> Option<TurnRight> {
        match std::mem::replace(&mut self.turn_state, SeatTurnState::Parked) {
            SeatTurnState::Baton(right) => Some(right),
            other @ (SeatTurnState::Parked | SeatTurnState::UnbridgedWorldSeat { .. }) => {
                self.turn_state = other;
                None
            }
        }
    }

    pub(crate) fn install_baton(&mut self, right: TurnRight) {
        debug_assert!(
            !matches!(self.turn_state, SeatTurnState::UnbridgedWorldSeat { .. }),
            "install_baton must not overwrite an unconsumed UnbridgedWorldSeat"
        );
        self.turn_state = SeatTurnState::Baton(right);
    }

    pub(crate) fn enter_unbridged_world_seat(&mut self) {
        let saved_baton = match std::mem::replace(&mut self.turn_state, SeatTurnState::Parked) {
            SeatTurnState::Parked => None,
            SeatTurnState::Baton(right) => Some(right),
            SeatTurnState::UnbridgedWorldSeat { .. } => {
                panic!("enter_unbridged_world_seat called while already UnbridgedWorldSeat")
            }
        };
        self.turn_state = SeatTurnState::UnbridgedWorldSeat { saved_baton };
    }

    /// Consume `UnbridgedWorldSeat` when decomposing or switching out an
    /// `ActiveWorldSeat`. Also accepts `Parked` because seats adopted via
    /// `ActiveWorldSeat::from_active_green_seat` (after `take_baton` left the
    /// seat `Parked`, e.g. `gc_collect_era_interval` step 4 `Err` and
    /// `probe_world_seat_refusals_in_main_job`) never transition through
    /// `ParkedWorldSeat::enter`.
    pub(crate) fn clear_unbridged_world_seat(&mut self) {
        let prev = std::mem::replace(&mut self.turn_state, SeatTurnState::Parked);
        self.turn_state = match prev {
            SeatTurnState::UnbridgedWorldSeat {
                saved_baton: Some(right),
            } => SeatTurnState::Baton(right),
            SeatTurnState::UnbridgedWorldSeat { saved_baton: None } | SeatTurnState::Parked => {
                SeatTurnState::Parked
            }
            SeatTurnState::Baton(_) => {
                panic!("clear_unbridged_world_seat must not drop an active Baton")
            }
        };
    }

    pub(crate) fn is_unbridged_world_seat(&self) -> bool {
        matches!(self.turn_state, SeatTurnState::UnbridgedWorldSeat { .. })
    }

    pub(super) fn take_owner_step_baton(
        &mut self,
    ) -> Result<TurnRight, host_service::HostRootError> {
        self.take_baton()
            .ok_or(host_service::HostRootError::BatonRequired)
    }

    pub(crate) fn restore_owner_step_baton(&mut self, baton: TurnRight) {
        self.control.debug_assert_turn_authority(&baton);
        if self.baton_ref().is_some() {
            tracing::error!("owner step attempted to duplicate its Green Baton");
            std::process::abort();
        }
        self.install_baton(baton);
    }

    pub(super) fn owner_step_receive(
        &mut self,
    ) -> Result<&mut OwnerReceive, host_service::HostRootError> {
        self.receiver
            .as_mut()
            .ok_or(host_service::HostRootError::OwnerNotParked)
    }

    pub(super) fn receiver_mut(&mut self) -> Option<&mut OwnerReceive> {
        self.receiver.as_mut()
    }
}

// Wake envelopes change only the cold channel payload, never the owner slot.
static_assertions::const_assert_eq!(
    std::mem::size_of::<mpsc::Receiver<Baton>>(),
    std::mem::size_of::<mpsc::Receiver<Wake>>()
);
static_assertions::const_assert_eq!(
    std::mem::size_of::<mpsc::Receiver<TurnRight>>(),
    std::mem::size_of::<mpsc::Receiver<Wake>>()
);

impl GreenSeat {
    pub(crate) fn trace_binding_resume_error(&self, visit: &mut dyn FnMut(Value)) {
        if let Some(BindingResumeError::Forward(_, value)) = self.binding_resume_error {
            visit(value);
        }
    }
}

impl std::fmt::Debug for GreenSeat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GreenSeat")
            .field("key", &self.key)
            .field("running", &self.baton_ref().is_some())
            .finish_non_exhaustive()
    }
}

/// Why a thread may not give the Baton up here.
pub(crate) fn switch_refusal(ctx: &Context) -> Option<&'static str> {
    if ctx.gc_inhibit_depth != 0 {
        Some("Cannot switch threads while garbage collection is inhibited")
    } else if ctx.gc_driver_active {
        Some("Cannot switch threads while a collection driver is active")
    } else if super::super::lifecycle::dynamic_module_call_active() {
        Some("Cannot switch threads inside a module call")
    } else if ctx.is_main_job_active() {
        Some("Cannot switch threads inside a main-Context job")
    } else {
        None
    }
}

impl Context {
    /// This owner's Green seat, if it runs in a Green runtime.
    pub(crate) fn green_seat(&mut self) -> Option<&mut GreenSeat> {
        self.owner.slab_mut()?.green_seat_mut()
    }

    /// Test helper: register a synthetic `ParallelActive` worker on this
    /// context's Green `Control` so external integration tests (`neovm-core`)
    /// can exercise parallel-peer `QuitRequest` invariants without exposing
    /// `GreenSeat` (#18052 SF2).
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn register_parallel_peer_for_test(&mut self, worker_id: u64) {
        let key = ThreadKey::Worker(
            std::num::NonZeroU64::new(worker_id).expect("worker_id must be non-zero"),
        );
        let control = self
            .green_seat()
            .expect("register_parallel_peer_for_test requires a Green seat")
            .control()
            .clone();
        let _ = control.register_parallel(key);
    }

    /// Test helper: unregister a synthetic `ParallelActive` worker registered
    /// by [`Self::register_parallel_peer_for_test`].
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn unregister_parallel_peer_for_test(&mut self, worker_id: u64) {
        let key = ThreadKey::Worker(
            std::num::NonZeroU64::new(worker_id).expect("worker_id must be non-zero"),
        );
        let control = self
            .green_seat()
            .expect("unregister_parallel_peer_for_test requires a Green seat")
            .control()
            .clone();
        control.unregister_parallel(key);
    }

    /// The running thread's key, if this owner runs in a Green runtime.
    pub(crate) fn green_key(&self) -> Option<ThreadKey> {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .map(|seat| seat.key)
    }

    /// Whether this owner is a non-main Green worker. Read-only: no seat,
    /// receiver or Baton access, so a builtin selector can call it.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn is_green_worker_owner(&self) -> bool {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .is_some_and(|seat| seat.key != ThreadKey::Main)
    }

    pub(crate) fn is_main_job_active(&self) -> bool {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .is_some_and(|seat| seat.active_main_job.is_some())
    }

    /// True while Main is executing a production [`NativeMainJob`] body that
    /// forbids Lisp evaluation and function invocation (`#22126` M2).
    #[inline(always)]
    pub(crate) fn is_native_main_job_forbidding_lisp(&self) -> bool {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .is_some_and(|seat| seat.active_main_job.is_some_and(|job| job.forbid_lisp))
    }

    pub(crate) fn run_within_main_job_guard<R>(
        &mut self,
        key: HostRequestKey,
        forbid_lisp: bool,
        f: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Flow> {
        self.run_within_main_job_guard_result(key, forbid_lisp, |ctx| Ok(f(ctx)))
    }

    pub(crate) fn run_within_main_job_guard_result<R>(
        &mut self,
        key: HostRequestKey,
        forbid_lisp: bool,
        f: impl FnOnce(&mut Self) -> Result<R, Flow>,
    ) -> Result<R, Flow> {
        struct ArmedMainJob {
            specpdl_count: usize,
            previous: Option<ActiveMainJob>,
        }

        #[must_use = "finish the main-job guard to propagate Lisp cleanup signals"]
        struct MainJobUnwindGuard<'a> {
            ctx: &'a mut Context,
            armed: Option<ArmedMainJob>,
        }

        impl MainJobUnwindGuard<'_> {
            fn finish<T>(mut self, result: Result<T, Flow>) -> Result<T, Flow> {
                let Some(ArmedMainJob { specpdl_count, .. }) = self.armed else {
                    return result;
                };
                // L-E (`#22269`): keep `forbid_lisp = false` across `unbind_to`
                // of `inhibit-quit` so a GNU-legal variable watcher on
                // `inhibit-quit` never trips the NativeMainJob no-Lisp guard.
                if let Some(seat) = self.ctx.green_seat()
                    && let Some(active) = seat.active_main_job.as_mut()
                {
                    active.forbid_lisp = false;
                }
                // Keep `self.armed` populated across `unbind_to_with_generic_result`:
                // if a cleanup watcher panics, `Drop` retires the remaining
                // suffix storage-only and restores `previous`.
                let final_result = self
                    .ctx
                    .unbind_to_with_generic_result(specpdl_count, result);
                if let Some(ArmedMainJob { previous, .. }) = self.armed.take()
                    && let Some(seat) = self.ctx.green_seat()
                {
                    seat.active_main_job = previous;
                }
                final_result
            }
        }

        impl Drop for MainJobUnwindGuard<'_> {
            fn drop(&mut self) {
                if let Some(ArmedMainJob {
                    specpdl_count,
                    previous,
                }) = self.armed.take()
                {
                    // Panic or leak recovery only: never evaluate Lisp in Drop.
                    self.ctx.discard_specpdl_to(specpdl_count);
                    if let Some(seat) = self.ctx.green_seat() {
                        seat.active_main_job = previous;
                    }
                    if !std::thread::panicking() {
                        crate::emacs_core::eval::record_specpdl_guard_drop_leak(
                            "MainJobUnwindGuard",
                        );
                    }
                }
            }
        }

        let seat = self.green_seat().expect("restored main is seated");
        debug_assert_eq!(seat.key, ThreadKey::Main, "MainJob must run on main");
        debug_assert!(
            seat.active_main_job.is_none(),
            "MainJob must never run nested"
        );
        // L-E (`#22269`): keep `forbid_lisp = false` across `specbind` and
        // `unbind_to` of `inhibit-quit` so a GNU-legal variable watcher on
        // `inhibit-quit` never trips the NativeMainJob no-Lisp guard in debug
        // builds. Enable `forbid_lisp` strictly around `f(guard.ctx)`.
        let previous = std::mem::replace(
            &mut seat.active_main_job,
            Some(ActiveMainJob {
                key,
                forbid_lisp: false,
            }),
        );
        // S3b.3 §2.4 (N2 + D7): bind `inhibit-quit` to t across the MainJob
        // body so a pending quit on main is neither consumed nor lost during
        // the job and fires at main's own next QUIT check after the job
        // returns. Fail closed if binding fails — never run unbound.
        let specpdl_count = self.specpdl.len();
        let guard = MainJobUnwindGuard {
            ctx: self,
            armed: Some(ArmedMainJob {
                specpdl_count,
                previous,
            }),
        };
        let result = match guard.ctx.try_specbind_or_unwind_to(
            specpdl_count,
            neovm_value::intern::intern("inhibit-quit"),
            Value::T,
        ) {
            Ok(()) => {
                if let Some(seat) = guard.ctx.green_seat() {
                    seat.active_main_job = Some(ActiveMainJob { key, forbid_lisp });
                }
                f(guard.ctx)
            }
            Err(flow) => Err(flow),
        };
        guard.finish(result)
    }

    /// Register Value result(s) allocated on main's restored Context inside a
    /// `MainJob` into the World host-call root slot keyed by `key` (S3b.3 §2.5).
    /// Enforces all safety premises (F7): caller must be main's seated Context,
    /// currently inside `run_within_main_job_guard` for the exact active `key`,
    /// holding the unique World Baton.
    #[allow(
        dead_code,
        reason = "Step 1 mechanism; Steps 2-4 add production MainJobRequest callers"
    )]
    pub(crate) fn register_main_job_result(
        &mut self,
        key: HostRequestKey,
        roots: &[Value],
    ) -> Result<crate::host_effect::contracts::RootedMainJobResult, String> {
        let seat = self
            .owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .ok_or_else(|| host_service::HostRootError::BatonRequired.to_string())?;
        if seat.key != ThreadKey::Main {
            return Err("main-Context job result registration requires the main owner".to_owned());
        }
        if seat.active_main_job.map(|job| job.key) != Some(key) {
            return Err(
                "main-Context job result registration requires the matching active MainJob"
                    .to_owned(),
            );
        }
        let control = Arc::clone(&seat.control);
        if control.has_published_parallel_host_record(key) {
            // Step 2 outside `Control::state()` lock: publish the `RootBatchLease`
            // while holding the unique World Baton.
            let (lease, payload) = {
                let baton = seat
                    .baton_ref()
                    .ok_or_else(|| host_service::HostRootError::BatonRequired.to_string())?;
                // SAFETY: verified above that `self` is main's restored owner
                // running the exact active `MainJob` `key` and holding the
                // unique World Baton; `roots` are live same-heap values and
                // remain live through publication with no GC or handoff.
                unsafe {
                    host_service::prepare_parallel_main_job_result_lease(
                        baton,
                        &self.tagged_heap,
                        roots,
                    )
                }
                .map_err(|error| error.to_string())?
            };
            // Step 3 under `Control::state()` lock: attach the published lease;
            // on refusal retire the unused lease AFTER unlocking.
            return match control.register_parallel_main_job_result(key, lease, payload) {
                Ok(result) => Ok(result),
                Err((error, unused_lease)) => {
                    self.retire_parallel_host_leases(vec![unused_lease]);
                    Err(error.to_string())
                }
            };
        }
        let baton = seat
            .baton_ref()
            .ok_or_else(|| host_service::HostRootError::BatonRequired.to_string())?;
        let runtime = baton.green_runtime();
        let runtime = runtime
            .as_ref()
            .ok_or_else(|| host_service::HostRootError::BatonRequired.to_string())?;
        // SAFETY: verified above that `self` is main's restored owner running
        // the exact active `MainJob` `key` and holding the unique World Baton;
        // `roots` are live same-heap values and remain live through publication
        // with no GC, callback, or handoff.
        unsafe {
            runtime
                .parked
                .borrow_mut()
                .hosts()
                .register_main_job_result(baton, &self.tagged_heap, key, roots)
                .map_err(|error| error.to_string())
        }
    }

    /// Test-only helper for S3b.3 F6/N1: publish a detached-reader-pinned empty
    /// `RootBatchLease` for `ThreadKey::Main` while main is running a `MainJob`
    /// body, so the subsequent `ParkDispatch::ReturnMainJob` loop iteration's
    /// `finish_retained_parked_roots(Main)` fails in `finish_restored_publication`
    /// (while `prepare_parked_root_retirement()` succeeds!) and executes
    /// `abort_main_job_repark!`.
    #[cfg(test)]
    pub(crate) fn pin_main_repark_failure_for_test(&mut self) {
        let baton = self
            .green_seat()
            .expect("restored main is seated")
            .take_baton()
            .expect("restored main holds the Baton");
        let prepared = baton
            .prepare_parked_batch(&self.tagged_heap, 0)
            .expect("prepare empty parked batch for test");
        // SAFETY: empty root slice under the Baton; no GC or handoff occurs.
        let lease = unsafe { prepared.finalize(&[]) }
            .expect("finalize empty parked batch")
            .publish_finalized_root_batch()
            .expect("publish empty parked batch");
        self.green_seat()
            .expect("restored main is seated")
            .install_baton(baton);
        let reader = lease
            .admit_detached_reader_for_test(&self.tagged_heap)
            .expect("admit detached test reader on pinned Main lease");
        *REPARK_PINNED_READER_FOR_TEST.lock().unwrap() = Some(reader);
        self.with_green_runtime(|runtime| {
            let prev = runtime.parked.borrow_mut().insert(
                ThreadKey::Main,
                lease,
                host_service::ParkedNativeJitState::OutsideNative,
            );
            assert!(
                prev.is_none(),
                "Main parked slot must be empty during MainJob"
            );
        });
    }

    #[cfg(test)]
    pub(crate) fn release_pinned_main_repark_reader_for_test() {
        if let Some(reader) = REPARK_PINNED_READER_FOR_TEST.lock().unwrap().take() {
            reader
                .finish()
                .expect("finish detached test reader from pin_main_repark_failure_for_test");
        }
    }

    #[cfg(test)]
    pub(crate) fn set_pin_retire_preflight_for_test(pinned: bool) {
        PIN_RETIRE_PREFLIGHT_FOR_TEST.store(pinned, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only helper (S3b.3 S1 / N-c): fail the next `retire_parked_roots`
    /// call for `thread_id` (`None` disables). Key-scoped so other threads'
    /// retirements (main, sibling workers) and `finish_owner_reply`'s
    /// `prepare_parked_root_retirement` preflight are unaffected.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn fail_next_parked_root_retirement_for_thread_for_test(thread_id: Option<u64>) {
        FAIL_RETIRE_PARKED_ROOTS_FOR_KEY.store(
            thread_id.unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    /// Test-only helper for S3b.3 D8: exercise `ActiveWorldSeat::from_active_green_seat`
    /// -> `try_switch_out` -> `try_exit`, `ParkedWorldSeat::park_seated`,
    /// `park_world_seat_with_roots`, and `green_yield` inside an active `MainJob`.
    #[cfg(any(test, feature = "test-support"))]
    #[allow(unsafe_code)]
    pub(crate) fn probe_world_seat_refusals_in_main_job(
        &mut self,
    ) -> (bool, bool, bool, bool, bool) {
        use super::super::parallel_entry::world_seat::{
            ActiveWorldSeat, ParkedWorldSeat, WorldSeatRefusal,
        };
        use super::super::world::{EraTurnRight, TurnRight};

        let green_park_refused = self.green_yield().is_err();
        let park_roots_refused = matches!(
            self.park_world_seat_with_roots(None),
            Err(WorldSeatRootError::MainJobActive)
        );
        // SAFETY: inside an active MainJob, `park_seated` refuses immediately
        // with `WorldSeatRefusal::MainJobActive` before touching TLS/carriers.
        let park_seated_refused = matches!(
            unsafe { ParkedWorldSeat::park_seated(self) },
            Err(WorldSeatRefusal::MainJobActive)
        );
        let mut try_switch_out_refused = false;
        let mut try_exit_refused = false;
        if let Some(baton) = self.green_seat().and_then(|seat| seat.take_baton()) {
            let retention = baton.parallel_epoch_retention().ok();
            let restored = match (baton, retention) {
                (TurnRight::Era(era), Some(retention)) => {
                    let (turn, lend, world_handle) = era.into_parts();
                    let active =
                        ActiveWorldSeat::from_active_green_seat(self, turn, lend, retention)
                            .expect("from_active_green_seat wraps active era turn during MainJob");
                    // SAFETY: refuses immediately on `MainJobActive`.
                    let active = match unsafe { active.try_switch_out(self) } {
                        Err((active, WorldSeatRefusal::MainJobActive)) => {
                            try_switch_out_refused = true;
                            active
                        }
                        other => panic!("try_switch_out must refuse MainJobActive, got {other:?}"),
                    };
                    // SAFETY: delegates to `try_switch_out`, refuses immediately.
                    let active = match unsafe { active.try_exit(self) } {
                        Err((active, WorldSeatRefusal::MainJobActive)) => {
                            try_exit_refused = true;
                            active
                        }
                        other => panic!("try_exit must refuse MainJobActive, got {other:?}"),
                    };
                    let (turn, lend, retention) = active.into_active_green_parts(self);
                    drop(retention);
                    let restored = TurnRight::Era(Box::new(
                        EraTurnRight::from_parts(turn, lend, world_handle)
                            .expect("restore era TurnRight"),
                    ));
                    restored.enter();
                    restored
                }
                (other, _) => other,
            };
            self.green_seat().expect("seated").install_baton(restored);
        }
        (
            try_switch_out_refused,
            try_exit_refused,
            park_seated_refused,
            park_roots_refused,
            green_park_refused,
        )
    }

    /// Seat this owner, which holds BATON, in the runtime CONTROL as KEY.
    pub(super) fn take_green_seat(
        &mut self,
        key: ThreadKey,
        control: Arc<Control>,
        receiver: mpsc::Receiver<Wake>,
        baton: TurnRight,
    ) {
        control.debug_assert_turn_authority(&baton);
        self.ensure_owner_slab()
            .install_green_seat(Box::new(GreenSeat {
                key,
                control,
                receiver: Some(OwnerReceive::new(key, receiver)),
                turn_state: SeatTurnState::Baton(baton),
                binding_resume_error: None,
                condition_wait: super::condition_wait::ConditionWait::Completed,
                parked_roots_buffer: Vec::new(),
                parked_root_batch: None,
                #[cfg(feature = "jit")]
                parked_jit_scratch: Default::default(),
                active_main_job: None,
            }));
        let is_non_main = !self.role.is_main() || key != ThreadKey::Main;
        if self.quit_requested.is_non_main_owner() != is_non_main {
            self.quit_requested = self.quit_requested.with_non_main_owner(is_non_main);
            neovm_value::quit::install_quit_requested_tls(self.quit_requested.clone());
        }
    }

    /// Seat a test worker during an open parallel era where the keeper holds
    /// the World's `Baton`.
    #[cfg(test)]
    pub(super) fn take_green_seat_without_baton_for_test(
        &mut self,
        key: ThreadKey,
        control: Arc<Control>,
        receiver: mpsc::Receiver<Wake>,
    ) {
        self.ensure_owner_slab()
            .install_green_seat(Box::new(GreenSeat {
                key,
                control,
                receiver: Some(OwnerReceive::new(key, receiver)),
                turn_state: SeatTurnState::Parked,
                binding_resume_error: None,
                condition_wait: super::condition_wait::ConditionWait::Completed,
                parked_roots_buffer: Vec::new(),
                parked_root_batch: None,
                #[cfg(feature = "jit")]
                parked_jit_scratch: Default::default(),
                active_main_job: None,
            }));
        let is_non_main = !self.role.is_main() || key != ThreadKey::Main;
        if self.quit_requested.is_non_main_owner() != is_non_main {
            self.quit_requested = self.quit_requested.with_non_main_owner(is_non_main);
            neovm_value::quit::install_quit_requested_tls(self.quit_requested.clone());
        }
    }

    /// Install the hosted main's real native adapter on this owner's pump.
    /// False when this owner is not the seated main (a worker, or no Green
    /// runtime yet); the caller degrades to `HostClosed` rather than aborting.
    pub(crate) fn install_main_host_effects(&mut self) -> bool {
        let Some(seat) = self.green_seat() else {
            return false;
        };
        if seat.key != ThreadKey::Main {
            return false;
        }
        let Some(receiver) = seat.receiver.as_mut() else {
            return false;
        };
        receiver.install_host_effects()
    }

    /// Copy every root only this owner holds: its private execution state
    /// and its thread-local roots, without the World's storage.
    pub(crate) fn collect_parked_roots(&mut self) -> Vec<Value> {
        let mut roots = std::mem::take(
            &mut self
                .green_seat()
                .expect("a parked owner is seated")
                .parked_roots_buffer,
        );
        debug_assert!(roots.is_empty(), "retirement clears the reusable buffer");
        // The vm_frames group includes drain_unwind_to's carried result or
        // Flow and PoppedBindingScope's popped entry and restoration lexenv.
        // These copies are published before a cleanup runs Lisp, so parking
        // inside that cleanup never exposes native-stack state to a peer.
        #[cfg(feature = "jit")]
        {
            let mut scratch =
                std::mem::take(&mut self.green_seat().expect("seated above").parked_jit_scratch);
            self.trace_private_roots_reusing(&mut roots, &mut scratch.called);
            self.green_seat().expect("seated above").parked_jit_scratch = scratch;
        }
        #[cfg(not(feature = "jit"))]
        self.trace_private_roots(&mut roots);
        // Parking needs values only, without the collection helper's group
        // timing, tagged copies, or temporary allocation for every group.
        let heap = self.tagged_heap.tagged_heap_identity();
        let epoch = self.tagged_heap.gc_collections();
        let scan = neovm_value::tagged::gc::CacheRootScan::Parked;
        super::super::for_each_thread_local_root_source(heap, epoch, scan, |_, collect| {
            collect(&mut roots);
        });
        roots
    }

    /// Give the Baton up, waiting for WAIT, and run again when it comes
    /// back (GNU's release and re-acquisition of the global lock). A no-op
    /// outside a Green runtime. Signals when switching is refused here, when
    /// no thread can run and this one waits for something only a running
    /// thread could give (GNU hangs there; neomacs reports the deadlock), or
    /// when the process is exiting. A pending `thread-signal` stays pending:
    /// [`Context::green_wait`] raises it.
    pub(crate) fn green_park(&mut self, wait: Wait) -> Result<(), Flow> {
        self.green_park_impl(ParkRequest::Ordinary(wait), |completion| match completion {
            ParkCompletion::Ordinary => Ok(()),
            ParkCompletion::Host { .. }
            | ParkCompletion::Intermediate(_)
            | ParkCompletion::MainNative(_) => std::process::abort(),
        })
    }

    /// Cooperative `BetweenCommands` fairness release (E7-P.2 §1.7 Q-B):
    /// stows Main's live seat through the single `green_park_impl` path,
    /// releases `WorldTurn` to `GroupTurn::Idle` for `slice`, resumes Main, and
    /// delivers any pending `thread-signal` symmetrically with [`Self::green_wait`]
    /// (MEDIUM #8).
    pub(crate) fn green_fairness_slice(&mut self, slice: Duration) -> Result<(), Flow> {
        self.green_idle_window(super::scheduler::IdleWindow::BetweenCommands { slice })
    }

    /// Park through the single `green_park_impl` path for one
    /// [`super::scheduler::IdleWindow`], then deliver any pending
    /// `thread-signal` as [`Self::green_wait`] does.
    fn green_idle_window(&mut self, window: super::scheduler::IdleWindow) -> Result<(), Flow> {
        let Some(key) = self.green_key() else {
            return Ok(());
        };
        self.green_park_impl(
            ParkRequest::IdleWindow(window),
            |completion| match completion {
                ParkCompletion::Ordinary => Ok(()),
                ParkCompletion::Host { .. }
                | ParkCompletion::Intermediate(_)
                | ParkCompletion::MainNative(_) => std::process::abort(),
            },
        )?;
        self.green_raise_pending_signal(key)
    }

    /// Consume unpublished admission before collector preflight. Every registry
    /// borrow ends before Context drains a collector; failure leaves drain-only
    /// roots in the World and cannot expose stale registered records.
    #[cold]
    #[inline(never)]
    pub(super) fn green_abandon_prepared_host_call(
        &mut self,
        call: PreparedHostCall,
    ) -> Result<(), Flow> {
        fn root_error(error: host_service::HostRootError) -> Flow {
            signal(LispCondition::Error, vec![Value::string(error.to_string())])
        }
        let abandoned = self
            .with_held_host_registry(|registry, baton, heap, owner| {
                registry.abandon_prepared(baton, heap, owner, call)
            })
            .map_err(root_error)?;
        self.prepare_parked_root_retirement()?;
        self.with_held_host_registry(|registry, baton, heap, owner| {
            registry.retire_abandoned(baton, heap, owner, abandoned)
        })
        .map_err(root_error)
    }

    /// Borrow the seated Baton in place. No take/restore pair or registry borrow
    /// survives the closure, and the closure receives no evaluator access.
    pub(super) fn with_held_host_registry<R>(
        &mut self,
        operation: impl FnOnce(
            &mut host_service::HostRegistry,
            &TurnRight,
            &neovm_value::tagged::gc::TaggedHeap,
            ThreadKey,
        ) -> Result<R, host_service::HostRootError>,
    ) -> Result<R, host_service::HostRootError> {
        let heap = &self.tagged_heap;
        let seat = self
            .owner
            .slab_mut()
            .and_then(|slab| slab.green_seat_mut())
            .ok_or(host_service::HostRootError::ForeignOwner)?;
        let baton = seat
            .baton_ref()
            .ok_or(host_service::HostRootError::BatonRequired)?;
        let runtime = baton.green_runtime();
        let runtime = runtime
            .as_ref()
            .ok_or(host_service::HostRootError::BatonRequired)?;
        operation(runtime.parked.borrow_mut().hosts(), baton, heap, seat.key)
    }

    #[cold]
    #[inline(never)]
    fn abandon_unpublished_park_request(&mut self, request: ParkRequest) -> Result<(), Flow> {
        match request {
            ParkRequest::Host { call, native: _ } => self.green_abandon_prepared_host_call(call),
            ParkRequest::Ordinary(_)
            | ParkRequest::HostContinue(_)
            | ParkRequest::MainNative { .. }
            | ParkRequest::IdleWindow(_) => Ok(()),
        }
    }

    /// Reserve request roots while this original owner still holds the Baton.
    ///
    /// # Safety
    /// Every input must be this owner's live same-heap Lisp value; no callback,
    /// GC or handoff may occur until the retained batch has been published.
    #[allow(
        dead_code,
        reason = "owned host adapters are installed in a later range"
    )]
    pub(super) unsafe fn green_prepare_host_call(
        &mut self,
        roots: &[Value],
    ) -> Result<PreparedHostCall, host_service::HostRootError> {
        let heap = &self.tagged_heap;
        let seat = self
            .owner
            .slab_mut()
            .and_then(|slab| slab.green_seat_mut())
            .ok_or(host_service::HostRootError::ForeignOwner)?;
        let baton = seat
            .baton_ref()
            .ok_or(host_service::HostRootError::BatonRequired)?;
        let runtime = baton.green_runtime();
        let runtime = runtime
            .as_ref()
            .ok_or(host_service::HostRootError::BatonRequired)?;
        // SAFETY: private original-owner admission keeps the supplied roots live
        // through retained publication while the unique Baton remains held.
        unsafe {
            runtime
                .parked
                .borrow_mut()
                .hosts()
                .prepare(baton, heap, seat.key, roots)
        }
    }

    /// Dormant routed boundary. Native service never receives this consumer;
    /// response decoding and errors stay on the requesting worker's OS thread.
    #[allow(
        dead_code,
        reason = "owned host adapters are installed in a later range"
    )]
    pub(super) fn green_host_call<R>(
        &mut self,
        call: PreparedHostCall,
        native: OwnedNativeData,
        consume: impl FnOnce(&RestoredHostOwner<'_>, &NativeSettlement) -> Result<R, Flow>,
    ) -> Result<R, Flow> {
        self.green_park_impl(
            ParkRequest::Host { call, native },
            |completion| match completion {
                ParkCompletion::Host { owner, settlement } => consume(owner, settlement),
                ParkCompletion::Ordinary
                | ParkCompletion::Intermediate(_)
                | ParkCompletion::MainNative(_) => std::process::abort(),
            },
        )
    }

    /// One suspendable routed turn. The immutable terminal decoder is invoked
    /// only when native semantic completion has actually settled the parent.
    #[cold]
    pub(super) fn green_host_call_turn<R>(
        &mut self,
        call: PreparedHostCall,
        native: OwnedNativeData,
        consume: impl FnOnce(&RestoredHostOwner<'_>, &NativeSettlement) -> Result<R, Flow>,
    ) -> Result<HostOwnerTurn<R>, Flow> {
        self.green_park_impl(
            ParkRequest::Host { call, native },
            |completion| match completion {
                ParkCompletion::Host { owner, settlement } => {
                    consume(owner, settlement).map(HostOwnerTurn::Final)
                }
                ParkCompletion::Intermediate(step) => Ok(HostOwnerTurn::NeedOwner(step)),
                ParkCompletion::Ordinary | ParkCompletion::MainNative(_) => std::process::abort(),
            },
        )
    }

    /// Continue after the registered owner frame has published its typed result.
    /// No new parent publication, FIFO hop or automatic signal check is added.
    #[allow(
        dead_code,
        reason = "owned host adapters are installed in a later range"
    )]
    #[cold]
    pub(super) fn green_continue_host_turn<R>(
        &mut self,
        parent: HostRequestKey,
        consume: impl FnOnce(&RestoredHostOwner<'_>, &NativeSettlement) -> Result<R, Flow>,
    ) -> Result<HostOwnerTurn<R>, Flow> {
        self.green_park_impl(
            ParkRequest::HostContinue(parent),
            |completion| match completion {
                ParkCompletion::Host { owner, settlement } => {
                    consume(owner, settlement).map(HostOwnerTurn::Final)
                }
                ParkCompletion::Intermediate(step) => Ok(HostOwnerTurn::NeedOwner(step)),
                ParkCompletion::Ordinary | ParkCompletion::MainNative(_) => std::process::abort(),
            },
        )
    }

    /// Route one selection host request from a non-main owner to the owning
    /// main owner and decode its settlement. The request is already converted
    /// (arity, nil/string/other, result and error construction stay on this
    /// caller); no Lisp value crosses and the published root batch is empty.
    ///
    /// GNU raises a pending `thread-signal` when the global lock is
    /// reacquired (`post_acquire_global_lock`, src/thread.c:141-154); this
    /// call therefore raises it before returning a value. A signal that the
    /// cancellation reported but that is no longer pending is an internal
    /// invariant violation, never a Lisp error.
    #[cold]
    pub(crate) fn green_host_selection(
        &mut self,
        request: SelectionRequest,
    ) -> Result<SelectionReply, Flow> {
        if self.in_active_serial_turn() {
            return self.parallel_host_selection(request);
        }
        // SAFETY: no Lisp value crosses; this original owner holds the Baton
        // and the sole mutator, and the extent publishes no roots (capacity
        // 0). No Lisp, collection or ownership handoff runs here.
        let call = match unsafe { self.green_prepare_host_call(&[]) } {
            Ok(call) => call,
            Err(error) => {
                tracing::error!(?error, "selection host request was not prepared");
                return Err(signal(
                    LispCondition::Error,
                    vec![Value::string(error.to_string())],
                ));
            }
        };
        let turn = self.green_host_call_turn(
            call,
            OwnedNativeData::SelectionRequest(request),
            decode_selection_settlement,
        )?;
        match turn {
            HostOwnerTurn::Final(SelectionTerminal::Reply(reply)) => Ok(reply),
            HostOwnerTurn::Final(SelectionTerminal::HostClosed) => Err(signal(
                LispCondition::Error,
                vec![Value::string("Display host is closed")],
            )),
            HostOwnerTurn::Final(SelectionTerminal::Interrupted(reason)) => match reason {
                CancelReason::TargetSignal => {
                    let key = self.green_key().expect("a routed owner is seated");
                    self.green_raise_pending_signal(key)?;
                    // A cancellation that reports a target signal while no
                    // signal is pending is an internal inconsistency; a Lisp
                    // error here would be mistaken for GNU behavior.
                    Err(selection_internal_error(
                        "target signal vanished before its delivery point",
                    ))
                }
                // A target quit is not a pending thread signal: GNU delivers
                // it as a quit at the target's next quit check, so surface the
                // quit flow instead of the signal-pending check.
                CancelReason::TargetQuit => Err(signal(LispCondition::Quit, vec![])),
                CancelReason::OwnerEnded => Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Host request interrupted: owner ended")],
                )),
                CancelReason::SessionClosing => Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Host request interrupted: session closing")],
                )),
            },
            HostOwnerTurn::NeedOwner(_) => {
                tracing::error!(
                    "selection host request produced an owner step, but its direct body runs no Lisp"
                );
                std::process::abort()
            }
        }
    }

    /// Route one typed host request (S3b.1 classes 8 and 2) from a non-main
    /// owner to the main owner and return the family's reply payload. Plain
    /// data crosses; no Lisp value, root or Context. Any terminal other than
    /// a reply is a Flow; HOST_CLOSED is the family's message for that one.
    /// Unified predicate selecting the parallel-owner host-routing path for
    /// both `green_host_typed` and `green_main_job_with` (`#22126` L5).
    #[inline(always)]
    fn uses_parallel_host_route(&self) -> bool {
        self.in_active_serial_turn()
    }

    #[cold]
    pub(crate) fn green_host_typed(
        &mut self,
        request: OwnedNativeData,
        host_closed: &'static str,
    ) -> Result<OwnedNativeData, Flow> {
        if self.uses_parallel_host_route() {
            return self.parallel_host_typed(request, host_closed);
        }
        // SAFETY: as `green_host_selection`: no Lisp value crosses, this
        // owner holds the Baton and the sole mutator, and the extent
        // publishes no roots.
        let call = match unsafe { self.green_prepare_host_call(&[]) } {
            Ok(call) => call,
            Err(error) => {
                tracing::error!(?error, "typed host request was not prepared");
                return Err(signal(
                    LispCondition::Error,
                    vec![Value::string(error.to_string())],
                ));
            }
        };
        let turn = self.green_host_call_turn(call, request, decode_typed_host_settlement)?;
        match turn {
            HostOwnerTurn::Final(TypedHostTerminal::Reply(reply)) => Ok(reply),
            HostOwnerTurn::Final(TypedHostTerminal::ReplyThenQuit(reply)) => {
                self.set_quit_flag_raw_value(Value::T);
                Ok(reply)
            }
            HostOwnerTurn::Final(TypedHostTerminal::HostClosed) => Err(signal(
                LispCondition::Error,
                vec![Value::string(host_closed)],
            )),
            HostOwnerTurn::Final(TypedHostTerminal::Interrupted(reason)) => match reason {
                CancelReason::TargetSignal => {
                    let key = self.green_key().expect("a routed owner is seated");
                    self.green_raise_pending_signal(key)?;
                    Err(selection_internal_error(
                        "target signal vanished before its delivery point",
                    ))
                }
                CancelReason::TargetQuit => Err(signal(LispCondition::Quit, vec![])),
                CancelReason::OwnerEnded => Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Host request interrupted: owner ended")],
                )),
                CancelReason::SessionClosing => Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Host request interrupted: session closing")],
                )),
            },
            HostOwnerTurn::NeedOwner(_) => {
                tracing::error!("a typed host request produced an owner step");
                std::process::abort()
            }
        }
    }

    #[cold]
    pub(super) fn retire_parallel_host_leases(
        &self,
        leases: Vec<neovm_value::tagged::transport::RootBatchLease>,
    ) {
        for lease in leases {
            if let Err(failure) = super::root_registry::finish(lease) {
                let (lease, _) = failure.into_parts();
                self.with_green_runtime(|runtime| {
                    runtime.parked.borrow_mut().push_retained(lease);
                });
            }
        }
    }

    /// Promote a deferred `CancelReason::TargetQuit` settlement into this
    /// owner's `quit-flag = t` ONLY if an owned pending `C-g` press is still
    /// available to consume (`#22269` M-A, GNU `keyboard.c:12713-12719`,
    /// `eval.c:1875-1895`). If another parallel owner or Main already consumed
    /// the single `C-g` press, this is a no-op so one press delivers strictly
    /// one `quit` across all owners.
    #[cold]
    pub(super) fn promote_deferred_target_quit(&mut self) -> bool {
        self.promote_owned_pending_quit_flag()
    }

    /// Shared submit -> park -> abort-on-fail -> take-settlement helper for
    /// both `parallel_host_call_settlement` (`NativeHost`) and
    /// `parallel_main_job_with` (`MainJob`) (`#22126` M1, NIT 3).
    #[cold]
    fn parallel_host_submit_and_settle(
        &mut self,
        park_label: &'static str,
        request: OwnedNativeData,
        defer_quit: bool,
        host_closed: &'static str,
    ) -> Result<
        (
            ThreadKey,
            HostRequestKey,
            super::host_service::NativeSettlement,
            Vec<neovm_value::tagged::transport::RootBatchLease>,
            std::collections::BTreeMap<
                crate::host_effect::contracts::RootRecordId,
                super::host_service::ParallelRegisteredSlot,
            >,
            Option<OwnedNativeData>,
        ),
        Flow,
    > {
        let Some(owner_key) =
            super::super::parallel_entry::thread_control::active_serial_park_key(self)
        else {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(host_closed)],
            ));
        };
        // F8: pre-dispatch pending thread-signal suppresses cancellable calls
        // before submitting to Main.
        if !request.defers_cancellation() && self.threads.has_pending_thread_signal(owner_key.id())
        {
            self.green_raise_pending_signal(owner_key)?;
        }
        // `#20299` Item 4: validate switch_refusal, active park bridge + owner
        // match, and Green lifecycle shutdown BEFORE submitting to Control so
        // Main can never execute a side-effecting host call for a turn that
        // will fail pre-park checks.
        let owner_key = self.preflight_parallel_park_in_turn(park_label)?;
        let control = self.green_control();
        let (target, key) = {
            let authority = super::host_service::HostOwnerAuthority::from_serial_context(self);
            match control.submit_parallel_host_request(&authority, owner_key, request, defer_quit) {
                Ok(submitted) => submitted,
                Err(super::host_service::HostRootError::Closed) => {
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string(host_closed)],
                    ));
                }
                Err(error) => {
                    tracing::error!(
                        ?error,
                        park_label,
                        "parallel host request submission failed"
                    );
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string(error.to_string())],
                    ));
                }
            }
        };
        if let Err(park_err) = self.parallel_park_in_turn(
            park_label,
            super::super::parallel_entry::thread_control::ParkWait::Host(key),
            &(),
            None,
        ) {
            let leases = match control.abort_unstarted_parallel_host_request(owner_key, key) {
                super::scheduler::AbortUnstartedOutcome::Aborted(leases) => leases,
                super::scheduler::AbortUnstartedOutcome::AlreadyClaimed => {
                    // `#22126` M1: Main already claimed `key`; never remove its
                    // live `services[key]` / payload entry behind Main.
                    control.abandon_claimed_parallel_host_request(owner_key, key)
                }
            };
            self.retire_parallel_host_leases(leases);
            tracing::debug!(
                ?park_err,
                ?key,
                park_label,
                "parallel host park ended with failure"
            );
            return Err(park_err);
        }
        let recovered = control.take_cancelled_parallel_host_request(key);
        // Step 3 of HostRootRecords lock order: acknowledge under Control's
        // lock; caller decodes any registered roots outside the lock and then
        // retires `leases`.
        let (settlement, leases, registered) = {
            let authority = super::host_service::HostOwnerAuthority::from_serial_context(self);
            match control.take_parallel_host_settlement_with_results(&authority, target, key) {
                Ok(parts) => parts,
                Err(error) => {
                    // `#20302` Item a + `#22126` M1: ensure no HostRootRecords
                    // entry or RootBatchLease leaks without tearing down a
                    // live claimed entry behind Main.
                    let leases = match control.abort_unstarted_parallel_host_request(owner_key, key)
                    {
                        super::scheduler::AbortUnstartedOutcome::Aborted(leases) => leases,
                        super::scheduler::AbortUnstartedOutcome::AlreadyClaimed => {
                            control.abandon_claimed_parallel_host_request(owner_key, key)
                        }
                    };
                    self.retire_parallel_host_leases(leases);
                    tracing::error!(
                        ?error,
                        ?key,
                        park_label,
                        "parallel host settlement take failed"
                    );
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string(host_closed)],
                    ));
                }
            }
        };
        Ok((owner_key, key, settlement, leases, registered, recovered))
    }

    /// Execute one routed host call from a hosted parallel owner (`SerialTurn`)
    /// through `Control`'s `Send` `HostRootRecords` + `ParkWait::Host(key)`
    /// (`PARALLEL-IN-HOSTED-r6` §2.4-2.5).
    #[cold]
    fn parallel_host_call_settlement(
        &mut self,
        request: OwnedNativeData,
        defer_quit: bool,
        host_closed: &'static str,
    ) -> Result<
        (
            ThreadKey,
            super::host_service::NativeSettlement,
            Option<OwnedNativeData>,
        ),
        Flow,
    > {
        let (owner_key, _key, settlement, leases, _registered, recovered) =
            self.parallel_host_submit_and_settle("host-service", request, defer_quit, host_closed)?;
        self.retire_parallel_host_leases(leases);
        Ok((owner_key, settlement, recovered))
    }

    #[cold]
    fn parallel_host_selection(
        &mut self,
        request: SelectionRequest,
    ) -> Result<SelectionReply, Flow> {
        let mut pending = OwnedNativeData::SelectionRequest(request);
        let mut defer_quit = false;
        loop {
            let (owner_key, settlement, recovered) =
                self.parallel_host_call_settlement(pending, defer_quit, "Display host is closed")?;
            match decode_selection_settlement_raw(&settlement)? {
                SelectionTerminal::Reply(reply) => return Ok(reply),
                SelectionTerminal::HostClosed => {
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string("Display host is closed")],
                    ));
                }
                SelectionTerminal::Interrupted(reason) => match reason {
                    CancelReason::TargetSignal => {
                        self.green_raise_pending_signal(owner_key)?;
                        return Err(selection_internal_error(
                            "target signal vanished before its delivery point",
                        ));
                    }
                    CancelReason::TargetQuit => {
                        // Ruling 6: `notify_parallel_owners_of_quit` cancelled
                        // pre-dispatch without consuming the `C-g` press. Let
                        // THIS owner decide with its own live dynamic bindings
                        // (e.g. `let`-bound `inhibit-quit`). If `inhibit-quit`
                        // is non-nil, `maybe_quit()` returns `Ok(())` leaving
                        // the press intact, and we retry with `defer_quit = true`;
                        // if another thread consumed the press while
                        // `inhibit-quit` is nil, keep `defer_quit = false` so a
                        // subsequent `C-g` still interrupts the retried call.
                        self.maybe_quit()?;
                        if let Some(req) = recovered {
                            pending = req;
                            defer_quit = self.is_inhibit_quit_live();
                            continue;
                        }
                        return Err(signal(LispCondition::Quit, vec![]));
                    }
                    CancelReason::OwnerEnded => {
                        return Err(signal(
                            LispCondition::Error,
                            vec![Value::string("Host request interrupted: owner ended")],
                        ));
                    }
                    CancelReason::SessionClosing => {
                        return Err(signal(
                            LispCondition::Error,
                            vec![Value::string("Host request interrupted: session closing")],
                        ));
                    }
                },
            }
        }
    }

    #[cold]
    fn parallel_host_typed(
        &mut self,
        request: OwnedNativeData,
        host_closed: &'static str,
    ) -> Result<OwnedNativeData, Flow> {
        let mut pending = request;
        let mut defer_quit = false;
        loop {
            let (owner_key, settlement, recovered) =
                self.parallel_host_call_settlement(pending, defer_quit, host_closed)?;
            match decode_typed_host_settlement_raw(&settlement)? {
                TypedHostTerminal::Reply(reply) => return Ok(reply),
                TypedHostTerminal::ReplyThenQuit(reply) => {
                    self.promote_deferred_target_quit();
                    return Ok(reply);
                }
                TypedHostTerminal::HostClosed => {
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string(host_closed)],
                    ));
                }
                TypedHostTerminal::Interrupted(reason) => match reason {
                    CancelReason::TargetSignal => {
                        self.green_raise_pending_signal(owner_key)?;
                        return Err(selection_internal_error(
                            "target signal vanished before its delivery point",
                        ));
                    }
                    CancelReason::TargetQuit => {
                        // Ruling 6: let THIS owner decide with its own live
                        // bindings (`maybe_quit()`). Under `let`-bound
                        // `inhibit-quit`, no quit is signaled, the `C-g` press
                        // stays preserved, and we retry with `defer_quit = true`;
                        // when `inhibit-quit` is nil, keep `defer_quit = false`
                        // so a second `C-g` still interrupts the retried call.
                        self.maybe_quit()?;
                        if let Some(req) = recovered {
                            pending = req;
                            defer_quit = self.is_inhibit_quit_live();
                            continue;
                        }
                        return Err(signal(LispCondition::Quit, vec![]));
                    }
                    CancelReason::OwnerEnded => {
                        return Err(signal(
                            LispCondition::Error,
                            vec![Value::string("Host request interrupted: owner ended")],
                        ));
                    }
                    CancelReason::SessionClosing => {
                        return Err(signal(
                            LispCondition::Error,
                            vec![Value::string("Host request interrupted: session closing")],
                        ));
                    }
                },
            }
        }
    }

    /// Route the host half of a host-affine frontend event (S3b.1 class 8).
    #[cold]
    pub(crate) fn green_host_display_event(
        &mut self,
        request: crate::host_effect::display_event::DisplayEventRequest,
    ) -> Result<crate::host_effect::display_event::DisplayEventReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::DisplayEventRequest(request),
            "Display host is closed; the display event was kept for the next reader",
        )? {
            OwnedNativeData::DisplayEventReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "display-event reply does not match its request",
            )),
        }
    }

    /// Route a font catalog query (S3b.1 class 1).
    #[cold]
    pub(crate) fn green_host_font(
        &mut self,
        request: crate::host_effect::font_host::FontHostRequest,
    ) -> Result<crate::host_effect::font_host::FontHostReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::FontHostRequest(request),
            "Display host is closed",
        )? {
            OwnedNativeData::FontHostReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "font host reply does not match its request",
            )),
        }
    }

    /// Route a GUI frame native-window change (S3b.1 class 2).
    #[cold]
    pub(crate) fn green_host_frame(
        &mut self,
        request: crate::host_effect::frame_host::FrameHostRequest,
    ) -> Result<crate::host_effect::frame_host::FrameHostReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::FrameHostRequest(request),
            "Display host is closed",
        )? {
            OwnedNativeData::FrameHostReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "frame host reply does not match its request",
            )),
        }
    }

    /// Route a platform resource or macOS AppKit call (S3b.1 class 6).
    #[cold]
    pub(crate) fn green_host_platform(
        &mut self,
        request: crate::host_effect::platform_host::PlatformHostRequest,
    ) -> Result<crate::host_effect::platform_host::PlatformHostReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::PlatformHostRequest(request),
            "Display host is closed",
        )? {
            OwnedNativeData::PlatformHostReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "platform host reply does not match its request",
            )),
        }
    }

    /// Route an image host query or cache operation (S3b.1 class 4).
    #[cold]
    pub(crate) fn green_host_image(
        &mut self,
        request: crate::host_effect::image_host::ImageHostRequest,
    ) -> Result<crate::host_effect::image_host::ImageHostReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::ImageHostRequest(request),
            "Display host is closed",
        )? {
            OwnedNativeData::ImageHostReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "image host reply does not match its request",
            )),
        }
    }

    /// Route a popup, dialog, or tooltip host call (S3b.1 class 5).
    #[cold]
    pub(crate) fn green_host_popup(
        &mut self,
        request: crate::host_effect::popup_host::PopupHostRequest,
    ) -> Result<crate::host_effect::popup_host::PopupHostReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::PopupHostRequest(request),
            "Display host is closed",
        )? {
            OwnedNativeData::PopupHostReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "popup host reply does not match its request",
            )),
        }
    }

    /// Route a webkit xwidget host call (S3b.1 xwidget follow-up).
    #[cold]
    pub(crate) fn green_host_xwidget(
        &mut self,
        request: crate::host_effect::xwidget_host::XwidgetHostRequest,
    ) -> Result<crate::host_effect::xwidget_host::XwidgetHostReply, Flow> {
        match self.green_host_typed(
            OwnedNativeData::XwidgetHostRequest(request),
            "Display host is closed",
        )? {
            OwnedNativeData::XwidgetHostReply(reply) => Ok(reply),
            _ => Err(selection_internal_error(
                "xwidget host reply does not match its request",
            )),
        }
    }

    /// Route one closed main-Context job (S3b.3 + Step 11 P4) from either a
    /// hosted parallel owner (`HostRouteTier::RoutedParallel`) or a non-main
    /// Green Baton worker to main. Main executes it AFTER restoring its owner
    /// (`&mut Context`) at its next restorable park turn, settles the requester,
    /// and re-parks for its original wait.
    ///
    /// `decode` runs BEFORE the job's root slot is retired, so any
    /// `RootedMainJobResult` value can be read onto the requester's live stack
    /// without an unrooted window.
    #[cold]
    pub(crate) fn green_main_job_with<T>(
        &mut self,
        request: crate::host_effect::contracts::MainJobRequest,
        decode: impl FnOnce(
            &MainJobResultReader<'_>,
            &crate::host_effect::contracts::MainJobReply,
        ) -> Result<T, Flow>,
    ) -> Result<T, Flow> {
        if self.uses_parallel_host_route() {
            return self.parallel_main_job_with(request, decode);
        }
        enum MainJobTerminal<T> {
            Decoded {
                result: Result<T, Flow>,
                quit_after: bool,
            },
            HostClosed {
                quit_after: bool,
            },
            Interrupted {
                reason: CancelReason,
                quit_after: bool,
            },
        }

        // SAFETY: no Lisp value crosses in the request; this owner holds the
        // Baton and the sole mutator, and the extent publishes no roots.
        let call = match unsafe { self.green_prepare_host_call(&[]) } {
            Ok(call) => call,
            Err(error) => {
                tracing::error!(?error, "main-Context job was not prepared");
                return Err(signal(
                    LispCondition::Error,
                    vec![Value::string(error.to_string())],
                ));
            }
        };
        let key = call.key();
        let turn = self.green_host_call_turn(
            call,
            OwnedNativeData::MainJobRequest(request),
            move |owner, settlement| {
                // Signal raise-point note (N4): `MainJobRequest` defers live-owner
                // cancellations (`TargetQuit`, `TargetSignal`). When main ran the
                // job and settled `CompletedAfterCancellation`, `TargetQuit` arms
                // `quit-flag = t` and returns the decoded reply, while
                // `TargetSignal` returns the decoded reply with the requester's
                // pending signal still armed in `self.threads` so caller post-hop
                // cleanup/state installation finishes before the next yield/wait
                // raises it (unlike an interrupted cancellable host call, which
                // raises immediately on return).
                let (outcome, quit_after) = match settlement {
                    NativeSettlement::Completed(outcome) => (outcome, false),
                    NativeSettlement::CompletedAfterCancellation {
                        outcome,
                        cancellation,
                    } => {
                        let quit_after = match cancellation {
                            CancelReason::TargetQuit => true,
                            CancelReason::TargetSignal
                            | CancelReason::OwnerEnded
                            | CancelReason::SessionClosing => false,
                        };
                        (outcome, quit_after)
                    }
                };
                match outcome {
                    NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::MainJobReply(
                        reply,
                    ))) => {
                        let reader = MainJobResultReader {
                            kind: MainJobResultReaderKind::Baton(owner),
                            key,
                        };
                        Ok(MainJobTerminal::Decoded {
                            result: decode(&reader, reply),
                            quit_after,
                        })
                    }
                    NativeOutcome::HostClosed => Ok(MainJobTerminal::HostClosed { quit_after }),
                    NativeOutcome::Interrupted(reason) => Ok(MainJobTerminal::Interrupted {
                        reason: *reason,
                        quit_after,
                    }),
                    NativeOutcome::Reply(_) => Err(selection_internal_error(
                        "main-Context job reply does not match its request",
                    )),
                }
            },
        )?;
        match turn {
            HostOwnerTurn::Final(MainJobTerminal::Decoded { result, quit_after }) => {
                if quit_after {
                    self.set_quit_flag_raw_value(Value::T);
                }
                result
            }
            HostOwnerTurn::Final(MainJobTerminal::HostClosed { quit_after }) => {
                if quit_after {
                    self.set_quit_flag_raw_value(Value::T);
                }
                Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Main-Context job refused: host is closed")],
                ))
            }
            HostOwnerTurn::Final(MainJobTerminal::Interrupted { reason, quit_after }) => {
                if quit_after && reason != CancelReason::TargetQuit {
                    self.set_quit_flag_raw_value(Value::T);
                }
                match reason {
                    CancelReason::TargetSignal => {
                        let key = self.green_key().expect("a routed owner is seated");
                        self.green_raise_pending_signal(key)?;
                        Err(selection_internal_error(
                            "target signal vanished before its delivery point",
                        ))
                    }
                    CancelReason::TargetQuit => Err(signal(LispCondition::Quit, vec![])),
                    CancelReason::OwnerEnded => Err(signal(
                        LispCondition::Error,
                        vec![Value::string("Main-Context job interrupted: owner ended")],
                    )),
                    CancelReason::SessionClosing => Err(signal(
                        LispCondition::Error,
                        vec![Value::string(
                            "Main-Context job interrupted: session closing",
                        )],
                    )),
                }
            }
            HostOwnerTurn::NeedOwner(_) => {
                tracing::error!("a main-Context job produced an owner step");
                std::process::abort()
            }
        }
    }

    /// Execute one closed main-Context job (`MainJobRequest`) from a hosted
    /// parallel owner (`SerialTurn`) through `Control`'s `Send`
    /// `HostRootRecords` + `ParkWait::Host(key)` (`Step 11 P4`,
    /// `PVM-ARCHITECTURE` r7 §4.1(3) & §5.1).
    ///
    /// Releases `SerialTurn` (zero L1 hold) while parked in `NativeStopped`,
    /// decodes any `RootedMainJobResult` OUTSIDE `Control::state()` lock before
    /// retiring `RootBatchLease`s, and honors `TargetQuit` deferral (`quit-flag = t`)
    /// even when `decode` returns `Err` (N3).
    #[cold]
    fn parallel_main_job_with<T>(
        &mut self,
        request: crate::host_effect::contracts::MainJobRequest,
        decode: impl FnOnce(
            &MainJobResultReader<'_>,
            &crate::host_effect::contracts::MainJobReply,
        ) -> Result<T, Flow>,
    ) -> Result<T, Flow> {
        let host_closed = "Main-Context job refused: host is closed";
        let mut req = OwnedNativeData::MainJobRequest(request);
        let mut defer_quit = false;
        let (owner_key, key, settlement, leases, registered) = loop {
            let (owner_key, key, settlement, leases, registered, recovered) =
                self.parallel_host_submit_and_settle("main-job", req, defer_quit, host_closed)?;
            if matches!(
                settlement,
                NativeSettlement::Completed(NativeOutcome::Interrupted(CancelReason::TargetQuit))
            ) {
                self.retire_parallel_host_leases(leases);
                // Ruling 6: pre-dispatch quit cancel does NOT consume the press;
                // decide with this owner's own live `inhibit-quit` binding.
                self.maybe_quit()?;
                if let Some(recovered_req) = recovered {
                    req = recovered_req;
                    defer_quit = self.is_inhibit_quit_live();
                    continue;
                }
                return Err(signal(LispCondition::Quit, vec![]));
            }
            break (owner_key, key, settlement, leases, registered);
        };
        // Step 4: decode outside `Control::state()` lock while `leases` keep
        // every registered `TaggedValue` rooted in `TransportRootTable`, then
        // retire `leases` cleanly (zero GC, zero lock).
        let (outcome, quit_after) = match &settlement {
            NativeSettlement::Completed(outcome) => (outcome, false),
            NativeSettlement::CompletedAfterCancellation {
                outcome,
                cancellation,
            } => (outcome, matches!(cancellation, CancelReason::TargetQuit)),
        };
        let decoded = match outcome {
            NativeOutcome::Reply(NativeReply::Returned(OwnedNativeData::MainJobReply(reply))) => {
                let reader = MainJobResultReader {
                    kind: MainJobResultReaderKind::Parallel {
                        heap: &self.tagged_heap,
                        roots: &leases,
                        registered: &registered,
                    },
                    key,
                };
                decode(&reader, reply)
            }
            NativeOutcome::HostClosed => Err(signal(
                LispCondition::Error,
                vec![Value::string(host_closed)],
            )),
            NativeOutcome::Interrupted(reason) => match reason {
                CancelReason::TargetSignal => {
                    self.retire_parallel_host_leases(leases);
                    if quit_after {
                        self.promote_deferred_target_quit();
                    }
                    self.green_raise_pending_signal(owner_key)?;
                    return Err(selection_internal_error(
                        "target signal vanished before its delivery point",
                    ));
                }
                CancelReason::TargetQuit => Err(signal(LispCondition::Quit, vec![])),
                CancelReason::OwnerEnded => Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Main-Context job interrupted: owner ended")],
                )),
                CancelReason::SessionClosing => Err(signal(
                    LispCondition::Error,
                    vec![Value::string(
                        "Main-Context job interrupted: session closing",
                    )],
                )),
            },
            NativeOutcome::Reply(_) => Err(selection_internal_error(
                "main-Context job reply does not match its request",
            )),
        };
        self.retire_parallel_host_leases(leases);
        if quit_after {
            self.promote_deferred_target_quit();
        }
        decoded
    }

    fn green_park_impl<R>(
        &mut self,
        request: ParkRequest,
        consume: impl FnOnce(ParkCompletion<'_>) -> Result<R, Flow>,
    ) -> Result<R, Flow> {
        enum ParkDispatch {
            Initial(ParkRequest),
            ReturnMainJob(host_service::MainJobCompletion),
        }

        let Some(seat) = self.green_seat() else {
            return match request {
                ParkRequest::Ordinary(_) | ParkRequest::IdleWindow(_) => {
                    consume(ParkCompletion::Ordinary)
                }
                ParkRequest::Host { .. }
                | ParkRequest::HostContinue(_)
                | ParkRequest::MainNative { .. } => Err(signal(
                    LispCondition::Error,
                    vec![Value::string("Host request requires a Green owner")],
                )),
            };
        };
        let key = seat.key;
        let control = Arc::clone(&seat.control);
        if let Some(refusal) = switch_refusal(self) {
            self.abandon_unpublished_park_request(request)?;
            return Err(signal("error", vec![Value::string(refusal)]));
        }
        let mut dispatch = ParkDispatch::Initial(request);
        let mut host_resume: Option<host_service::HostResume> = None;
        let mut native_resume: Option<
            std::io::Result<crate::host_effect::wake::ControlWakeOutcome>,
        > = None;
        let mut verdict: Option<DeadlockVerdict> = None;
        loop {
            let is_era_park = self
                .green_seat()
                .expect("seated above")
                .baton_ref()
                .is_some_and(TurnRight::is_era);
            // A failed retirement kept the restored owner's lease in the World.
            // Finish that obligation before publishing another census for this key.
            // Inside an open era, use the Q2 non-marking phase guard without
            // `drain_to_quiescent` and close open bump-allocation regions so
            // stopped collections or era exit never see `OpenRegion`.
            macro_rules! abort_main_job_repark {
                ($completion:expr) => {{
                    let baton = self
                        .green_seat()
                        .expect("restored main holds the Baton")
                        .take_baton()
                        .expect("restored main holds the Baton");
                    match $completion {
                        host_service::MainJobCompletion::Baton(slice) => {
                            control.abort_serving_main_job(slice, &baton);
                        }
                        host_service::MainJobCompletion::Parallel(job_key) => {
                            control.abort_serving_parallel_main_job(job_key, &baton);
                        }
                    }
                    if let Some(resume) = host_resume.take() {
                        host_service::abort_pending_owner_resume(self, &baton, resume);
                    }
                    self.green_seat()
                        .expect("restored main holds the Baton")
                        .install_baton(baton);
                }};
            }
            if is_era_park {
                self.try_retire_world_seat_parked_roots(key);
                self.tagged_heap.close_alloc_regions();
            } else if let Err(error) = self.finish_retained_parked_roots(key) {
                match dispatch {
                    ParkDispatch::Initial(req) => {
                        self.abandon_unpublished_park_request(req)?;
                    }
                    ParkDispatch::ReturnMainJob(slice) => {
                        abort_main_job_repark!(slice);
                    }
                }
                return Err(error);
            }
            // Capture exact sources before any binding exchange. Operand roots
            // are copied below from trace_roots' jit_window on this owner only.
            // G6 B.6 invariant: stay QSBR-pinned across `ParkedJit::prepare_reusing`,
            // `park_owner()`, `collect_parked_roots()`, `stow_owner_state`,
            // `stow_carried_state`, and `publish_parked_roots*`; suspend to
            // `EPOCH_INACTIVE (0)` only AFTER root census and stow complete.
            #[cfg(feature = "jit")]
            let parked_jit = {
                let mut scratch = std::mem::take(
                    &mut self.green_seat().expect("seated above").parked_jit_scratch,
                );
                let prepared = crate::emacs_core::jit::green_owner::ParkedJit::prepare_reusing(
                    self,
                    &mut scratch,
                );
                self.green_seat().expect("seated above").parked_jit_scratch = scratch;
                match prepared {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        match dispatch {
                            ParkDispatch::Initial(req) => {
                                self.abandon_unpublished_park_request(req)?;
                            }
                            ParkDispatch::ReturnMainJob(slice) => {
                                abort_main_job_repark!(slice);
                            }
                        }
                        return Err(signal("error", vec![Value::string(error.to_string())]));
                    }
                }
            };
            let parked = self.park_owner();
            #[allow(unused_mut)]
            let mut roots = self.collect_parked_roots();
            #[cfg(feature = "jit")]
            roots.extend_from_slice(parked_jit.roots());
            macro_rules! cancel_park {
                ($error:expr) => {{
                    self.return_parked_root_buffer(roots);
                    #[cfg(feature = "jit")]
                    parked_jit.return_scratch(
                        &mut self.green_seat().expect("seated above").parked_jit_scratch,
                    );
                    self.resume_owner(parked);
                    match dispatch {
                        ParkDispatch::Initial(req) => {
                            self.abandon_unpublished_park_request(req)?;
                        }
                        ParkDispatch::ReturnMainJob(slice) => {
                            abort_main_job_repark!(slice);
                        }
                    }
                    return Err(signal("error", vec![Value::string($error.to_string())]));
                }};
            }
            let prepared = self
                .green_seat()
                .expect("seated above")
                .parked_root_batch
                .take();
            let prepared = match prepared {
                Some(mut prepared) => match prepared.ensure_capacity(roots.len()) {
                    Ok(()) => Ok(prepared),
                    Err(error) => {
                        self.green_seat().expect("seated above").parked_root_batch = Some(prepared);
                        Err(error)
                    }
                },
                None => self
                    .owner
                    .slab_mut()
                    .and_then(|slab| slab.green_seat_mut())
                    .and_then(|seat| seat.baton_ref())
                    .expect("the running thread holds the Baton")
                    .prepare_parked_batch(&self.tagged_heap, roots.len()),
            };
            let prepared = match prepared {
                Ok(prepared) => prepared,
                Err(error) => cancel_park!(error),
            };
            // SAFETY: this is the original sole mutator, holding the Baton and
            // its marking exclusion after park_owner completed. The census was
            // copied from this heap's live roots; no GC, Lisp or handoff occurs
            // between its collection, finalization and publication.
            let finalized = match unsafe { prepared.finalize(&roots) } {
                Ok(finalized) => finalized,
                Err(failure) => {
                    let (prepared, error) = failure.into_parts();
                    self.green_seat().expect("seated above").parked_root_batch = Some(prepared);
                    cancel_park!(error);
                }
            };
            let publication = match finalized.publish_finalized_root_batch() {
                Ok(publication) => publication,
                Err(failure) => {
                    let (finalized, error) = failure.into_parts();
                    drop(finalized);
                    cancel_park!(error);
                }
            };
            // The immutable typed publication now owns the census. Native scratch
            // can be cleared and retained before another owner receives the Baton.
            self.return_parked_root_buffer(roots);
            let seat = self.green_seat().expect("seated above");
            let mut baton = seat
                .take_baton()
                .expect("the running thread holds the Baton");
            let mut receiver = seat.receiver.take().expect("a seat keeps its channel");
            // The thread record keeps what another thread may read or change
            // while this one is parked: its current buffer and its errors.
            let current = self.edit.buffers.current_buffer_id();
            self.threads.set_thread_current_buffer(key.id(), current);
            if let Some(runtime) = baton.green_runtime().as_ref() {
                runtime.outgoing_constant_error.set(
                    self.failed_constant_owner_binding(true)
                        .map(|symbol| (key, symbol)),
                );
            }
            let parked_era_tls = baton.is_era();
            let parked_native_jit = Self::current_parked_native_jit_state();
            {
                let era_stow_guard = parked_era_tls.then(|| {
                    crate::emacs_core::eval::AbortOnUnwind::arm(
                        "era-park",
                        ERA_TRANSITION_ABORT_REASON,
                    )
                });
                stow_owner_state(self, &baton);
                stow_carried_state(&baton);
                if parked_era_tls {
                    self.publish_parked_roots_retaining(
                        &baton,
                        key,
                        publication,
                        parked_native_jit,
                    );
                    // SAFETY: owner state and carried World state are stowed above and no
                    // TLS heap loan is live; the prologue resets carrier TLS before reuse.
                    unsafe { super::carrier_tls::park_carrier_tls() };
                    let proof =
                        super::super::parallel_entry::world_seat::prove_stowed_for_era_switch(self);
                    baton.set_stowed_for_return(proof);
                } else {
                    self.publish_parked_roots(&baton, key, publication, parked_native_jit);
                }
                if let Some(guard) = era_stow_guard {
                    guard.disarm();
                }
            }
            // All World/registry borrows and root census/stow have ended before
            // the unique Baton moves. Transition Main / parked Green Context to
            // `EPOCH_INACTIVE (0)` (or unregister parked Baton worker) here,
            // right before entering the blocking park / pre-8c WS-ticket yield
            // (G6 F6 + B.6).
            let saved_reclaim_pin = self.suspend_reclaim_for_green_park(key.id() == 0);
            self.assert_reclaim_inactive_for_park("green_park_impl");
            let wake = match dispatch {
                ParkDispatch::Initial(request) => {
                    let (outcome, initial_host_resume, initial_native_resume) = match request {
                        ParkRequest::Ordinary(wait) => (
                            control.transfer(key, wait, baton, receiver.as_channel()),
                            None,
                            None,
                        ),
                        ParkRequest::IdleWindow(window) => (
                            control.transfer_era_idle_window(
                                key,
                                baton,
                                receiver.as_channel(),
                                window,
                            ),
                            None,
                            None,
                        ),
                        ParkRequest::MainNative { mut wait, wait_end } => {
                            let mut handoff = MainNativeHandoff {
                                control: &control,
                                receiver: &mut receiver,
                                wait_end,
                                authority: MainWaitAuthority::Held(baton),
                                host: self.display_host.as_mut().map(|host| {
                                    &mut **host
                                        as &mut dyn crate::emacs_core::eval::protocol::DisplayHost
                                }),
                                pending_main_job: None,
                            };
                            let result = wait.wait_with(&mut handoff);
                            let (baton, main_job) = handoff.into_baton_and_main_job();
                            let wake = match main_job {
                                Some((job_key, tier)) => Wake::MainJob {
                                    key: job_key,
                                    tier,
                                    baton,
                                },
                                None => Wake::Resume(baton),
                            };
                            (Ok(wake), None, Some(result))
                        }
                        ParkRequest::Host { call, native } => {
                            let (wake, resume) = host_service::dispatch_host(
                                call,
                                native,
                                baton,
                                &control,
                                receiver.as_channel(),
                            );
                            (Ok(wake), Some(resume), None)
                        }
                        ParkRequest::HostContinue(parent) => {
                            let wake = host_service::resume_owner_step(
                                parent,
                                baton,
                                &control,
                                receiver.as_channel(),
                            );
                            (
                                Ok(wake),
                                Some(host_service::HostResume::Actor(parent)),
                                None,
                            )
                        }
                    };
                    host_resume = initial_host_resume;
                    native_resume = initial_native_resume;
                    match outcome {
                        Ok(wake) => wake,
                        Err(Handoff::NoRunnable { baton, verdict: v }) => {
                            verdict = Some(v);
                            Wake::Resume(baton)
                        }
                    }
                }
                ParkDispatch::ReturnMainJob(completion) => {
                    let returned = match completion {
                        host_service::MainJobCompletion::Baton(slice) => {
                            control.return_from_service(slice, baton)
                        }
                        host_service::MainJobCompletion::Parallel(job_key) => Ok(control
                            .return_from_parallel_main_job(job_key, baton, receiver.as_channel())),
                    };
                    match returned {
                        Ok(ServiceReturn::ResumeMain(baton)) => Wake::Resume(baton),
                        Ok(ServiceReturn::ResumeMainJob {
                            key: job_key,
                            tier,
                            baton,
                        }) => Wake::MainJob {
                            key: job_key,
                            tier,
                            baton,
                        },
                        Ok(ServiceReturn::ResumeOwnerStep { key: parent, baton }) => {
                            Wake::OwnerStep { key: parent, baton }
                        }
                        Ok(ServiceReturn::WakeNext(wake)) => wake,
                        Ok(ServiceReturn::Sent) => match receiver.as_channel().recv() {
                            Ok(wake) => wake,
                            Err(_) => std::process::abort(),
                        },
                        Err(refusal) => {
                            tracing::error!(
                                ?refusal.reason,
                                "main-Context job lost its scheduler reservation"
                            );
                            std::process::abort();
                        }
                    }
                }
            };
            // A service turn must not restore main's Lisp continuation, JIT pins,
            // bindings or TLS, or consume its original semantic Wait.
            let mut host = self
                .display_host
                .as_mut()
                .map(|host| &mut **host as &mut dyn crate::emacs_core::eval::protocol::DisplayHost);
            let RestoringTurn {
                mut baton,
                disposition,
            } = receive_owner_turn(key, wake, &control, &mut receiver, &mut host);
            // Re-pin Main or re-register resumed Green Baton worker (`fence(SeqCst)`)
            // BEFORE restoring carrier state or loading any reclaimable backing pointer.
            self.resume_reclaim_after_green_park(saved_reclaim_pin);
            // If Main's deadlock verdict arrived on a plain `Wake::Resume`
            // inside `receive_owner_turn` (after serving a `ServiceTurn`) or
            // across `ParkDispatch::ReturnMainJob` (neither of which returns
            // through `Control::transfer`), claim it here before restoring.
            if matches!(disposition, OwnerRestore::Ordinary)
                && verdict.is_none()
                && key == ThreadKey::Main
                && let Some(v) = control.take_main_deadlock()
            {
                verdict = Some(v);
            }
            let resumed_era = parked_era_tls || baton.is_era();
            let (exit, case_table_changed, moved, case_table) = {
                let era_resume_guard = resumed_era.then(|| {
                    crate::emacs_core::eval::AbortOnUnwind::arm(
                        "era-resume",
                        ERA_TRANSITION_ABORT_REASON,
                    )
                });
                if resumed_era {
                    baton.clear_stowed_for_return();
                    if !parked_era_tls {
                        // This Baton worker parked before the parallel era opened
                        // (Solo mode), so `park_carrier_tls` did not run on the way
                        // out. Park its stale pre-era carrier TLS now while holding
                        // the exclusive `TurnRight::Era` before unstowing so
                        // `reset_carrier_tls_for_resume` observes its parked-TLS
                        // precondition cleanly (E7-P.2 D2 pre-era Baton survival).
                        //
                        // SAFETY: this carrier currently holds the exclusive
                        // `TurnRight::Era`, World carriers are still stowed, and no
                        // Lisp/GC/heap loan is live on this OS thread yet.
                        unsafe { super::carrier_tls::park_carrier_tls() };
                    }
                    match self.reset_carrier_tls_for_resume() {
                        super::CarrierTlsResume::GreenReinstalled => {}
                        super::CarrierTlsResume::SimNeedsInstall(cleared) => {
                            // An era resume always has a Green runtime; the proof
                            // cannot be satisfied here, so surface the invariant
                            // and let the fence's unwinding guard take the drop.
                            debug_assert!(
                                false,
                                "green_park_impl era-resume requires a GreenRuntime"
                            );
                            drop(cleared);
                        }
                    }
                }
                // Only the returning continuation refreshes its private dispatch
                // header from canonical cells. A peer's function write updates its own
                // header, so comparing our stale header would miss that redefinition.
                self.obarray.refresh_admission();
                // Invalidate shared leaf slots before dispatch or owner mirror work,
                // and restore old-source pins while the immutable batch still roots them.
                #[cfg(feature = "jit")]
                {
                    let mut scratch = std::mem::take(
                        &mut self.green_seat().expect("seated above").parked_jit_scratch,
                    );
                    let resumed = parked_jit.resume_reusing(self, &mut scratch);
                    self.green_seat().expect("seated above").parked_jit_scratch = scratch;
                    resumed.expect("the original owner resumes in its own heap");
                }
                unstow_carried_state(&baton);
                unstow_owner_state(self, &baton);
                let changed_owner = self.threads.current_thread_id() != key.id();
                let outgoing_error = baton
                    .green_runtime()
                    .as_ref()
                    .and_then(|runtime| runtime.outgoing_constant_error.take())
                    .filter(|(previous, _)| *previous != key)
                    .map(|(_, symbol)| symbol);
                let returning_error = changed_owner
                    .then(|| self.failed_constant_owner_binding(false))
                    .flatten();
                self.threads.enter_thread(key.id());
                let (exit, case_table) = baton
                    .green_runtime()
                    .as_ref()
                    .map(|runtime| {
                        (
                            runtime.exit_for(key, &control),
                            runtime.standard_case_table.get(),
                        )
                    })
                    .unwrap_or((None, self.cached_standard_case_table));
                let seat = self.green_seat().expect("seated above");
                seat.receiver = Some(receiver);
                // GNU enters this owner before unbinding the previous one. Its
                // failure wins over this owner's own rebind, and condition-wait
                // still retakes its mutex before either error is delivered.
                if let Some(symbol) = outgoing_error.or(returning_error) {
                    self.green_defer_binding_resume_error(symbol);
                }
                // GNU `post_acquire_global_lock` sets the thread's buffer again: a
                // thread that killed it moved this one to another, which the
                // owner's mirrors must read from as they come back.
                let moved = self
                    .threads
                    .thread_current_buffer(key.id())
                    .filter(|buffer| {
                        current != Some(*buffer) && self.edit.buffers.get(*buffer).is_some()
                    });
                if let Some(buffer) = moved {
                    let _ = self.edit.buffers.switch_current_unrecorded(buffer);
                }
                let case_table_changed =
                    case_table.map(Value::bits) != self.cached_standard_case_table.map(Value::bits);
                self.cached_standard_case_table = case_table;
                self.resume_owner(parked);
                if let Some(guard) = era_resume_guard {
                    guard.disarm();
                }
                (exit, case_table_changed, moved, case_table)
            };
            if case_table_changed {
                neovm_text::emacs_core::casetab::activate_casetab_thread_locals(case_table);
            }
            if moved.is_some() {
                let _ = self.sync_current_buffer_runtime_state();
            }
            // Another thread may have edited strings in place or changed the
            // syntax tables these caches answer from.
            neovm_value::string_pos_cache::reset_string_pos_cache();
            neovm_text::emacs_core::regex::reset_regex_thread_locals();
            // S3b.3 §2.2 drain point: run a queued MainJob AFTER restoring
            // main's owner and retiring main's parked roots, BEFORE consuming
            // the original park's completion, then settle the worker and
            // re-park main for its original wait.
            if let OwnerRestore::MainJob { key: job_key, tier } = disposition {
                let seat = self.green_seat().expect("restored owner is seated");
                debug_assert!(
                    !seat.is_unbridged_world_seat(),
                    "resuming Green owner must not hold stale UnbridgedWorldSeat"
                );
                seat.install_baton(baton);
                self.with_green_runtime(|runtime| {
                    runtime.parked.borrow_mut().clear_owner_native_jit(&key);
                });
                let retirement = if resumed_era {
                    self.try_retire_world_seat_parked_roots(key);
                    Ok(())
                } else {
                    self.retire_parked_roots(key)
                };
                if let Some(request) = exit {
                    host_service::abort_claimed_main_job(
                        self,
                        job_key,
                        tier,
                        host_service::MainJobAbortReason::SessionClosing,
                    );
                    // F5 / N1 / N2: clean up any pending local host_resume
                    // (terminal Refused or unfinished Actor) before shutdown.
                    if let Some(resume) = host_resume.take() {
                        let baton = self
                            .green_seat()
                            .expect("restored owner holds the Baton")
                            .take_baton()
                            .expect("restored owner holds the Baton");
                        host_service::abort_pending_owner_resume(self, &baton, resume);
                        self.green_seat()
                            .expect("restored owner holds the Baton")
                            .install_baton(baton);
                    }
                    self.set_shutdown_request(Some(request));
                    self.command_loop.running = false;
                    return Err(Flow::shutdown(request));
                }
                if let Err(flow) = retirement {
                    host_service::abort_claimed_main_job(
                        self,
                        job_key,
                        tier,
                        host_service::MainJobAbortReason::RetirementFailed,
                    );
                    if let Some(resume) = host_resume.take() {
                        let baton = self
                            .green_seat()
                            .expect("restored owner holds the Baton")
                            .take_baton()
                            .expect("restored owner holds the Baton");
                        host_service::abort_pending_owner_resume(self, &baton, resume);
                        self.green_seat()
                            .expect("restored owner holds the Baton")
                            .install_baton(baton);
                    }
                    return Err(flow);
                }
                let slice = host_service::execute_restored_main_job(self, job_key, tier);
                dispatch = ParkDispatch::ReturnMainJob(slice);
                continue;
            }
            // Registered results/errors are decoded, acknowledged and retired on
            // this restored owner BEFORE its ordinary parked publication retires.
            let completion = match disposition {
                OwnerRestore::Intermediate(step) => {
                    // This is only a metadata return. The registered frame will be
                    // materialized after this complete restore and census retirement.
                    // Do not decode a terminal, acknowledge the parent, or raise a
                    // pending signal at an artificial owner/native hop.
                    consume(ParkCompletion::Intermediate(step))
                }
                OwnerRestore::Ordinary => match host_resume {
                    Some(resume) => host_service::finish_owner_reply(
                        self,
                        &baton,
                        resume,
                        |owner, settlement| consume(ParkCompletion::Host { owner, settlement }),
                    ),
                    None => match native_resume {
                        Some(result) => consume(ParkCompletion::MainNative(result)),
                        None => consume(ParkCompletion::Ordinary),
                    },
                },
                OwnerRestore::MainJob { .. } => unreachable!("handled above"),
            };
            {
                let seat = self.green_seat().expect("restored owner is seated");
                debug_assert!(
                    !seat.is_unbridged_world_seat(),
                    "resuming Green owner must not hold stale UnbridgedWorldSeat"
                );
                seat.install_baton(baton);
            }
            self.with_green_runtime(|runtime| {
                runtime.parked.borrow_mut().clear_owner_native_jit(&key);
            });
            let retirement = if resumed_era {
                self.try_retire_world_seat_parked_roots(key);
                Ok(())
            } else {
                self.retire_parked_roots(key)
            };
            if let Some(request) = exit {
                // The process exits: like GNU's `exit`, no cleanup form of this
                // thread runs on the way out.
                self.set_shutdown_request(Some(request));
                self.command_loop.running = false;
                return Err(Flow::shutdown(request));
            }
            retirement?;
            match verdict {
                Some(DeadlockVerdict::Blocked) => {
                    return Err(crate::emacs_core::threads::all_threads_blocked());
                }
                Some(DeadlockVerdict::IndexInconsistent(error)) => {
                    let message = format!(
                        "neomacs internal error: scheduler wait-index invariant violated: {error}"
                    );
                    // A handler may swallow the signal; the log keeps the
                    // maintenance bug visible. Cold path, so this costs nothing.
                    tracing::error!("{message}");
                    return Err(signal("error", vec![Value::string(message)]));
                }
                None => {}
            }
            return completion;
        }
    }

    /// [`Context::green_park`], then raise an error another thread signalled
    /// into this one (GNU `post_acquire_global_lock`).
    pub(crate) fn green_wait(&mut self, wait: Wait) -> Result<(), Flow> {
        let Some(key) = self.green_key() else {
            return Ok(());
        };
        self.green_park(wait)?;
        self.green_raise_pending_signal(key)
    }

    /// Preserve GNU's first failed rebind until the safe resume signal point.
    pub(crate) fn green_defer_binding_resume_error(&mut self, symbol: SymId) {
        if let Some(seat) = self.green_seat() {
            seat.binding_resume_error
                .get_or_insert(BindingResumeError::Constant(symbol));
        }
    }

    pub(crate) fn green_defer_forward_resume_error(
        &mut self,
        error: neovm_value::forward::ForwardStoreError,
        value: Value,
    ) {
        if let Some(seat) = self.green_seat() {
            seat.binding_resume_error
                .get_or_insert(BindingResumeError::Forward(error, value));
        }
    }

    /// Raise a failed rebind or an error another thread signalled into KEY.
    pub(crate) fn green_raise_pending_signal(&mut self, key: ThreadKey) -> Result<(), Flow> {
        #[cfg(any(test, feature = "test-support"))]
        if self
            .green_seat()
            .is_some_and(|seat| seat.control.take_owner_quit_for_test(key))
            && let Some(me) = self.threads.thread_handle(key.id())
        {
            self.threads
                .signal_thread_for_value(me, Value::cons(Value::symbol("quit"), Value::NIL));
        }
        if let Some(error) = self.green_seat().and_then(|seat| seat.binding_resume_error) {
            // Keep a forwarded offending value rooted in the seat while
            // constructing signal data, which may allocate a Lisp string.
            let flow = match error {
                BindingResumeError::Constant(symbol) => signal(
                    neovm_value::error::LispCondition::SettingConstant,
                    vec![Value::from_sym_id(symbol)],
                ),
                BindingResumeError::Forward(error, value) => {
                    super::super::forward_store_signal(error, value)
                }
            };
            self.green_seat()
                .expect("seated above")
                .binding_resume_error = None;
            return Err(flow);
        }
        match self.threads.take_pending_thread_signal(key.id()) {
            Some(flow) => Err(flow),
            None => Ok(()),
        }
    }

    /// GNU `thread_select`: how a wait of WAIT_TIME for input or a
    /// deadline shares the Baton.
    /// Every permitted blocking wait publishes and parks, even with no ready
    /// peer: GNU releases its global lock before select in that case too.
    /// The idle scheduler observes owned native readiness and the deadline.
    /// Outside Green, at zero timeout, or where switching is refused, the
    /// existing wait backend remains responsible for the block.
    #[doc(hidden)]
    pub fn green_select_switch(&mut self, wait_time: Duration) -> Result<SelectTurn, Flow> {
        self.green_select_switch_with_interest(
            wait_time,
            super::fd_wait_table::WaiterInterest::sleep_only(),
            None,
        )
    }

    /// Select-wait switch carrying the caller's exact descriptor interest for
    /// per-fd `FdWaitTable` claim-before-poll arbitration
    /// (`PARALLEL-IN-HOSTED-r6` §3.3).
    ///
    /// When `wait_release_guard` is `Some`, claims stay active across the
    /// post-select service/read pass and are released when `wait_release_guard`
    /// drops at `wait_reading_process_output` exit (GNU
    /// `wait_reading_process_output_unwind`, `src/process.c:5265-5269`).
    #[doc(hidden)]
    pub fn green_select_switch_with_interest(
        &mut self,
        wait_time: Duration,
        interest: super::fd_wait_table::WaiterInterest,
        wait_release_guard: Option<&mut WaitFdClaimReleaseGuard>,
    ) -> Result<SelectTurn, Flow> {
        if self.in_active_serial_turn() {
            return self.parallel_select_turn_with_interest(
                wait_time,
                interest,
                wait_release_guard,
            );
        }
        if self.green_seat().is_none() {
            return Ok(SelectTurn::Block(wait_time));
        }
        self.green_select_turn_with_interest(wait_time, interest, wait_release_guard)
    }

    /// Fan out an OS-signal / child-status wakeup observed by a `SelectTurn::Block`
    /// poller wait to parked targeted waiters (`#22572` M1).
    #[doc(hidden)]
    pub fn green_wake_selects_for_os_signal(&self) {
        if let Some(control) = self.green_control_if_started() {
            control.wake_selects_for_os_signal();
        }
    }

    /// Wake the Green owner (Baton `Wait::Select` OR parallel
    /// `Wait::ParallelSelect`) of Lisp thread NATIVE if it waits in a select.
    /// A wait of another thread saw output of a process locked to NATIVE
    /// and left it unread (GNU's per-thread select masks).  Without a Green
    /// runtime every waiter polls for itself, so there is nothing to wake.
    pub fn green_wake_select_owner(&mut self, native: u64) {
        if let Some(control) = self.green_control_if_started() {
            control.wake_select_owner(ThreadKey::from_id(native));
        }
    }

    /// Active terminal id for keyboard fd arbitration (`FdKey::Keyboard`).
    #[doc(hidden)]
    pub fn active_keyboard_terminal_id(&self) -> u64 {
        self.command_loop.keyboard.active_terminal_id()
    }

    /// Create the `WaitFdClaimReleaseGuard` for `wait_reading_process_output_inner`.
    ///
    /// Mirrors GNU `record_unwind_protect_int(wait_reading_process_output_unwind, ...)`
    /// (`src/process.c:5372-5373`): when nested inside an enclosing wait
    /// (`wait_reading_process_output_depth > 1`) under an active Green runtime,
    /// arm immediately so even a zero-timeout nested wait that exits on its
    /// first pass clears outer claims via `release_fd_wait` (`clear_waiting_thread_info`).
    /// For outermost waits (`depth <= 1`), start empty and arm only when
    /// `block_for_wait_request` actually claims descriptors (zero lock overhead
    /// on outermost first-pass polls).
    #[doc(hidden)]
    pub fn new_wait_fd_claim_release_guard(&self) -> WaitFdClaimReleaseGuard {
        let mut guard = WaitFdClaimReleaseGuard::empty();
        if self.wait_reading_process_output_depth > 1
            && let Some(control) = self.green_control_if_started()
        {
            let key = ThreadKey::from_id(self.threads.current_thread_id());
            guard.arm(control, key);
        }
        guard
    }

    /// Enter one level of `wait_reading_process_output` nesting on this
    /// `Context` and return a panic-safe RAII [`WaitReadingDepthGuard`] that
    /// decrements the depth on drop (normal exit, `Flow`, or unwind).
    #[doc(hidden)]
    #[inline]
    pub fn enter_wait_reading_process_output_depth(&mut self) -> WaitReadingDepthGuard<'_> {
        self.wait_reading_process_output_depth =
            self.wait_reading_process_output_depth.saturating_add(1);
        WaitReadingDepthGuard { ctx: self }
    }

    /// Claim `FdWaitTable` entries for a blocking native wait (`SelectTurn::Block`)
    /// and return a RAII guard that releases those claims on drop (unless handed
    /// off to an outer `WaitFdClaimReleaseGuard`).
    #[doc(hidden)]
    pub fn green_fd_wait_claim_for_block(
        &mut self,
        interest: super::fd_wait_table::WaiterInterest,
        wait_release_guard: Option<&mut WaitFdClaimReleaseGuard>,
    ) -> Option<FdWaitBlockGuard> {
        let control = self.green_control_if_started()?;
        let key = ThreadKey::from_id(self.threads.current_thread_id());
        let release_on_drop = if let Some(outer) = wait_release_guard {
            outer.arm(Arc::clone(&control), key);
            false
        } else {
            true
        };
        control.enter_fd_wait_block_mode(key);
        let outcome = control.claim_fd_wait(key, interest, &[]);
        Some(FdWaitBlockGuard {
            control,
            key,
            outcome,
            in_block_mode: true,
            release_on_drop,
        })
    }

    /// Single GNU `compute_input_wait_mask`-equivalent read-admission seam
    /// (`src/process.c:588-608, 5605-5610`).
    ///
    /// Returns:
    /// - `Ok(())` if the current thread is allowed to read `process_id`.
    /// - `Err(owner_id)` if `process_id` is excluded by `read_lock` OR
    ///   currently claimed by another waiter's `waiting_thread` in `FdWaitTable`.
    ///
    /// For `just_this_one_target == Some(process_id)`, `waiting_thread` is
    /// bypassed per GNU `src/process.c:5605-5610` (while `read_lock` still applies).
    #[doc(hidden)]
    pub fn process_read_admission(
        &self,
        process_id: neovm_value::heap_types::ProcessId,
        just_this_one_target: Option<neovm_value::heap_types::ProcessId>,
    ) -> Result<(), u64> {
        let reader = self.threads.current_thread_id();
        let lock_excluding_owner = self.processes.read_lock(process_id).excluding_owner(reader);
        // Single `Control.state` acquisition (closes `#22524` B2 and N4):
        // checks per-iteration `active_select_mask` (R1B2 in-flight select
        // bypass, dropped on later iterations after `set-process-thread`),
        // `lock_excluding_owner`, `just_this_one_target`, and other-waiter
        // `waiting_thread` claims atomically.
        if let Some(control) = self.green_control_if_started() {
            return control.fd_wait_read_admission(
                ThreadKey::from_id(reader),
                process_id,
                just_this_one_target,
                lock_excluding_owner,
            );
        }
        if let Some(lock_owner) = lock_excluding_owner {
            return Err(lock_owner);
        }
        Ok(())
    }

    /// Wake the existing parked claim holder of `process_id` iff it is parked
    /// in select AND its registered interest accepts `process_id`.
    #[doc(hidden)]
    pub fn green_fd_wait_wake_parked_claim_holder(
        &self,
        process_id: neovm_value::heap_types::ProcessId,
    ) {
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_wake_parked_claim_holder(process_id);
        }
    }

    /// Withhold `process_id` on the OS poller while another waiter's claim
    /// excludes the current reader, preventing `MainNative` / `pick_next`
    /// spinning until the claimer runs.
    #[doc(hidden)]
    pub fn green_fd_wait_withhold_claimed_process(
        &self,
        process_id: neovm_value::heap_types::ProcessId,
    ) {
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_withhold_claimed_process(process_id);
        }
    }

    /// Re-arm any scheduler-withheld process fds now admitted for the current thread.
    #[doc(hidden)]
    pub fn green_fd_wait_rearm_for_reader(&self) {
        if let Some(control) = self.green_control_if_started() {
            let reader = ThreadKey::from_id(self.threads.current_thread_id());
            control.fd_wait_rearm_for_reader(reader);
        }
    }

    /// Re-arm scheduler-withheld process fds ONLY within the current thread's
    /// active select mask, returning that mask for post-`SelectTurn::Switched`
    /// filtering (attested GNU Emacs 31.1 R1B1 / R1C).
    #[doc(hidden)]
    pub fn green_fd_wait_rearm_for_select_mask(
        &self,
        jto_target: Option<neovm_value::heap_types::ProcessId>,
    ) -> Vec<neovm_value::heap_types::ProcessId> {
        if let Some(control) = self.green_control_if_started() {
            let reader = ThreadKey::from_id(self.threads.current_thread_id());
            control.fd_wait_rearm_for_select_mask(reader, jto_target)
        } else {
            Vec::new()
        }
    }

    /// Clear latched `ready_pending` for a batch of process ids under ONE lock.
    #[doc(hidden)]
    pub fn green_fd_wait_clear_ready_pending_batch(
        &mut self,
        pids: &[neovm_value::heap_types::ProcessId],
    ) {
        if pids.is_empty() {
            return;
        }
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_clear_ready_pending_batch(pids);
        }
    }

    /// Synchronize a process's read lock in `FdWaitTable` (`set-process-thread`),
    /// matching attested GNU Emacs 31.1 `set_proc_thread` (no eviction, no wake).
    #[doc(hidden)]
    pub fn green_fd_wait_set_process_lock(
        &mut self,
        process_id: neovm_value::heap_types::ProcessId,
        lock: crate::emacs_core::eval::data::process_state::ProcessReadLock,
    ) {
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_set_process_lock(process_id, lock.to_fd_owner_lock());
        }
    }

    /// Release `FdWaitTable` claims and locks held by a dying thread, matching
    /// attested GNU Emacs 31.1 `update_processes_for_thread_death` (no wake).
    #[doc(hidden)]
    pub fn green_fd_wait_release_dying_thread(
        &mut self,
        dying_id: u64,
        unlocked_processes: &[neovm_value::heap_types::ProcessId],
    ) {
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_release_dying_thread(dying_id, unlocked_processes);
        }
    }

    /// Remove a deactivated/deleted process from `FdWaitTable` (GNU
    /// `deactivate_process`, `src/process.c:4837-4838`).
    #[doc(hidden)]
    pub fn green_fd_wait_remove_process(&mut self, process_id: neovm_value::heap_types::ProcessId) {
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_remove_process(process_id);
        }
    }

    /// Clear latched `ready_pending` on `fd` after direct drain.
    #[doc(hidden)]
    pub fn green_fd_wait_clear_ready_pending(&mut self, fd: super::fd_wait_table::FdKey) {
        if let Some(control) = self.green_control_if_started() {
            control.fd_wait_clear_ready_pending(fd);
        }
    }

    /// True iff ANOTHER thread currently holds `FdKey::Keyboard(terminal_id)`
    /// (e.g. Main parked in `read_char`), so this thread must not steal
    /// keyboard input from `terminal_id`.
    #[doc(hidden)]
    pub fn green_fd_wait_kbd_is_held_by_other(&self, terminal_id: u64) -> bool {
        let Some(control) = self.green_control_if_started() else {
            return false;
        };
        let key = ThreadKey::from_id(self.threads.current_thread_id());
        control.fd_wait_kbd_is_held_by_other(key, terminal_id)
    }

    /// GNU `kbd_is_ours()` (`src/process.c:697-708`): true iff the current
    /// thread currently holds `FdKey::Keyboard(terminal_id)`.
    #[doc(hidden)]
    pub fn green_fd_wait_kbd_is_owned_by(&self, terminal_id: u64) -> bool {
        let Some(control) = self.green_control_if_started() else {
            return true;
        };
        let key = ThreadKey::from_id(self.threads.current_thread_id());
        control.fd_wait_kbd_is_owned_by(key, terminal_id)
    }

    /// Install the one-shot test hook firing right before `FdWaitTable`
    /// publishes `waiting_thread` (`PARALLEL-IN-HOSTED-r6` §3.3, P2 row 4(f)).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn set_before_fd_wait_register_hook_for_test(
        &mut self,
        hook: Option<Box<dyn FnMut() + Send>>,
    ) {
        if let Some(control) = self.green_control_if_started() {
            control.set_before_fd_wait_register_hook_for_test(hook);
        }
    }

    /// Total `Wait::ParallelSelect` wakes recorded for a Lisp thread id in tests.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn green_parallel_select_wake_count_for_test(&self, thread_id: u64) -> usize {
        self.green_control_if_started()
            .map(|c| c.parallel_select_wake_count_for_test(ThreadKey::from_id(thread_id)))
            .unwrap_or(0)
    }

    /// Reset all `Wait::ParallelSelect` wake counters in tests.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn reset_green_parallel_select_wake_counts_for_test(&self) {
        if let Some(control) = self.green_control_if_started() {
            control.reset_parallel_select_wake_counts_for_test();
        }
    }

    /// Count of live process entries currently in `FdWaitTable` (Ruling 1 leak test).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn green_fd_wait_process_entry_count_for_test(&self) -> usize {
        self.green_control_if_started()
            .map(|c| c.fd_wait_process_entry_count_for_test())
            .unwrap_or(0)
    }

    /// Count of idle-scheduler OS-poller wait iterations in `pick_next` (Ruling 2 spin test).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn green_select_poll_iterations_for_test(&self) -> usize {
        self.green_control_if_started()
            .map(|c| c.select_poll_iterations_for_test())
            .unwrap_or(0)
    }

    /// Reset the `pick_next` OS-poller wait iteration counter for tests.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn reset_green_select_poll_iterations_for_test(&self) {
        if let Some(control) = self.green_control_if_started() {
            control.reset_select_poll_iterations_for_test();
        }
    }

    /// Whether any parallel owner is currently parked in `Wait::ParallelSelect`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn has_parked_parallel_select_for_test(&self) -> bool {
        self.green_control_if_started()
            .is_some_and(|c| c.parallel_select_state_for_test().0)
    }

    /// Count of transitions into `Wait::ParallelSelect` (Ruling 11 park proof).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn green_parallel_select_parks_for_test(&self) -> usize {
        self.green_control_if_started()
            .map(|c| c.parallel_select_parks_for_test())
            .unwrap_or(0)
    }

    /// Count of `MainNativeWaitEvent::PhysicalBlockEntered` transitions recorded
    /// by `MainNativeHandoff` and `PumpHandoff` (H1 / M2 spin tests).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn green_main_native_block_entries_for_test(&self) -> usize {
        self.green_control_if_started()
            .map(|c| {
                c.main_native_events_for_test()
                    .into_iter()
                    .filter(|ev| {
                        matches!(
                            ev,
                            super::scheduler::MainNativeWaitEvent::PhysicalBlockEntered
                        )
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// Test-only helper for M2 (`#22630`): install a delayed pending selection
    /// adapter on Main's `MainNativePump` so a worker's `(neomacs-clipboard-get)`
    /// parks Main inside `MainNativePump::run`'s native poller wait for `delay`.
    ///
    /// `on_enter` is bound to the delayed-selection request. It runs once on
    /// the pump thread, inside the physical block of a wait that still has
    /// that request pending (scheduler already released, `poll` not yet
    /// entered). An earlier pump wait does not take it. `None` stores nothing.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn green_install_delayed_selection_pump_for_test(
        &mut self,
        delay: std::time::Duration,
        on_enter: Option<Box<dyn FnOnce() + Send>>,
    ) {
        struct NoopPumpDisplayHost;
        impl crate::emacs_core::eval::protocol::DisplayHost for NoopPumpDisplayHost {
            fn realize_gui_frame(
                &mut self,
                _request: crate::emacs_core::eval::GuiFrameHostRequest,
            ) -> Result<(), String> {
                Ok(())
            }
            fn resize_gui_frame(
                &mut self,
                _request: crate::emacs_core::eval::GuiFrameHostRequest,
            ) -> Result<(), String> {
                Ok(())
            }
            fn set_clipboard_text(&mut self, _text: Option<&str>) -> Result<(), String> {
                Ok(())
            }
            fn clipboard_text(
                &mut self,
            ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
                Ok(None)
            }
            fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
                Ok(())
            }
            fn primary_selection_text(
                &mut self,
            ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
                Ok(None)
            }
            fn primary_selection_owner(
                &mut self,
            ) -> Result<neomacs_display_protocol::SelectionOwner, String> {
                Ok(neomacs_display_protocol::SelectionOwner::None)
            }
        }
        self.set_display_host(Box::new(NoopPumpDisplayHost));
        assert!(
            self.in_hosted_green_session(),
            "NoopPumpDisplayHost must activate hosted Green session"
        );
        let seat = self
            .green_seat()
            .expect("green_install_delayed_selection_pump_for_test requires started Green seat");
        assert_eq!(seat.key, ThreadKey::Main);
        let installed = seat
            .receiver
            .as_mut()
            .is_some_and(|receiver| receiver.install_delayed_selection_for_test(delay, on_enter));
        assert!(installed, "Main receiver must host MainNativePump");
    }

    /// Arm the next Main select park for one pending TCP connect.
    ///
    /// The scheduler tests that need this live above eval, and they must not
    /// name `Control` or the park types. The returned pieces are: a receiver
    /// that yields once Main is parked on this connect, the sender the peer
    /// uses after it has written, the callback's completion, and a wake that
    /// requests quit and wakes Main.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn arm_main_connect_select_park_for_test(
        &mut self,
        process: neovm_value::heap_types::ProcessId,
    ) -> (
        mpsc::Receiver<()>,
        mpsc::Sender<()>,
        mpsc::Receiver<Result<(), String>>,
        Box<dyn Fn() + Send>,
    ) {
        self.eval_str("(thread-join (make-thread (lambda () nil)))")
            .expect("seat the owned Green scheduler");
        let control = Arc::clone(&self.green_seat().expect("Green main seat").control);
        let (parked_tx, parked_rx) = mpsc::channel();
        let (ack_tx, ack_rx) = mpsc::channel();
        let (completed_tx, completed_rx) = mpsc::channel();
        let weak = Arc::downgrade(&control);
        let wake_weak = weak.clone();
        let wake: Box<dyn Fn() + Send> = Box::new(move || {
            if let Some(control) = wake_weak.upgrade() {
                control.signal_owner_quit_for_test(ThreadKey::Main);
            }
        });
        control.after_next_select_park_for_test(
            ThreadKey::Main,
            super::scheduler::SelectParkExpectation::MainConnectPending(process),
            move |witness| {
                let outcome = (|| {
                    if witness.owner() != ThreadKey::Main {
                        return Err("unexpected Main Select owner".to_string());
                    }
                    match witness.into_facts() {
                        super::scheduler::SelectParkFacts::MainConnectPending(pending)
                            if pending.process() == process => {}
                        super::scheduler::SelectParkFacts::MainConnectPending(_) => {
                            return Err("wrong pending-connect owner".to_string());
                        }
                        super::scheduler::SelectParkFacts::Ordinary => {
                            return Err("wrong Main Select phase".to_string());
                        }
                    }
                    parked_tx
                        .send(())
                        .map_err(|_| "Main Select witness receiver closed".to_string())?;
                    match ack_rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(()) => Ok(()),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            Err("real output write acknowledgement missing".to_string())
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            Err("real output writer disconnected".to_string())
                        }
                    }
                })();
                if outcome.is_err() {
                    match weak.upgrade() {
                        Some(control) => control.signal_owner_quit_for_test(ThreadKey::Main),
                        None => {
                            let _ = completed_tx
                                .send(Err("Main Select owner closed before failure cancellation"
                                    .to_string()));
                            return;
                        }
                    }
                }
                let _ = completed_tx.send(outcome);
            },
        );
        (parked_rx, ack_tx, completed_rx, wake)
    }

    /// Arm the next Main select park for an ordinary (no pending connect)
    /// park. Same channel contract as [`Self::arm_main_connect_select_park_for_test`];
    /// the witness must be an ordinary Main park, not a connect phase.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn arm_main_ordinary_select_park_for_test(
        &mut self,
    ) -> (
        mpsc::Receiver<()>,
        mpsc::Sender<()>,
        mpsc::Receiver<Result<(), String>>,
        Box<dyn Fn() + Send>,
    ) {
        self.eval_str("(thread-join (make-thread (lambda () nil)))")
            .expect("seat the owned Green scheduler");
        let control = Arc::clone(&self.green_seat().expect("Green main seat").control);
        let (parked_tx, parked_rx) = mpsc::channel();
        let (ack_tx, ack_rx) = mpsc::channel();
        let (completed_tx, completed_rx) = mpsc::channel();
        let weak = Arc::downgrade(&control);
        let wake_weak = weak.clone();
        let wake: Box<dyn Fn() + Send> = Box::new(move || {
            if let Some(control) = wake_weak.upgrade() {
                control.signal_owner_quit_for_test(ThreadKey::Main);
            }
        });
        control.after_next_select_park_for_test(
            ThreadKey::Main,
            super::scheduler::SelectParkExpectation::Ordinary,
            move |witness| {
                let outcome = (|| {
                    if witness.owner() != ThreadKey::Main {
                        return Err("unexpected Main Select owner".to_string());
                    }
                    match witness.into_facts() {
                        super::scheduler::SelectParkFacts::Ordinary => {}
                        super::scheduler::SelectParkFacts::MainConnectPending(_) => {
                            return Err("wrong Main Select phase".to_string());
                        }
                    }
                    parked_tx
                        .send(())
                        .map_err(|_| "Main Select witness receiver closed".to_string())?;
                    match ack_rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(()) => Ok(()),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            Err("real output write acknowledgement missing".to_string())
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            Err("real output writer disconnected".to_string())
                        }
                    }
                })();
                if outcome.is_err() {
                    match weak.upgrade() {
                        Some(control) => control.signal_owner_quit_for_test(ThreadKey::Main),
                        None => {
                            let _ = completed_tx
                                .send(Err("Main Select owner closed before failure cancellation"
                                    .to_string()));
                            return;
                        }
                    }
                }
                let _ = completed_tx.send(outcome);
            },
        );
        (parked_rx, ack_tx, completed_rx, wake)
    }

    /// Whether Main's scheduler peer set reads Blocked right now. Read-only
    /// projection of `Control::peers` for the re-homed select tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn main_select_peers_blocked_for_test(&mut self) -> bool {
        let control = Arc::clone(&self.green_seat().expect("Green main seat").control);
        matches!(
            control.peers(ThreadKey::Main, Instant::now()),
            super::scheduler::Peers::Blocked
        )
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn green_select_turn_with_interest(
        &mut self,
        wait_time: Duration,
        interest: super::fd_wait_table::WaiterInterest,
        wait_release_guard: Option<&mut WaitFdClaimReleaseGuard>,
    ) -> Result<SelectTurn, Flow> {
        if wait_time.is_zero() || switch_refusal(self).is_some() {
            return Ok(SelectTurn::Block(wait_time));
        }
        let (key, control) = {
            let seat = self.green_seat().expect("seated");
            (seat.key, Arc::clone(&seat.control))
        };
        let release_on_drop = if let Some(outer) = wait_release_guard {
            outer.arm(Arc::clone(&control), key);
            false
        } else {
            true
        };
        let claim_outcome = control.claim_fd_wait(key, interest, &[]);
        let _fd_claim_guard = FdWaitBlockGuard {
            control: Arc::clone(&control),
            key,
            outcome: claim_outcome,
            in_block_mode: false,
            release_on_drop,
        };
        if claim_outcome.already_ready {
            self.green_raise_pending_signal(key)?;
            return Ok(SelectTurn::Switched);
        }
        let wait_end = Instant::now() + wait_time;
        // GNU really_call_select releases the global lock even when no peer
        // is ready. Publish this owner before the scheduler's native wait so
        // a later control publication can wake it without needing the Baton.
        #[cfg(any(test, feature = "test-support"))]
        let prepare_park = |context: &Context| {
            control
                .prepare_select_park_for_test(key, &context.processes)
                .map_err(|error| {
                    signal(LispCondition::Error, vec![Value::string(error.to_string())])
                })
        };
        #[cfg(any(test, feature = "test-support"))]
        SELECT_PARKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.green_key() == Some(ThreadKey::Main) {
            // When main retains an idle Baton, an earlier sleeping peer must
            // still get its deadline. Runnable peers take the Baton themselves.
            let physical_end = match control.peers(ThreadKey::Main, Instant::now()) {
                super::scheduler::Peers::Sleeping(end) => end.min(wait_end),
                super::scheduler::Peers::Ready | super::scheduler::Peers::Blocked => wait_end,
            };
            match crate::emacs_core::eval::process_hooks::prepare_main_wait(self, physical_end) {
                crate::emacs_core::eval::process_hooks::MainWaitPreparation::Ready => {}
                crate::emacs_core::eval::process_hooks::MainWaitPreparation::Native(wait) => {
                    #[cfg(any(test, feature = "test-support"))]
                    prepare_park(self)?;
                    self.green_park_impl(
                        ParkRequest::MainNative { wait, wait_end },
                        |completion| match completion {
                            ParkCompletion::MainNative(result) => {
                                result.map(|_| ()).map_err(|error| {
                                    signal(
                                        LispCondition::Error,
                                        vec![Value::string(error.to_string())],
                                    )
                                })
                            }
                            ParkCompletion::Ordinary
                            | ParkCompletion::Intermediate(_)
                            | ParkCompletion::Host { .. } => std::process::abort(),
                        },
                    )?;
                }
                crate::emacs_core::eval::process_hooks::MainWaitPreparation::Scheduler => {
                    #[cfg(any(test, feature = "test-support"))]
                    prepare_park(self)?;
                    self.green_wait(Wait::Select { wait_end })?;
                    return Ok(SelectTurn::Switched);
                }
            }
            self.green_raise_pending_signal(ThreadKey::Main)?;
        } else {
            #[cfg(any(test, feature = "test-support"))]
            prepare_park(self)?;
            self.green_wait(Wait::Select { wait_end })?;
        }
        Ok(SelectTurn::Switched)
    }

    /// If another Green thread is currently `Wait::Runnable` (actively
    /// executing/yielding Lisp rather than blocked or sleeping in select),
    /// yield the Baton once so the runnable peer can observe a pending `C-g`
    /// in its `maybe_quit()` before an idle `read_char` synthesizes `quit_char`.
    pub(crate) fn green_yield_to_runnable_peer_if_any(&mut self) -> Result<(), Flow> {
        let has_peer = self
            .green_seat()
            .is_some_and(|seat| seat.control.has_runnable_peer(seat.key));
        if has_peer && switch_refusal(self).is_none() {
            self.green_wait(Wait::Runnable)?;
        }
        Ok(())
    }

    /// Yield only when another owner can run. A sleeping selector remains
    /// watched at this safepoint, but an owner that reacquires its own turn
    /// needs no binding exchange or parked-root publication (GNU's
    /// post_acquire_global_lock also skips exchange for the same owner).
    pub(crate) fn green_yield(&mut self) -> Result<(), Flow> {
        // GNU `eval_sub`/`Ffuncall`/`Bcall` (`src/eval.c:2600,3194`,
        // `src/bytecode.c:781`) poll `maybe_quit` before entering
        // `Fthread_yield`. Check quit here so a yielding worker consumes a
        // pending `C-g` itself instead of handing the Baton to an idle
        // `read_char` with `quit_requested` still raised.
        self.maybe_quit()?;
        let Some(seat) = self.green_seat() else {
            return Ok(());
        };
        let key = seat.key;
        let control = Arc::clone(&seat.control);
        if let Some(refusal) = switch_refusal(self) {
            return Err(signal("error", vec![Value::string(refusal)]));
        }
        let target = if self.with_green_runtime(|runtime| runtime.exit.get().is_some()) {
            super::scheduler::YieldTarget::Peer
        } else {
            control.yield_target(key)
        };
        match target {
            super::scheduler::YieldTarget::ParkedOwner { quantum } => {
                let until = self.yield_window_end(quantum);
                let attention = super::scheduler::YieldAttention::capture(&self.quit_requested);
                self.green_idle_window(super::scheduler::IdleWindow::YieldHandBack {
                    until,
                    attention,
                })?;
                // A `C-g` that arrived during the window is consumed here,
                // as after any other yield.
                return self.maybe_quit();
            }
            super::scheduler::YieldTarget::Peer => {
                self.green_wait(Wait::Runnable)?;
                // If an idle `read_char` yielded a pending `C-g` turn back to
                // this runnable worker, consume it immediately on resume.
                return self.maybe_quit();
            }
            super::scheduler::YieldTarget::Stay => {}
        }
        // GNU's yield reacquires the lock even when no peer runs
        // (src/thread.c:724-732), and that `post_acquire_global_lock` raises
        // a pending error, such as one signalled before this thread ran.
        self.green_raise_pending_signal(key)
    }

    /// Open this runtime's later yield windows for QUANTUM instead of
    /// `YIELD_WINDOW_QUANTUM` (test-only).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_yield_window_quantum_for_test(&mut self, quantum: Duration) {
        if let Some(seat) = self.green_seat() {
            seat.control.set_yield_window_quantum_for_test(quantum);
        }
    }

    /// Yield windows this runtime opened so far (test-only).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn yield_windows_opened_for_test(&mut self) -> u64 {
        self.green_seat()
            .map_or(0, |seat| seat.control.yield_windows_opened_for_test())
    }

    /// When a yield window opened now for at most QUANTUM closes: no later
    /// than the next ordinary timer, when that timer is still in the future.
    /// An overdue timer does not shorten it: Main's yield loop does not run
    /// timers (GNU's `thread-yield` services none), so it would end every
    /// window at once. `timer-list` is read first so a session without
    /// timers asks the timer service nothing.
    fn yield_window_end(&mut self, quantum: Duration) -> Instant {
        let now = Instant::now();
        let window_end = now + quantum;
        let has_timers = self
            .eval_symbol("timer-list")
            .is_ok_and(|timers| !timers.is_nil());
        if !has_timers {
            return window_end;
        }
        match crate::emacs_core::eval::hooks_proof::timer::next_ordinary_gnu_timer_timeout_before(
            self,
        ) {
            Some(timeout) if !timeout.is_zero() => window_end.min(now + timeout),
            Some(_) | None => window_end,
        }
    }

    /// Main is ending (its Context drops): every other thread ends without
    /// running more Lisp, as GNU's process exit abandons them, and main
    /// joins their OS threads.
    #[cold]
    #[inline(never)]
    pub(crate) fn green_teardown(&mut self) {
        if self.green_key() != Some(ThreadKey::Main) {
            return;
        }
        self.processes.set_green_fd_wait_control(None);
        let Some(seat) = self.green_seat() else {
            return;
        };
        let control = Arc::clone(&seat.control);
        let mut native_drain = match seat.receiver.as_mut() {
            Some(receiver) => receiver.close_native(),
            // A running main owns its receive-side storage. Losing it cannot
            // authorize dropping outstanding native tickets or parked roots.
            None => std::process::abort(),
        };
        control.close();
        loop {
            match native_drain {
                MainNativeDrain::Drained => {
                    if !control.others_could_run(ThreadKey::Main) {
                        break;
                    }
                }
                MainNativeDrain::Pending => {}
            }
            // Each hand-off ends a thread; main's own exit flow, if any, has
            // nowhere left to go. Native-only HostRequest waiters remain a
            // drain obligation even with no ordinarily runnable peer.
            let _ = self.green_park(Wait::Runnable);
            native_drain = match self.green_seat().and_then(|seat| seat.receiver.as_mut()) {
                Some(receiver) => receiver.native_drain(),
                None => std::process::abort(),
            };
        }
        // E6-P.4 Seam 2 (`E6-P4-I2`): if a live parallel keeper era is open,
        // wake every parked `Participant::Parallel` owner via `Control::close()`,
        // release Main's `TurnRight::Era` while waiting for all owners to finish
        // G5 retirement, close the keeper era, and restore `TurnRight::Solo(Baton)`
        // onto Main before draining carriers and retiring parked roots.
        self.teardown_live_parallel_era();
        // Every carrier is idle here (no Lisp thread can run after the loop
        // above). Wake and join them deterministically; idle carriers hold no
        // Baton and touch no World state. Suspend Main's QSBR pin across the
        // blocking `carriers.drain()` join with RAII unwind safety (G6 F6 + B.2).
        self.with_green_runtime_reclaim_suspended("green_teardown::carrier_drain", |runtime| {
            runtime.carriers.drain();
        });
        // All continuations have restored or terminated, and their scoped
        // collectors/readers have returned. Finish any retained failure before
        // dropping the main reservation; keep the Baton for post-teardown
        // inspection until this Context itself retires.
        if let Err(blocked) = self.finish_ended_parked_roots() {
            blocked.retain_for_shutdown();
        }
        self.green_seat().expect("main is seated").parked_root_batch = None;
    }

    /// Context retirement, while its ordinary views still keep the World alive.
    #[cold]
    #[inline(never)]
    pub(crate) fn green_release_seat(&mut self) {
        if let Some(slab) = self.owner.slab_mut() {
            drop(slab.take_green_seat());
        }
    }

    /// Test-only: borrow this seated owner's `Control` handle.
    #[cfg(test)]
    pub(crate) fn green_control_for_test(&self) -> Option<Arc<Control>> {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .map(|seat| Arc::clone(&seat.control))
    }

    /// Test-only: seat this main owner without a Solo Baton while an era is open.
    #[cfg(test)]
    pub(crate) fn seat_green_main_without_baton_for_test(&mut self, control: Arc<Control>) {
        let (_tx, rx) = mpsc::channel();
        self.take_green_seat_without_baton_for_test(ThreadKey::Main, control, rx);
    }

    /// Test-only: drain carrier pool, retire seated era main's Context, close
    /// alloc regions, stow World carriers, park carrier TLS, and return its
    /// final `TurnRight::Era` carrying `StowedForReturn`.
    #[cfg(test)]
    pub(crate) fn retire_seated_era_main_for_test(mut self) -> TurnRight {
        self.with_green_runtime(|runtime| runtime.carriers.drain());
        if let Some(key) = self.green_key() {
            self.try_retire_world_seat_parked_roots(key);
        }
        self.clear_cached_parked_root_batch_for_test();
        self.tagged_heap.close_alloc_regions();
        let mut baton = self
            .green_seat()
            .expect("seated era main")
            .take_baton()
            .expect("seated era main holds TurnRight::Era");
        stow_owner_state(&mut self, &baton);
        self.green_release_seat();
        self.retire_green_owner();
        stow_carried_state(&baton);
        // SAFETY: the seat is released and retired and World state is stowed, so no
        // TLS heap loan is live; the prologue resets carrier TLS before reuse.
        unsafe { super::carrier_tls::park_carrier_tls() };
        let proof =
            super::super::parallel_entry::world_seat::prove_retired_worker_stowed_for_era(&baton);
        baton.set_stowed_for_return(proof);
        baton
    }

    /// Whether this seated owner's `ThreadKey` currently has an active parked
    /// `RootBatchLease` published in `GreenRuntime::parked` (MEDIUM-1 / P1).
    pub(in crate::emacs_core::eval) fn has_published_parked_roots_for_seat(&self) -> bool {
        let Some(key) = self
            .owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .map(|seat| seat.key)
        else {
            return false;
        };
        self.green_runtime_ref()
            .as_ref()
            .is_some_and(|runtime| runtime.parked.borrow().contains_key(&key))
    }

    fn current_parked_native_jit_state() -> host_service::ParkedNativeJitState {
        #[cfg(feature = "jit")]
        {
            if crate::emacs_core::jit::cache::native_depth() != 0
                || crate::emacs_core::jit::compile::is_inside_native_extent()
            {
                host_service::ParkedNativeJitState::InsideLegacyJit
            } else {
                host_service::ParkedNativeJitState::OutsideNative
            }
        }
        #[cfg(not(feature = "jit"))]
        {
            host_service::ParkedNativeJitState::OutsideNative
        }
    }

    /// Keep ROOTS traced while KEY is parked inside an open era, preserving any
    /// previously deferred lease in `retained` rather than panicking (Q2).
    fn publish_parked_roots_retaining(
        &self,
        baton: &TurnRight,
        key: ThreadKey,
        publication: neovm_value::tagged::transport::RootBatchLease,
        native_jit: host_service::ParkedNativeJitState,
    ) {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            return;
        };
        let mut parked = runtime.parked.borrow_mut();
        if let Some(previous) = parked.insert(key, publication, native_jit) {
            parked.push_retained(previous);
        }
    }

    /// Keep ROOTS traced while KEY is parked.
    fn publish_parked_roots(
        &self,
        baton: &TurnRight,
        key: ThreadKey,
        publication: neovm_value::tagged::transport::RootBatchLease,
        native_jit: host_service::ParkedNativeJitState,
    ) {
        let runtime = baton.green_runtime();
        let runtime = runtime.as_ref().expect("a seated owner has a runtime");
        assert!(
            runtime
                .parked
                .borrow_mut()
                .insert(key, publication, native_jit)
                .is_none(),
            "an owner parks exactly once before resuming"
        );
    }

    /// KEY runs again: its roots are its own Context's once more.
    pub(crate) fn retire_parked_roots(&mut self, key: ThreadKey) -> Result<(), Flow> {
        #[cfg(any(test, feature = "test-support"))]
        if FAIL_RETIRE_PARKED_ROOTS_FOR_KEY
            .compare_exchange(
                key.id(),
                u64::MAX,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
        {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Cannot retire parked roots: test retirement failed for thread",
                )],
            ));
        }
        self.prepare_parked_root_retirement()?;
        let publication = self
            .with_green_runtime(|runtime| runtime.parked.borrow_mut().remove(&key))
            .expect("each returning owner has a parked batch");
        // Called only after ParkedJit::resume and resume_owner have restored
        // the original continuation. The retained Green epoch excludes a
        // concurrent marker, and no synchronous collection is active here.
        let prepared = match publication.try_recycle() {
            Ok(prepared) => prepared,
            Err(failure) => {
                // Storage reuse is optional. Busy, generation exhaustion or
                // a retained observer must never abandon the rooted lease.
                let (publication, _) = failure.into_parts();
                return self.finish_restored_publication(key, publication);
            }
        };
        let seat = self.green_seat().expect("a returning owner is seated");
        assert!(seat.parked_root_batch.is_none(), "one batch per owner");
        seat.parked_root_batch = Some(prepared);
        Ok(())
    }

    pub(crate) fn finish_retained_parked_roots(&mut self, key: ThreadKey) -> Result<(), Flow> {
        let (has_own_key, has_retained) = self.with_green_runtime(|runtime| {
            let parked = runtime.parked.borrow();
            (parked.contains_key(&key), parked.has_retained())
        });
        if !has_own_key && !has_retained {
            return Ok(());
        }
        if has_own_key {
            self.prepare_parked_root_retirement()?;
            if let Some(publication) =
                self.with_green_runtime(|runtime| runtime.parked.borrow_mut().remove(&key))
            {
                self.finish_restored_publication(key, publication)?;
            }
        }
        // Drain stale duplicate leases in `WorldRootRegistry::retained`
        // best-effort: never force `drain_to_quiescent` for an unrelated
        // owner's stuck lease and never turn a still-live reader into a Lisp
        // error (over-rooting is safe, matching `try_retire_world_seat_parked_roots`).
        if has_retained && (has_own_key || self.world_seat_retirement_phase_is_safe()) {
            self.with_green_runtime(|runtime| {
                runtime.parked.borrow_mut().drain_retained_with(|lease| {
                    super::root_registry::finish(lease).map_err(|failure| failure.into_parts().0)
                });
            });
        }
        Ok(())
    }

    pub(crate) fn finish_restored_publication(
        &mut self,
        key: ThreadKey,
        publication: neovm_value::tagged::transport::RootBatchLease,
    ) -> Result<(), Flow> {
        match super::root_registry::finish(publication) {
            Ok(()) => Ok(()),
            Err(failure) => {
                let (publication, error) = failure.into_parts();
                // Owner has already resumed; re-inserting only because lease finish failed.
                self.with_green_runtime(|runtime| {
                    runtime.parked.borrow_mut().insert(
                        key,
                        publication,
                        host_service::ParkedNativeJitState::OutsideNative,
                    );
                });
                Err(signal("error", vec![Value::string(error.to_string())]))
            }
        }
    }

    /// A restored owner may retire its duplicate publication during a pending
    /// sweep: marking has finished, and sweep never reads root tables. Keep
    /// every other collector state on the complete drain and validation path.
    pub(crate) fn prepare_parked_root_retirement(&mut self) -> Result<(), Flow> {
        #[cfg(test)]
        if PIN_RETIRE_PREFLIGHT_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Cannot retire parked roots: test preflight pinned",
                )],
            ));
        }
        // switch_refusal prevents any owner from parking a synchronous driver
        // extent. Defend that proof here too, before retirement or a drain.
        if self.gc_driver_active {
            return Err(signal(
                "error",
                vec![Value::string(
                    "Cannot retire parked roots while a collection driver is active",
                )],
            ));
        }
        let sweep_only = match self.tagged_heap.mark_phase() {
            MarkPhase::Sweeping => true,
            MarkPhase::Idle
            | MarkPhase::ConcurrentRunning
            | MarkPhase::StoppedMarking
            | MarkPhase::PublishingSweep => false,
        };
        if sweep_only && !self.tagged_heap.gc_locks_poisoned() {
            // The Baton still excludes concurrent launch; no callback,
            // safepoint or handoff runs before the transport table closes the
            // publication and checks its explicit readers. The restored owner
            // supplies its roots to every later collection in the usual way.
            return Ok(());
        }
        let heap: *mut neovm_value::tagged::gc::TaggedHeap = self.tagged_heap.heap_root().as_ptr();
        // SAFETY: the Baton holder has restored its owner; no Lisp, callback
        // or handoff runs until retirement. Reseeding uses the full registered
        // census, including every still-published owner and symbol cell.
        let collector = unsafe {
            (*heap).drain_to_quiescent(|heap| {
                self.seed_registered_mutator_roots_world_stopped(heap);
            })
        }
        .map_err(|error| signal("error", vec![Value::string(error.to_string())]))?;
        drop(collector);
        Ok(())
    }

    /// Retain census scratch without retaining any of its raw Lisp words.
    pub(crate) fn return_parked_root_buffer(&mut self, mut roots: Vec<Value>) {
        roots.clear();
        let seat = self.green_seat().expect("a publishing owner is seated");
        debug_assert!(seat.parked_roots_buffer.is_empty());
        seat.parked_roots_buffer = roots;
    }

    /// Whether this seated owner's heap is in a safe non-marking phase for
    /// retiring a duplicate parked `RootBatchLease` under a live `WorldTurn`
    /// without calling `drain_to_quiescent` (L6.7b b4 Q2 ruling).
    fn world_seat_retirement_phase_is_safe(&self) -> bool {
        !self.gc_driver_active
            && matches!(
                self.tagged_heap.mark_phase(),
                MarkPhase::Idle | MarkPhase::Sweeping
            )
            && !self.tagged_heap.gc_locks_poisoned()
    }

    /// Best-effort fail-closed retirement of this owner's parked lease (and
    /// any previously deferred leases) under the Q2 non-marking phase guard.
    /// Over-rooting is safe: if the guard fails or a reader is held, the lease
    /// stays live in `GreenRuntime::parked` and retires at a later safe point.
    #[cold]
    #[inline(never)]
    pub(crate) fn try_retire_world_seat_parked_roots(&mut self, key: ThreadKey) {
        if !self.world_seat_retirement_phase_is_safe() {
            return;
        }
        let publication =
            self.with_green_runtime(|runtime| runtime.parked.borrow_mut().remove(&key));
        if let Some(publication) = publication {
            match publication.try_recycle() {
                Ok(prepared) => {
                    let seat = self.green_seat().expect("a returning owner is seated");
                    if seat.parked_root_batch.is_none() {
                        seat.parked_root_batch = Some(prepared);
                    }
                }
                Err(failure) => {
                    let (publication, _) = failure.into_parts();
                    if let Err(failure) = super::root_registry::finish(publication) {
                        let (publication, _) = failure.into_parts();
                        // Owner has already resumed; re-inserting only because lease finish failed.
                        self.with_green_runtime(|runtime| {
                            if let Some(existing) = runtime.parked.borrow_mut().insert(
                                key,
                                publication,
                                host_service::ParkedNativeJitState::OutsideNative,
                            ) {
                                runtime.parked.borrow_mut().push_retained(existing);
                            }
                        });
                    }
                }
            }
        }
        self.with_green_runtime(|runtime| {
            runtime.parked.borrow_mut().drain_retained_with(|lease| {
                super::root_registry::finish(lease).map_err(|failure| failure.into_parts().0)
            });
        });
    }

    /// Park a seated Green `Context`'s private roots and JIT pins into the
    /// World's `GreenRuntime::parked` table before stowing World carriers.
    ///
    /// Keeps `world_seat.rs` `#![forbid(unsafe_code)]` while sharing Green's
    /// exact census + `RootBatchLease` publication contract.
    #[cold]
    #[inline(never)]
    pub(crate) fn park_world_seat_with_roots(
        &mut self,
        retention: Option<&neovm_value::tagged::gc::FacadeEpochRetention>,
    ) -> Result<
        (
            WorldSeatParkedRoots,
            neovm_value::tagged::gc::FacadeEpochRetention,
        ),
        WorldSeatRootError,
    > {
        self.park_world_seat_with_roots_inner(retention, false)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn park_world_seat_with_roots_inner(
        &mut self,
        retention: Option<&neovm_value::tagged::gc::FacadeEpochRetention>,
        allow_main_job_era_gc: bool,
    ) -> Result<
        (
            WorldSeatParkedRoots,
            neovm_value::tagged::gc::FacadeEpochRetention,
        ),
        WorldSeatRootError,
    > {
        if !allow_main_job_era_gc && self.is_main_job_active() {
            return Err(WorldSeatRootError::MainJobActive);
        }
        let (key, seat_retention) = {
            let Some(seat) = self.green_seat() else {
                return Err(WorldSeatRootError::Unseated);
            };
            let key = seat.key;
            let retained = match retention {
                Some(existing) => existing
                    .retain()
                    .map_err(|_| WorldSeatRootError::Retention)?,
                None => match seat.baton_ref() {
                    Some(baton) => baton
                        .parallel_epoch_retention()
                        .map_err(|_| WorldSeatRootError::Retention)?,
                    None => return Err(WorldSeatRootError::Retention),
                },
            };
            (key, retained)
        };
        // Opportunistically retire any previously deferred lease for this key
        // before publishing a fresh census. If retirement still refuses (e.g.
        // a held reader), preserve the old lease in `retained` below so zero
        // live leases are dropped.
        self.try_retire_world_seat_parked_roots(key);
        // Close any open bump-allocation regions before the World turn ends so
        // stopped collections never trip `ImageError::RegionsOpen`.
        self.tagged_heap.close_alloc_regions();
        #[cfg(feature = "jit")]
        let parked_jit = {
            let mut scratch =
                std::mem::take(&mut self.green_seat().expect("seated above").parked_jit_scratch);
            let prepared =
                crate::emacs_core::jit::green_owner::ParkedJit::prepare_reusing(self, &mut scratch);
            self.green_seat().expect("seated above").parked_jit_scratch = scratch;
            prepared.map_err(|_| WorldSeatRootError::JitPrepare)?
        };
        let parked = self.park_owner();
        #[allow(unused_mut)]
        let mut roots = self.collect_parked_roots();
        #[cfg(feature = "jit")]
        roots.extend_from_slice(parked_jit.roots());
        macro_rules! rollback_park {
            ($err:expr) => {{
                self.return_parked_root_buffer(roots);
                #[cfg(feature = "jit")]
                parked_jit.return_scratch(
                    &mut self.green_seat().expect("seated above").parked_jit_scratch,
                );
                self.resume_owner(parked);
                return Err($err);
            }};
        }
        let prepared = self
            .green_seat()
            .expect("seated above")
            .parked_root_batch
            .take();
        let prepared = match prepared {
            Some(mut prepared) => match prepared.ensure_capacity(roots.len()) {
                Ok(()) => Ok(prepared),
                Err(_) => {
                    self.green_seat().expect("seated above").parked_root_batch = Some(prepared);
                    Err(WorldSeatRootError::BatchPrepare)
                }
            },
            None => match seat_retention.retain() {
                Ok(batch_epoch) => {
                    neovm_value::tagged::transport::PreparedRootBatch::reserve_retained(
                        &self.tagged_heap,
                        batch_epoch,
                        roots.len(),
                    )
                    .map_err(|_| WorldSeatRootError::BatchPrepare)
                }
                Err(_) => Err(WorldSeatRootError::Retention),
            },
        };
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(err) => rollback_park!(err),
        };
        // SAFETY: this seated owner holds exclusive World access after
        // `park_owner` completed. The census was copied from this heap's live
        // roots; no GC, Lisp or handoff occurs between collection,
        // finalization and publication.
        let finalized = match unsafe { prepared.finalize(&roots) } {
            Ok(finalized) => finalized,
            Err(failure) => {
                let (prepared, _) = failure.into_parts();
                self.green_seat().expect("seated above").parked_root_batch = Some(prepared);
                rollback_park!(WorldSeatRootError::BatchFinalize);
            }
        };
        let publication = match finalized.publish_finalized_root_batch() {
            Ok(publication) => publication,
            Err(failure) => {
                let (finalized, _) = failure.into_parts();
                drop(finalized);
                rollback_park!(WorldSeatRootError::BatchPublish);
            }
        };
        self.return_parked_root_buffer(roots);
        let parked_native_jit = Self::current_parked_native_jit_state();
        self.with_green_runtime(|runtime| {
            let mut parked_map = runtime.parked.borrow_mut();
            if let Some(previous) = parked_map.insert(key, publication, parked_native_jit) {
                parked_map.push_retained(previous);
            }
        });
        Ok((
            WorldSeatParkedRoots {
                parked,
                #[cfg(feature = "jit")]
                jit: parked_jit,
                key,
            },
            seat_retention,
        ))
    }

    /// Restore a seated Green `Context`'s JIT pins and host bindings FIRST,
    /// then retire its parked `RootBatchLease` under the Q2 non-marking phase
    /// guard without calling `drain_to_quiescent`.
    #[cold]
    #[inline(never)]
    pub(crate) fn resume_world_seat_with_roots(&mut self, parked_roots: WorldSeatParkedRoots) {
        self.obarray.refresh_admission();
        #[cfg(feature = "jit")]
        {
            let mut scratch = std::mem::take(
                &mut self
                    .green_seat()
                    .expect("returning owner is seated")
                    .parked_jit_scratch,
            );
            let resumed = parked_roots.jit.resume_reusing(self, &mut scratch);
            self.green_seat()
                .expect("returning owner is seated")
                .parked_jit_scratch = scratch;
            resumed.expect("the original seated owner resumes in its own heap");
        }
        self.resume_owner(parked_roots.parked);
        self.with_green_runtime(|runtime| {
            runtime
                .parked
                .borrow_mut()
                .clear_owner_native_jit(&parked_roots.key);
        });
        self.try_retire_world_seat_parked_roots(parked_roots.key);
    }

    /// True when this Context is seated in a Green runtime and currently holds
    /// an open parallel-era turn right (`TurnRight::Era`, QD1).
    ///
    /// Cold-path check only (never called from `gc_safe_point_exact_should_collect`).
    #[inline]
    pub(crate) fn green_seat_holds_era_turn(&self) -> bool {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .and_then(GreenSeat::baton_ref)
            .is_some_and(super::super::world::TurnRight::is_era)
    }

    /// True while this seated Green `Context` holds an unbridged
    /// `ActiveWorldSeat` (`SeatTurnState::UnbridgedWorldSeat`), entered via
    /// `ParkedWorldSeat::enter` and consumed by `ActiveWorldSeat::into_active_green_parts`
    /// or `ActiveWorldSeat::try_switch_out_inner`. Mirrors `in_active_serial_turn()`
    /// so direct single-mutator `TaggedHeap` STW collection is inhibited while
    /// entry 0 is frozen in the active parallel era (#22275 (c)4).
    #[inline]
    pub(crate) fn in_active_unbridged_world_seat_turn(&self) -> bool {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .is_some_and(GreenSeat::is_unbridged_world_seat)
    }

    #[cfg(test)]
    pub(crate) fn green_era_turn_epoch_for_test(&self) -> Option<std::num::NonZeroU64> {
        self.owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .and_then(GreenSeat::baton_ref)
            .and_then(super::super::world::TurnRight::era_turn_epoch_for_test)
    }

    /// L6.7b b4.4: run a synchronous collection from a seated Baton thread
    /// inside an open parallel era via `ActiveWorldSeat::exit` ->
    /// `Control::collect_era_interval` -> `ParkedWorldSeat::enter`.
    ///
    /// Called strictly BEFORE `gc_driver_active = true` (Q2: the keeper is the
    /// GC driver, so `ParkedWorldSeat::enter` can recycle its parked
    /// `RootBatchLease` immediately on resume). Never falls through to direct
    /// `TaggedHeap` collection on refusal.
    #[cold]
    #[inline(never)]
    pub(crate) fn gc_collect_era_interval(&mut self, _force_complete: bool) -> Result<(), Flow> {
        use super::super::parallel_entry::world_seat::ActiveWorldSeat;
        use super::super::world::{EraTurnRight, TurnRight};

        debug_assert!(
            !self.gc_driver_active,
            "b4.4 Q2: gc_driver_active must remain false across era collection"
        );
        // 1. Pre-stop World prep while this Baton thread holds the World and
        //    heap TLS (GNU `src/alloc.c:5796-5800`).
        neovm_edit::emacs_core::undo::compact_buffers_for_gc(self);
        let start = std::time::Instant::now();
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();

        // 2. Take the active `TurnRight::Era` and `Control` from `GreenSeat`.
        let (control, era_right) = {
            let seat = self
                .green_seat()
                .expect("green_seat_holds_era_turn verified an active GreenSeat");
            let control = Arc::clone(&seat.control);
            let right = seat
                .take_baton()
                .expect("green_seat_holds_era_turn verified TurnRight::Era");
            let era_right = match right.into_era() {
                Ok(era) => era,
                Err(solo) => {
                    seat.install_baton(solo);
                    unreachable!("green_seat_holds_era_turn verified TurnRight::Era");
                }
            };
            (control, era_right)
        };

        // 3. Decompose `EraTurnRight` (`into_parts` restores `World::baton_holder`
        //    to the keeper thread, HIGH-1) and adopt into `ActiveWorldSeat` so
        //    `ActiveWorldSeat::exit` mints `StowedForReturn` strictly via
        //    `world_seat` (Nit 6).
        let (turn, lend, world_handle) = era_right.into_parts();
        let seat_retention = match world_handle.parallel_epoch_retention() {
            Ok(retention) => retention,
            Err(error) => {
                let restored = TurnRight::Era(Box::new(
                    EraTurnRight::from_parts(turn, lend, world_handle)
                        .expect("turn and world_handle came from the same EraTurnRight"),
                ));
                restored.enter();
                self.green_seat().expect("seated").install_baton(restored);
                return Err(signal(
                    LispCondition::Error,
                    vec![Value::string(format!(
                        "era collection metadata retention refused: {error:?}"
                    ))],
                ));
            }
        };
        let active = match ActiveWorldSeat::from_active_green_seat(self, turn, lend, seat_retention)
        {
            Ok(active) => active,
            Err((turn, lend, retention, refusal)) => {
                drop(retention);
                let restored = TurnRight::Era(Box::new(
                    EraTurnRight::from_parts(turn, lend, world_handle)
                        .expect("turn and world_handle came from the same EraTurnRight"),
                ));
                restored.enter();
                self.green_seat().expect("seated").install_baton(restored);
                return Err(signal(
                    LispCondition::Error,
                    vec![Value::string(format!(
                        "era collection seat adoption refused: {refusal:?}"
                    ))],
                ));
            }
        };

        // 4. Exit the Baton-group interval: closes open alloc regions, parks
        //    host bindings + JIT pins, publishes parked roots into
        //    `GreenRuntime::parked`, stows World carriers to
        //    `CarriedHolder::Stowed`, parks carrier TLS, and mints
        //    `WorldReturned` via `WorldReturned::from_stowed_seat`.
        // SAFETY: the active seat is the caller-owned `self` turn, its World carriers
        // are stowed by `try_exit_for_era_gc` itself under the same contract as
        // `try_switch_out`, `GroupTurn::Collecting` prevents any other Lisp thread
        // from running during the keeper stop, and step 6 immediately re-enters
        // `self` on `turn2` (F1).
        let (parked, lend, returned) = match unsafe { active.try_exit_for_era_gc(self) } {
            Ok(parts) => parts,
            Err((active, refusal)) => {
                let (turn, lend, retention) = active.into_active_green_parts(self);
                drop(retention);
                let restored = TurnRight::Era(Box::new(
                    EraTurnRight::from_parts(turn, lend, world_handle)
                        .expect("turn and world_handle came from the same EraTurnRight"),
                ));
                restored.enter();
                self.green_seat().expect("seated").install_baton(restored);
                return Err(signal(
                    LispCondition::Error,
                    vec![Value::string(format!(
                        "era collection seat exit refused: {refusal:?}"
                    ))],
                ));
            }
        };
        // G6 F6 + B.2 invariant: `try_exit_for_era_gc` parked Main's WorldSeat
        // (`EPOCH_INACTIVE`); assert inactivity in release before blocking on
        // the keeper's `collect_era_interval` / `report_rx.recv()`.
        self.assert_reclaim_inactive_for_park("gc_collect_era_interval");

        // 5. Ask the keeper to collect first in its next stop and re-lend the
        //    World to this Baton group at ring HEAD. `Control::collect_era_interval`
        //    holds `GroupTurn::Collecting` unlocked across `GroupPort::collect`
        //    so sibling wakes join FIFO without emitting a duplicate request.
        //
        //    Fail-closed policy (LOW-2, matching b4.3's poisoned-era abort in
        //    `Control::await_era_world_with_port` / `AbortOnUnwind`):
        //    once `WorldReturn` is in flight (`GroupPort::collect` cleared
        //    `lend.armed`), carrier TLS is parked and `parked` holds a retained
        //    `RootBatchLease` in `GreenRuntime::parked`. Unwinding a Baton
        //    thread without a `WorldTurn` would leak that lease and leave a
        //    half-parked seat, so a refusal or closed report channel aborts the
        //    process cleanly rather than panicking or falling through to direct
        //    `TaggedHeap` collection.
        let (report_tx, report_rx) = mpsc::sync_channel(1);
        let (turn2, _epoch2, lend2) = match control.collect_era_interval(
            lend,
            returned,
            Some(report_tx),
        ) {
            Ok(resumed) => resumed,
            Err(refusal) => {
                tracing::error!(
                    ?refusal,
                    "era collection refused by keeper driver while seat is parked; aborting per b4.3 poisoned-era policy"
                );
                std::process::abort();
            }
        };
        let report = match report_rx.recv() {
            Ok(Ok(report)) => report,
            Ok(Err(refusal)) => {
                tracing::error!(
                    ?refusal,
                    "era collection report refused after re-grant while seat is parked; aborting per b4.3 poisoned-era policy"
                );
                std::process::abort();
            }
            Err(_) => {
                tracing::error!(
                    "era collection report channel closed after re-grant while seat is parked; aborting per b4.3 poisoned-era policy"
                );
                std::process::abort();
            }
        };

        // 6. Re-enter the seated Baton Context on the re-granted WorldTurn
        //    (restores carrier TLS, unstows World carriers, resumes JIT + host
        //    bindings, and retires parked `RootBatchLease` under Q2).
        let resumed = parked
            .enter(self, turn2, lend2)
            .expect("re-entering seated Baton Context after keeper collection must succeed");
        let (turn2, lend2, retention2) = resumed.into_active_green_parts(self);
        drop(retention2);
        let new_right = TurnRight::Era(Box::new(
            EraTurnRight::from_parts(turn2, lend2, world_handle)
                .expect("keeper re-granted WorldTurn must match this World's heap identity"),
        ));
        new_right.enter();
        self.green_seat()
            .expect("seated Baton Context")
            .install_baton(new_right);

        // 7. Post-collection bookkeeping on the resumed Baton thread sourced
        //    from the keeper's completed collection (no second local scan).
        self.finish_keeper_collection(&report, start)
    }

    /// Test-only helper: admit a detached reader on this seated owner's parked
    /// `RootBatchLease` to exercise Q2 `ReadersOutstanding` deferral.
    #[cfg(test)]
    pub(crate) fn admit_parked_root_reader_for_test(
        &self,
    ) -> Result<
        neovm_value::tagged::transport::HeldRootBatchReaderForTest,
        neovm_value::tagged::transport::RootBatchError,
    > {
        let key = self
            .owner
            .slab()
            .and_then(|slab| slab.green_seat())
            .expect("seated owner")
            .key;
        self.with_green_runtime(|runtime| {
            let parked = runtime.parked.borrow();
            let lease = parked
                .owner_lease_for_test(&key)
                .expect("parked owner has an active RootBatchLease");
            lease.admit_detached_reader_for_test(&self.tagged_heap)
        })
    }

    /// Test-only helper: finish an already-started stopped mark extent into
    /// `MarkPhase::Sweeping` so `#![forbid(unsafe_code)]` tests can exercise
    /// the Q2 `StoppedMarking -> Sweeping` transition.
    #[cfg(test)]
    pub(crate) fn finish_stopped_mark_into_sweep_for_test(&mut self) {
        let heap: *mut neovm_value::tagged::gc::TaggedHeap = self.tagged_heap.heap_root().as_ptr();
        // SAFETY: sole owner in a single-threaded unit test; no concurrent
        // collector, callback, or handoff runs during this root seed.
        unsafe { self.seed_registered_mutator_roots_world_stopped(heap) };
        self.tagged_heap.incremental_drain_all();
        let bytes = self.tagged_heap.live_bytes();
        self.tagged_heap
            .incremental_finish_for_test(bytes, std::time::Instant::now());
    }

    /// Test-only helper: whether this seated owner holds a recycled
    /// `PreparedRootBatch` cached on its `GreenSeat` (proving retirement took
    /// the `RootBatchLease::try_recycle` fast path rather than the
    /// `root_registry::finish` fallback).
    #[cfg(test)]
    pub(crate) fn parked_root_batch_is_cached_for_test(&mut self) -> bool {
        self.green_seat()
            .is_some_and(|seat| seat.parked_root_batch.is_some())
    }

    /// Test-only helper: drop any cached recycled `PreparedRootBatch` on this
    /// seated owner's `GreenSeat` before teardown.
    #[cfg(test)]
    pub(crate) fn clear_cached_parked_root_batch_for_test(&mut self) {
        if let Some(seat) = self.green_seat() {
            seat.parked_root_batch = None;
        }
    }

    /// GNU `make-thread` (ARGS: FUNCTION, NAME, BUFFER-DISPOSITION) in a
    /// Green World: a Lisp thread on its own OS thread, starting in this
    /// thread's current buffer and running in its turn. This thread keeps
    /// running (GNU does not yield here). Starts the Green runtime on first
    /// use. Returns the thread object.
    #[cold]
    #[inline(never)]
    pub(crate) fn green_spawn(&mut self, args: &[Value]) -> Result<Value, Flow> {
        if self.green_seat().is_none() && !self.in_active_serial_turn() {
            self.start_green_threads()
                .map_err(|error| signal("error", vec![Value::string(error.to_string())]))?;
        }
        let current = self.edit.buffers.current_buffer_id();
        let (id, function) =
            crate::emacs_core::threads::prepare_make_thread(&mut self.threads, args)?;
        self.threads.set_thread_current_buffer(id, current);
        let handle = self.threads.thread_handle(id).unwrap_or(Value::NIL);
        let key = ThreadKey::from_id(id);
        let control = self.green_control();
        let receiver = control.register_worker(key);
        self.with_green_runtime(|runtime| {
            runtime.pending_starts.borrow_mut().insert(key, function);
        });
        let job = CarrierJob {
            key,
            receiver,
            control: Arc::clone(&control),
            // Set by the pool when an idle carrier is handed this job.
            reused: false,
        };
        // Reuse an idle carrier when one is parked, otherwise spawn one. The
        // Lisp thread object above is already fresh; only the OS executor is
        // recycled.
        if let Err(refusal) = self.with_green_runtime(|runtime| runtime.carriers.dispatch(job)) {
            // GNU `make-thread` (src/thread.c:933-938) restores the previous
            // situation (the never-started thread never appears in
            // `all-threads`) and then signals; the same resource failure must
            // not abort the editor. Undo every Lisp-side and scheduler-side
            // registration before the signal.
            let refused = refusal.job.key;
            self.with_green_runtime(|runtime| {
                runtime.pending_starts.borrow_mut().remove(&refused);
            });
            control.unregister_worker(refused);
            self.threads.discard_unstarted_thread(id);
            drop(refusal);
            return Err(signal(
                "error",
                vec![Value::string("Could not start a new thread")],
            ));
        }
        Ok(handle)
    }

    /// Start the Green runtime and seat this owner as its main thread.
    #[cold]
    #[inline(never)]
    pub(crate) fn start_green_threads(&mut self) -> Result<(), super::GreenThreadStartError> {
        self.green_admission_readiness()
            .map_err(super::GreenThreadStartError::Admission)?;
        let baton = self.start_green_runtime()?;
        // The main carrier runs Lisp on this OS thread; reserve its dense
        // SymId/NameId caches as worker owners do on creation.
        neovm_value::intern::prepare_thread_symbol_caches();
        let control = self.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        control.install_select(crate::emacs_core::eval::process_hooks::select_handle(self));
        let receiver = control.register_main();
        self.take_green_seat(ThreadKey::Main, control, receiver, baton.into());
        // A host attached before Green start marks the World hosted; seat
        // main's adapter now that the pump exists. Without a host this is a
        // no-op and every host request settles closed.
        if self.in_hosted_green_session() && !self.install_main_host_effects() {
            tracing::warn!(
                "hosted Green session started without a native host adapter; host requests will settle closed"
            );
        }
        Ok(())
    }

    /// Run OP on this World's Green runtime (which has started).
    pub(crate) fn with_green_runtime<R>(&self, op: impl FnOnce(&super::GreenRuntime) -> R) -> R {
        let runtime = self.green_runtime_ref();
        op(runtime.as_ref().expect("the Green runtime has started"))
    }
}

/// Native service runs on evaluator-host main before ANY owner restoration.
/// Returning from it resumes main's original channel wait, not its Lisp Wait.
fn receive_owner_turn(
    key: ThreadKey,
    mut wake: Wake,
    control: &Control,
    receiver: &mut OwnerReceive,
    host: &mut Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)>,
) -> RestoringTurn {
    let abort_on_panic = crate::emacs_core::eval::AbortOnUnwind::arm(
        "receive-owner-turn",
        GREEN_CARRIER_ABORT_REASON,
    );
    let turn = loop {
        wake = control.intercept_acquire(key, wake, receiver.as_channel());
        let result = match wake {
            Wake::Resume(baton) => {
                control.debug_assert_turn_authority(&baton);
                baton.enter();
                break RestoringTurn::ordinary(baton);
            }
            Wake::OwnerStep { key: parent, baton } => {
                control.debug_assert_turn_authority(&baton);
                break restoring_owner_step(key, parent, baton);
            }
            Wake::ContinuationTurn { key: parent, baton } => {
                if key != ThreadKey::Main {
                    tracing::error!(?key, "native continuation addressed a non-main owner");
                    std::process::abort();
                }
                receiver.continue_owner_step(
                    parent,
                    baton,
                    control,
                    host.as_mut().map(|host| &mut **host),
                )
            }
            Wake::ServiceTurn {
                key: request,
                tier,
                baton,
            } => {
                if key != ThreadKey::Main {
                    tracing::error!(?key, "native service addressed a non-main owner");
                    std::process::abort();
                }
                receiver.serve(
                    request,
                    tier,
                    baton,
                    control,
                    host.as_mut().map(|host| &mut **host),
                )
            }
            Wake::NativePump { baton } => {
                if key != ThreadKey::Main {
                    tracing::error!(?key, "native pump addressed a non-main owner");
                    std::process::abort();
                }
                receiver.drive(baton, control, host.as_mut().map(|host| &mut **host))
            }
            Wake::MainJob {
                key: job_key,
                tier,
                baton,
            } => {
                if key != ThreadKey::Main {
                    tracing::error!(?key, "main-Context job addressed a non-main owner");
                    std::process::abort();
                }
                // Never served as a native ServiceTurn; return to green_park_impl
                // so main restores its owner (`&mut Context`) before running it.
                control.debug_assert_turn_authority(&baton);
                baton.enter();
                break RestoringTurn::main_job(job_key, tier, baton);
            }
        };
        match result {
            // Already qualified by the native scheduler. Re-intercepting would
            // steal a ready original main turn merely because A remains pending.
            ServiceReturn::ResumeMain(baton) => {
                control.debug_assert_turn_authority(&baton);
                baton.enter();
                break RestoringTurn::ordinary(baton);
            }
            ServiceReturn::ResumeOwnerStep { key: parent, baton } => {
                control.debug_assert_turn_authority(&baton);
                break restoring_owner_step(key, parent, baton);
            }
            ServiceReturn::ResumeMainJob {
                key: job_key,
                tier,
                baton,
            } => {
                control.debug_assert_turn_authority(&baton);
                baton.enter();
                break RestoringTurn::main_job(job_key, tier, baton);
            }
            ServiceReturn::Sent => {
                wake = match receiver.as_channel().recv() {
                    Ok(wake) => wake,
                    Err(_) => std::process::abort(),
                };
            }
            ServiceReturn::WakeNext(next_wake) => {
                wake = next_wake;
            }
        }
    };
    abort_on_panic.disarm();
    turn
}

/// An OwnerStep wake carries no execution authority. Resolve the durable
/// expected step under the Baton; heap materialization happens only after the
/// original owner's JIT/carried/binding restoration has completed.
fn restoring_owner_step(
    owner: ThreadKey,
    parent: HostRequestKey,
    baton: TurnRight,
) -> RestoringTurn {
    baton.enter();
    let step = {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            std::process::abort();
        };
        let mut parked = runtime.parked.borrow_mut();
        match parked.hosts().awaiting_owner_step(parent) {
            Ok(step) if step.owner() == owner => step,
            Ok(_) | Err(_) => {
                tracing::error!(
                    ?owner,
                    ?parent,
                    "owner-step wake lost its durable requester correlation"
                );
                std::process::abort();
            }
        }
    };
    RestoringTurn {
        baton,
        disposition: OwnerRestore::Intermediate(step),
    }
}

/// One carrier job: wait for the Baton, build the Lisp thread's owner, run
/// its function, record the outcome and hand the Baton on. The carrier loop
/// parks the OS thread afterwards; the job's heap-pointer TLS is nulled at
/// that park, and the remaining cache resets run here at the start of a
/// reused job, before the new owner's prologue.
pub(super) fn run_carrier_job(
    job: CarrierJob,
    pool: &super::carrier::PoolShared,
    carrier: super::carrier::CarrierId,
) -> super::carrier::ParkResult {
    let CarrierJob {
        key,
        receiver,
        control,
        reused,
    } = job;
    // A panic here would drop the Baton with this thread's owner, and every
    // parked thread would wait for it forever: end the process instead.
    let abort_on_panic =
        crate::emacs_core::eval::AbortOnUnwind::arm("run-carrier-job", GREEN_CARRIER_ABORT_REASON);
    let mut receiver = OwnerReceive::new(key, receiver);
    let Ok(wake) = receiver.as_channel().recv() else {
        // The runtime went away before this thread ever ran; the pool is
        // draining and never reuses this slot.
        abort_on_panic.disarm();
        return super::carrier::ParkResult::Exit;
    };
    // A reused carrier went idle with its heap pointers park-nulled; prove it
    // did not acquire one while idle (debug builds), then run the deferred
    // cache resets. This is the first action of a reused job, before
    // `baton.enter` and before any owner or World state is installed. A fresh
    // carrier captures its pristine TLS reference instead.
    //
    // A reused carrier's reset returns the reinstall proof; it travels to the
    // owner constructor below, which is the only consumer. Dropping it here
    // (any early return) trips the fence in debug/test builds, because a
    // thread that has cleared the tables must not run Lisp again.
    let carrier_reset = if reused {
        super::carrier_tls::carrier_tls_idle_state_and_check();
        let cleared = super::carrier_tls::reset_carrier_tls();
        super::carrier_tls::carrier_tls_reset_and_check();
        Some(cleared)
    } else {
        super::carrier_tls::carrier_tls_job_started();
        None
    };
    #[cfg(test)]
    CARRIER_JOB_THREADS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .push((key.id(), std::thread::current().id()));
    // A reused carrier's park left the heap slot empty; a fresh carrier
    // starts empty. `new_green_owner` installs the World's heap below.
    debug_assert!(
        neovm_value::tagged::gc::carrier_heap_is_acceptable_for_job_start(),
        "carrier job starts with a stale TAGGED_HEAP TLS pointer"
    );
    let mut no_host: Option<&mut (dyn crate::emacs_core::eval::protocol::DisplayHost + 'static)> =
        None;
    let mut baton =
        receive_owner_turn(key, wake, &control, &mut receiver, &mut no_host).into_ordinary_baton();
    baton.clear_stowed_for_return();
    baton.enter();
    set_job_thread_name(key);
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::green_owner::begin_owner_turn();
    unstow_carried_state(&baton);
    let mut owner = match carrier_reset {
        Some(cleared) => Context::new_green_owner_with_turn_after_carrier_reset(&baton, cleared),
        None => Context::new_green_owner_with_turn(&baton),
    };
    unstow_owner_state(&mut owner, &baton);
    let completion_id = match owner.threads.get_thread(key.id()) {
        Some(thread) => thread.id(),
        None => std::process::abort(),
    };
    if control.lifecycle() == Lifecycle::Closing {
        // Main ended before this thread ever ran.
        let completion = match owner.threads.prepare_thread_completion(
            completion_id,
            crate::emacs_core::threads::CompletionExit::ClosingBeforeStart,
        ) {
            Ok(completion) => completion,
            Err(error) => error.fail_stop(),
        };
        if let Some(runtime) = baton.green_runtime().as_ref() {
            runtime.pending_starts.borrow_mut().remove(&key);
        }
        if baton.is_era() {
            owner.tagged_heap.close_alloc_regions();
        }
        stow_owner_state(&mut owner, &baton);
        owner.retire_green_owner();
        stow_carried_state(&baton);
        // Park-time heap-pointer nulls (see the prologue): the carrier must
        // name no heap or World object before it may be registered idle.
        // Park before publishing the exit: no other Lisp thread holds the
        // Baton until `finish` hands it on, so the idle registration is
        // visible to any dispatcher that runs after `exited` is observed.
        // SAFETY: `owner` is stowed and retired, carried World state is stowed,
        // no TLS heap loan is live, and the carrier prologue runs
        // `reset_carrier_tls()` before reusing this OS thread.
        unsafe { super::carrier_tls::park_carrier_tls() };
        if baton.is_era() {
            let proof =
                super::super::parallel_entry::world_seat::prove_retired_worker_stowed_for_era(
                    &baton,
                );
            baton.set_stowed_for_return(proof);
        }
        let parked = pool.park(carrier);
        let retired = baton.retire_thread_completion(completion);
        control.finish(retired, baton);
        abort_on_panic.disarm();
        return parked;
    }
    let outgoing_error = baton
        .green_runtime()
        .as_ref()
        .and_then(|runtime| runtime.outgoing_constant_error.take())
        .filter(|(previous, _)| *previous != key)
        .map(|(_, symbol)| symbol);
    // Enter the thread before its buffer: a buffer switch records itself as
    // the current thread's buffer.
    owner.threads.enter_thread(key.id());
    if let Some(buffer) = owner.threads.thread_current_buffer(key.id()) {
        owner.restore_current_buffer_if_live(buffer);
    }
    owner.threads.start_thread(key.id());
    // An error signalled into this thread before it ran stays pending: GNU's
    // first acquire comes before the thread has handlers, so
    // `post_acquire_global_lock` (src/thread.c:146-154) does not raise it
    // there, but leaves it in `error_symbol`. Nothing raises before the
    // function runs. Inside it, every wait sees the pending error and every
    // delivery point raises it.
    let function = baton
        .green_runtime()
        .as_ref()
        .and_then(|runtime| runtime.pending_starts.borrow_mut().remove(&key));
    owner.take_green_seat(
        key,
        Arc::clone(&control),
        receiver.into_worker_channel(),
        baton,
    );
    #[cfg(test)]
    if PANIC_NEXT_WORKER.swap(false, std::sync::atomic::Ordering::Relaxed) {
        panic!("test hook: a Green worker panics");
    }
    // GNU's analogous failure before a newborn thread has handlers crashes
    // the process. Keep the internal error as this thread's last-error;
    // established threads take the exact catchable path in green_park.
    let outcome = match (outgoing_error, function) {
        (Some(symbol), _) => Err(signal(
            neovm_value::error::LispCondition::SettingConstant,
            vec![Value::from_sym_id(symbol)],
        )),
        (None, Some(function)) => {
            owner.push_vm_root_frame();
            owner.push_vm_frame_root(function);
            let outcome = owner.apply(function, Vec::new());
            owner.pop_vm_root_frame();
            outcome
        }
        (None, None) => Ok(Value::NIL),
    };
    let exit = outcome.as_ref().err().and_then(Flow::shutdown_request);
    crate::emacs_core::threads::release_dying_thread_processes(&mut owner, key.id());
    // A kill-emacs is the process's, not this thread's: it is not recorded.
    let _ = crate::emacs_core::threads::finish_make_thread_result(
        &mut owner.threads,
        key.id(),
        outcome,
    );
    let completion = match owner.threads.prepare_thread_completion(
        completion_id,
        crate::emacs_core::threads::CompletionExit::Executed,
    ) {
        Ok(completion) => completion,
        Err(error) => error.fail_stop(),
    };
    let seat = owner.green_seat().expect("seated above");
    let mut baton = seat
        .take_baton()
        .expect("a finishing thread holds the Baton");
    if let Some(runtime) = baton.green_runtime().as_ref() {
        // GNU clears prev_thread when a thread exits: no outgoing unbind.
        runtime.outgoing_constant_error.set(None);
    }
    if let Some(request) = exit
        && control.lifecycle() == Lifecycle::Running
        && let Some(runtime) = baton.green_runtime().as_ref()
    {
        // GNU's `kill-emacs` exits the process from any thread: main runs
        // next, only to leave.
        runtime.exit.set(Some(request));
        control.prioritize(ThreadKey::Main);
    }
    if baton.is_era() {
        owner.tagged_heap.close_alloc_regions();
    }
    stow_owner_state(&mut owner, &baton);
    owner.retire_green_owner();
    stow_carried_state(&baton);
    // Park-time heap-pointer nulls (see the prologue): the carrier must name
    // no heap or World object before it may be registered idle. Idle
    // registration precedes the exit publication so a dispatcher that runs
    // after `exited` is observed always finds the slot parked.
    // SAFETY: `owner` is stowed and retired, carried World state is stowed,
    // no TLS heap loan is live, and the carrier prologue runs
    // `reset_carrier_tls()` before reusing this OS thread.
    unsafe { super::carrier_tls::park_carrier_tls() };
    if baton.is_era() {
        let proof =
            super::super::parallel_entry::world_seat::prove_retired_worker_stowed_for_era(&baton);
        baton.set_stowed_for_return(proof);
    }
    let parked = pool.park(carrier);
    let retired = baton.retire_thread_completion(completion);
    control.finish(retired, baton);
    abort_on_panic.disarm();
    parked
}

/// The World's thread-local state leaves this OS thread with the Baton
/// (`carried`).
fn stow_carried_state(baton: &TurnRight) {
    if let Some(runtime) = baton.green_runtime().as_ref() {
        runtime.carried.borrow_mut().stow();
        runtime.carried_holder.set(super::CarriedHolder::Stowed);
    }
}

/// The World's thread-local state arrives on this OS thread with the Baton.
fn unstow_carried_state(baton: &TurnRight) {
    if let Some(runtime) = baton.green_runtime().as_ref() {
        assert_eq!(
            runtime.carried_holder.get(),
            super::CarriedHolder::Stowed,
            "A-1: World carried TLS must be stowed before unstowing onto a Green owner"
        );
        runtime.carried.borrow_mut().unstow();
    }
}

/// The warm GNU-global state leaves OWNER with the Baton (`owner_carried`).
fn stow_owner_state(owner: &mut Context, baton: &TurnRight) {
    if let Some(runtime) = baton.green_runtime().as_ref() {
        let mut slot = runtime.owner_carried.borrow_mut();
        assert!(slot.is_none(), "the World's warm state is in two places");
        *slot = Some(super::owner_carried::OwnerCarried::take(owner));
    }
}

/// The warm GNU-global state arrives in OWNER with the Baton.
fn unstow_owner_state(owner: &mut Context, baton: &TurnRight) {
    let owner_slab = super::OwnerSlabId::from_slab(owner.ensure_owner_slab());
    let state = {
        let runtime = baton.green_runtime();
        let Some(runtime) = runtime.as_ref() else {
            return;
        };
        assert_eq!(
            runtime.carried_holder.get(),
            super::CarriedHolder::Stowed,
            "A-1: World warm carriers must be stowed before unstowing onto a Green owner"
        );
        runtime.carried_holder.set(super::CarriedHolder::Held {
            slab: owner_slab,
            thread: std::thread::current().id(),
        });
        runtime.owner_carried.borrow_mut().take()
    };
    if let Some(state) = state {
        state.put(owner);
    }
}

/// Linux `comm` name for a running job (diagnostics only). `std` fixes the
/// thread name at spawn, so the carrier renames the kernel view per job; other
/// platforms keep the carrier's spawn name.
fn set_job_thread_name(key: ThreadKey) {
    #[cfg(target_os = "linux")]
    {
        let name = format!("neovm-lisp-{}", key.id());
        let mut buf = [0u8; 16];
        let bytes = name.as_bytes();
        let n = bytes.len().min(buf.len() - 1);
        buf[..n].copy_from_slice(&bytes[..n]);
        // SAFETY: PR_SET_NAME copies a NUL-terminated string of at most 16
        // bytes from the buffer for the duration of the call.
        unsafe {
            libc::prctl(
                libc::PR_SET_NAME,
                buf.as_ptr() as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = key;
}

/// Test hook: `(Lisp thread id, OS thread id)` for every carrier job, in
/// dispatch order.
#[cfg(test)]
pub(crate) static CARRIER_JOB_THREADS: std::sync::Mutex<Vec<(u64, std::thread::ThreadId)>> =
    std::sync::Mutex::new(Vec::new());

/// Recorded `(Lisp thread id, OS thread id)` for every carrier job, in order.
#[cfg(test)]
pub(crate) fn carrier_job_threads_for_test() -> Vec<(u64, std::thread::ThreadId)> {
    CARRIER_JOB_THREADS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

const ERA_TRANSITION_ABORT_REASON: &str =
    "a seated Green era transition panicked between stow/TLS steps; aborting";
const GREEN_CARRIER_ABORT_REASON: &str =
    "a Green Lisp thread panicked; its Baton would be lost, so the process aborts";

/// Test hook: the next worker panics as it starts its function.
#[cfg(test)]
pub(crate) static PANIC_NEXT_WORKER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
