//! E6-P.4 live-Green parallel admission, era-open/teardown, and opt-in owner
//! execution loop.
//!
//! Closes the three architectural seams locked in `E6-P4-ADMISSION-PREREAD.md` r1:
//! - **Seam 1 (`prepare_era_from_live_green` + `E6-P4-I1`):** unwind-safe live
//!   `&mut Context` era-open transition `(a) surrender Solo -> (b) open keeper &
//!   Driver & Control::open_era -> (c) acquire initial Era turn` guarded by
//!   [`LiveEraOpenGuard`] so any error or panic either rolls back cleanly to
//!   `TurnRight::Solo(Baton)` or closes out the keeper/era cleanly.
//! - **Seam 2 (`teardown_live_parallel_era` + `E6-P4-I2`):** retire-by-wake
//!   (`Control::close()`, which wakes every blocked `Participant::Parallel`
//!   via `OwnerWake` and surfaces `Flow::shutdown`) followed by releasing
//!   Main's `TurnRight::Era` and exit-gated `Control::close_era(baton)` once
//!   every opt-in owner has retired via G5 Steps 1–6 and joined inside the
//!   keeper's `std::thread::scope`.
//! - **Seam 3 (`spawn_parallel_opt_in_thread` + `run_parallel_opt_in_owner`):**
//!   `b6`-capable opt-in owner running on E5.3a/E5.3b/E5.4a (`ChannelPort` +
//!   `ParallelOwnerControl` + `SerialRebindFrame` composing the independent
//!   `SERIAL_TURN_COLLECT_SCOPE` and `SERIAL_TURN_PARK_SCOPE` TLS bridges +
//!   single-turn G5 retirement), supporting Lisp execution, explicit
//!   `(garbage-collect)` (`L6.7c (c)`), and in-stack wait parking
//!   (`condition-wait`, `mutex-lock`, `thread-join`, `thread-yield`).

use super::super::Context;
use super::super::green::{
    Control, Lifecycle, SignalHint, ThreadKey, clear_current_thread_observations_without_ticket,
    restore_current_thread_observations, stash_current_thread_observations,
};
use super::super::world::{
    Baton, EraWorldHandle, TurnRight, freeze_live_legacy_roots, prepare_reference_free_transfer,
    recover_transferred_source,
};
use super::driver_core::{TurnStats, TurnStatsSnapshot};
use super::keeper_driver::{ChannelLend, ChannelPort, Driver, DriverEnd, GroupPort, KeeperMsg};
use super::owned_source::{
    EraGraceStats, EraGraceStatsSnapshot, KeeperEra, KeeperStartNotice, PreparedEraStart,
    ReturnedEraEnd, keeper_serve,
};
use super::owner_reserve_hub::{OwnerReserveHub, OwnerReserveStats, OwnerReserveStatsSnapshot};
use super::serial_park::{
    KeeperPort, LiveSerial, PortRefusal, SerialHome, give_back_initial_seat_releasing,
    receive_initial_seat,
};
use super::serial_ticket::LocalSerialOwner;
use super::serial_turn::OwnerSerialState;
use super::source_jit_backend::{self, SourceJitBackend};

/// Module-private capability seal proving the caller is inside
/// `live_admission.rs` before any `Context` or Lisp `Value` exists on the
/// parallel owner OS thread (`#20302` Item b).
pub(super) struct LiveAdmissionBootstrapSeal(());
use super::source_jit_cache::{self, SourceJitCache};
use super::source_jit_compiler::{self, SourceJitCompiler};
use super::thread_control::{
    ParallelOwnerControl, RegisteredParallelOwner, complete_parallel_owner_retirement,
    finish_live_turn_for_retire, with_park_scope_on_frame,
};
use super::world_seat::{ParkedWorldSeat, prove_stowed_for_era_switch};
use crate::emacs_core::jit::parallel::NmjitCodeRegistry;
use neovm_value::error::Flow;
use neovm_value::tagged::collection_reads::SourceObservationError;
use neovm_value::tagged::gc::heap_transfer::{PendingHeapReturn, TransferError};
use neovm_value::tagged::gc::{
    Gen1Admission, Mutator, MutatorPermit, RegistrationError, RendezvousError,
};
use neovm_value::value::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Default per-owner root capacity registered on the keeper era.
const OWNER_ROOT_CAPACITY: usize = 64;

/// Bounded wait for parked opt-in owners to wake and exit during teardown
/// (`E6-P4-I2`).
#[cfg(not(test))]
const TEARDOWN_OWNER_EXIT_BOUND: Duration = Duration::from_secs(30);
#[cfg(test)]
const TEARDOWN_OWNER_EXIT_BOUND: Duration = Duration::from_secs(5);

/// Why live-Green era-open refused before admitting an opt-in owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveEraOpenError {
    NotSeatedMain,
    NotSolo,
    GcBusy,
    Closing,
    SeatPark,
    DrainFailed,
    HeapInvariantViolated,
    DisplayAuthorityBusy,
    ObservationCertificatesHeld,
    /// Structural bug: one or more observation certificates survived
    /// `Context::release_observation_certificates_for_era_transition()`.
    ObservationCertificateReleaseSurvivor(
        neovm_value::tagged::collection_reads::LiveCertificateHolders,
    ),
    TransferFailed,
    KeeperStartFailed,
    OpenEraFailed,
    InitialTurnFailed,
    NativeActivation,
    LegacyJitBusy,
    LegacyJitWithdrawalFailed,
    DeferredToBetweenCommands,
    ActivationRefused,
    #[cfg(test)]
    InjectedFault,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveEraOpenFault {
    FailAfterSurrenderBeforeOpen,
    PanicAfterSurrenderBeforeOpen,
    FailKeeperSpawn,
    PanicAfterIdleKeeperSpawn,
    FailAfterOpenBeforeAcquire,
    FailLegacyJitWithdrawalStructural,
}

#[cfg(test)]
static INJECTED_ERA_OPEN_FAULT: Mutex<Option<LiveEraOpenFault>> = Mutex::new(None);

#[cfg(test)]
static ERA_OPEN_ATTEMPTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
static KEEPER_SPAWNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
static ERA_OPEN_PARKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn era_open_attempts_for_test() -> usize {
    ERA_OPEN_ATTEMPTS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn keeper_spawns_for_test() -> usize {
    KEEPER_SPAWNS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn era_open_parks_for_test() -> usize {
    ERA_OPEN_PARKS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn set_era_open_fault_for_test(fault: Option<LiveEraOpenFault>) {
    *INJECTED_ERA_OPEN_FAULT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = fault;
}

#[cfg(test)]
fn take_era_open_fault_matching(expected: LiveEraOpenFault) -> bool {
    let mut slot = INJECTED_ERA_OPEN_FAULT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *slot == Some(expected) {
        *slot = None;
        true
    } else {
        false
    }
}

/// Request sent from Main/Baton to the keeper thread's `between_stops_hook`
/// to register and spawn a newly admitted opt-in parallel owner.
struct PendingOwnerSpawn {
    owner_id: u64,
    owner_inbox: mpsc::Sender<KeeperMsg>,
    registered: RegisteredParallelOwner,
    world_handle: EraWorldHandle,
}

/// Join handle for the dedicated keeper OS thread.
///
/// Returns `Ok(None)` when the keeper was spawned idle and rolled back before
/// receiving `PreparedEraStart`, `Ok(Some(ReturnedEraEnd))` after a normal era
/// exit, or `Err(KeeperStartNotice)` if `keeper_serve` refused admission.
type KeeperJoinHandle = std::thread::JoinHandle<Result<Option<ReturnedEraEnd>, KeeperStartNotice>>;

/// Keeper OS thread already spawned and waiting for its `PreparedEraStart`.
///
/// Spawning the OS thread BEFORE transferring `Baton` out of
/// `LiveEraOpenGuard<SoloSurrendered>` ensures OS thread creation failure
/// (`EAGAIN` / `ENOMEM` / injected `FailKeeperSpawn`) happens while `Baton` is
/// still owned non-optionally by the guard and rolls back cleanly.
type KeeperReadyPayload = (
    GroupPort,
    mpsc::Sender<KeeperMsg>,
    Arc<NmjitCodeRegistry>,
    Arc<EraGraceStats>,
    Arc<OwnerReserveStats>,
);

struct SpawnedIdleKeeper {
    start_tx: mpsc::SyncSender<PreparedEraStart>,
    ready_rx: mpsc::Receiver<Result<KeeperReadyPayload, KeeperStartNotice>>,
    keeper_join: KeeperJoinHandle,
    driver_drained: Arc<AtomicBool>,
    turn_stats: Arc<TurnStats>,
    pending_spawns: Arc<Mutex<VecDeque<PendingOwnerSpawn>>>,
}

/// Main-thread-confined receipts proving Main's legacy serial JIT cache,
/// backend, and compiler scopes were withdrawn for the lifetime of an open
/// parallel era.
struct WithdrawnLegacyJit {
    _cache: SourceJitCache,
    _backend: SourceJitBackend,
    _compiler: SourceJitCompiler,
}
/// Live parallel era state owned by `GreenRuntime` from the first opt-in
/// admission until `green_teardown`.
pub(crate) struct LiveEraRuntime {
    pending_return: Option<PendingHeapReturn>,
    saved_observation_placeholder: Option<Box<dyn std::any::Any>>,
    keeper_join: Option<KeeperJoinHandle>,
    driver_drained: Arc<AtomicBool>,
    turn_stats: Arc<TurnStats>,
    inbox: Option<mpsc::Sender<KeeperMsg>>,
    pending_spawns: Arc<Mutex<VecDeque<PendingOwnerSpawn>>>,
    next_owner_id: AtomicU64,
    /// Era-scoped `nmjit` executable code registry shared between Main,
    /// admitted owners, and the keeper's stop-bound grace reclamation (`B18`).
    nmjit_registry: Arc<NmjitCodeRegistry>,
    /// Production counters for keeper `EraGraceReceipt` reclamation (`B18`).
    grace_stats: Arc<EraGraceStats>,
    /// Production counters for per-era `OwnerReserveHub` grants/refusals (A2b).
    owner_reserve_stats: Arc<OwnerReserveStats>,
    /// Type-erased `WithdrawnLegacyJit` receipts retained for the open parallel
    /// era. Erased to `Box<dyn Any>` (matching `saved_observation_placeholder`)
    /// so `LiveEraRuntime`'s auto-trait graph stays unchanged.
    _withdrawn_legacy_jit: Option<Box<dyn std::any::Any>>,
}

impl std::fmt::Debug for LiveEraRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveEraRuntime")
            .field("has_pending_return", &self.pending_return.is_some())
            .field("has_keeper_join", &self.keeper_join.is_some())
            .field("has_inbox", &self.inbox.is_some())
            .finish_non_exhaustive()
    }
}

/// Fail-closed RAII guard armed ONLY across irreversible by-value state
/// transitions (`transfer_to_keeper`, `open_era_on_control`, `commit`) where
/// ownership is temporarily on the local stack between two typestate guards.
///
/// If an unexpected panic unwinds while armed, `Drop` aborts fail-closed
/// rather than silently returning to Lisp with `Control::SoloSurrendered` or
/// parked `TAGGED_HEAP` TLS. Disarmed via [`Self::disarm`] as soon as the
/// target typestate guard is constructed or rollback finishes.
struct AbortOnUnwind(&'static str);

impl AbortOnUnwind {
    #[inline]
    fn arm(step: &'static str) -> Self {
        Self(step)
    }

    #[inline]
    fn disarm(self) {
        std::mem::forget(self);
    }
}

impl Drop for AbortOnUnwind {
    fn drop(&mut self) {
        tracing::error!(
            step = self.0,
            "E6-P4-I1: panic during non-recoverable era-open transition; aborting fail-closed"
        );
        std::process::abort();
    }
}

/// Main-thread resources shared across every active typestate phase of
/// [`LiveEraOpenGuard`]. Plain struct with no `Drop` and zero `Option` fields.
struct OpenContext<'a> {
    ctx: &'a mut Context,
    control: Arc<Control>,
    parked: ParkedWorldSeat,
}

impl<'a> OpenContext<'a> {
    /// Restore `Control::SoloActive` and Main's `TAGGED_HEAP` TLS directly
    /// from an un-transferred `Baton`.
    fn restore_from_baton(self, baton: Baton) {
        let solo_right = self
            .control
            .restore_surrendered_solo(baton)
            .expect("E6-P4-I1 rollback: Control must be in SoloSurrendered");
        self.parked.resume_with_turn_right(self.ctx, solo_right);
    }

    /// Unified rollback restore from a joined `ReturnedEraEnd` back to
    /// `Control::SoloActive` with Main's `TAGGED_HEAP` TLS reinstalled.
    fn restore_from_returned_end(
        self,
        pending_return: PendingHeapReturn,
        saved_observation_placeholder: Box<dyn std::any::Any>,
        returned_end: ReturnedEraEnd,
        close_control_era: bool,
    ) {
        self.ctx.with_green_runtime(|rt| {
            rt.carried.borrow_mut().reset_observations_to_placeholder();
        });
        restore_current_thread_observations(saved_observation_placeholder);
        let restored = match pending_return.restore(returned_end.into_heap_transfer()) {
            Ok(restored) => restored,
            Err(failure) => {
                tracing::error!(
                    ?failure,
                    "E6-P4-I1 rollback: PendingHeapReturn::restore failed; aborting fail-closed"
                );
                std::process::abort();
            }
        };
        // SAFETY: Main's OS thread is the original transfer source; the keeper
        // joined and no other World loan exists.
        let (baton, _roots, transfer_pub) = match unsafe { recover_transferred_source(restored) } {
            Ok(parts) => parts,
            Err(failure) => {
                tracing::error!(
                    ?failure,
                    "E6-P4-I1 rollback: recover_transferred_source failed; aborting fail-closed"
                );
                std::process::abort();
            }
        };
        // Put the restored canonical ObservationWorld into stowed
        // `GreenRuntime::carried` so `resume_with_turn_right`'s
        // `unstow_serial_world_state` installs it cleanly onto Main's TLS.
        self.ctx
            .with_green_runtime(|rt| rt.carried.borrow_mut().swap_observations_only());
        let solo_right = if close_control_era {
            let (right, era_wh, _unused) = self
                .control
                .close_era(baton)
                .expect("E6-P4-I1 rollback: close_era succeeds with zero owners");
            drop(era_wh);
            right
        } else {
            self.control
                .restore_surrendered_solo(baton)
                .expect("E6-P4-I1 rollback: restore_surrendered_solo succeeds")
        };
        self.parked.resume_with_turn_right(self.ctx, solo_right);
        let _ = super::super::green::retire_transfer_publication_on_main(self.ctx, transfer_pub);
    }
}

/// Marker trait implemented ONLY by active, uncommitted era-open phases.
///
/// There is NO `Committed` sentinel variant or no-op rollback state anywhere:
/// every [`LiveEraOpenGuard`] unconditionally runs its phase's rollback on
/// `Drop` unless consumed by a typed state transition or [`LiveEraOpenGuard::commit`].
trait OpenPhaseRollback<'a>: Sized {
    fn rollback(self, open: OpenContext<'a>);
}

/// Linear typestate RAII guard enforcing **`E6-P4-I1`** across the live-Green
/// era-open transition:
/// `SoloSurrendered -> IdleKeeperSpawned -> KeeperStarting -> KeeperStarted -> EraOpened -> commit()`.
///
/// Invalid states (`(SoloSurrendered, baton = None)`, `Committed` sentinel
/// during transitions, partial `Option` fields) are unrepresentable by
/// construction.
struct LiveEraOpenGuard<'a, S: OpenPhaseRollback<'a>> {
    inner: std::mem::ManuallyDrop<(OpenContext<'a>, S)>,
}

impl<'a, S: OpenPhaseRollback<'a>> LiveEraOpenGuard<'a, S> {
    fn new(open: OpenContext<'a>, state: S) -> Self {
        Self {
            inner: std::mem::ManuallyDrop::new((open, state)),
        }
    }

    fn into_parts(self) -> (OpenContext<'a>, S) {
        let mut this = std::mem::ManuallyDrop::new(self);
        // SAFETY: `this` is wrapped in `ManuallyDrop`, suppressing `Drop`, so
        // `this.inner` is taken out exactly once and never read again.
        unsafe { std::mem::ManuallyDrop::take(&mut this.inner) }
    }
}

impl<'a, S: OpenPhaseRollback<'a>> Drop for LiveEraOpenGuard<'a, S> {
    fn drop(&mut self) {
        // SAFETY: `Drop::drop` runs at most once and never runs after
        // `into_parts()` suppressed drop via `ManuallyDrop`.
        let (open, state) = unsafe { std::mem::ManuallyDrop::take(&mut self.inner) };
        state.rollback(open);
    }
}

/// Phase 1: `Control::surrender_solo_for_era` succeeded; `Baton` is owned
/// non-optionally on Main's OS thread and no keeper thread has been spawned yet.
struct SoloSurrendered {
    baton: Baton,
}

impl<'a> OpenPhaseRollback<'a> for SoloSurrendered {
    fn rollback(self, open: OpenContext<'a>) {
        open.restore_from_baton(self.baton);
    }
}

/// Phase 2: the idle keeper OS thread is spawned and waiting on `start_rx`,
/// while `Baton` is STILL owned non-optionally on Main's OS thread across all
/// preflights (`pull_observations_to_tls`, `era_world_handle`,
/// `parallel_epoch_retention`, `drain_to_quiescent`, `Gen1Admission::check`,
/// `preflight_era_supported`, `freeze_live_legacy_roots`).
struct IdleKeeperSpawned {
    baton: Baton,
    observations_pulled_out: bool,
    idle_keeper: SpawnedIdleKeeper,
}

impl<'a> OpenPhaseRollback<'a> for IdleKeeperSpawned {
    fn rollback(self, open: OpenContext<'a>) {
        let Self {
            baton,
            observations_pulled_out,
            idle_keeper,
        } = self;
        // Dropping `start_tx` wakes the idle keeper thread to exit cleanly
        // with `Ok(None)` without ever touching the World.
        drop(idle_keeper.start_tx);
        let _ = open
            .ctx
            .with_reclaim_suspended_for_os_wait("live_admission_rollback_idle_keeper_join", |_| {
                idle_keeper.keeper_join.join()
            });
        if observations_pulled_out {
            open.ctx
                .with_green_runtime(|rt| rt.carried.borrow_mut().swap_observations_only());
        }
        open.restore_from_baton(baton);
    }
}

/// Phase 3: `Baton` has been transferred into `PreparedHeapTransfer` and sent
/// to the already-spawned keeper thread; Main is awaiting `ready_rx.recv()`.
struct KeeperStarting {
    pending_return: PendingHeapReturn,
    saved_observation_placeholder: Box<dyn std::any::Any>,
    keeper_join: KeeperJoinHandle,
    driver_drained: Arc<AtomicBool>,
    turn_stats: Arc<TurnStats>,
    world_handle: EraWorldHandle,
}

impl<'a> OpenPhaseRollback<'a> for KeeperStarting {
    fn rollback(self, open: OpenContext<'a>) {
        let Self {
            pending_return,
            saved_observation_placeholder,
            keeper_join,
            driver_drained: _,
            turn_stats: _,
            world_handle,
        } = self;
        drop(world_handle);
        match open.ctx.with_reclaim_suspended_for_os_wait(
            "live_admission_rollback_starting_keeper_join",
            |_| keeper_join.join(),
        ) {
            Ok(Ok(Some(returned_end))) => {
                open.restore_from_returned_end(
                    pending_return,
                    saved_observation_placeholder,
                    returned_end,
                    false,
                );
            }
            Ok(Err(notice)) => {
                // `ScopedEraFailure` permanently poisons and retains
                // `WorldLoan` inside `!Send ManuallyDrop<EraScope>`. Never
                // return to Lisp with `SoloSurrendered` and parked `TAGGED_HEAP`
                // TLS; fail closed.
                tracing::error!(
                    ?notice,
                    "E6-P4-I1 rollback: unrecoverable keeper admission failure after transfer; aborting fail-closed"
                );
                std::process::abort();
            }
            Ok(Ok(None)) | Err(_) => {
                tracing::error!(
                    "E6-P4-I1 rollback: keeper thread terminated unexpectedly during startup; aborting fail-closed"
                );
                std::process::abort();
            }
        }
    }
}

/// Phase 4: the keeper acknowledged readiness and is running `keeper_serve` +
/// `Driver::run()`, before `Control::open_era` has committed.
struct KeeperStarted {
    pending_return: PendingHeapReturn,
    saved_observation_placeholder: Box<dyn std::any::Any>,
    keeper_join: KeeperJoinHandle,
    driver_drained: Arc<AtomicBool>,
    turn_stats: Arc<TurnStats>,
    inbox: mpsc::Sender<KeeperMsg>,
    nmjit_registry: Arc<NmjitCodeRegistry>,
    grace_stats: Arc<EraGraceStats>,
    owner_reserve_stats: Arc<OwnerReserveStats>,
    world_handle: EraWorldHandle,
    group_port: GroupPort,
}

impl<'a> OpenPhaseRollback<'a> for KeeperStarted {
    fn rollback(self, open: OpenContext<'a>) {
        let Self {
            pending_return,
            saved_observation_placeholder,
            keeper_join,
            driver_drained: _,
            turn_stats: _,
            inbox,
            nmjit_registry: _,
            grace_stats: _,
            owner_reserve_stats: _,
            world_handle,
            group_port,
        } = self;
        group_port.exit();
        drop(inbox);
        drop(world_handle);
        match open.ctx.with_reclaim_suspended_for_os_wait(
            "live_admission_rollback_started_keeper_join",
            |_| keeper_join.join(),
        ) {
            Ok(Ok(Some(returned_end))) => {
                open.restore_from_returned_end(
                    pending_return,
                    saved_observation_placeholder,
                    returned_end,
                    false,
                );
            }
            Ok(Err(notice)) => {
                tracing::error!(
                    ?notice,
                    "E6-P4-I1 rollback: started keeper exited with error; aborting fail-closed"
                );
                std::process::abort();
            }
            Ok(Ok(None)) | Err(_) => {
                tracing::error!(
                    "E6-P4-I1 rollback: started keeper terminated unexpectedly; aborting fail-closed"
                );
                std::process::abort();
            }
        }
    }
}

/// Phase 5: `Control::open_era` committed; Main is about to acquire its
/// initial `TurnRight::Era` and commit into [`LiveEraRuntime`].
struct EraOpened {
    pending_return: PendingHeapReturn,
    saved_observation_placeholder: Box<dyn std::any::Any>,
    keeper_join: KeeperJoinHandle,
    driver_drained: Arc<AtomicBool>,
    turn_stats: Arc<TurnStats>,
    inbox: mpsc::Sender<KeeperMsg>,
    nmjit_registry: Arc<NmjitCodeRegistry>,
    grace_stats: Arc<EraGraceStats>,
    owner_reserve_stats: Arc<OwnerReserveStats>,
}

impl<'a> OpenPhaseRollback<'a> for EraOpened {
    fn rollback(self, open: OpenContext<'a>) {
        let Self {
            pending_return,
            saved_observation_placeholder,
            keeper_join,
            driver_drained: _,
            turn_stats: _,
            inbox,
            nmjit_registry: _,
            grace_stats: _,
            owner_reserve_stats: _,
        } = self;
        if let Some(gp) = open.control.take_era_port_for_exit() {
            gp.exit();
        }
        drop(inbox);
        match open.ctx.with_reclaim_suspended_for_os_wait(
            "live_admission_rollback_opened_keeper_join",
            |_| keeper_join.join(),
        ) {
            Ok(Ok(Some(returned_end))) => {
                open.restore_from_returned_end(
                    pending_return,
                    saved_observation_placeholder,
                    returned_end,
                    true,
                );
            }
            Ok(Err(notice)) => {
                tracing::error!(
                    ?notice,
                    "E6-P4-I1 rollback: opened-era keeper exited with error; aborting fail-closed"
                );
                std::process::abort();
            }
            Ok(Ok(None)) | Err(_) => {
                tracing::error!(
                    "E6-P4-I1 rollback: opened-era keeper terminated unexpectedly; aborting fail-closed"
                );
                std::process::abort();
            }
        }
    }
}

impl<'a> LiveEraOpenGuard<'a, SoloSurrendered> {
    fn baton_ref(&self) -> &Baton {
        &self.inner.1.baton
    }

    fn heap_ptr(&self) -> *mut neovm_value::tagged::gc::TaggedHeap {
        self.inner.0.ctx.tagged_heap.heap_root().as_ptr()
    }

    /// Spawn the idle keeper OS thread BEFORE moving `Baton` out of
    /// `SoloSurrendered`, after all cheap and fallible preflights (including
    /// heap support, display authority release, and live observation
    /// certificate checks) have passed.
    ///
    /// Takes `admission` by value and explicitly drops it BEFORE rolling back
    /// `self` on any failure so the heap `CollectorLoan` is always released
    /// before `SoloSurrendered::rollback` restores `Control::SoloActive` and
    /// Main's `TAGGED_HEAP` TLS.
    fn spawn_idle_keeper<'b>(
        self,
        admission: Gen1Admission<'b>,
    ) -> Result<(LiveEraOpenGuard<'a, IdleKeeperSpawned>, Gen1Admission<'b>), LiveEraOpenError>
    {
        #[cfg(test)]
        if take_era_open_fault_matching(LiveEraOpenFault::FailKeeperSpawn) {
            drop(admission);
            return Err(LiveEraOpenError::KeeperStartFailed);
        }

        let pending_spawns: Arc<Mutex<VecDeque<PendingOwnerSpawn>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let keeper_spawns = Arc::clone(&pending_spawns);
        let driver_drained = Arc::new(AtomicBool::new(false));
        let keeper_drained = Arc::clone(&driver_drained);
        let turn_stats = Arc::new(TurnStats::default());
        let keeper_stats = Arc::clone(&turn_stats);
        let (start_tx, start_rx) = mpsc::sync_channel::<PreparedEraStart>(1);
        let (ready_tx, ready_rx) =
            mpsc::sync_channel::<Result<KeeperReadyPayload, KeeperStartNotice>>(1);

        #[cfg(test)]
        KEEPER_SPAWNS.fetch_add(1, Ordering::Relaxed);

        let keeper_join = match std::thread::Builder::new()
            .name("neomacs-keeper".to_string())
            .spawn(move || {
                let Ok(prepared) = start_rx.recv() else {
                    // Main rolled back during preflight before transferring
                    // the heap; exit cleanly without touching any World state.
                    return Ok(None);
                };
                let outcome = keeper_serve(prepared, |era| {
                    std::thread::scope(|scope| {
                        let (inbox_tx, inbox_rx) = mpsc::channel::<KeeperMsg>();
                        let mut driver =
                            Driver::new(era, inbox_rx).with_turn_stats(Arc::clone(&keeper_stats));
                        #[cfg(test)]
                        {
                            // E7-P D3: test suites use 100ms overdue bound so
                            // production's 5s threshold stays out of test noise.
                            driver = driver.with_stop_bound(Duration::from_millis(100));
                        }
                        let group_link = driver.enroll_group();
                        let group_port = GroupPort::new(inbox_tx.clone(), group_link);
                        if ready_tx
                            .send(Ok((
                                group_port,
                                inbox_tx,
                                Arc::clone(era.nmjit_registry()),
                                Arc::clone(era.grace_stats()),
                                Arc::clone(era.owner_reserve_stats()),
                            )))
                            .is_err()
                        {
                            return;
                        }
                        let spawns_ref = &keeper_spawns;
                        let owner_handles = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                        let hook_handles = std::rc::Rc::clone(&owner_handles);
                        driver = driver.with_between_stops_hook(move |drv| {
                            let mut handles = hook_handles.borrow_mut();
                            drain_pending_spawns(era, scope, drv, spawns_ref, &mut handles);
                        });
                        if driver.run() == DriverEnd::Drained {
                            keeper_drained.store(true, Ordering::Release);
                        }
                        // Explicitly join every scoped owner OS thread (real
                        // OS join, completing all TLS destructors) before
                        // `keeper_serve` finishes the era.
                        for handle in owner_handles.borrow_mut().drain(..) {
                            let _ = handle.join();
                        }
                    });
                });
                match outcome {
                    Ok((end, ())) => Ok(Some(end)),
                    Err(failure) => {
                        let notice = failure.notice();
                        let _ = ready_tx.send(Err(notice));
                        Err(notice)
                    }
                }
            }) {
            Ok(join) => join,
            Err(_) => {
                drop(admission);
                return Err(LiveEraOpenError::KeeperStartFailed);
            }
        };

        let idle_keeper = SpawnedIdleKeeper {
            start_tx,
            ready_rx,
            keeper_join,
            driver_drained,
            turn_stats,
            pending_spawns,
        };
        let (open, SoloSurrendered { baton }) = self.into_parts();
        Ok((
            LiveEraOpenGuard::new(
                open,
                IdleKeeperSpawned {
                    baton,
                    observations_pulled_out: false,
                    idle_keeper,
                },
            ),
            admission,
        ))
    }
}

impl<'a> LiveEraOpenGuard<'a, IdleKeeperSpawned> {
    fn baton_ref(&self) -> &Baton {
        &self.inner.1.baton
    }

    fn heap_ptr(&self) -> *mut neovm_value::tagged::gc::TaggedHeap {
        self.inner.0.ctx.tagged_heap.heap_root().as_ptr()
    }

    #[cfg(feature = "jit")]
    fn invalidate_function_bindings_for_era_open(&mut self) {
        // Bump `function_epoch` while Main still holds strict Solo exclusivity
        // (before `transfer_to_keeper`) so any live `Vm::recent_interpreter_call`
        // entry cached prior to era entry is invalidated without carrying an
        // `nmjit_epoch` on the hot Bcall hit path (`S4`). Note: a `Vm` created
        // after era teardown stays `InterpreterOnly` for life (`vm.rs:3028`).
        self.inner.0.ctx.obarray.invalidate_all_function_bindings(
            neovm_value::symbol::FunctionEpochBump::InternalCellWrite,
        );
    }

    fn pull_observations_to_tls(&mut self) {
        if !self.inner.1.observations_pulled_out {
            self.inner
                .0
                .ctx
                .with_green_runtime(|rt| rt.carried.borrow_mut().swap_observations_only());
            self.inner.1.observations_pulled_out = true;
        }
    }

    /// Atomically transfer `Baton` into the already-spawned keeper thread and
    /// advance to `LiveEraOpenGuard<KeeperStarting>`.
    ///
    /// `AbortOnUnwind` protects the narrow by-value transfer window so even an
    /// unexpected panic inside `prepare_reference_free_transfer` or channel
    /// send fails closed instead of silently skipping rollback.
    #[allow(clippy::type_complexity)]
    fn transfer_to_keeper(
        self,
        admission: Gen1Admission<'_>,
        frozen: neovm_value::tagged::gc::FrozenLegacyRoots,
        world_handle: EraWorldHandle,
    ) -> Result<
        (
            LiveEraOpenGuard<'a, KeeperStarting>,
            mpsc::Receiver<Result<KeeperReadyPayload, KeeperStartNotice>>,
            Arc<Mutex<VecDeque<PendingOwnerSpawn>>>,
        ),
        LiveEraOpenError,
    > {
        let abort_guard = AbortOnUnwind::arm("transfer_to_keeper");
        let (
            open,
            IdleKeeperSpawned {
                baton,
                observations_pulled_out,
                idle_keeper,
            },
        ) = self.into_parts();

        // SAFETY: `park_seated` uninstalled carrier heap TLS, `drain_to_quiescent`
        // quiesced the heap, and `baton` is the sole World authority.
        let (pending_return, transfer) =
            match unsafe { prepare_reference_free_transfer(admission, baton, frozen) } {
                Ok(pair) => pair,
                Err(failure) => {
                    let (reason, admission, owner, _roots, _obs) = failure.into_parts();
                    tracing::warn!(?reason, "E6-P.4 prepare_reference_free_transfer refused");
                    let err = match reason {
                        TransferError::Observations(SourceObservationError::LiveCertificates) => {
                            LiveEraOpenError::ObservationCertificatesHeld
                        }
                        _ => LiveEraOpenError::TransferFailed,
                    };
                    drop(admission);
                    let baton = Baton::from_world_loan(owner);
                    let restored_guard = LiveEraOpenGuard::new(
                        open,
                        IdleKeeperSpawned {
                            baton,
                            observations_pulled_out,
                            idle_keeper,
                        },
                    );
                    abort_guard.disarm();
                    drop(restored_guard);
                    return Err(err);
                }
            };

        // Preserve `PendingHeapReturn`'s exact observation placeholder out of
        // Main's TLS so resuming Main (and any Baton workers) during the live
        // era cannot displace it before `PendingHeapReturn::restore()`.
        let saved_observation_placeholder = stash_current_thread_observations();

        let SpawnedIdleKeeper {
            start_tx,
            ready_rx,
            keeper_join,
            driver_drained,
            turn_stats,
            pending_spawns,
        } = idle_keeper;
        let prepared = PreparedEraStart::from_heap_transfer(transfer);
        if let Err(mpsc::SendError(prepared)) = start_tx.send(prepared) {
            // The idle keeper exited before reading `start_rx`, so `prepared`
            // never entered `keeper_serve` and returns cleanly to Main.
            let _ = open.ctx.with_reclaim_suspended_for_os_wait(
                "live_admission_send_failed_keeper_join",
                |_| keeper_join.join(),
            );
            drop(world_handle);
            let returned_end = ReturnedEraEnd::from_transfer(prepared.into_heap_transfer())
                .expect("unstarted PreparedHeapTransfer returns cleanly to source");
            open.restore_from_returned_end(
                pending_return,
                saved_observation_placeholder,
                returned_end,
                false,
            );
            abort_guard.disarm();
            return Err(LiveEraOpenError::KeeperStartFailed);
        }

        let next = LiveEraOpenGuard::new(
            open,
            KeeperStarting {
                pending_return,
                saved_observation_placeholder,
                keeper_join,
                driver_drained,
                turn_stats,
                world_handle,
            },
        );
        abort_guard.disarm();
        Ok((next, ready_rx, pending_spawns))
    }
}

impl<'a> LiveEraOpenGuard<'a, KeeperStarting> {
    /// Block on the keeper's readiness handshake while `KeeperStarting` stays
    /// armed, advancing to `LiveEraOpenGuard<KeeperStarted>` only on success.
    fn await_ready(
        mut self,
        ready_rx: mpsc::Receiver<Result<KeeperReadyPayload, KeeperStartNotice>>,
    ) -> Result<LiveEraOpenGuard<'a, KeeperStarted>, LiveEraOpenError> {
        let (group_port, inbox, nmjit_registry, grace_stats, owner_reserve_stats) = match self
            .inner
            .0
            .ctx
            .with_reclaim_suspended_for_os_wait("live_admission_await_ready", |_| ready_rx.recv())
        {
            Ok(Ok(payload)) => payload,
            Ok(Err(notice)) => {
                tracing::warn!(?notice, "E6-P.4 keeper thread refused era admission");
                return Err(LiveEraOpenError::KeeperStartFailed);
            }
            Err(_) => {
                tracing::warn!("E6-P.4 keeper readiness channel closed before startup");
                return Err(LiveEraOpenError::KeeperStartFailed);
            }
        };

        let (
            open,
            KeeperStarting {
                pending_return,
                saved_observation_placeholder,
                keeper_join,
                driver_drained,
                turn_stats,
                world_handle,
            },
        ) = self.into_parts();
        Ok(LiveEraOpenGuard::new(
            open,
            KeeperStarted {
                pending_return,
                saved_observation_placeholder,
                keeper_join,
                driver_drained,
                turn_stats,
                inbox,
                nmjit_registry,
                grace_stats,
                owner_reserve_stats,
                world_handle,
                group_port,
            },
        ))
    }
}

impl<'a> LiveEraOpenGuard<'a, KeeperStarted> {
    fn open_era_on_control(self) -> Result<LiveEraOpenGuard<'a, EraOpened>, LiveEraOpenError> {
        let abort_guard = AbortOnUnwind::arm("open_era_on_control");
        let (
            open,
            KeeperStarted {
                pending_return,
                saved_observation_placeholder,
                keeper_join,
                driver_drained,
                turn_stats,
                inbox,
                nmjit_registry,
                grace_stats,
                owner_reserve_stats,
                world_handle,
                group_port,
            },
        ) = self.into_parts();

        match open.control.open_era(world_handle, group_port) {
            Ok(()) => {
                if let Some((waiter, _, _)) = open.control.era_between_commands_handles() {
                    fn mirror_ring_waiter_to_async_attention(raised: bool) {
                        if raised {
                            neovm_value::quit::ASYNC_ATTENTION.raise_ring_waiter();
                        } else {
                            neovm_value::quit::ASYNC_ATTENTION.clear_ring_waiter();
                        }
                    }
                    waiter.attach_attention_hook(mirror_ring_waiter_to_async_attention);
                }
                let next = LiveEraOpenGuard::new(
                    open,
                    EraOpened {
                        pending_return,
                        saved_observation_placeholder,
                        keeper_join,
                        driver_drained,
                        turn_stats,
                        inbox,
                        nmjit_registry,
                        grace_stats,
                        owner_reserve_stats,
                    },
                );
                abort_guard.disarm();
                Ok(next)
            }
            Err((world_handle, group_port, _err)) => {
                let rollback_guard = LiveEraOpenGuard::new(
                    open,
                    KeeperStarted {
                        pending_return,
                        saved_observation_placeholder,
                        keeper_join,
                        driver_drained,
                        turn_stats,
                        inbox,
                        nmjit_registry,
                        grace_stats,
                        owner_reserve_stats,
                        world_handle,
                        group_port,
                    },
                );
                abort_guard.disarm();
                drop(rollback_guard);
                Err(LiveEraOpenError::OpenEraFailed)
            }
        }
    }
}

impl<'a> LiveEraOpenGuard<'a, EraOpened> {
    /// Acquire the Baton group's initial `TurnRight::Era` while Main's
    /// `WorldSeat` is parked (`EPOCH_INACTIVE`), asserting F6 inactivity in
    /// release BEFORE `await_world()` blocks on the keeper channel (G6 F6/B.2).
    fn acquire_initial_era_turn(&mut self) -> Result<TurnRight, LiveEraOpenError> {
        self.inner
            .0
            .ctx
            .assert_reclaim_inactive_for_park("LiveEraOpenGuard::acquire_initial_era_turn");
        self.inner
            .0
            .control
            .acquire_initial_era_turn()
            .map_err(|_| LiveEraOpenError::InitialTurnFailed)
    }

    /// Commit the already-opened era and withdraw Main's legacy serial JIT at
    /// the exact commit boundary (after all fallible transfer/open/turn steps
    /// have already succeeded).
    ///
    /// Rollback safety (P1):
    /// - Any refusal before this function (`transfer_to_keeper`, `await_ready`,
    ///   `open_era_on_control`, `acquire_initial_era_turn`) never touches the
    ///   one-way `ManuallyDrop` withdrawal receipts and rolls back cleanly to
    ///   `SoloActive` with `legacy_jit_withdrawn() == false` and intact JIT.
    /// - If `source_jit_cache::withdraw` refuses here, zero JIT TLS slots were
    ///   mutated: `era_right` is returned to `Idle` and `EraOpened::drop` rolls
    ///   back cleanly to `SoloActive` with `legacy_jit_withdrawn() == false`.
    /// - Once `source_jit_cache::withdraw` succeeds (the single irreversible
    ///   point of no return, since `DetachedSourceCache` permanently retains
    ///   its `ManuallyDrop` payload), `AbortOnUnwind` is armed and any refusal
    ///   in `source_jit_backend::withdraw` or `source_jit_compiler::close`
    ///   aborts fail-closed so Lisp can never resume with leaked JIT state and
    ///   a false withdrawal flag.
    ///
    /// Session-lifetime contract (P2):
    /// - On success, `mark_legacy_jit_withdrawn()` sets `World::legacy_jit_withdrawn`
    ///   monotonically `false -> true` for the remainder of the session. It is
    ///   never cleared on `teardown_live_parallel_era()`, matching the one-way
    ///   `ManuallyDrop` retention of `WithdrawnLegacyJit`.
    fn commit(
        mut self,
        mut era_right: TurnRight,
        pending_spawns: Arc<Mutex<VecDeque<PendingOwnerSpawn>>>,
    ) -> Result<LiveEraRuntime, LiveEraOpenError> {
        #[cfg(test)]
        if take_era_open_fault_matching(LiveEraOpenFault::FailLegacyJitWithdrawalStructural) {
            let proof = prove_stowed_for_era_switch(self.inner.0.ctx);
            era_right.set_stowed_for_return(proof);
            self.inner.0.control.release_era_turn_to_idle(era_right);
            return Err(LiveEraOpenError::LegacyJitWithdrawalFailed);
        }

        // SAFETY: `ParkedWorldSeat::park_seated` uninstalled `TAGGED_HEAP` on
        // Main, Main holds the exclusive initial `TurnRight::Era` (no parallel
        // owners are spawned yet), and `native_depth() == 0` is enforced.
        let cache = match unsafe { source_jit_cache::withdraw(self.inner.0.ctx) } {
            Ok(cache) => cache,
            Err(err) => {
                // `source_jit_cache::withdraw` guarantees zero mutation on
                // refusal. Return `era_right` to `Idle` so dropping `self`
                // runs `EraOpened::rollback` cleanly back to `SoloActive`.
                let proof = prove_stowed_for_era_switch(self.inner.0.ctx);
                era_right.set_stowed_for_return(proof);
                self.inner.0.control.release_era_turn_to_idle(era_right);
                #[cfg(feature = "jit")]
                {
                    use crate::emacs_core::jit::cache::source_detachment::SourceCacheError;
                    return Err(match err {
                        SourceCacheError::NativeActivation => LiveEraOpenError::NativeActivation,
                        SourceCacheError::PendingJobs | SourceCacheError::Borrowed(_) => {
                            LiveEraOpenError::LegacyJitBusy
                        }
                        _ => LiveEraOpenError::LegacyJitWithdrawalFailed,
                    });
                }
                #[cfg(not(feature = "jit"))]
                match err {}
            }
        };

        // Point of no return: `DetachedSourceCache` has irreversibly moved
        // Main's legacy cache into `ManuallyDrop`. Any failure or unwind from
        // here until `mark_legacy_jit_withdrawn()` completes MUST fail closed.
        let abort_guard = AbortOnUnwind::arm("commit");
        // SAFETY: `cache` is the actual withdrawn cache receipt for `open.ctx`.
        let backend = match unsafe { source_jit_backend::withdraw(&cache) } {
            Ok(backend) => backend,
            Err(err) => {
                tracing::error!(
                    ?err,
                    "legacy JIT backend withdrawal failed after irreversible cache withdrawal; aborting fail-closed"
                );
                std::process::abort();
            }
        };
        // SAFETY: `backend` is the actual preceding withdrawn backend receipt.
        let compiler = match unsafe { source_jit_compiler::close(&backend) } {
            Ok(compiler) => compiler,
            Err(err) => {
                tracing::error!(
                    ?err,
                    "legacy JIT compiler scope closure failed after irreversible cache/backend withdrawal; aborting fail-closed"
                );
                std::process::abort();
            }
        };
        let withdrawn_legacy_jit = WithdrawnLegacyJit {
            _cache: cache,
            _backend: backend,
            _compiler: compiler,
        };

        let (
            open,
            EraOpened {
                pending_return,
                saved_observation_placeholder,
                keeper_join,
                driver_drained,
                turn_stats,
                inbox,
                nmjit_registry,
                grace_stats,
                owner_reserve_stats,
            },
        ) = self.into_parts();
        open.parked.resume_with_turn_right(open.ctx, era_right);
        open.ctx.mark_legacy_jit_withdrawn();
        abort_guard.disarm();
        Ok(LiveEraRuntime {
            pending_return: Some(pending_return),
            saved_observation_placeholder: Some(saved_observation_placeholder),
            keeper_join: Some(keeper_join),
            driver_drained,
            turn_stats,
            inbox: Some(inbox),
            pending_spawns,
            next_owner_id: AtomicU64::new(1),
            nmjit_registry,
            grace_stats,
            owner_reserve_stats,
            _withdrawn_legacy_jit: Some(Box::new(withdrawn_legacy_jit) as Box<dyn std::any::Any>),
        })
    }
}

/// Drain any pending opt-in owner spawn requests strictly between stops on the
/// keeper OS thread (`Driver::with_between_stops_hook`).
fn drain_pending_spawns<'scope, 'k, 'service, 'heap>(
    era: &'k KeeperEra<'service, 'heap>,
    scope: &'scope std::thread::Scope<'scope, '_>,
    driver: &mut Driver<'k, 'service, 'heap>,
    pending_spawns: &Mutex<VecDeque<PendingOwnerSpawn>>,
    owner_handles: &mut Vec<std::thread::ScopedJoinHandle<'scope, ()>>,
) where
    'k: 'scope,
    'service: 'scope,
    'heap: 'scope,
{
    // Reap already-finished owner OS threads before spawning new ones so
    // long-lived eras with repeated spawn/join rounds do not accumulate
    // unjoined pthread stacks/descriptors and hit EAGAIN (`WouldBlock`).
    let mut i = 0;
    while i < owner_handles.len() {
        if owner_handles[i].is_finished() {
            let handle = owner_handles.swap_remove(i);
            let _ = handle.join();
        } else {
            i += 1;
        }
    }
    let queued: Vec<PendingOwnerSpawn> = {
        let mut guard = pending_spawns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.drain(..).collect()
    };
    for req in queued {
        if req.registered.control().lifecycle() == Lifecycle::Closing {
            // Dropping `req.registered` calls `control.unregister_parallel(key)`.
            continue;
        }
        // `era.register` acquires the registry gate via non-blocking `try_lock`,
        // which returns transient `RegistrationError::Busy` whenever another
        // admitted owner briefly holds the gate (activating, publishing,
        // leaving native, or retiring). Retry transient `Busy` on the keeper
        // thread (which holds no registry guard here) instead of dropping the
        // owner spawn on contention.
        let permit = match super::driver_core::retry_contended(
            |error| error == RegistrationError::Busy,
            || era.register(req.owner_id, OWNER_ROOT_CAPACITY),
        ) {
            Ok(permit) => permit,
            Err(error) => {
                tracing::error!(
                    owner_id = req.owner_id,
                    ?error,
                    "keeper failed to register admitted parallel owner"
                );
                // Dropping `req.registered` unregisters the participant cleanly
                // and wakes any joiners waiting on this thread.
                continue;
            }
        };
        let key = permit.key();
        let home = SerialHome {
            heap: era.heap_identity(),
            owner: req.owner_id,
        };
        let (grants_tx, grants_rx) = mpsc::sync_channel(1);
        driver.enroll(req.owner_id, key, grants_tx);
        let publishing_owners = driver.publishing_owners_counter();
        let turn_stats = driver.turn_stats();
        let nmjit_registry = Arc::clone(era.nmjit_registry());
        let owner_reserves = Arc::clone(era.owner_reserves());
        let thread_name = format!("neomacs-par-{}", req.owner_id);
        let exit_inbox = req.owner_inbox.clone();
        let spawn_result =
            std::thread::Builder::new()
                .name(thread_name)
                .spawn_scoped(scope, move || {
                    run_parallel_opt_in_owner(
                        home,
                        permit,
                        req.owner_inbox,
                        grants_rx,
                        publishing_owners,
                        req.world_handle,
                        req.registered,
                        turn_stats,
                        nmjit_registry,
                        owner_reserves,
                    );
                });
        match spawn_result {
            Ok(handle) => owner_handles.push(handle),
            Err(error) => {
                tracing::error!(
                    owner_id = req.owner_id,
                    ?error,
                    "keeper failed to spawn OS thread for admitted parallel owner"
                );
                let _ = exit_inbox.send(KeeperMsg::Exit {
                    owner: req.owner_id,
                });
                // `req.registered` was moved into the unstarted closure and
                // drops here, unregistering `Participant::Parallel`.
            }
        }
    }
}

fn activate_owner_permit<'era>(
    mut permit: MutatorPermit<'era>,
    home: SerialHome,
    inbox: &mpsc::Sender<KeeperMsg>,
) -> Mutator<'era> {
    let start = std::time::Instant::now();
    loop {
        match permit.activate(home.heap, home.owner) {
            Ok(mutator) => return mutator,
            Err(failure)
                if failure.reason == RegistrationError::Busy
                    && start.elapsed() < TEARDOWN_OWNER_EXIT_BOUND =>
            {
                permit = failure.into_permit();
                let _ = inbox.send(KeeperMsg::Wake);
                std::thread::yield_now();
            }
            Err(failure) => {
                tracing::error!(
                    owner = home.owner,
                    reason = ?failure.reason,
                    "admitted parallel owner failed to activate MutatorPermit"
                );
                std::process::abort();
            }
        }
    }
}

fn retire_owner_mutator(
    mut mutator: Mutator<'_>,
    inbox: &mpsc::Sender<KeeperMsg>,
) -> Result<(), RendezvousError> {
    let start = std::time::Instant::now();
    loop {
        match mutator.retire_rooted(&[]) {
            Ok(()) => return Ok(()),
            Err(failure)
                if matches!(failure.reason, RendezvousError::Busy)
                    && start.elapsed() < TEARDOWN_OWNER_EXIT_BOUND =>
            {
                mutator = failure.into_owner();
                let _ = inbox.send(KeeperMsg::Wake);
                std::thread::yield_now();
            }
            Err(failure) => return Err(failure.reason),
        }
    }
}

fn standalone_serial_activate(
    _local: &mut LocalSerialOwner,
) -> Result<(), std::convert::Infallible> {
    Ok(())
}

/// A refused owner bootstrap ends the Lisp thread the way GNU ends a thread
/// whose function signalled (thread.c:818 `internal_condition_case
/// (invoke_thread_function, Qt, record_thread_error)`): the thread is no
/// longer live, `thread-join` returns nil (`tstate->result` was never set
/// and `Fthread_join` re-signals only an injected `thread-signal`,
/// thread.c:1130-1141), `thread-last-error` holds the error form
/// (`record_thread_error`, thread.c:754-758). The two records are what
/// `finish_make_thread_result`'s signal arm does.
///
/// The form is GNU's own failure for a thread that could not start,
/// thread.c:938 `error ("Could not start a new thread")`. GNU signals it in
/// `make-thread`'s caller because its failure is synchronous; ours is
/// detected on the new OS thread after `make-thread` returned, so the
/// died-with-error end state is the closest GNU shape. Source contract
/// only: a refused owner bootstrap has no GNU counterpart to run.
///
/// The caller builds the form on its still-attached Context, under the
/// ticket it holds through this call: no collection can run in between, so
/// the form needs no root of its own.
const COULD_NOT_START_A_NEW_THREAD: &str = "Could not start a new thread";

fn complete_refused_owner_thread(
    threads: &mut crate::emacs_core::threads::ThreadManager,
    key: ThreadKey,
    refusal_form: Value,
) {
    threads.record_thread_internal_error(key.id(), refusal_form);
    threads.record_last_error(refusal_form);
}

/// Test-only stimulus for the two bootstrap refusals of
/// [`run_parallel_opt_in_owner`] (`OwnerSerialState::new`, `begin`), which
/// no production input reaches: the NEXT owner thread to start takes the
/// armed fault once and runs the refusal arm with a refusal of the real
/// type. The rows drive another owner's tickets through that exit, under
/// ThreadSanitizer, so the arm's release order is exercised, not read.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerBootstrapFault {
    None,
    /// `OwnerSerialState::new` refuses (the initial detach): the Context
    /// spawned under the seat must die under the ticket, after the thread
    /// object was completed with the refusal.
    RefuseState,
}

#[cfg(any(test, feature = "test-support"))]
static OWNER_BOOTSTRAP_FAULT_FOR_TEST: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// Arm `fault` for the next owner thread that starts.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn arm_owner_bootstrap_fault_for_test(fault: OwnerBootstrapFault) {
    OWNER_BOOTSTRAP_FAULT_FOR_TEST.store(fault as u8, Ordering::SeqCst);
}

/// Whether a fault is still armed (none was taken).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn owner_bootstrap_fault_armed_for_test() -> bool {
    OWNER_BOOTSTRAP_FAULT_FOR_TEST.load(Ordering::SeqCst) != 0
}

#[cfg(any(test, feature = "test-support"))]
fn take_owner_bootstrap_fault_for_test() -> OwnerBootstrapFault {
    match OWNER_BOOTSTRAP_FAULT_FOR_TEST.swap(0, Ordering::SeqCst) {
        1 => OwnerBootstrapFault::RefuseState,
        _ => OwnerBootstrapFault::None,
    }
}

/// Opt-in parallel owner OS-thread entry point (`E6-P.4` Seam 3).
///
/// Runs inside the keeper's `std::thread::scope` so `MutatorPermit<'era>` and
/// `ChannelPort<'era>` require zero lifetime erasure and every owner OS thread
/// is guaranteed joined before `era.finish()`. Composes the two independent
/// TLS scopes (`SERIAL_TURN_COLLECT_SCOPE` and `SERIAL_TURN_PARK_SCOPE`) over
/// one [`SerialRebindFrame`](super::serial_park::SerialRebindFrame) and
/// retires directly through G5 Steps 1–6 via [`finish_live_turn_for_retire`]
/// and [`complete_parallel_owner_retirement`].
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn run_parallel_opt_in_owner<'era>(
    home: SerialHome,
    permit: MutatorPermit<'era>,
    inbox: mpsc::Sender<KeeperMsg>,
    grants: mpsc::Receiver<super::keeper_driver::GrantMsg>,
    publishing_owners: Arc<std::sync::atomic::AtomicUsize>,
    world_handle: EraWorldHandle,
    registered: RegisteredParallelOwner,
    turn_stats: Option<Arc<TurnStats>>,
    nmjit_registry: Arc<NmjitCodeRegistry>,
    owner_reserves: Arc<OwnerReserveHub>,
) {
    let mut owner = ParallelOwnerControl::from_registered(registered);
    let thread_key = owner.key();
    let control = Arc::clone(owner.control());
    let signal_hint = owner.signal_hint().clone();
    #[cfg(any(test, feature = "test-support"))]
    let bootstrap_fault = take_owner_bootstrap_fault_for_test();
    let wake_inbox = inbox.clone();
    let mutator = activate_owner_permit(permit, home, &wake_inbox);
    control.bind_parallel_poll_entry(thread_key, mutator.entry());
    let mut port = ChannelPort::new(home.owner, mutator, inbox, grants, publishing_owners)
        .with_park_waiter(control.era_ring_waiter_handle());

    // Acquire our first SerialSeat BEFORE touching World or constructing Context.
    let bootstrap_witness = super::serial_park::RootlessTurnWitness::bootstrap_before_context(
        LiveAdmissionBootstrapSeal(()),
    );
    let initial_grant = loop {
        match port.request_turn_rootless(&bootstrap_witness) {
            Ok(granted) => break granted,
            Err(PortRefusal::Retry) => std::thread::yield_now(),
            Err(PortRefusal::Poisoned | PortRefusal::Failed) => {
                let mutator = port.exit();
                let _ = retire_owner_mutator(mutator, &wake_inbox);
                drop(wake_inbox);
                // No Context was created on this OS thread: the carrier is
                // the fresh placeholder, nothing World-shared is dropped.
                clear_current_thread_observations_without_ticket();
                owner.unregister();
                return;
            }
        }
    };
    let (seat, local, guard) =
        match receive_initial_seat(home, initial_grant, &mut port, standalone_serial_activate) {
            Ok(received) => received,
            Err(_) => {
                let mutator = port.exit();
                let _ = retire_owner_mutator(mutator, &wake_inbox);
                drop(wake_inbox);
                // As above: no Context yet, the carrier is the placeholder.
                clear_current_thread_observations_without_ticket();
                owner.unregister();
                return;
            }
        };

    // Holding `seat` proves exclusive World ownership on this OS thread.
    let mut ctx = world_handle.spawn_unseated_serial_context(&seat);
    // Lend this OS thread's single `ReclaimParticipant` from `port.mutator`
    // while `ctx` runs attached setup, then return it right before the initial
    // detach so the thread never registers a second participant (Item 4).
    port.lend_reclaim_to_context(&mut ctx);
    // Enter this parallel owner's Lisp thread and adopt its inherited buffer
    // BEFORE `OwnerSerialState::new` runs its initial `detach_serial_owner`, so
    // the initial detach records this owner's own thread id and buffer instead
    // of overwriting the previously running peer's (e.g. Main's) buffer.
    ctx.threads.enter_thread(thread_key.id());
    debug_assert!(
        !ctx.is_main_owner() && ctx.quit_requested.is_non_main_owner(),
        "parallel owner Context must be constructed with ContextRole::ParallelOwner"
    );
    if let Some(buf) = ctx.threads.thread_current_buffer(thread_key.id())
        && ctx.edit.buffers.current_buffer_id() != Some(buf)
        && ctx.edit.buffers.get(buf).is_some()
    {
        let _ = ctx.edit.buffers.switch_current_unrecorded(buf);
    }
    port.reclaim_from_context(&mut ctx);
    #[cfg(any(test, feature = "test-support"))]
    let constructed = if bootstrap_fault == OwnerBootstrapFault::RefuseState {
        Err((
            Box::new(ctx),
            super::serial_detach::HostRefusal::NotInstalled,
        ))
    } else {
        OwnerSerialState::new(home.owner, Box::new(ctx))
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let constructed = OwnerSerialState::new(home.owner, Box::new(ctx));
    let mut state = match constructed {
        Ok(state) => state,
        Err((mut ctx, _refusal)) => {
            // Fall back to a clean port exit without leaking the ticket. The
            // Lisp thread object ends as GNU ends an erroring thread (see
            // `complete_refused_owner_thread`). A refused initial detach
            // returned before `stow_serial_world_state` ran, so this thread
            // still holds the World carriers: put them back (the keeper's
            // A-1 proof at its next lend requires them Stowed; the
            // fault-injected row found this arm dropping them with the
            // Context). Then the Context, which owns an `ObservationWorld`
            // clone, dies and the thread's carrier is cleared UNDER the
            // ticket, inside the give-back (a named `_ctx` that dropped at
            // the end of this block, after the give-back, was the race).
            //
            // The Context came back ATTACHED (`DormantContext::new`: a host
            // that refuses to detach is handed back as it was), so the error
            // form is built here, on this thread's heap, under the ticket
            // the owner still holds: no collection runs between the cons and
            // the two records, which is what keeps the form live.
            port.lend_reclaim_to_context(&mut ctx);
            complete_refused_owner_thread(
                &mut ctx.threads,
                thread_key,
                Value::list(vec![
                    Value::symbol("error"),
                    Value::string(COULD_NOT_START_A_NEW_THREAD),
                ]),
            );
            ctx.stow_serial_world_state();
            let _ = port.reclaim_from_context(&mut ctx);
            give_back_initial_seat_releasing(seat, local, guard, &mut port, ctx);
            let mutator = port.exit();
            let _ = retire_owner_mutator(mutator, &wake_inbox);
            drop(wake_inbox);
            owner.unregister();
            return;
        }
    };

    // G6 B.1 invariant: lend & pin this OS thread's single `ReclaimParticipant`
    // onto the dormant `Context` BEFORE `state.begin(local)` runs
    // `reattach_serial_owner` (which unstows World state, switches buffers,
    // resumes JIT pins, and retires parked RootBatchLeases).
    state.with_dormant_host_mut(|ctx| port.lend_reclaim_to_context(ctx));
    let finished = match state.begin(local) {
        Ok(turn) => {
            let mut live = LiveSerial::from_parts(turn, seat, guard, home);
            let exit_kind =
                live.with_rebind_frame(&mut port, standalone_serial_activate, |ev, frame| {
                    frame.with_collect_scope(ev, |ev| {
                        with_park_scope_on_frame(frame, ev, &mut owner, |ev| {
                            run_opt_in_owner_lisp_body(
                                ev,
                                frame,
                                &control,
                                thread_key,
                                &signal_hint,
                                turn_stats.as_ref(),
                                Some(&nmjit_registry),
                                Some(&owner_reserves),
                            )
                        })
                    })
                });
            // Transition directly from this live turn into G5 Steps 1–3a so
            // zero unrooted `EvalResult`/`Value` crosses a turn boundary and
            // `finish_live_turn_for_retire` unwinds specpdl to depth 0, mints
            // `CompletingThread`, detaches the dynamic-module registry, and
            // runs final detach (`turn.end()`). Return this thread's single
            // `ReclaimParticipant` to `port.mutator` right before final detach.
            finish_live_turn_for_retire(live, thread_key, exit_kind, |ev| {
                port.reclaim_from_context(ev);
            })
        }
        Err((_local, refusal)) => {
            // Unreachable for a fresh owner by construction: `begin` refuses
            // only `WrongOwner` (this function passes its own `home.owner`)
            // or a reattach refusal, and `OwnerSerialState::new` has just
            // detached THIS Context on THIS thread, so neither
            // `HeapInstalled` nor `WorldHeldElsewhere` can hold. Were it
            // reached, the thread could neither run nor record its death:
            // the Context is detached (no heap on this thread, so the thread
            // object's error form cannot even be stored: the fault-injected
            // row that tried to reach this arm found the thread manager's
            // record needing the heap) and cannot be reattached (that is the
            // refusal). Fail closed, as the mutator-retirement refusal below
            // does.
            tracing::error!(
                owner = home.owner,
                ?refusal,
                "a fresh parallel owner's begin refused; aborting fail-closed"
            );
            std::process::abort();
        }
    };

    let _ = complete_parallel_owner_retirement(state, owner, None, port, finished, |mutator| {
        retire_owner_mutator(mutator, &wake_inbox)
    });
    drop(wake_inbox);
    drop(world_handle);
}

/// Execute the admitted opt-in parallel owner's Lisp function inside its live
/// `SerialTurn`, recording its result/error (or `ShutdownRequest`) while the
/// turn is still active so zero unrooted `Value` crosses a turn boundary.
/// Returns the [`CompletionExit`](crate::emacs_core::threads::CompletionExit)
/// for [`finish_live_turn_for_retire`].
#[allow(clippy::too_many_arguments)]
fn run_opt_in_owner_lisp_body<A>(
    ev: &mut Context,
    frame: &super::serial_park::SerialRebindFrame<'_, '_, ChannelLend, ChannelPort<'_>, A>,
    control: &Arc<Control>,
    key: ThreadKey,
    signal_hint: &SignalHint,
    turn_stats: Option<&Arc<TurnStats>>,
    nmjit_registry: Option<&Arc<NmjitCodeRegistry>>,
    owner_reserves: Option<&Arc<OwnerReserveHub>>,
) -> crate::emacs_core::threads::CompletionExit {
    let thread_id = key.id();
    let function =
        ev.with_green_runtime(|runtime| runtime.pending_starts.borrow_mut().remove(&key));

    if control.lifecycle() == Lifecycle::Closing {
        return crate::emacs_core::threads::CompletionExit::ClosingBeforeStart;
    }

    let Some(function) = function else {
        return crate::emacs_core::threads::CompletionExit::Executed;
    };

    if let Some(buf) = ev.threads.thread_current_buffer(thread_id) {
        if ev.edit.buffers.current_buffer_id() != Some(buf) {
            let _ =
                ev.select_current_buffer(buf, crate::emacs_core::eval::BufferRecording::Unrecorded);
        }
        let _ = ev.sync_current_buffer_runtime_state();
    }
    ev.threads.mark_handlerlist_installed(thread_id);

    let specpdl_base = ev.specpdl.len();
    // Phase 4: an admitted byte-code thread function runs owner-locally
    // between tickets; anything else runs under this ticket as before.
    let result = super::owner_local::run_owner_thread_function(
        ev,
        frame,
        function,
        key,
        control,
        signal_hint,
        turn_stats,
        nmjit_registry,
        owner_reserves,
    );
    // Unwind any dynamic bindings introduced by `function` before recording
    // its outcome; `finish_live_turn_for_retire` independently asserts
    // `ev.unbind_to(0)` / `ev.specpdl.is_empty()` for G5 Step 2.
    ev.unbind_to(specpdl_base);
    debug_assert_eq!(
        ev.specpdl.len(),
        specpdl_base,
        "G5: specpdl must unwind to depth 0 before final SerialTurn::end"
    );

    crate::emacs_core::threads::release_dying_thread_processes(ev, thread_id);
    if let Err(ref flow) = result {
        if let Some(shutdown) = Flow::shutdown_request(flow) {
            if control.lifecycle() != Lifecycle::Closing {
                ev.with_green_runtime(|runtime| {
                    if runtime.exit.get().is_none() {
                        runtime.exit.set(Some(shutdown));
                    }
                });
            }
            ev.threads.finish_thread(thread_id, Value::NIL);
        } else {
            let _ = crate::emacs_core::threads::finish_make_thread_result(
                &mut ev.threads,
                thread_id,
                result,
            );
        }
    } else {
        let _ = crate::emacs_core::threads::finish_make_thread_result(
            &mut ev.threads,
            thread_id,
            result,
        );
    }

    crate::emacs_core::threads::CompletionExit::Executed
}

/// Outcome of attempting to spawn an admitted opt-in parallel thread.
#[derive(Debug)]
pub(crate) enum SpawnParallelError {
    /// Lisp arity or argument-type validation error (must be surfaced to Lisp,
    /// matching `make-thread`, never swallowed by Baton fallback).
    Lisp(Flow),
    /// Runtime admission refusal (not an error; caller falls back to Baton
    /// `builtin_make_thread` with `neomacs-thread-parallel-p` = `nil`).
    Refused(LiveEraOpenError),
}

/// Whether closing the live parallel era also closes `Control` (terminal
/// shutdown) or leaves `Control` open so parked Green workers can resume Solo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EraCloseMode {
    Terminal,
    #[cfg(test)]
    ToSolo,
}

/// Typed outcome of releasing memoized `CollectionReads` observation
/// certificates during parallel-era teardown (`Step 11 P3 r3 N3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TeardownCertificateReleaseOutcome {
    /// Both the display authority (if installed) and all buffer word-wrap
    /// caches released their observation certificates.
    Released,
    /// The display authority reported busy while buffer word-wrap caches were
    /// still cleared unconditionally.
    DisplayAuthorityBusy(crate::emacs_core::eval::DisplayAuthorityCertificateReleaseError),
}

/// Fail-closed teardown invariant check (`Step 11 P3 L3`): once every parallel
/// participant has exited, the display authority must not remain busy with
/// unreleased observation certificates; otherwise `era.finish()` would fail
/// with an opaque `LiveCertificates` error.
pub(crate) fn assert_teardown_certificates_released(outcome: TeardownCertificateReleaseOutcome) {
    match outcome {
        TeardownCertificateReleaseOutcome::Released => {}
        TeardownCertificateReleaseOutcome::DisplayAuthorityBusy(err) => {
            panic!(
                "display authority remained busy ({err:?}) during parallel-era teardown after all parallel participants exited; cannot guarantee observation certificates are idle before era.finish()"
            );
        }
    }
}
impl Context {
    /// Drop all memoized `CollectionReads` observation certificates held by
    /// the frontend display authority (`RedisplayRuntime`) and buffers
    /// (`CachedWordWrapPolicy`) before an era heap transfer (`Step 11 P3 M2`).
    ///
    /// Releases the fallible display authority first so a busy layout pass
    /// (`DisplayAuthorityBusy`) returns early without dropping buffer
    /// word-wrap caches.
    fn release_observation_certificates_for_era_transition(
        &mut self,
    ) -> Result<(), LiveEraOpenError> {
        self.world_lease()
            .release_display_authority_observation_certificates()
            .map_err(|_| LiveEraOpenError::DisplayAuthorityBusy)?;
        self.edit.buffers.clear_all_word_wrap_policy_caches();
        Ok(())
    }

    /// Drop era-minted observation certificates during parallel-era teardown,
    /// after every parallel participant has finished unwinding and exited
    /// (`Step 11 P3 r3 N3`). Always clears buffer word-wrap caches even if the
    /// display authority reports busy, and returns a typed outcome instead of
    /// panicking via `debug_assert!(false)`.
    pub(crate) fn release_observation_certificates_for_era_teardown(
        &self,
    ) -> TeardownCertificateReleaseOutcome {
        let display_result = self
            .world_lease()
            .release_display_authority_observation_certificates();
        self.edit.buffers.clear_all_word_wrap_policy_caches();
        match display_result {
            Ok(()) => TeardownCertificateReleaseOutcome::Released,
            Err(err) => TeardownCertificateReleaseOutcome::DisplayAuthorityBusy(err),
        }
    }

    /// Ensure a live parallel keeper era is open on this Green World (`E6-P.4`
    /// Seam 1 + `E6-P4-I1`).
    ///
    /// - If a live era is already open on `GreenRuntime`, returns `Ok(())`.
    /// - Otherwise, requires Main seated with `TurnRight::Solo(Baton)` and GEN1
    ///   enabled, performs `(a) surrender Solo -> (b) start keeper & open_era ->
    ///   (c) acquire_initial_era_turn` under [`LiveEraOpenGuard`].
    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_live_parallel_era(&mut self) -> Result<(), LiveEraOpenError> {
        #[cfg(test)]
        ERA_OPEN_ATTEMPTS.fetch_add(1, Ordering::Relaxed);

        if self
            .green_runtime_ref()
            .as_ref()
            .is_some_and(|rt| rt.live_era.borrow().is_some())
        {
            return Ok(());
        }
        if self.gc_driver_active || self.gc_inhibit_depth > 0 {
            return Err(LiveEraOpenError::GcBusy);
        }
        let Some(seat) = self.green_seat() else {
            return Err(LiveEraOpenError::NotSeatedMain);
        };
        if seat.key != ThreadKey::Main {
            return Err(LiveEraOpenError::NotSeatedMain);
        }
        if !seat.baton_ref().is_some_and(TurnRight::is_solo) {
            return Err(LiveEraOpenError::NotSolo);
        }
        let control = Arc::clone(seat.control());
        if control.lifecycle() != Lifecycle::Running {
            return Err(LiveEraOpenError::Closing);
        }
        #[cfg(feature = "jit")]
        {
            let parked_worker_in_native = self.with_green_runtime(|runtime| {
                runtime.parked.borrow().has_parked_owner_in_native_jit()
            });
            if crate::emacs_core::jit::cache::native_depth() != 0
                || crate::emacs_core::jit::compile::is_inside_native_extent()
                || parked_worker_in_native
            {
                return Err(LiveEraOpenError::NativeActivation);
            }
            crate::emacs_core::jit::cache::drain_ready_pending(Some(self));
        }

        // B16 / MEDIUM-2 pre-side-effect pinned-certificate check: if any
        // non-memo (`CertificateHolder::Pinned`) observation certificate or
        // active capture is live, return `ObservationCertificatesHeld`
        // immediately with zero `close_alloc_regions`, zero seat parking, zero
        // drain, zero full-heap walk, zero memo-cache eviction, zero keeper
        // spawn, and zero `function_epoch` invalidation — even when
        // `DisplayAuthority` and memoized layout/query/word-wrap caches are
        // active.
        if self.tagged_heap.has_live_pinned_observation_certificates() {
            return Err(LiveEraOpenError::ObservationCertificatesHeld);
        }

        // B14a: weak hash tables (including GNU's `window-dead-windows-table`,
        // empty or populated) are admitted directly in the era without retiring
        // them or running a spurious serial GC on era open.
        self.tagged_heap.close_alloc_regions();
        if self.prepare_parked_root_retirement().is_err() {
            return Err(LiveEraOpenError::DrainFailed);
        }

        #[cfg(test)]
        ERA_OPEN_PARKS.fetch_add(1, Ordering::Relaxed);

        // SAFETY: `LiveEraOpenGuard` unconditionally resumes `parked` onto `self`
        // on every success, error, and panic-unwind exit path.
        let parked = match unsafe { ParkedWorldSeat::park_seated(self) } {
            Ok(parked) => parked,
            Err(_) => {
                return Err(LiveEraOpenError::SeatPark);
            }
        };

        let right = self
            .green_seat()
            .expect("Main is seated")
            .take_baton()
            .expect("Main holds Solo Baton");
        let baton = match control.surrender_solo_for_era(right) {
            Ok(baton) => baton,
            Err((right, _err)) => {
                parked.resume_with_turn_right(self, right);
                return Err(LiveEraOpenError::NotSolo);
            }
        };

        // Arm E6-P4-I1 linear typestate guard immediately after surrendering Solo.
        let mut guard = LiveEraOpenGuard::new(
            OpenContext {
                ctx: self,
                control: Arc::clone(&control),
                parked,
            },
            SoloSurrendered { baton },
        );

        #[cfg(test)]
        {
            if take_era_open_fault_matching(LiveEraOpenFault::FailAfterSurrenderBeforeOpen) {
                return Err(LiveEraOpenError::InjectedFault);
            }
            if take_era_open_fault_matching(LiveEraOpenFault::PanicAfterSurrenderBeforeOpen) {
                panic!("E6-P4-I1 test fault: panic between surrender_solo_for_era and open_era");
            }
        }

        // Run all fallible preflights while `Baton` is still non-optionally
        // owned by `LiveEraOpenGuard<SoloSurrendered>` (BEFORE spawning the
        // keeper OS thread and BEFORE bumping `function_epoch`), so any refusal
        // (`GcBusy`, `HeapInvariantViolated`, `DisplayAuthorityBusy`,
        // `ObservationCertificatesHeld`, `DrainFailed`, `TransferFailed`) or
        // unwind returns `Control` to `SoloActive` and reinstalls Main's
        // `TAGGED_HEAP` TLS without spawning an OS thread or invalidating JIT
        // function bindings.
        let world_handle = guard
            .baton_ref()
            .era_world_handle()
            .map_err(|_| LiveEraOpenError::TransferFailed)?;
        // Verify epoch retention is valid before transferring `Baton`
        // (dropping `FacadeEpochRetention` immediately releases the count).
        let _epoch_check = guard
            .baton_ref()
            .parallel_epoch_retention()
            .map_err(|_| LiveEraOpenError::TransferFailed)?;
        drop(_epoch_check);

        let heap_ptr = guard.heap_ptr();
        // SAFETY: `guard` exclusively holds `Baton` on this OS thread, Main's
        // roots and all parked Baton roots are published in
        // `GreenRuntime::parked`, World carriers are `Stowed`, and carrier heap
        // TLS is uninstalled.
        let collector = unsafe { (*heap_ptr).drain_to_quiescent(|_| {}) }
            .map_err(|_| LiveEraOpenError::DrainFailed)?;
        let mut admission = Gen1Admission::check(collector);
        if let Err(err) = admission.preflight_era_supported() {
            drop(admission);
            return match err {
                RendezvousError::Busy => {
                    tracing::debug!(
                        "E6-P.4 heap preflight transiently busy (active weak hash-table test/authority)"
                    );
                    Err(LiveEraOpenError::GcBusy)
                }
                other => {
                    tracing::error!(
                        ?other,
                        "E6-P.4 structural heap preflight invariant violated; refusing parallel era"
                    );
                    Err(LiveEraOpenError::HeapInvariantViolated)
                }
            };
        }

        // Step 11 P3 M2 / N4: drop memoized `CollectionReads` observation
        // certificates ONLY after earlier fallible preflights (`DrainFailed`,
        // `SeatPark`, `NotSolo`, `GcBusy`, `HeapInvariantViolated`,
        // `InjectedFault`) have succeeded, and BEFORE spawning the keeper OS
        // thread or bumping `function_epoch` so `DisplayAuthorityBusy` and
        // `ObservationCertificatesHeld` retries spawn zero OS threads and leave
        // `function_epoch` untouched.
        if let Err(err) = guard
            .inner
            .0
            .ctx
            .release_observation_certificates_for_era_transition()
        {
            drop(admission);
            return Err(err);
        }

        // B16 / LOW-1 post-release check: if any `CollectionReads` certificate
        // (e.g. a `ReleasableMemo` held by an unregistered holder or a leaked
        // TLS slot) survived `release_observation_certificates_for_era_transition()`,
        // treat it as a structural permanent refusal (like
        // `HeapInvariantViolated`) with a diagnostic naming the surviving
        // holder class(es), BEFORE spawning the keeper OS thread or bumping
        // `function_epoch`.
        // SAFETY: `heap_ptr` is exclusively held under `guard` on this OS thread.
        let survivors = unsafe { (*heap_ptr).live_observation_certificate_holders() };
        if !survivors.is_empty() {
            tracing::error!(
                %survivors,
                "E6-P.4 structural era-open refusal: observation certificates survived release_observation_certificates_for_era_transition()"
            );
            drop(admission);
            return Err(LiveEraOpenError::ObservationCertificateReleaseSurvivor(
                survivors,
            ));
        }

        // Spawn the idle keeper OS thread ONLY after every preflight has
        // succeeded, while `Baton` is still owned non-optionally in
        // `LiveEraOpenGuard<SoloSurrendered>`, so OS thread creation failure
        // rolls back cleanly without moving `Baton`.
        let (mut guard, admission) = guard.spawn_idle_keeper(admission)?;

        // Move the heap's canonical `ObservationWorld` back into Main's TLS
        // `STATE` so `prepare_reference_free_transfer` -> `detach_source_observations`
        // finds `RefOwners::HeapAndTls` and installs its receipt placeholder.
        guard.pull_observations_to_tls();

        #[cfg(test)]
        if take_era_open_fault_matching(LiveEraOpenFault::PanicAfterIdleKeeperSpawn) {
            drop(admission);
            panic!("E6-P4-I1 test fault: panic after idle keeper spawn and observation pull");
        }

        // SAFETY: `guard` still exclusively holds `Baton` on this OS thread
        // (so even a panic here rolls back `IdleKeeperSpawned`), Main's live
        // roots stay published in `GreenRuntime::parked` for the whole open
        // era, and `freeze_live_legacy_roots` mints `MayBeActive` inside
        // `eval/world/` (`keeper_world_designator_seam_guard`).
        let frozen = unsafe { freeze_live_legacy_roots(guard.baton_ref()) };
        #[cfg(feature = "jit")]
        guard.invalidate_function_bindings_for_era_open();

        let (guard, ready_rx, pending_spawns) =
            guard.transfer_to_keeper(admission, frozen, world_handle)?;
        let guard = guard.await_ready(ready_rx)?;
        let mut guard = guard.open_era_on_control()?;

        #[cfg(test)]
        if take_era_open_fault_matching(LiveEraOpenFault::FailAfterOpenBeforeAcquire) {
            return Err(LiveEraOpenError::InjectedFault);
        }

        let era_right = guard.acquire_initial_era_turn()?;
        let live_era = guard.commit(era_right, pending_spawns)?;
        #[cfg(feature = "jit")]
        {
            self.cached_nmjit_era = Some(Box::new(super::super::NmjitMainEraCache {
                registry: Arc::clone(&live_era.nmjit_registry),
                ring_waiter: control.era_ring_waiter_handle(),
                turn_stats: Arc::clone(&live_era.turn_stats),
                active_native_anchors: Arc::new(std::sync::Mutex::new(Vec::new())),
            }));
        }

        self.with_green_runtime(|runtime| {
            *runtime.live_era.borrow_mut() = Some(live_era);
        });
        Ok(())
    }

    /// Tear down an open live parallel era during `green_teardown` (`E6-P.4`
    /// Seam 2 + `E6-P4-I2`).
    ///
    /// 1. **`E6-P4-I2(a)` (retire-by-wake):** wakes all parked opt-in parallel
    ///    owners (which sit in `ParkedSerial` / `condition-wait` and will never
    ///    observe `kill-emacs` unless explicitly woken).
    /// 2. Releases Main's `TurnRight::Era` to `Idle` so woken opt-in owners can
    ///    acquire their final `SerialTurn` to unwind `specpdl`, record exit, and
    ///    send `KeeperMsg::Exit`.
    /// 3. **`E6-P4-I2(b)` (exit-gated `close_era`):** waits until every admitted
    ///    parallel owner has reached `Exit` (zero live tickets or parked images),
    ///    sends `GroupExit`, drops the last `inbox` sender so `Driver::run()`
    ///    drains and joins all owner threads in `std::thread::scope`, joins the
    ///    keeper thread, restores `PendingHeapReturn`, calls `Control::close_era`
    ///    (which independently verifies zero live parallel owners remain), and
    ///    resumes Main under `TurnRight::Solo(Baton)`.
    #[cold]
    #[inline(never)]
    pub(crate) fn teardown_live_parallel_era(&mut self) {
        self.teardown_live_parallel_era_inner(EraCloseMode::Terminal);
    }

    /// Test-only non-terminal era close: finishes the open parallel era and
    /// restores `TurnRight::Solo` without calling `Control::close()`, so parked
    /// Green workers can resume and continue running in Solo mode.
    #[cfg(test)]
    #[cold]
    #[inline(never)]
    pub(crate) fn close_live_parallel_era_to_solo_for_test(&mut self) {
        self.teardown_live_parallel_era_inner(EraCloseMode::ToSolo);
    }

    #[cold]
    #[inline(never)]
    fn teardown_live_parallel_era_inner(&mut self, mode: EraCloseMode) {
        let Some(mut live_era) = self
            .green_runtime_ref()
            .as_ref()
            .and_then(|rt| rt.live_era.borrow_mut().take())
        else {
            #[cfg(feature = "jit")]
            {
                if let Some(cache) = self.cached_nmjit_era.take() {
                    self.with_reclaim_suspended_for_os_wait(
                        "teardown_live_parallel_era::shutdown_bg_worker_no_era",
                        |_| cache.registry.shutdown_bg_worker(),
                    );
                }
            }
            self.reset_parallel_activation_on_teardown();
            return;
        };
        let control = Arc::clone(
            self.green_seat()
                .expect("Main seated for era teardown")
                .control(),
        );
        // E6-P4-I2(a): closing `Control` wakes every blocked
        // `Participant::Parallel` owner via `OwnerWake` so parked waits return
        // `Flow::shutdown` instead of blocking forever.
        match mode {
            EraCloseMode::Terminal => control.close(),
            #[cfg(test)]
            EraCloseMode::ToSolo => {}
        }
        if let Some(inbox) = live_era.inbox.as_ref() {
            let _ = inbox.send(KeeperMsg::Wake);
        }

        // Park Main's live seat and release its `TurnRight::Era` to `Idle` so
        // woken opt-in owners can take their exit `SerialTurn`s without deadlock.
        //
        // SAFETY: upholds `ParkedWorldSeat::park_seated`'s 2-part contract
        // (`world_seat.rs:236-242`): no Lisp evaluation, allocation, or
        // collection runs on `self` between here and `parked.resume_with_turn_right`
        // below, and `clear_tagged_heap_if_installed` detaches the store protocol
        // immediately after parking.
        let parked = unsafe { ParkedWorldSeat::park_seated(self) }
            .expect("Main parks cleanly for live era teardown");
        // `park_carrier_tls()` cleared `TAGGED_HEAP` without detaching the
        // observation store protocol; detach it via the existing dormant-heap
        // uninstall path while Main still holds the exclusive `TurnRight::Era`
        // so `era.finish()` observes a detached store.
        //
        // SAFETY: upholds `clear_tagged_heap_if_installed`'s 3-part contract
        // (`gc_thread.rs:1954-1960`):
        // 1. `&self.tagged_heap` is Main's own heap on its owning OS thread;
        // 2. `ParkedWorldSeat::park_seated(self)` just parked Main dormant until
        //    `parked.resume_with_turn_right(...)` restores it below;
        // 3. No TLS-derived heap loan or reference is live after `park_seated`.
        unsafe { neovm_value::tagged::gc::clear_tagged_heap_if_installed(&self.tagged_heap) };
        let mut era_right = self
            .green_seat()
            .expect("Main is seated")
            .take_baton()
            .expect("Main holds TurnRight::Era");
        let proof = prove_stowed_for_era_switch(self);
        era_right.set_stowed_for_return(proof);
        control.release_era_turn_to_idle(era_right);

        // G6 F6 + B.2 invariant: `ParkedWorldSeat::park_seated` suspended Main
        // to `EPOCH_INACTIVE (0)`; assert inactivity in release BEFORE waiting
        // on parallel owners to exit or joining the keeper thread.
        self.assert_reclaim_inactive_for_park("teardown_live_parallel_era");

        // E6-P4-I2(b): gate `GroupExit` and `Control::close_era` on every
        // admitted `Participant::Parallel` owner having completed G5 Steps 1–6.
        let all_exited = control.wait_all_parallel_participants_exited(TEARDOWN_OWNER_EXIT_BOUND);
        assert!(
            all_exited,
            "E6-P4-I2(b): timed out waiting for admitted parallel owners to wake and exit (remaining: {})",
            control.live_parallel_participant_count()
        );

        // Step 11 P3 r3 N3 / L3: drop era-minted observation certificates AFTER
        // every parallel participant has exited (so exiting owners'
        // `unwind-protect` cleanups cannot mint new certificates after release)
        // and BEFORE `group_port.exit()` -> `era.finish()` inspects
        // `CertificateAvailability::Idle`. Dropping `CollectionReads` /
        // `OwnedRoots` / `Rc<CachedWordWrapPolicy>` is pure refcount release
        // with no TLS heap access or Lisp evaluation. If the display authority
        // somehow remained busy here, panic with an explicit invariant message
        // naming the display authority instead of letting `era.finish()` fail
        // obscurely with `LiveCertificates`.
        assert_teardown_certificates_released(
            self.release_observation_certificates_for_era_teardown(),
        );

        // Every Baton worker is idle and every opt-in parallel owner has now
        // finished stowing and exited. Drop any `Rc<ObservationWorld>` clone in
        // `GreenRuntime::carried` and Main's TLS `STATE` BEFORE `group_port.exit()`
        // so `keeper_serve` -> `ReturnedEraEnd::from_transfer` observes
        // `RefOwners::HeapOnly`.
        self.with_green_runtime(|rt| {
            rt.carried.borrow_mut().reset_observations_to_placeholder();
        });
        // Every owner has exited (`wait_all_parallel_participants_exited`
        // above) and the keeper reads `RefOwners` only after `group_port.exit()`
        // below: no other thread can touch the clone, so no ticket is needed.
        clear_current_thread_observations_without_ticket();

        if let Some(group_port) = control.take_era_port_for_exit() {
            group_port.exit();
        }
        // Drop the last `inbox` sender clone so `Driver::run()` sees
        // `Disconnected`, joins all scoped owner threads, and runs `era.finish()`.
        drop(live_era.inbox.take());

        let join = live_era.keeper_join.take().expect("keeper thread handle");
        self.assert_reclaim_inactive_for_park("teardown_live_parallel_era");
        let returned_end = join
            .join()
            .expect("keeper thread did not panic")
            .expect("keeper era finished cleanly")
            .expect("started keeper returned ReturnedEraEnd");
        debug_assert!(
            live_era.driver_drained.load(Ordering::Acquire),
            "E6-P4-I2(b): Driver must drain cleanly on teardown"
        );

        // Restore the exact placeholder `PendingHeapReturn` installed at
        // era-open onto Main's TLS `STATE` before `PendingHeapReturn::restore()`.
        if let Some(placeholder) = live_era.saved_observation_placeholder.take() {
            restore_current_thread_observations(placeholder);
        }

        let pending_return = live_era
            .pending_return
            .take()
            .expect("Main holds PendingHeapReturn");
        let restored = pending_return
            .restore(returned_end.into_heap_transfer())
            .expect("PendingHeapReturn::restore succeeds on Main OS thread");
        // SAFETY: Main's OS thread is the original transfer source; keeper
        // joined after every owner exited and no other World loan exists.
        let (baton, _roots, transfer_pub) = unsafe { recover_transferred_source(restored) }
            .expect("recover_transferred_source succeeds after keeper exit");
        // Move the restored canonical `ObservationWorld` into stowed
        // `GreenRuntime::carried` so `resume_with_turn_right`'s
        // `unstow_serial_world_state` installs it cleanly onto Main's TLS.
        self.with_green_runtime(|rt| {
            rt.carried.borrow_mut().swap_observations_only();
        });

        let (solo_right, era_world_handle, _unused_port) = control
            .close_era(baton)
            .expect("E6-P4-I2(b): Control::close_era succeeds once all parallel owners exited");
        drop(era_world_handle);

        parked.resume_with_turn_right(self, solo_right);
        // Drop cached `Arc` handles on `Context` AFTER `close_era` and
        // `resume_with_turn_right` so any GC triggered during exit `SerialTurn`s
        // while Main is parked still traces `active_native_anchors`, while still
        // releasing the era's `NmjitCodeRegistry` and `RingWaiter` cleanly with
        // 0 B retained on teardown (`N-b`).
        #[cfg(feature = "jit")]
        {
            if let Some(cache) = self.cached_nmjit_era.take() {
                self.with_reclaim_suspended_for_os_wait(
                    "teardown_live_parallel_era::shutdown_bg_worker",
                    |_| cache.registry.shutdown_bg_worker(),
                );
            }
        }
        // Session-lifetime withdrawal contract (P2): `World::legacy_jit_withdrawn`
        // remains `true` after `teardown_live_parallel_era()` because
        // `live_era._withdrawn_legacy_jit` drops its one-way `ManuallyDrop`
        // receipts (retaining their payloads rather than restoring TLS).
        // `reset_parallel_activation_on_teardown()` resets only activation state
        // and fast flag while leaving `legacy_jit_withdrawn` monotonic.
        self.reset_parallel_activation_on_teardown();
        let _ = super::super::green::retire_transfer_publication_on_main(self, transfer_pub);
    }

    /// Era-scoped `nmjit` executable code registry for the currently open
    /// parallel era (`B18`), or `None` outside an open era.
    #[cfg_attr(not(any(test, feature = "jit")), allow(dead_code))]
    pub(crate) fn live_era_nmjit_registry(&self) -> Option<Arc<NmjitCodeRegistry>> {
        self.with_green_runtime(|rt| {
            rt.live_era
                .borrow()
                .as_ref()
                .map(|era| Arc::clone(&era.nmjit_registry))
        })
    }

    /// Open-era `RingWaiter` handle for Main's `nmjit` safepoint poll (`S1`),
    /// carrying `RING_WAITER_BIT | CLOSING_BIT | QUIT_BIT`.
    #[cfg(feature = "jit")]
    pub(crate) fn live_era_ring_waiter(&self) -> Option<Arc<super::driver_core::RingWaiter>> {
        self.with_green_runtime(|rt| {
            rt.live_era.borrow().as_ref()?;
            rt.control.era_ring_waiter_handle()
        })
    }

    /// Increment `TurnStats::nmjit_dispatches` for the currently open live
    /// parallel era (called when Main executes a compiled `nmjit` kernel under
    /// `BatonWorldTurn`).
    #[cfg(feature = "jit")]
    pub(crate) fn record_live_era_nmjit_dispatch(&self) {
        self.with_green_runtime(|rt| {
            if let Some(era) = rt.live_era.borrow().as_ref() {
                era.turn_stats
                    .nmjit_dispatches
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }

    /// Snapshot of production keeper `EraGraceReceipt` reclamation counters
    /// for the currently open parallel era (`B18`), or `None` outside an era.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn live_era_grace_stats(&self) -> Option<EraGraceStatsSnapshot> {
        self.with_green_runtime(|rt| {
            rt.live_era
                .borrow()
                .as_ref()
                .map(|era| era.grace_stats.snapshot())
        })
    }

    /// Snapshot of per-era production `OwnerReserveHub` counters (A2b), or
    /// `None` outside an open parallel era.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn live_era_owner_reserve_stats(&self) -> Option<OwnerReserveStatsSnapshot> {
        self.with_green_runtime(|rt| {
            rt.live_era
                .borrow()
                .as_ref()
                .map(|era| era.owner_reserve_stats.snapshot())
        })
    }

    /// Spawn one admitted opt-in parallel owner (`E6-P.4` Seam 3).
    ///
    /// Opens the live parallel era on first opt-in (if not already open),
    /// registers the Lisp thread in `ThreadManager` (same object/APIs as
    /// `make-thread`), records the thread ID in `GreenRuntime::parallel_admitted`,
    /// enqueues its spawn onto the keeper thread's `between_stops_hook`, and
    /// sends `KeeperMsg::Wake` so the keeper enrolls and starts the owner at
    /// the next stop boundary.
    #[cold]
    #[inline(never)]
    pub(crate) fn spawn_parallel_opt_in_thread(
        &mut self,
        args: &[Value],
    ) -> Result<Value, SpawnParallelError> {
        // Validate args before opening the keeper era or arming PendingUpgrade
        // so bad arity/type signals GNU's error without side effects.
        crate::emacs_core::threads::expect_args_range("make-thread", args, 1, 3)
            .map_err(SpawnParallelError::Lisp)?;
        let _ = crate::emacs_core::threads::ThreadName::from_lisp(
            args.get(1).copied().unwrap_or(Value::NIL),
        )
        .map_err(SpawnParallelError::Lisp)?;

        // E7-P D2: inside an interactive command loop (`CommandLoopBaseline`
        // active), mid-command `neomacs-make-parallel-thread` before the era
        // has been opened at a quiescent top-level `BetweenCommands` boundary
        // arms `PendingUpgrade` and falls back to an ordinary Baton thread
        // (hint nil, never runtime-upgraded). `--batch --eval` without an
        // interactive baseline keeps E6-P.4 G4 immediate admission.
        match self.parallel_activation_tag() {
            super::between_commands::ParallelActivationTag::Refused => {
                return Err(SpawnParallelError::Refused(
                    LiveEraOpenError::ActivationRefused,
                ));
            }
            super::between_commands::ParallelActivationTag::PendingUpgrade => {
                return Err(SpawnParallelError::Refused(
                    LiveEraOpenError::DeferredToBetweenCommands,
                ));
            }
            super::between_commands::ParallelActivationTag::Inactive
                if self.command_loop_baseline_active() =>
            {
                self.arm_pending_parallel_upgrade();
                return Err(SpawnParallelError::Refused(
                    LiveEraOpenError::DeferredToBetweenCommands,
                ));
            }
            super::between_commands::ParallelActivationTag::Inactive
            | super::between_commands::ParallelActivationTag::Active => {}
        }

        // Ensure Green runtime is started first (if configured Green).
        if self.green_seat().is_none() && !self.in_active_serial_turn() {
            if self.start_green_threads().is_err() {
                return Err(SpawnParallelError::Refused(LiveEraOpenError::NotSeatedMain));
            }
        }

        // Open the live era on first opt-in (or reuse an already-open era).
        // Latch permanent refusals (e.g. `HeapInvariantViolated`) on the batch
        // path too so subsequent `neomacs-make-parallel-thread` calls do not
        // redo park, drain, and full-heap preflight.
        if let Err(err) = self.ensure_live_parallel_era() {
            if let super::between_commands::EraOpenErrorClass::Permanent(refusal) =
                super::between_commands::classify_era_open_error(err)
            {
                self.record_activation_refusal(refusal);
            }
            return Err(SpawnParallelError::Refused(err));
        }

        // Create the ordinary Lisp thread object.
        let current = self.edit.buffers.current_buffer_id();
        let (id, function) =
            crate::emacs_core::threads::prepare_make_thread(&mut self.threads, args)
                .map_err(SpawnParallelError::Lisp)?;
        self.threads.set_thread_current_buffer(id, current);
        let handle = self.threads.thread_handle(id).unwrap_or(Value::NIL);
        let key = ThreadKey::from_id(id);
        let control = self.green_control();

        let world_handle = {
            let from_seat = self
                .green_seat()
                .and_then(|seat| seat.baton_ref())
                .and_then(TurnRight::try_clone_era_world_handle);
            match from_seat.or_else(|| control.try_clone_era_world_handle()) {
                Some(wh) => wh,
                None => {
                    self.threads.discard_unstarted_thread(id);
                    return Err(SpawnParallelError::Refused(LiveEraOpenError::OpenEraFailed));
                }
            }
        };

        let mut registered = Some(RegisteredParallelOwner::register(Arc::clone(&control), key));
        let enqueued = self.with_green_runtime(|runtime| {
            let live_ref = runtime.live_era.borrow();
            let Some(live) = live_ref.as_ref() else {
                return false;
            };
            let Some(inbox) = live.inbox.as_ref() else {
                return false;
            };
            let owner_id = live.next_owner_id.fetch_add(1, Ordering::Relaxed);
            runtime.pending_starts.borrow_mut().insert(key, function);
            runtime.parallel_admitted.borrow_mut().insert(id);
            live.pending_spawns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back(PendingOwnerSpawn {
                    owner_id,
                    owner_inbox: inbox.clone(),
                    registered: registered
                        .take()
                        .expect("RegisteredParallelOwner created above"),
                    world_handle,
                });
            let _ = inbox.send(KeeperMsg::Wake);
            true
        });
        if !enqueued {
            // Dropping `registered` unregisters `Participant::Parallel`.
            drop(registered);
            self.with_green_runtime(|runtime| {
                runtime.pending_starts.borrow_mut().remove(&key);
                runtime.parallel_admitted.borrow_mut().remove(&id);
            });
            self.threads.discard_unstarted_thread(id);
            return Err(SpawnParallelError::Refused(LiveEraOpenError::Closing));
        }
        Ok(handle)
    }

    /// Whether `thread_id` was admitted to parallel execution via
    /// `neomacs-make-parallel-thread` (readable live and after `thread-join`).
    /// The open era's serial-turn counters (PARALLEL-DEFAULT §3.2), or
    /// `None` when no parallel era is open in this World.
    pub(crate) fn parallel_turn_stats_snapshot(&self) -> Option<TurnStatsSnapshot> {
        self.green_runtime_ref().as_ref().and_then(|rt| {
            rt.live_era
                .borrow()
                .as_ref()
                .map(|era| era.turn_stats.snapshot())
        })
    }

    /// Test-only observation of the open parallel era's keeper stop count
    /// (`None` when no live parallel era is open).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn parallel_era_stops_taken_for_test(&self) -> Option<u64> {
        self.parallel_turn_stats_snapshot()
            .map(|snapshot| snapshot.stops_taken)
    }

    pub(crate) fn parallel_turn_stats(&self) -> Option<Arc<TurnStats>> {
        self.green_runtime_ref().as_ref().and_then(|rt| {
            rt.live_era
                .borrow()
                .as_ref()
                .map(|era| Arc::clone(&era.turn_stats))
        })
    }

    pub(crate) fn is_thread_parallel_admitted(&self, thread_id: u64) -> bool {
        self.green_runtime_ref()
            .as_ref()
            .is_some_and(|rt| rt.parallel_admitted.borrow().contains(&thread_id))
    }
}

#[cfg(test)]
#[path = "tests/live_admission_test.rs"]
mod tests;
