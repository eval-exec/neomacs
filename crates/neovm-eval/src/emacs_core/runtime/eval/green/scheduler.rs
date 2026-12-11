//! Who holds the Baton next (ported from F4's `Control`, research branch
//! `facade_threads.rs`).
//!
//! Each Lisp thread has a key and a channel; a parked thread blocks in its
//! channel's receive until the Baton arrives. The holder hands the Baton on
//! only at a switch point: it records what it waits for, picks the first
//! ready thread (FIFO, as GNU's runnable queue) and sends it the Baton.
//! A thread waiting for a mutex, a condition, another thread's end or a
//! deadline is not ready until another thread makes it so.

use super::super::parallel_entry::driver_core::{IdleStatus, RingWaiter};
use super::super::parallel_entry::keeper_driver::{
    CollectRefusal, GroupGiveBack, GroupPort, GroupRequestSender, WorldLend,
};
use super::super::parallel_entry::serial_park::{KeeperPort, PortRefusal};
mod sync {
    pub(super) use std::sync::{Arc, Condvar, Mutex, PoisonError, atomic, mpsc};
}
use super::super::parallel_entry::world_seat::prove_lent_world_stowed;
use super::super::parallel_entry::world_turn::{WorldReturned, WorldTurn};
use super::super::world::{Baton, EraWorldHandle, TurnRight};
use super::host_service::{
    HostParkRegistration, HostRequestKey, HostRequester, RealWaitPermit, SettledHostCall,
};
#[cfg(any(test, feature = "test-support"))]
use crate::emacs_core::eval::data::process_state::{
    MainConnectPending, PendingConnectObservationError,
};
#[cfg(any(test, feature = "test-support"))]
use neovm_value::heap_types::ProcessId;
use neovm_value::tagged::gc::CollectionReport;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

mod completion_exit;
mod era_turn;
#[path = "scheduler/main_deadlock_core.rs"]
pub(super) mod main_deadlock_core;
pub(crate) mod wait_core;

use main_deadlock_core::{ExitNoRunnableAction, MainDeadlockSlot, MainWaitKind};
pub(crate) use wait_core::{OwnerWake, ParallelParticipant, Participant, SignalHint, WakeSlot};

/// When a parallel select wait releases its `FdWaitTable` claims (N1 `#22368`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectClaimRelease {
    /// Standalone select wait (no enclosing `WaitFdClaimReleaseGuard`):
    /// release claims as soon as the parallel select park returns.
    AtSelectExit,
    /// Select wait scoped inside `wait_reading_process_output_inner` (or a
    /// non-select wait such as `Mutex`/`Join`/`Native`/`Host` inside a filter):
    /// keep claims across the post-select read pass so the enclosing
    /// `WaitFdClaimReleaseGuard` releases them on wait exit.
    AtWaitExit,
}

/// Outcome of a parallel owner blocking on `OwnerWake` in a releasing wait
/// (`Wait::Mutex`, `Wait::Condition`, or `Wait::Join`) under E5.3 D8.
#[derive(Debug)]
pub(crate) enum ParallelWaitOutcome {
    /// Woken normally (mutex released, condition notified, target exited,
    /// thread-signal received, or runtime closing).
    Woken,
    /// D8 confirmed that every Baton and Parallel participant is blocked in a
    /// deadlock wait with an idle keeper ring and unchanged `deadlock_epoch`.
    Deadlock {
        invariant: Result<(), SchedulerIndexInconsistency>,
    },
}

/// A Lisp thread's identity in the scheduler.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThreadKey {
    /// The thread the World started on (GNU's `main-thread`).
    Main,
    Worker(NonZeroU64),
}

impl ThreadKey {
    /// The thread's id in the World's `ThreadManager` (0 for main).
    #[doc(hidden)]
    pub fn id(self) -> u64 {
        match self {
            Self::Main => 0,
            Self::Worker(id) => id.get(),
        }
    }

    /// The key of the thread with ID in the World's `ThreadManager`.
    #[doc(hidden)]
    pub fn from_id(id: u64) -> Self {
        NonZeroU64::new(id).map_or(Self::Main, Self::Worker)
    }
}

/// A mutex object id (the Lisp handle's numeric id). Distinct from a
/// condition id at the scheduler boundary; converted once in `api.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct MutexId(u64);

impl MutexId {
    #[doc(hidden)]
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// A condition-variable object id (the Lisp handle's numeric id).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ConditionId(u64);

impl ConditionId {
    #[doc(hidden)]
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// What a thread that gave the Baton up waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    /// Nothing: a Baton thread runs again in its turn.
    Runnable,
    /// A parallel owner running owner-local code, inside a serial turn, or
    /// woken and re-requesting a serial turn (E5.3 Q3a). Kept distinct from
    /// `Wait::Runnable` so Baton `runnable_count` / `eligible_runnable_count`
    /// never include parallel owners.
    ParallelActive,
    /// Another thread's end (`thread-join`).
    Join(ThreadKey),
    /// A mutex another thread holds (`mutex-lock`).
    Mutex(MutexId),
    /// A condition variable's notification (`condition-wait`).
    Condition(ConditionId),
    /// A `thread_select` wait, ready on input, a scheduler event, or its
    /// absolute deadline. The scheduler watches I/O while no owner runs.
    Select { wait_end: Instant },
    /// A parallel owner's bounded `sleep-for` / `select-wait` park
    /// (`ParkWait::Select`): kept disjoint from Baton's `Wait::Select` so
    /// Baton's `select_index`/`select_keys`/`pick()` remain Baton-only. Not
    /// interrupted by ordinary `thread-signal` (`src/thread.c:974-982`), woken
    /// by OS I/O readiness (`wake_selects_at`), deadline expiry
    /// (`expire_deadlines`), or `Control::close()` (`E6-P4-I2(a)`), and counts
    /// as a live progress source for D8 deadlock detection.
    ParallelSelect { wait_end: Instant },
    /// A parallel owner's blocking native wait (`ParkWait::Native`, E5.3 Q3b /
    /// Row 3): not interrupted by `thread-signal`, and a live progress source
    /// that prevents D8 deadlock detection.
    Native,
    /// A rooted host request; only the service lifecycle can complete it.
    HostRequest(HostRequestKey),
    /// It ended.
    Exited,
}

/// How long a `thread-yield` keeps the Baton group out of the World for a
/// parallel owner parked on its stop ([`IdleWindow::YieldHandBack`]):
/// symmetric with how long Main may hold the World against owners
/// (`BATON_BURST_QUANTUM`). It also bounds the latency of input and timers
/// that arrive while Main yields, since the window watches neither.
pub(crate) const YIELD_WINDOW_QUANTUM: Duration =
    super::super::parallel_entry::between_commands::BATON_BURST_QUANTUM;

/// The longest single wait inside a yield window: the attention word
/// (`C-g`, OS signals) is a plain atomic that wakes no condvar.
const YIELD_WINDOW_ATTENTION_STEP: Duration = Duration::from_millis(5);

/// What an explicit `thread-yield` hands its turn to
/// ([`Control::yield_target`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum YieldTarget {
    /// Nothing else can run: the yield keeps its turn.
    Stay,
    /// A Baton peer, a host service or a ready select waiter: an ordinary
    /// transfer.
    Peer,
    /// A parallel owner is parked on the stop the open era's interval holds:
    /// the yield opens an [`IdleWindow::YieldHandBack`] of at most QUANTUM.
    ParkedOwner { quantum: Duration },
}

/// A span during which the Baton group leaves `GroupTurn::Idle` open so
/// parallel owners run outside `AllStopped`
/// ([`Control::transfer_era_idle_window`]).
#[derive(Clone)]
pub(crate) enum IdleWindow {
    /// The cooperative `BetweenCommands` fairness slice (E7-P.2 §1.7 Q-B).
    BetweenCommands { slice: Duration },
    /// An explicit `thread-yield` for a parallel owner parked on the stop,
    /// open until UNTIL unless it ends early. ATTENTION ends it on a quit or
    /// OS signal that arrives while it is open.
    YieldHandBack {
        until: Instant,
        attention: YieldAttention,
    },
}

/// What ends a yield window from Main's side: a new C-g press, seen as a move
/// of the World quit request's raise epoch (a per-press counter, so a second
/// press while the first is still pending is seen, and a `thread-signal` of
/// `quit` aimed at an owner is not), or an OS signal raised during the window.
/// Read-only: the press itself is consumed after the window by Main's
/// `maybe_quit`, through the one quit-claim path (`QuitRequest`).
#[derive(Clone)]
pub(crate) struct YieldAttention {
    quit: neovm_value::quit::QuitRequest,
    quit_epoch: u32,
    signals_at_entry: bool,
}

impl YieldAttention {
    /// Observe QUIT's raise epoch and the OS-signal bits as the window opens.
    pub(crate) fn capture(quit: &neovm_value::quit::QuitRequest) -> Self {
        Self {
            quit_epoch: quit.observe().epoch,
            quit: quit.clone(),
            signals_at_entry: Self::os_signal_raised(),
        }
    }

    fn os_signal_raised() -> bool {
        use neovm_value::quit::{ASYNC_ATTENTION, AsyncSource};
        ASYNC_ATTENTION.is_raised(AsyncSource::OsSignal)
            || ASYNC_ATTENTION.is_raised(AsyncSource::TerminationSignal)
    }

    /// A C-g press or an OS signal arrived since [`Self::capture`].
    fn arrived(&self) -> bool {
        self.quit.observe().epoch != self.quit_epoch
            || (!self.signals_at_entry && Self::os_signal_raised())
    }
}

/// One Select wait in the deadline index. Field order is the observable
/// order: earliest deadline first, `ThreadKey` for ties (the b262 pin).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DeadlineKey {
    wait_end: Instant,
    key: ThreadKey,
}

/// Identity of one queued ready turn. A stale entry's ticket never matches
/// its key's slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReadyTicket(NonZeroU64);

/// Whether KEY's current ready turn is queued, and under which ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadySlot {
    Queued(ReadyTicket),
    NotQueued,
}

/// What the other threads are doing, seen by a thread about to wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Peers {
    /// One can run now.
    Ready,
    /// None can run before this deadline, the earliest one sleeps to.
    Sleeping(Instant),
    /// None can run until a running thread wakes it.
    Blocked,
}

/// Whether the runtime still runs threads, or is shutting down because its
/// main thread ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    Running,
    Closing,
}

/// What the scheduler concluded when no owner could run.
#[derive(Debug)]
pub(crate) enum DeadlockVerdict {
    /// No runnable owner and the wait index agrees: the GNU deadlock signal.
    Blocked,
    /// No runnable owner but the wait index disagrees with the wait map: a
    /// typed internal error instead of the misleading deadlock message.
    IndexInconsistent(SchedulerIndexInconsistency),
}

impl DeadlockVerdict {
    #[inline]
    pub(crate) fn from_invariant(invariant: Result<(), SchedulerIndexInconsistency>) -> Self {
        match invariant {
            Ok(()) => Self::Blocked,
            Err(error) => Self::IndexInconsistent(error),
        }
    }
}

/// Why a hand-off did not happen.
#[derive(Debug)]
pub(crate) enum Handoff {
    /// No other thread can run and the caller waits for something only a
    /// running thread could give it: GNU would hang (neomacs signals).
    /// `verdict` is evaluated from the wait-index predicate under the same
    /// state lock that decided no owner could run; carrying it out of that
    /// critical section keeps a later transition from rewriting the evidence.
    NoRunnable {
        baton: TurnRight,
        verdict: DeadlockVerdict,
    },
}

/// One violated wait-index invariant. Cold-path diagnostics only; it never
/// repairs the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitIndexKind {
    SelectDeadline,
    SelectKeys,
    JoinWaiters,
    MutexWaiters,
    ConditionWaiters,
    RunnableCount,
    SelectIndexCount,
    SelectKeysCount,
    JoinWaiterCount,
    MutexWaiterCount,
    ConditionWaiterCount,
    ReadySlotCount,
    ReadySlotEntry,
    ReadyKeyNotRunnable,
}

/// The first violated wait-index invariant: the index's view of KEY and the
/// wait map's view of the same key (or the two counts for a count check).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SchedulerIndexInconsistency {
    pub(crate) kind: WaitIndexKind,
    pub(crate) key: Option<ThreadKey>,
    pub(crate) index_view: String,
    pub(crate) wait_view: String,
}

impl SchedulerIndexInconsistency {
    #[doc(hidden)]
    pub fn new(
        kind: WaitIndexKind,
        key: Option<ThreadKey>,
        index_view: String,
        wait_view: String,
    ) -> Self {
        Self {
            kind,
            key,
            index_view,
            wait_view,
        }
    }
}

impl std::fmt::Display for SchedulerIndexInconsistency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.kind)?;
        if let Some(key) = self.key {
            write!(f, " key={key:?}")?;
        }
        write!(f, ": index={} wait-map={}", self.index_view, self.wait_view)
    }
}

/// Test-only fault hook for the release verdict test: skip exactly one
/// Condition index removal, reproducing the released SCHEDIDX bug without a
/// production knob. Absent from non-test builds, and from debug test builds
/// where the per-transition checker would catch the skipped removal first.
#[cfg(all(test, not(debug_assertions)))]
static SKIP_NEXT_CONDITION_INDEX_REMOVAL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(all(test, not(debug_assertions)))]
pub(crate) fn skip_next_condition_index_removal_for_test() {
    SKIP_NEXT_CONDITION_INDEX_REMOVAL.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A native service turn does not resume main's suspended Lisp continuation.
#[derive(Debug)]
#[must_use]
pub(super) enum Wake {
    Resume(TurnRight),
    ServiceTurn {
        key: HostRequestKey,
        tier: ServiceTier,
        baton: TurnRight,
    },
    /// Resume the exact published owner step, without a terminal or signal hop.
    OwnerStep {
        key: HostRequestKey,
        baton: TurnRight,
    },
    /// Continue an admitted semantic operation; do not dispatch its actor again.
    ContinuationTurn {
        key: HostRequestKey,
        baton: TurnRight,
    },
    /// Reenter the owned native driver without restoring main's Lisp owner.
    NativePump {
        baton: TurnRight,
    },
    /// Wake main to restore its owner (`&mut Context`) and run a queued
    /// main-Context job (S3b.3), never served as a native ServiceTurn.
    MainJob {
        key: HostRequestKey,
        tier: ServiceTier,
        baton: TurnRight,
    },
}

impl Wake {
    pub(crate) fn baton(&self) -> &TurnRight {
        match self {
            Self::Resume(baton)
            | Self::ServiceTurn { baton, .. }
            | Self::OwnerStep { baton, .. }
            | Self::ContinuationTurn { baton, .. }
            | Self::NativePump { baton }
            | Self::MainJob { baton, .. } => baton,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerLocation {
    Running,
    Receiving,
    NativeReleased,
    NativeDriving,
    Serving(HostRequestKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServicePhase {
    Reserved,
    Serving,
    PendingNative,
    /// Pump-owned non-modal pending op that has crossed a release point;
    /// main's OS stack is NOT pinned inside a modal native call, so `MainJob`s
    /// remain dispatch-eligible.
    RealWait,
    /// Modal `release_service` (`receive_native`) wait where main's OS stack
    /// IS pinned inside the native call until `reacquire_service`; `MainJob`s
    /// must defer until it completes.
    ModalRealWait,
    Reacquiring,
    ServingAfterWait,
    Continuing(ContinuationEligibility),
    Resuming(ContinuationEligibility),
    Ended(EndedContinuationPhase),
}

/// The retirement seam preserves the exact continuation phase it observed.
/// Absence from the indexed wait registry cannot construct this authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndedContinuationPhase {
    Continuing(ContinuationEligibility),
    Resuming(ContinuationEligibility),
}

/// Genuine GNU release history survives any number of intermediate hops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContinuationEligibility {
    Reserved,
    Released,
}

/// Distinguishes a native host call (served before owner restore) from a
/// main-Context job (run by main after restoring its owner in `green_park_impl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServiceKind {
    NativeHost,
    MainJob,
}

/// Requester tier stamped at submission time (`#22126` M1): main dispatches
/// strictly by this type rather than inferring Baton vs Parallel from payload
/// presence, so a concurrent removal or close can never fall through to Baton's
/// `take_turn` / `fatal_service` abort path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServiceTier {
    Baton,
    Parallel,
}

/// Outcome of rolling back an unstarted parallel host request before park
/// (`#22126` M1).
#[derive(Debug)]
#[must_use]
pub(crate) enum AbortUnstartedOutcome {
    /// Entry was still `ServicePhase::Reserved` (or already absent); rolled
    /// back cleanly and returned any unstarted root leases to retire outside
    /// `Control::state()` lock.
    Aborted(Vec<neovm_value::tagged::transport::RootBatchLease>),
    /// Main has already claimed the request (`phase != ServicePhase::Reserved`).
    /// The entry, payload, and root record were left untouched so Main can
    /// finish and settle cleanly without aborting.
    AlreadyClaimed,
}

#[derive(Clone, Copy, Debug)]
struct ServiceMetadata {
    requester: ThreadKey,
    kind: ServiceKind,
    tier: ServiceTier,
    phase: ServicePhase,
}

/// Only an explicit exit fact authorizes native-only cleanup. A live or
/// unobserved owner keeps its continuation and resume authority retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContinuationProgress {
    NotContinuing,
    AwaitingOwner,
    OwnerEnded,
}

/// Linear reservation held beside the World-owned host root record.
#[derive(Debug)]
#[must_use]
pub(super) struct ReservedServiceSlice {
    key: HostRequestKey,
    requester: ThreadKey,
    _confined: PhantomData<Rc<()>>,
}

/// Proof that this exact service's requester has ended in its owning World.
/// The held serial Baton prevents another owner transition during cleanup.
#[derive(Debug)]
#[must_use]
pub(super) struct EndedServiceOwner {
    key: HostRequestKey,
    requester: ThreadKey,
    _confined: PhantomData<Rc<()>>,
}

impl EndedServiceOwner {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }

    pub(crate) fn requester(&self) -> ThreadKey {
        self.requester
    }
}

static_assertions::assert_not_impl_any!(EndedServiceOwner: Send, Sync, Clone, Copy);

impl ReservedServiceSlice {
    #[doc(hidden)]
    pub fn key(&self) -> HostRequestKey {
        self.key
    }

    #[doc(hidden)]
    pub fn requester(&self) -> ThreadKey {
        self.requester
    }

    /// A pending-map key with no live service. The pump unit row uses it so
    /// `pending.contains` sees a real entry.
    #[cfg(test)]
    pub(super) fn for_test(key: HostRequestKey) -> Self {
        Self {
            key,
            requester: ThreadKey::Main,
            _confined: PhantomData,
        }
    }
}

static_assertions::assert_not_impl_any!(ReservedServiceSlice: Send, Sync, Clone, Copy);

/// Prepared under the registry borrow, consumed only after that borrow ends.
#[derive(Debug)]
#[must_use]
pub(super) struct ServiceTransferPlan {
    key: HostRequestKey,
    requester: HostRequester,
    _confined: PhantomData<Rc<()>>,
}
impl ServiceTransferPlan {
    #[doc(hidden)]
    pub fn requester(&self) -> HostRequester {
        self.requester
    }
}

static_assertions::assert_not_impl_any!(ServiceTransferPlan: Send, Sync, Clone, Copy);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServiceRefusal {
    Closing,
    MainUnavailable,
    MainIsRequester,
    RequesterUnavailable,
    DuplicateRequest,
    WrongServiceState,
    WrongMainThread,
    /// Requester already owns an active `NativeHost` continuation (`Continuing`)
    /// and cannot request a `MainJob` without deadlocking or nesting.
    MainJobNestedInHostCall,
}

#[derive(Debug)]
#[must_use]
pub(super) enum ServiceTransfer {
    Dispatched,
    /// Main is inside a native release. The requester keeps the Baton in a
    /// metadata-only queued wait until main's native acquire is announced.
    Queued(TurnRight),
    /// Main is `Receiving` but the queued `MainJob` must wait behind an active
    /// `NativeHost` continuation; caller hands off the Baton (via `transfer_era`
    /// or `pick_next`) and awaits its wake.
    Deferred(TurnRight),
}

#[derive(Debug)]
#[must_use]
pub(super) struct ServiceTransferRefusal {
    pub(super) reason: ServiceRefusal,
    pub(super) baton: TurnRight,
}

#[derive(Debug)]
#[must_use]
#[allow(
    dead_code,
    reason = "rejection retains linear obligations for recovery or fail-stop"
)]
pub(super) struct ServiceReturnRefusal {
    pub(super) reason: ServiceRefusal,
    pub(super) slice: ReservedServiceSlice,
    pub(super) baton: TurnRight,
}

#[derive(Debug)]
#[must_use]
#[allow(
    dead_code,
    reason = "rejection retains linear obligations for recovery or fail-stop"
)]
pub(super) struct ServiceCancelRefusal {
    pub(super) reason: ServiceRefusal,
    pub(super) slice: ReservedServiceSlice,
    pub(super) settled: SettledHostCall,
}

/// The actual native wait holds either the idle Baton, inaccessible to Lisp,
/// or an obligation to reacquire it after another eligible owner ran.
#[derive(Debug)]
#[must_use]
pub(super) enum NativeRelease {
    Transferred,
    Idle(TurnRight),
    /// Inside an open era, Case (i) gave the `WorldTurn` back to the keeper
    /// and moved `GroupTurn` to `Idle` before the native OS wait began.
    EraIdle,
}

/// Outcome of a `NativeReleased` transition (`release_main_wait`,
/// `release_service`, `release_native_pump`), pairing the Baton disposition
/// with the earliest sleeping peer select deadline when no peer was
/// immediately runnable (#877).
#[derive(Debug)]
#[must_use]
pub(super) struct ReleasedNativeWait {
    pub(super) release: NativeRelease,
    pub(super) wait_bound: crate::host_effect::wake::native_wait::ReleaseWaitBound,
}

#[derive(Debug)]
#[must_use]
#[allow(
    dead_code,
    reason = "rejection retains linear obligations for recovery or fail-stop"
)]
pub(super) struct ServiceAcquireRefusal {
    pub(super) reason: ServiceRefusal,
    pub(super) release: NativeRelease,
}

#[derive(Debug)]
#[must_use]
pub(super) enum ServiceReturn {
    Sent,
    ResumeMain(TurnRight),
    ResumeOwnerStep {
        key: HostRequestKey,
        baton: TurnRight,
    },
    ResumeMainJob {
        key: HostRequestKey,
        tier: ServiceTier,
        baton: TurnRight,
    },
    /// Main's `transfer_era` selected another native wake directly for Main
    /// (e.g. a queued sibling parallel host request) after completing a
    /// parallel host request.
    WakeNext(Wake),
}

/// Metadata prepared while the registry still owns its linear slice. It is
/// revalidated with the held Baton after every World borrow has ended.
pub(super) struct OwnerResumePlan {
    key: HostRequestKey,
    requester: ThreadKey,
    eligibility: ContinuationEligibility,
}

pub(super) struct IntermediateReturnPlan {
    key: HostRequestKey,
    requester: ThreadKey,
    eligibility: ContinuationEligibility,
}

/// A nonterminal return never clears the parent's scheduler reservation.
#[derive(Debug)]
#[must_use]
pub(super) enum IntermediateReturn {
    Sent,
    LocalMain {
        key: HostRequestKey,
        baton: TurnRight,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NextOwner {
    Resume(ThreadKey),
    Native(NativeTurn),
}

/// Outcome of waiting without a `WorldTurn` while `GroupTurn::Idle` (Case i).
enum EraIdleWait {
    Acquired(TurnRight),
    WokenByPeer(Wake),
    Deadlock {
        baton: TurnRight,
        invariant: Result<(), SchedulerIndexInconsistency>,
    },
}

/// The owner-selection loop's outcome. `NoRunnable` carries the wait-index
/// predicate evaluated inside the same critical section that found no owner;
/// a check taken after the lock is dropped could see a state a later
/// transition has already re-synced.
enum PickNext {
    Owner(NextOwner),
    NoRunnable(Result<(), SchedulerIndexInconsistency>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeTurn {
    Service {
        key: HostRequestKey,
        tier: ServiceTier,
    },
    Continuation(HostRequestKey),
    Pump,
    MainJob {
        key: HostRequestKey,
        tier: ServiceTier,
    },
}

enum NativePumpChoice {
    Native(NativeTurn),
    OriginalMain,
}

/// A driver acquire is the one physical cycle's return, not a request key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeAcquire {
    Service(HostRequestKey),
    Pump,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeWork {
    Ready,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativePumpPurpose {
    Serving,
    Draining,
}

enum ReadySelection {
    NextEligible,
    /// Main already owns the idle Baton: consume only its old ready turn.
    NativeMainAcquire,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "ordinary completion is reserved for later host cancellation delivery"
)]
enum CancelPlacement {
    CurrentBatonOwner,
    OrdinaryCompletion,
}

/// The per-thread wait table plus every wait-derived index. One type owns the
/// table and its indexes so a mutation can never leave them out of step; the
/// cfg(test) module may insert directly (the pinned deadline-order tests do)
/// and the same maintenance runs.
#[derive(Default)]
struct WaitMap {
    by_key: BTreeMap<ThreadKey, Wait>,
    /// One entry per `Wait::Select`, ordered by `(wait_end, ThreadKey)`:
    /// expiry iterates in deadline order for free, ties in key order.
    select_index: BTreeMap<DeadlineKey, ()>,
    /// The same Select keys in `ThreadKey` order, for `wake_selects`'s
    /// remaining key-ordered pass after expiry.
    select_keys: BTreeSet<ThreadKey>,
    join_waiters: BTreeMap<ThreadKey, BTreeSet<ThreadKey>>,
    mutex_waiters: BTreeMap<MutexId, BTreeSet<ThreadKey>>,
    condition_waiters: BTreeMap<ConditionId, BTreeSet<ThreadKey>>,
    /// `Wait::Runnable` entries (peer amendment 1's `runnable_count`).
    runnable_count: usize,
}

impl WaitMap {
    #[doc(hidden)]
    pub fn insert(&mut self, key: ThreadKey, wait: Wait) -> Option<Wait> {
        let old = self.by_key.insert(key, wait);
        if let Some(old) = old {
            self.unindex(key, old);
        }
        self.index(key, wait);
        old
    }

    #[doc(hidden)]
    pub fn remove(&mut self, key: &ThreadKey) -> Option<Wait> {
        let old = self.by_key.remove(key)?;
        self.unindex(*key, old);
        Some(old)
    }

    pub(crate) fn runnable_count(&self) -> usize {
        self.runnable_count
    }

    pub(crate) fn select_len(&self) -> usize {
        self.select_index.len()
    }

    #[doc(hidden)]
    pub fn index(&mut self, key: ThreadKey, wait: Wait) {
        match wait {
            Wait::Runnable => self.runnable_count += 1,
            Wait::Select { wait_end } => {
                self.select_index.insert(DeadlineKey { wait_end, key }, ());
                self.select_keys.insert(key);
            }
            Wait::Join(target) => {
                self.join_waiters.entry(target).or_default().insert(key);
            }
            Wait::Mutex(id) => {
                self.mutex_waiters.entry(id).or_default().insert(key);
            }
            Wait::Condition(id) => {
                self.condition_waiters.entry(id).or_default().insert(key);
            }
            Wait::ParallelActive
            | Wait::ParallelSelect { .. }
            | Wait::Native
            | Wait::HostRequest(_)
            | Wait::Exited => {}
        }
    }

    pub(crate) fn unindex(&mut self, key: ThreadKey, wait: Wait) {
        match wait {
            Wait::Runnable => {
                debug_assert!(self.runnable_count > 0, "runnable_count underflow");
                self.runnable_count -= 1;
            }
            Wait::Select { wait_end } => {
                // The removals run in every build; only the checks are debug.
                // Inside `debug_assert!` they vanished from release builds and
                // left retired waits indexed, which the deadlock verdict then
                // counted as live (false "All threads are blocked").
                let indexed = self.select_index.remove(&DeadlineKey { wait_end, key });
                debug_assert!(indexed.is_some(), "Select wait was not indexed");
                let keyed = self.select_keys.remove(&key);
                debug_assert!(keyed, "Select key was not indexed");
            }
            Wait::Join(target) => Self::remove_waiter(&mut self.join_waiters, target, key),
            Wait::Mutex(id) => Self::remove_waiter(&mut self.mutex_waiters, id, key),
            Wait::Condition(id) => {
                #[cfg(all(test, not(debug_assertions)))]
                if Self::take_condition_index_skip_for_test() {
                    return;
                }
                Self::remove_waiter(&mut self.condition_waiters, id, key)
            }
            Wait::ParallelActive
            | Wait::ParallelSelect { .. }
            | Wait::Native
            | Wait::HostRequest(_)
            | Wait::Exited => {}
        }
    }

    #[cfg(all(test, not(debug_assertions)))]
    pub(crate) fn take_condition_index_skip_for_test() -> bool {
        SKIP_NEXT_CONDITION_INDEX_REMOVAL.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn remove_waiter<K: Ord>(
        waiters: &mut BTreeMap<K, BTreeSet<ThreadKey>>,
        object: K,
        key: ThreadKey,
    ) {
        let Some(set) = waiters.get_mut(&object) else {
            debug_assert!(false, "waiter object missing from its index");
            return;
        };
        let removed = set.remove(&key);
        debug_assert!(removed, "waiter was not indexed under its object");
        if set.is_empty() {
            waiters.remove(&object);
        }
    }

    /// The single wait-index predicate. Debug builds run it at every
    /// transition seam; every build runs it at the cold deadlock verdict.
    /// It only reports: no mutation, no repair.
    #[doc(hidden)]
    pub fn verify(&self) -> Result<(), SchedulerIndexInconsistency> {
        let mut runnable = 0usize;
        let mut selects = 0usize;
        let mut joiners = 0usize;
        let mut mutexes = 0usize;
        let mut conditions = 0usize;
        for (key, wait) in &self.by_key {
            match *wait {
                Wait::Runnable => runnable += 1,
                Wait::Select { wait_end } => {
                    selects += 1;
                    if !self.select_index.contains_key(&DeadlineKey {
                        wait_end,
                        key: *key,
                    }) {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::SelectDeadline,
                            Some(*key),
                            format!("select_index lacks (deadline={wait_end:?}, key={key:?})"),
                            format!("by_key[{key:?}]=Select {{ wait_end: {wait_end:?} }}"),
                        ));
                    }
                    if !self.select_keys.contains(key) {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::SelectKeys,
                            Some(*key),
                            format!("select_keys lacks {key:?}"),
                            format!("by_key[{key:?}]=Select {{ wait_end: {wait_end:?} }}"),
                        ));
                    }
                }
                Wait::Join(target) => {
                    joiners += 1;
                    if !self
                        .join_waiters
                        .get(&target)
                        .is_some_and(|set| set.contains(key))
                    {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::JoinWaiters,
                            Some(*key),
                            format!("join_waiters[{target:?}] lacks {key:?}"),
                            format!("by_key[{key:?}]=Join({target:?})"),
                        ));
                    }
                }
                Wait::Mutex(id) => {
                    mutexes += 1;
                    if !self
                        .mutex_waiters
                        .get(&id)
                        .is_some_and(|set| set.contains(key))
                    {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::MutexWaiters,
                            Some(*key),
                            format!("mutex_waiters[{id:?}] lacks {key:?}"),
                            format!("by_key[{key:?}]=Mutex({id:?})"),
                        ));
                    }
                }
                Wait::Condition(id) => {
                    conditions += 1;
                    if !self
                        .condition_waiters
                        .get(&id)
                        .is_some_and(|set| set.contains(key))
                    {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::ConditionWaiters,
                            Some(*key),
                            format!("condition_waiters[{id:?}] lacks {key:?}"),
                            format!("by_key[{key:?}]=Condition({id:?})"),
                        ));
                    }
                }
                Wait::ParallelActive
                | Wait::ParallelSelect { .. }
                | Wait::Native
                | Wait::HostRequest(_)
                | Wait::Exited => {}
            }
        }
        // Reverse direction: no index entry may name a key whose current wait
        // is a different kind, Exited, or Runnable.
        for deadline in self.select_index.keys() {
            let DeadlineKey { wait_end, key } = *deadline;
            match self.by_key.get(&key) {
                Some(Wait::Select { wait_end: current }) if *current == wait_end => {}
                other => {
                    return Err(SchedulerIndexInconsistency::new(
                        WaitIndexKind::SelectDeadline,
                        Some(key),
                        format!("select_index has (deadline={wait_end:?}, key={key:?})"),
                        format!("by_key[{key:?}]={other:?}"),
                    ));
                }
            }
        }
        for key in &self.select_keys {
            match self.by_key.get(key) {
                Some(Wait::Select { .. }) => {}
                other => {
                    return Err(SchedulerIndexInconsistency::new(
                        WaitIndexKind::SelectKeys,
                        Some(*key),
                        format!("select_keys contains {key:?}"),
                        format!("by_key[{key:?}]={other:?}"),
                    ));
                }
            }
        }
        for (target, set) in &self.join_waiters {
            for key in set {
                match self.by_key.get(key) {
                    Some(Wait::Join(current)) if *current == *target => {}
                    other => {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::JoinWaiters,
                            Some(*key),
                            format!("join_waiters[{target:?}] contains {key:?}"),
                            format!("by_key[{key:?}]={other:?}"),
                        ));
                    }
                }
            }
        }
        for (id, set) in &self.mutex_waiters {
            for key in set {
                match self.by_key.get(key) {
                    Some(Wait::Mutex(current)) if *current == *id => {}
                    other => {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::MutexWaiters,
                            Some(*key),
                            format!("mutex_waiters[{id:?}] contains {key:?}"),
                            format!("by_key[{key:?}]={other:?}"),
                        ));
                    }
                }
            }
        }
        for (id, set) in &self.condition_waiters {
            for key in set {
                match self.by_key.get(key) {
                    Some(Wait::Condition(current)) if *current == *id => {}
                    other => {
                        return Err(SchedulerIndexInconsistency::new(
                            WaitIndexKind::ConditionWaiters,
                            Some(*key),
                            format!("condition_waiters[{id:?}] contains {key:?}"),
                            format!("by_key[{key:?}]={other:?}"),
                        ));
                    }
                }
            }
        }
        if runnable != self.runnable_count {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::RunnableCount,
                None,
                format!("runnable_count={}", self.runnable_count),
                format!("Runnable waits={runnable}"),
            ));
        }
        if selects != self.select_index.len() {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::SelectIndexCount,
                None,
                format!("select_index.len()={}", self.select_index.len()),
                format!("Select waits={selects}"),
            ));
        }
        if selects != self.select_keys.len() {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::SelectKeysCount,
                None,
                format!("select_keys.len()={}", self.select_keys.len()),
                format!("Select waits={selects}"),
            ));
        }
        let join_entries = self.join_waiters.values().map(BTreeSet::len).sum::<usize>();
        if joiners != join_entries {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::JoinWaiterCount,
                None,
                format!("join_waiters entries={join_entries}"),
                format!("Join waits={joiners}"),
            ));
        }
        let mutex_entries = self
            .mutex_waiters
            .values()
            .map(BTreeSet::len)
            .sum::<usize>();
        if mutexes != mutex_entries {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::MutexWaiterCount,
                None,
                format!("mutex_waiters entries={mutex_entries}"),
                format!("Mutex waits={mutexes}"),
            ));
        }
        let condition_entries = self
            .condition_waiters
            .values()
            .map(BTreeSet::len)
            .sum::<usize>();
        if conditions != condition_entries {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::ConditionWaiterCount,
                None,
                format!("condition_waiters entries={condition_entries}"),
                format!("Condition waits={conditions}"),
            ));
        }
        Ok(())
    }
}

impl std::ops::Deref for WaitMap {
    type Target = BTreeMap<ThreadKey, Wait>;

    fn deref(&self) -> &Self::Target {
        &self.by_key
    }
}

/// The ready FIFO plus its per-key invalidation state. One type owns the
/// queue, the slots and the valid count, so a test may push/pop bare keys
/// (the pinned regression tests do) and the pairing stays consistent.
#[derive(Default)]
struct ReadyQueue {
    entries: VecDeque<(ThreadKey, ReadyTicket)>,
    slots: BTreeMap<ThreadKey, ReadySlot>,
    valid_count: usize,
    next_ticket: u64,
}

impl ReadyQueue {
    pub(crate) fn fresh_ticket(&mut self) -> ReadyTicket {
        self.next_ticket += 1;
        ReadyTicket(NonZeroU64::new(self.next_ticket).expect("ready tickets start at one"))
    }

    /// Queue KEY at the back unless it already owns a queued turn.
    pub(crate) fn enqueue_back(&mut self, key: ThreadKey) -> bool {
        if self.is_queued(&key) {
            return false;
        }
        let ticket = self.fresh_ticket();
        self.entries.push_back((key, ticket));
        self.slots.insert(key, ReadySlot::Queued(ticket));
        self.valid_count += 1;
        true
    }

    /// Queue KEY at the front unless it already owns a queued turn.
    pub(crate) fn enqueue_front(&mut self, key: ThreadKey) -> bool {
        if self.is_queued(&key) {
            return false;
        }
        let ticket = self.fresh_ticket();
        self.entries.push_front((key, ticket));
        self.slots.insert(key, ReadySlot::Queued(ticket));
        self.valid_count += 1;
        true
    }

    /// `prioritize`: drop every existing turn for KEY, then queue a fresh one
    /// at the front (the old `ready.retain` + `push_front`).
    pub(crate) fn move_to_front(&mut self, key: ThreadKey) {
        self.discard(key);
        let ticket = self.fresh_ticket();
        self.entries.push_front((key, ticket));
        self.slots.insert(key, ReadySlot::Queued(ticket));
        self.valid_count += 1;
    }

    /// Remove every entry for KEY and its slot (the old `ready.retain`).
    #[doc(hidden)]
    pub fn discard(&mut self, key: ThreadKey) {
        self.entries.retain(|(entry, _)| *entry != key);
        if matches!(self.slots.remove(&key), Some(ReadySlot::Queued(_))) {
            self.valid_count -= 1;
        }
    }

    /// KEY's wait stopped being `Runnable`: its queued turn is stale from now
    /// on (lazy: the entry goes when the queue reaches it).
    #[doc(hidden)]
    pub fn invalidate(&mut self, key: ThreadKey) {
        if let Some(ReadySlot::Queued(_)) = self.slots.get(&key) {
            self.slots.insert(key, ReadySlot::NotQueued);
            self.valid_count -= 1;
        }
    }

    #[doc(hidden)]
    pub fn is_queued(&self, key: &ThreadKey) -> bool {
        matches!(self.slots.get(key), Some(ReadySlot::Queued(_)))
    }

    pub(crate) fn valid_count(&self) -> usize {
        self.valid_count
    }

    /// The first eligible queued turn, dropping invalid entries met on the
    /// way. An entry is valid only when its ticket still matches the slot AND
    /// its key is `Runnable` (the old `ready.retain` rule); eligible-but-
    /// ineligible entries (main in a native wait) keep their place, exactly
    /// as the old position scan did.
    pub(crate) fn pop_valid(
        &mut self,
        mut runnable: impl FnMut(ThreadKey) -> bool,
        mut eligible: impl FnMut(ThreadKey) -> bool,
    ) -> Option<ThreadKey> {
        let mut index = 0;
        while index < self.entries.len() {
            let (key, ticket) = self.entries[index];
            let queued = matches!(
                self.slots.get(&key),
                Some(ReadySlot::Queued(current)) if *current == ticket
            );
            if !queued {
                self.entries.remove(index);
                continue;
            }
            if !runnable(key) {
                // The key's wait left Runnable without the slot being
                // invalidated (a cfg(test) direct push, or a missed seam):
                // the old ready.retain dropped exactly this entry.
                self.entries.remove(index);
                self.slots.insert(key, ReadySlot::NotQueued);
                self.valid_count -= 1;
                continue;
            }
            if !eligible(key) {
                index += 1;
                continue;
            }
            self.entries.remove(index);
            self.slots.insert(key, ReadySlot::NotQueued);
            self.valid_count -= 1;
            return Some(key);
        }
        None
    }

    /// Consume main's turn only (the idle-Baton acquire path). The old code
    /// removed the first Main entry whether or not it was still valid.
    pub(crate) fn pop_main(&mut self) -> Option<ThreadKey> {
        let index = self
            .entries
            .iter()
            .position(|(key, _)| *key == ThreadKey::Main)?;
        let (key, ticket) = self.entries.remove(index)?;
        if matches!(
            self.slots.get(&key),
            Some(ReadySlot::Queued(current)) if *current == ticket
        ) {
            self.slots.insert(key, ReadySlot::NotQueued);
            self.valid_count -= 1;
        }
        Some(key)
    }

    pub(crate) fn valid_excluding(&self, me: &ThreadKey) -> usize {
        self.valid_count - usize::from(self.is_queued(me))
    }

    /// The ready part of the shared invariant predicate: a queued slot has a
    /// matching entry and belongs to a Runnable key; valid_count is exact.
    #[doc(hidden)]
    pub fn verify(&self, waits: &WaitMap) -> Result<(), SchedulerIndexInconsistency> {
        let queued = self
            .slots
            .values()
            .filter(|slot| matches!(slot, ReadySlot::Queued(_)))
            .count();
        if queued != self.valid_count {
            return Err(SchedulerIndexInconsistency::new(
                WaitIndexKind::ReadySlotCount,
                None,
                format!("valid_count={}", self.valid_count),
                format!("queued slots={queued}"),
            ));
        }
        for (key, slot) in &self.slots {
            if let ReadySlot::Queued(ticket) = slot {
                if !self
                    .entries
                    .iter()
                    .any(|(entry, entry_ticket)| entry == key && entry_ticket == ticket)
                {
                    return Err(SchedulerIndexInconsistency::new(
                        WaitIndexKind::ReadySlotEntry,
                        Some(*key),
                        format!("slots[{key:?}]=Queued({ticket:?})"),
                        "ready entries hold no matching ticket".to_owned(),
                    ));
                }
                if waits.get(key) != Some(&Wait::Runnable) {
                    return Err(SchedulerIndexInconsistency::new(
                        WaitIndexKind::ReadyKeyNotRunnable,
                        Some(*key),
                        format!("ready slot Queued({ticket:?})"),
                        format!("by_key[{key:?}]={:?}", waits.get(key)),
                    ));
                }
            }
        }
        Ok(())
    }

    // --- cfg(test) surface for the pinned scheduler tests ----------------
    #[cfg(test)]
    #[doc(hidden)]
    pub fn push_back(&mut self, key: ThreadKey) {
        let ticket = self.fresh_ticket();
        self.entries.push_back((key, ticket));
        if !matches!(
            self.slots.insert(key, ReadySlot::Queued(ticket)),
            Some(ReadySlot::Queued(_))
        ) {
            self.valid_count += 1;
        }
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn pop_front(&mut self) -> Option<ThreadKey> {
        let (key, ticket) = self.entries.pop_front()?;
        if matches!(
            self.slots.get(&key),
            Some(ReadySlot::Queued(current)) if *current == ticket
        ) {
            self.slots.insert(key, ReadySlot::NotQueued);
            self.valid_count -= 1;
        }
        Some(key)
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn front(&self) -> Option<&ThreadKey> {
        self.entries.front().map(|(key, _)| key)
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn iter(&self) -> impl Iterator<Item = &ThreadKey> {
        self.entries.iter().map(|(key, _)| key)
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The valid queued keys in FIFO order (the differential's ready view).
    #[cfg(test)]
    pub(crate) fn valid_keys(&self) -> Vec<ThreadKey> {
        self.entries
            .iter()
            .filter(|(key, ticket)| {
                matches!(
                    self.slots.get(key),
                    Some(ReadySlot::Queued(current)) if current == ticket
                )
            })
            .map(|(key, _)| *key)
            .collect()
    }
}

/// Why a Green `Control` refused to surrender `Solo(Baton)` or open a parallel
/// era (L6.7b r1 §2, QD1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EraOpenError {
    /// A Green thread still holds `TurnRight::Solo(Baton)` (QD1).
    SoloBatonHeld,
    /// `Solo(Baton)` was already surrendered for an era admission.
    AlreadySurrendered,
    /// A parallel era is already open on this `Control`.
    AlreadyOpen,
    /// The Green runtime is closing.
    Closing,
}

/// Why closing a parallel era on `Control` was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EraCloseError {
    /// No parallel era is currently open on this `Control`.
    NotOpen,
    /// At least one admitted `Participant::Parallel` owner has not yet retired
    /// (`E6-P4-I2(b)` exit-gated `close_era`).
    LiveOwnersRemaining,
}

/// Typed QD1 check failure when a `Wake` carries the wrong `TurnRight` variant
/// for the scheduler's current era state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeAuthorityError {
    /// An era is open; every era-time wake must carry `TurnRight::Era` (QD1).
    SoloWakeInOpenEra,
    /// No era is open; every non-era wake must carry `TurnRight::Solo`.
    EraWakeOutsideEra,
    /// `Solo(Baton)` was surrendered for era admission and no era is open yet.
    SoloSurrendered,
}

/// Baton-group turn state inside an open parallel era (L6.7b r1 §3, b4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupTurn {
    Idle,
    Requested,
    Holding,
    /// A Baton thread ended its interval via `GroupPort::collect` and is
    /// waiting for the keeper's ring-HEAD re-lend (b4.4 / b5 QB3). Kept
    /// distinct from `Idle` so concurrently woken sibling Baton threads join
    /// the FIFO without sending a duplicate `BatonRequest`.
    Collecting,
}

/// Era state attached to `ControlState` while a parallel era is open.
pub(crate) struct EraLink {
    world: EraWorldHandle,
    waiter: Arc<RingWaiter>,
    /// Monotonically incremented each time `GroupTurn` enters `Idle` so
    /// `BetweenCommands` resets `baton_burst_since` after every real idle park
    /// without locking `ControlState` (E7-P §1.7 Q-B).
    idle_epoch: Arc<std::sync::atomic::AtomicU64>,
    requester: Option<GroupRequestSender>,
    /// Owned by `EraLink` except while one Baton thread is actively blocking
    /// in `GroupPort::await_world()`.
    port: Option<GroupPort>,
    turn: era_turn::TurnCell,
}

impl std::fmt::Debug for EraLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EraLink")
            .field("world", &self.world)
            .field("ring_waiter", &self.waiter.raised())
            .field("port_present", &self.port.is_some())
            .field("turn", &self.turn)
            .finish_non_exhaustive()
    }
}

/// Which turn authority governs Green switch points (L6.7b r1 §2, QD1).
#[derive(Debug, Default)]
enum EraState {
    /// Outside an era: Green holds `TurnRight::Solo(Baton)`.
    #[default]
    SoloActive,
    /// `TurnRight::Solo(Baton)` has been linearly surrendered out of Green so
    /// the keeper can escrow the `Baton` in a parallel era.
    SoloSurrendered,
    /// A parallel era is open; every Green turn and wake must carry
    /// `TurnRight::Era` (QD1).
    EraOpen(EraLink),
}

struct ParallelHostRequestEntry {
    target: super::host_service::ParallelTarget,
    request: Option<crate::host_effect::contracts::OwnedNativeData>,
    defers_cancellation: bool,
    deferred_cancellation: Option<super::host_service::CancelReason>,
}

#[derive(Default)]
pub(super) struct ControlState {
    // Participants registered with Green `Control` (E5.3 D1): Baton threads
    // hold a single-slot `SyncSender<Wake>` channel; parallel owners hold a
    // `ParallelParticipant` (`OwnerWake` + `SignalHint`) and never enter the
    // Baton `ReadyQueue`.
    participants: BTreeMap<ThreadKey, Participant<Wake>>,
    /// Per-parallel-owner `MutatorEntry` handles whose `poll_word` receives
    /// `POLL_SIGNAL_PENDING` and `POLL_CLOSING` (`JIT-MODERN-r1` Q4 / §9.2b).
    parallel_poll_entries: BTreeMap<ThreadKey, Arc<neovm_value::tagged::gc::MutatorEntry>>,
    waits: WaitMap,
    ready: ReadyQueue,
    closing: bool,
    /// A deadlock verdict recorded by an exiting owner (`Control::finish` or
    /// `Control::finish_era`) for a live `ThreadKey::Main` parked in a wait
    /// only a running thread could end (`Wait::Join | Wait::Mutex | Wait::Condition`).
    ///
    /// Cleared under `Control.state` lock by:
    /// - a real `Join | Mutex | Condition -> Runnable` wake targeting
    ///   `ThreadKey::Main` (`wake_locked`, LOW 5),
    /// - Main starting a new park (`transfer` / `transfer_era_idle_window`),
    /// - Main claiming the verdict on `Wake::Resume` (`claim_main_deadlock` /
    ///   `take_main_deadlock`).
    main_deadlock: MainDeadlockSlot<DeadlockVerdict>,
    era: era_turn::EraSlot,
    /// Monotonic counter bumped on every wait/wake/participant/turn transition
    /// so D8's before-and-after deadlock check rejects ABA races where a
    /// participant wakes, runs, and re-parks during `IdleQuery`.
    deadlock_epoch: u64,
    /// Set by `set_era_turn` and `install_era`. [`ControlStateGuard`] notifies
    /// `metadata_changed` before it releases the mutex, for condvar parks.
    /// `BlockOnChannel` does not wait on that condvar. It waits on its signal.
    turn_changed: bool,
    physical: BTreeMap<ThreadKey, OwnerLocation>,
    services: BTreeMap<HostRequestKey, ServiceMetadata>,
    pending_services: VecDeque<HostRequestKey>,
    pending_acquires: VecDeque<NativeAcquire>,
    /// Strictly `Send` host-root records for hosted parallel owners
    /// (`PARALLEL-IN-HOSTED-r6` §2.5.1 N3). Never locked by GC.
    host_roots: super::host_service::HostRootRecords,
    /// Active parallel host requests awaiting or undergoing Main service.
    parallel_host_requests: BTreeMap<HostRequestKey, ParallelHostRequestEntry>,
    /// Terminal settlements awaiting acknowledgement by their parallel owners.
    parallel_host_settlements: BTreeMap<HostRequestKey, super::host_service::NativeSettlement>,
    /// Unexecuted request payloads saved when `notify_parallel_owners_of_quit`
    /// cancels a pre-dispatch `Reserved` request without consuming `C-g`, so
    /// the owner can resubmit with `defer_quit = true` if its own live
    /// `inhibit-quit` binding suppresses quit (Ruling 6, zero-clone).
    parallel_host_cancelled_requests:
        BTreeMap<HostRequestKey, crate::host_effect::contracts::OwnedNativeData>,
    /// Claimed parallel requests abandoned by a requester whose park failed
    /// `PreDetach` after Main already moved the request out of `Reserved`
    /// (`#22126` M1). Main still runs/settles on the `ServiceTier::Parallel`
    /// path and retires any leases without waking the resumed requester.
    abandoned_parallel_requests: BTreeSet<HostRequestKey>,
    /// Test-only (`#22126` M4): hold the next settled parallel `MainJob` in
    /// `TerminalAwaitingOwner` without waking the requester until
    /// `release_held_parallel_settlements_for_test` runs, opening a real
    /// settle-to-read GC/churn window.
    #[cfg(any(test, feature = "test-support"))]
    hold_next_parallel_settlement: bool,
    #[cfg(any(test, feature = "test-support"))]
    held_parallel_settlements: BTreeMap<HostRequestKey, ThreadKey>,
    /// Monotonic per-submission `SerialTurnId` sequence for parallel host hops.
    next_serial_turn_id: u64,
    main_os_thread: Option<std::thread::ThreadId>,
    /// Test-only (S3b.1 hop-roots): the next served requester is made
    /// runnable instead of receiving the Baton directly, so a runnable main
    /// runs first while the requester is parked at its call's return.
    #[cfg(any(test, feature = "test-support"))]
    hold_next_served_requester: bool,
    /// Test-only (S3b.3 R1): defer `MainJob` dispatch until at least this many
    /// `MainJob` requests are concurrently queued in `Reserved`, then clear to
    /// `0` so all queued jobs drain normally.
    #[cfg(any(test, feature = "test-support"))]
    defer_main_job_until_queued: usize,
    /// The request epoch (see `QuitRequest::observe`) whose pending presses
    /// were last offered to a runnable peer by an idle reader's
    /// [`Control::claim_quit_for_idle_reader`]. One offer per epoch: once the
    /// peer has had its turn, the next claim for the same epoch is Main's,
    /// so a peer that never consumes (inhibit-quit, or it never polls)
    /// cannot keep Main from reading its C-g. A later press moves the epoch
    /// and earns a fresh offer.
    quit_offered_epoch: Option<u32>,
    /// Runnable peers already offered `quit_offered_epoch`, so when multiple
    /// peers are runnable (e.g. Thread A holding `inhibit-quit = t` and Thread B
    /// ready to catch `(quit)`), Main offers each peer a turn before claiming
    /// the epoch itself (#18052).
    quit_offered_peers: Vec<ThreadKey>,
    /// True while Main is sitting idle in `read_char` (not executing a Lisp
    /// command, timer, filter, sentinel, or redisplay `:eval`). Combined with
    /// `physical[Main]` and `waits[Main]` into the single lock-free
    /// `main_owns_keyboard_quit` word (#18052 F5/F6/F7).
    main_idle_in_read_char: bool,
    /// Per-fd lock + single-waiter table (`PARALLEL-IN-HOSTED-r6` §3.3; GNU
    /// `fd_callback_info[fd]`, `src/process.c:594-608, 682-708`).
    fd_wait_table: super::fd_wait_table::FdWaitTable,
    /// Refcount of active native Block-mode `FdWaitBlockGuard`s per thread id
    /// (`#22272` LOW-A): a waiter in native Block-mode wait is actively waiting
    /// on the shared OS poller, so `waiter_parked_in_select` treats it as
    /// parked and prevents a concurrent dispatcher from withholding its own fd.
    block_mode_fd_waiters: BTreeMap<u64, usize>,
    /// Test-only counter of targeted/expired/quit wakes delivered to each
    /// parallel owner while parked in `Wait::ParallelSelect` (P2 rows 4(a)-(b)).
    #[cfg(any(test, feature = "test-support"))]
    parallel_select_wake_counts: BTreeMap<ThreadKey, usize>,
    /// Test-only targeted quit requests aimed at a specific owner from a
    /// scheduler callback that only holds `Arc<Control>` (no `Context`). The
    /// target owner transfers its entry into `ThreadManager`'s existing
    /// pending-signal slot under the Baton in `green_raise_pending_signal`.
    #[cfg(any(test, feature = "test-support"))]
    pending_test_owner_quit: BTreeSet<ThreadKey>,
    /// Test-only override of [`YIELD_WINDOW_QUANTUM`], so a row can open a
    /// window long enough that only an early end can close it.
    #[cfg(any(test, feature = "test-support"))]
    yield_window_quantum_override: Option<Duration>,
    /// Test-only: yield windows that released the group turn.
    #[cfg(any(test, feature = "test-support"))]
    yield_windows_opened: u64,
}

impl ControlState {
    pub(super) fn bump_deadlock_epoch(&mut self) {
        self.deadlock_epoch = self.deadlock_epoch.wrapping_add(1);
    }

    /// Transition `EraLink.turn` and bump `deadlock_epoch` together so every
    /// `GroupTurn` change invalidates any in-flight D8 `IdleQuery` snapshot
    /// (Nit D8-2).
    pub(super) fn set_era_turn(&mut self, turn: GroupTurn) {
        self.era.publish_turn(turn);
        self.bump_deadlock_epoch();
        // Condvar parks recheck under this mutex and wait on `metadata_changed`.
        // `publish_turn` already signaled `BlockOnChannel` waiters.
        self.turn_changed = true;
    }

    /// Replace the whole era. [`EraSlot::install_signaled`] signals parked
    /// waiters before it returns, while this mutex is still held.
    fn install_era(&mut self, next: EraState) -> EraState {
        let prev = self.era.install_signaled(next);
        self.bump_deadlock_epoch();
        self.turn_changed = true;
        prev
    }

    pub(super) fn baton_participants_empty(&self) -> bool {
        !self.participants.values().any(Participant::is_baton)
    }

    pub(super) fn has_baton_participant(&self, key: ThreadKey) -> bool {
        self.participants
            .get(&key)
            .is_some_and(Participant::is_baton)
    }

    pub(super) fn parallel_participant_count(&self) -> usize {
        self.participants
            .values()
            .filter(|participant| participant.is_parallel())
            .count()
    }

    /// The one wait-index predicate: wait map and ready queue. Debug builds
    /// call it at every transition seam; release builds call it only at the
    /// cold deadlock verdict. It only reports; it never repairs.
    pub(crate) fn verify_invariants(&self) -> Result<(), SchedulerIndexInconsistency> {
        self.waits.verify()?;
        self.ready.verify(&self.waits)?;
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, thiserror::Error)]
pub(crate) enum SelectParkObservationError {
    #[error("select park gate lock poisoned")]
    GatePoisoned,
    #[error("MainConnectPending requires the Main owner")]
    NotMain,
    #[error("select park gate prepared twice")]
    AlreadyPrepared,
    #[error(transparent)]
    PendingConnect(#[from] PendingConnectObservationError),
}
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(SelectParkObservationError: std::error::Error, Send, Sync);

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectParkExpectation {
    Ordinary,
    MainConnectPending(ProcessId),
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(crate) enum SelectParkFacts {
    Ordinary,
    MainConnectPending(MainConnectPending),
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(crate) struct SelectParked {
    owner: ThreadKey,
    wait_end: Instant,
    facts: SelectParkFacts,
}

#[cfg(any(test, feature = "test-support"))]
impl SelectParked {
    #[doc(hidden)]
    pub fn owner(&self) -> ThreadKey {
        self.owner
    }
    pub(crate) fn wait_end(&self) -> Instant {
        self.wait_end
    }
    pub(crate) fn into_facts(self) -> SelectParkFacts {
        self.facts
    }
}

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(SelectParked: Send, std::fmt::Debug);
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_not_impl_any!(SelectParked: Clone, Copy);

#[cfg(any(test, feature = "test-support"))]
type SelectParkCallback = Box<dyn FnOnce(SelectParked) + Send>;

#[cfg(any(test, feature = "test-support"))]
enum SelectParkGate {
    Armed {
        owner: ThreadKey,
        expectation: SelectParkExpectation,
        callback: SelectParkCallback,
    },
    Prepared {
        owner: ThreadKey,
        facts: SelectParkFacts,
        callback: SelectParkCallback,
    },
}

#[cfg(any(test, feature = "test-support"))]
impl std::fmt::Debug for SelectParkGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Armed {
                owner,
                expectation,
                callback: _,
            } => f
                .debug_struct("ArmedSelectParkGate")
                .field("owner", owner)
                .field("expectation", expectation)
                .finish_non_exhaustive(),
            Self::Prepared {
                owner,
                facts,
                callback: _,
            } => f
                .debug_struct("PreparedSelectParkGate")
                .field("owner", owner)
                .field("facts", facts)
                .finish_non_exhaustive(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(SelectParkGate: Send, std::fmt::Debug);

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainNativeWaitEvent {
    Released,
    PhysicalBlockEntered,
    PhysicalBlockReturned,
    Reacquired,
}

/// The outcome of an idle reader's one decision about the pending C-g
/// presses ([`Control::claim_quit_for_idle_reader`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuitClaim {
    /// No press was pending at the observation.
    Nothing,
    /// A peer is runnable: it is the reader. The caller takes nothing and
    /// yields once so the peer consumes the presses at its next QUIT check.
    PeerOwns(ThreadKey),
    /// The caller is the reader. The presses were taken inside the decision.
    MainOwns { presses: u32 },
}

/// The scheduler, shared by every thread's seat.
#[derive(Default)]
pub(crate) struct Control {
    state: Mutex<ControlState>,
    #[cfg(any(test, feature = "test-support"))]
    main_native_events: Mutex<Vec<MainNativeWaitEvent>>,
    metadata_changed: Condvar,
    #[cfg(any(test, feature = "test-support"))]
    after_next_select_park: Mutex<Option<SelectParkGate>>,
    /// An owned I/O handle: the idle scheduler never reads World storage.
    select: OnceLock<Option<crate::emacs_core::eval::process_hooks::SelectHandleToken>>,
    /// Lock-free mirror of `ControlState::parallel_participant_count()` for
    /// `BetweenCommands` Q-B fairness checks (0 when no parallel owner is live).
    parallel_count: Arc<std::sync::atomic::AtomicUsize>,
    /// Lock-free mirror of whether Main currently owns keyboard `C-g`
    /// (`!main_idle_in_read_char && physical[Main] == Running &&
    /// waits[Main] in {Runnable, ParallelActive}`). Synced on every
    /// `ControlStateGuard` drop and before every `Condvar::wait`, and also
    /// mirrored onto `quit_request_mirror` so non-Main owners and `quit-flag`
    /// forwarding pay one atomic load and zero `Control` mutex locks (#18052 F7).
    main_owns_keyboard_quit_fast: std::sync::atomic::AtomicBool,
    /// Lock-free mirror of `Control::queued_native_work(state) == NativeWork::Ready`
    /// (`Step 11 P3` Condition 4). Synced under `Control::state`'s mutex on every
    /// `ControlStateGuard` drop and before every `Condvar::wait`, so there is no
    /// lost-wake window between enqueueing a `DisplayHost` hop / `MainJob` and
    /// publishing the flag. Shared by `BetweenCommands` (`between_commands.rs`)
    /// and `IdleWindow::BetweenCommands` (`transfer_era_idle_window`).
    pending_host_service_fast: std::sync::atomic::AtomicBool,
    quit_request_mirror: OnceLock<neovm_value::quit::QuitRequest>,
    /// Debug-only non-zero token of the OS thread currently holding `self.state`
    /// (zero when unlocked, zero TLS). Guards the lock-order invariant
    /// (`#21864` item 4) that no global `inhibit-quit` store / `C-g` wake hook
    /// runs while the current thread already holds `Control.state`.
    #[cfg(debug_assertions)]
    state_holder_tid: std::sync::atomic::AtomicU64,
    /// Test-only: runs between a quit claim's observation and its take, so a
    /// row can land a press in that window and prove the claim re-decides.
    #[cfg(any(test, feature = "test-support"))]
    between_quit_observe_and_take: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Test-only (`PARALLEL-IN-HOSTED-r6` §3.3, P2 row 4(f)): runs right
    /// before `FdWaitTable::claim_for_waiter` publishes `waiting_thread`,
    /// stressing the readiness-vs-registration lost-wakeup window.
    #[cfg(any(test, feature = "test-support"))]
    before_fd_wait_register: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Test-only: counts idle-scheduler `pick_next` OS-poller wait iterations
    /// so regressions can prove O(1) bounded polling when a locked ready fd
    /// has no eligible waiter (no busy-spin).
    #[cfg(any(test, feature = "test-support"))]
    select_poll_iterations: std::sync::atomic::AtomicUsize,
    /// Test-only: counts transitions into `Wait::ParallelSelect` so E2E tests
    /// prove `ParkWait::Select` actually parked (rather than spinning in
    /// `ParallelActive`).
    #[cfg(any(test, feature = "test-support"))]
    parallel_select_parks: std::sync::atomic::AtomicUsize,
    /// Lock-free handle to the open era's `RingWaiter` for the active Q-A
    /// `BetweenCommands` fast path (zero mutex locks when `count == 0`).
    /// `era_waiter_reused` falls back to locking `state` only if a test harness
    /// re-opens a second era on the same `Control`.
    era_waiter_fast: OnceLock<Arc<RingWaiter>>,
    era_waiter_reused: std::sync::atomic::AtomicBool,
    /// Receivers for [`ControlState::era_signal`]. The matching sender lives
    /// under `Control.state`. A waiter takes its receiver for one park and
    /// puts it back on drop. Never locked while `Control.state` is held.
    era_signal_rx: Mutex<BTreeMap<ThreadKey, mpsc::Receiver<()>>>,
    /// Nesting depth of main's native host-service driver (`MainNativePump::run`).
    /// Non-zero exactly while main executes a host request for another owner
    /// with its own Context parked. Layout must never run then ON MAIN'S
    /// THREAD: the display pass's cursor-source observation is per-OS-thread
    /// dynamic scope and a foreign walk on a parked pass's thread would
    /// corrupt it (C4b-redisplay R2 invariant I2). Workers holding the Baton
    /// meanwhile lay out on their own threads. Read, with the driving thread,
    /// by `Context::in_host_service_turn`.
    host_service_depth: std::sync::atomic::AtomicU32,
    /// The OS thread that drives this runtime's host-service turns (main's),
    /// recorded at its first turn.
    host_service_driver: std::sync::OnceLock<std::thread::ThreadId>,
    /// Counts Acquire loads of the keeper's ring-waiter word at Green switch
    /// points (QB2 condition: stays 0 on a Baton-only World).
    #[cfg(test)]
    ring_waiter_loads: std::sync::atomic::AtomicUsize,
    /// Deterministic test-only hook invoked inside `finish_era` immediately
    /// after releasing `Control.state` for `EraFinishStep` (compiled out of
    /// non-test builds).
    #[cfg(test)]
    after_finish_era_step: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// One-shot test hook. Runs after `wait_while_era_idle` has dropped
    /// `Control.state` and committed to `BlockOnChannel`, before the channel
    /// park, so a row can publish `GroupTurn::Idle` in that window.
    #[cfg(test)]
    block_on_channel_before_recv: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// One-shot test hook. Runs at the start of an era-idle loop, before the
    /// waiter locks `Control.state` and checks the `Wake` slot. A `Wake`
    /// queued here must still be observed by that locked check.
    #[cfg(test)]
    era_idle_before_lock: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// One-shot test hook. Runs in the unparked arm of `deliver_era_wake`
    /// after the scheduler mutex drops and before the Wake is queued.
    #[cfg(test)]
    deliver_after_unlock: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// One-shot test hook. Runs in the closed-era fallback after the waiter
    /// has left the parked set and before `recv_wake`.
    #[cfg(test)]
    closed_era_before_recv: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control").finish_non_exhaustive()
    }
}

/// Process-wide count of host-service drives in progress, mirrored from every
/// runtime's `Control::host_service_depth`. The fast path of
/// [`host_service_turn_active_here`]: zero means no thread is driving one.
static HOST_SERVICE_TURNS_ANYWHERE: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

/// The OS threads driving a host-service turn: a lock-free table of
/// `(thread token, nesting depth)` slots, read only while
/// [`HOST_SERVICE_TURNS_ANYWHERE`] is non-zero. Only the thread named by a
/// slot changes that slot's depth; other threads only claim empty slots. No
/// new TLS: the token is derived from `ThreadId` on demand.
const HOST_SERVICE_SLOTS: usize = 16;
#[allow(clippy::declare_interior_mutable_const)]
const EMPTY_SLOT: (std::sync::atomic::AtomicU64, std::sync::atomic::AtomicU32) = (
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU32::new(0),
);
static HOST_SERVICE_THREADS: [(std::sync::atomic::AtomicU64, std::sync::atomic::AtomicU32);
    HOST_SERVICE_SLOTS] = [EMPTY_SLOT; HOST_SERVICE_SLOTS];

/// A non-zero token for THREAD. `DefaultHasher::new()` has fixed keys, so
/// the token is stable for the process; `ThreadId`s are never reused.
fn host_service_thread_token(thread: std::thread::ThreadId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    thread.hash(&mut hasher);
    hasher.finish() | 1
}

/// Whether THIS OS thread is driving a host-service turn.
///
/// I2 is a same-thread property: a display pass parked on main's stack keeps
/// its cursor-source observation in main's thread-local scope, so only layout
/// on that thread could corrupt it. A Green worker lays out on its own thread
/// while main drives the pump and hands the Baton out, so a World-wide marker
/// would refuse a sound worker pass (C4b-redisplay R4).
pub(crate) fn host_service_turn_active_here() -> bool {
    use std::sync::atomic::Ordering;
    if HOST_SERVICE_TURNS_ANYWHERE.load(Ordering::Acquire) == 0 {
        return false;
    }
    let token = host_service_thread_token(std::thread::current().id());
    HOST_SERVICE_THREADS.iter().any(|(slot, depth)| {
        slot.load(Ordering::Acquire) == token && depth.load(Ordering::Acquire) != 0
    })
}

fn note_host_service_thread(thread: std::thread::ThreadId, entering: bool) {
    use std::sync::atomic::Ordering;
    let token = host_service_thread_token(thread);
    if let Some((slot, depth)) = HOST_SERVICE_THREADS
        .iter()
        .find(|(slot, _)| slot.load(Ordering::Acquire) == token)
    {
        if entering {
            depth.fetch_add(1, Ordering::AcqRel);
        } else if depth.fetch_sub(1, Ordering::AcqRel) == 1 {
            slot.store(0, Ordering::Release);
        }
        return;
    }
    assert!(entering, "a host-service scope leaves a thread it entered");
    for (slot, depth) in &HOST_SERVICE_THREADS {
        if slot
            .compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            depth.store(1, Ordering::Release);
            return;
        }
    }
    panic!("more than {HOST_SERVICE_SLOTS} OS threads drive host-service turns at once");
}

/// Scope of one native host-service drive on main; see
/// `Control::host_service_depth`. Restores the depth on every exit, including
/// unwind.
#[must_use]
pub(crate) struct HostServiceTurnScope<'control> {
    control: &'control Control,
    /// The OS thread that entered; the scope leaves it even when a
    /// test-support holder drops the scope elsewhere.
    thread: std::thread::ThreadId,
}

impl Drop for HostServiceTurnScope<'_> {
    fn drop(&mut self) {
        note_host_service_thread(self.thread, false);
        self.control
            .host_service_depth
            .fetch_sub(1, std::sync::atomic::Ordering::Release);
        HOST_SERVICE_TURNS_ANYWHERE.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}

/// RAII guard over `Control::state` that mirrors `compute_main_owns_keyboard_quit`
/// lock-free onto `Control::main_owns_keyboard_quit_fast` and `QuitRequest`
/// whenever the lock is released (Drop or Condvar::wait), so non-Main owners
/// never drift out of sync and never acquire the `Control` mutex on quit polls
/// (#18052 F7).
pub(super) struct ControlStateGuard<'a> {
    control: &'a Control,
    guard: Option<MutexGuard<'a, ControlState>>,
}

#[cfg(debug_assertions)]
#[inline]
fn current_thread_lock_token() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut hasher);
    hasher.finish() | 1
}

impl<'a> ControlStateGuard<'a> {
    fn into_raw_synced(mut self) -> MutexGuard<'a, ControlState> {
        let mut guard = self.guard.take().expect("ControlStateGuard still held");
        self.control.sync_main_owns_keyboard_quit(&guard);
        self.control.sync_pending_host_service(&guard);
        self.control.take_turn_notify(&mut guard);
        #[cfg(debug_assertions)]
        self.control
            .state_holder_tid
            .store(0, std::sync::atomic::Ordering::Release);
        guard
    }
}

impl std::ops::Deref for ControlStateGuard<'_> {
    type Target = ControlState;
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.guard.as_ref().expect("ControlStateGuard still held")
    }
}

impl std::ops::DerefMut for ControlStateGuard<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard.as_mut().expect("ControlStateGuard still held")
    }
}

impl Drop for ControlStateGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if let Some(mut guard) = self.guard.take() {
            self.control.sync_main_owns_keyboard_quit(&guard);
            self.control.sync_pending_host_service(&guard);
            self.control.take_turn_notify(&mut guard);
            #[cfg(debug_assertions)]
            self.control
                .state_holder_tid
                .store(0, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Drops the era-idle signal receiver after `Control.state` is released.
/// [`Control::remove_key`] builds it. Drop it after that guard: this locks
/// `era_signal_rx`, which is never held together with `Control.state`.
#[must_use = "drop it after the scheduler mutex is released"]
pub(crate) struct EraReceiverDrop<'a> {
    control: &'a Control,
    key: ThreadKey,
}

impl Drop for EraReceiverDrop<'_> {
    fn drop(&mut self) {
        self.control.drop_era_signal_receiver(self.key);
    }
}

impl Control {
    /// Enter main's native host-service drive. Nested drives (a pump wake that
    /// carries another service turn) stack.
    pub(crate) fn enter_host_service_turn(&self) -> HostServiceTurnScope<'_> {
        let thread = std::thread::current().id();
        let driver = *self.host_service_driver.get_or_init(|| thread);
        debug_assert_eq!(
            driver, thread,
            "one OS thread drives this runtime's host service"
        );
        note_host_service_thread(thread, true);
        self.host_service_depth
            .fetch_add(1, std::sync::atomic::Ordering::Acquire);
        HOST_SERVICE_TURNS_ANYWHERE.fetch_add(1, std::sync::atomic::Ordering::Acquire);
        HostServiceTurnScope {
            control: self,
            thread,
        }
    }

    /// Re-adopt a scope whose guard was forgotten on THREAD (test-support
    /// holder only).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn adopt_host_service_turn(
        &self,
        thread: std::thread::ThreadId,
    ) -> HostServiceTurnScope<'_> {
        HostServiceTurnScope {
            control: self,
            thread,
        }
    }

    /// Whether this OS thread is driving a host-service turn for this
    /// runtime: the depth is non-zero and this is the thread that drives it
    /// (stored per runtime; only main drives one).
    pub(crate) fn in_host_service_turn(&self) -> bool {
        self.host_service_depth
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
            && self.host_service_driver.get() == Some(&std::thread::current().id())
    }

    #[cfg(test)]
    pub(crate) fn ring_waiter_loads_for_test(&self) -> usize {
        self.ring_waiter_loads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn observe_finish_era_step_for_test(&self) {
        let callback = self
            .after_finish_era_step
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(callback) = callback {
            callback();
        }
    }

    #[cfg(test)]
    fn take_block_on_channel_hook(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.block_on_channel_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    #[cfg(test)]
    fn take_deliver_after_unlock(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.deliver_after_unlock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    #[cfg(test)]
    fn take_closed_era_before_recv(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.closed_era_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    #[cfg(test)]
    pub(crate) fn reset_ring_waiter_loads_for_test(&self) {
        self.ring_waiter_loads
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn era_ring_waiter_raised_for_test(&self) -> bool {
        let state = self.state();
        matches!(state.era.get(), EraState::EraOpen(era) if era.waiter.raised())
    }

    #[cfg(test)]
    pub(crate) fn park_worker_for_coalesce_test(&self, key: ThreadKey, wait: Wait) {
        let mut state = self.state();
        Self::set_wait(&mut state, key, wait);
    }

    #[cfg(test)]
    pub(crate) fn register_main_guard_for_test(&self) -> Box<dyn std::any::Any> {
        Box::new(self.register_main())
    }

    #[cfg(test)]
    pub(crate) fn register_worker_guard_for_test(&self, key: ThreadKey) -> Box<dyn std::any::Any> {
        Box::new(self.register_worker(key))
    }

    #[cfg(test)]
    pub(crate) fn open_era_stowed_for_test(
        &self,
        world: EraWorldHandle,
        port: GroupPort,
    ) -> Result<(), (EraWorldHandle, GroupPort, EraOpenError)> {
        {
            let mut state = self.state();
            if matches!(state.era.get(), EraState::SoloActive) {
                state.install_era(EraState::SoloSurrendered);
            }
        }
        self.open_era(world, port)
    }

    /// Check the keeper's ring-waiter word (L6.7b b4.1, QB2): one Acquire
    /// load, no lock beyond the caller's `ControlState`, no syscall. On a
    /// Baton-only World (`EraState::SoloActive`), returns `false` without
    /// touching any atomic or ring word.
    #[inline]
    fn era_ring_waiter(&self, state: &ControlState) -> bool {
        match state.era.get() {
            EraState::EraOpen(era) => {
                #[cfg(test)]
                self.ring_waiter_loads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                era.waiter.raised()
            }
            EraState::SoloActive | EraState::SoloSurrendered => false,
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn record_main_native_event_for_test(&self, event: MainNativeWaitEvent) {
        self.main_native_events.lock().unwrap().push(event);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn main_native_events_for_test(&self) -> Vec<MainNativeWaitEvent> {
        self.main_native_events.lock().unwrap().clone()
    }

    pub(crate) fn install_select(
        &self,
        select: Option<crate::emacs_core::eval::process_hooks::SelectHandleToken>,
    ) {
        assert!(
            self.select.set(select).is_ok(),
            "select handle installed twice"
        );
    }

    pub(crate) fn notify_select(&self) {
        self.metadata_changed.notify_all();
        if let Some(Some(select)) = self.select.get() {
            let select = *select;
            // `SchedulerReady` interrupts the idle wait so `pick_next` can
            // choose the owner `wake` just published. It is not input:
            // `wait_registered` reports it as a plain timeout so a peer's
            // `thread_select` is not ended (`src/thread.c:974-982`).
            crate::emacs_core::eval::process_hooks::select_nudge(
                select,
                crate::host_effect::wake::ControlDestination::IdleScheduler,
                crate::host_effect::wake::ControlNudge::SchedulerReady,
            );
            // A released native main owns a distinct registration. Its
            // durable scheduler state may become ready before or during the
            // OS wait; the idle-selector epoch alone cannot wake that role.
            // Drop the metadata guard before publishing to the paired source.
            let main_native =
                self.state().physical.get(&ThreadKey::Main) == Some(&OwnerLocation::NativeReleased);
            if main_native {
                crate::emacs_core::eval::process_hooks::select_nudge(
                    select,
                    crate::host_effect::wake::ControlDestination::NativeMain,
                    crate::host_effect::wake::ControlNudge::SchedulerReady,
                );
            }
        }
    }

    pub(crate) fn nudge_main_mailbox(&self) {
        self.nudge_main(crate::host_effect::wake::ControlNudge::MainMailboxReady);
    }

    pub(crate) fn nudge_main(&self, reason: crate::host_effect::wake::ControlNudge) {
        self.metadata_changed.notify_all();
        if let Some(Some(select)) = self.select.get() {
            crate::emacs_core::eval::process_hooks::select_nudge(
                *select,
                crate::host_effect::wake::ControlDestination::NativeMain,
                reason,
            );
        }
    }

    #[doc(hidden)]
    /// Make the next served requester runnable instead of handing it the
    /// Baton (test-only, S3b.1 hop-roots).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn hold_next_served_requester_for_test(&self) {
        self.state().hold_next_served_requester = true;
    }

    /// Test-only (`#22126` M4): hold the next parallel `MainJob` settlement in
    /// `TerminalAwaitingOwner` without waking the requester until released.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn hold_next_parallel_settlement_for_test(&self) {
        self.state().hold_next_parallel_settlement = true;
    }

    /// Test-only (`#22126` M4): true once a parallel `MainJob` has settled and
    /// is held in `HostRootState::TerminalAwaitingOwner` awaiting release.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn has_held_parallel_settlement_awaiting_owner_for_test(&self) -> bool {
        let state = self.state();
        state
            .held_parallel_settlements
            .keys()
            .any(|key| state.host_roots.is_terminal_awaiting_owner(*key))
    }

    /// Test-only (`#22126` M4): wake every parallel requester held between
    /// settle and read so it resumes and decodes its rooted settlement.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn release_held_parallel_settlements_for_test(&self) {
        {
            let mut state = self.state();
            let held = std::mem::take(&mut state.held_parallel_settlements);
            for (_, requester) in held {
                if let Some(parallel) = state
                    .participants
                    .get(&requester)
                    .and_then(Participant::as_parallel)
                {
                    let wake = parallel.wake.clone();
                    Self::set_wait(&mut state, requester, Wait::ParallelActive);
                    wake.wake();
                }
            }
        }
        self.notify_select();
    }

    /// Test-only (S3b.3 R1): defer `MainJob` dispatch until at least
    /// `min_queued` `MainJob` requests are concurrently queued in `Reserved`
    /// (`0` disables).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn defer_main_job_until_queued_for_test(&self, min_queued: usize) {
        self.state().defer_main_job_until_queued = min_queued;
    }

    /// Test-only (`#22126` M3): release `defer_main_job_until_queued` and nudge
    /// Main so deferred `MainJob`s drain immediately.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn release_deferred_main_jobs_for_test(&self) {
        self.state().defer_main_job_until_queued = 0;
        self.nudge_main(crate::host_effect::wake::ControlNudge::HostServiceReady);
        self.notify_select();
    }

    /// Test-only (`#22126` M1): invoke `Control::pick_reserved_service` under
    /// lock to deterministically force the `Reserved -> Serving` transition
    /// before a concurrent `abort_unstarted_parallel_host_request`.
    #[cfg(test)]
    pub(crate) fn pick_reserved_service_for_test(
        &self,
    ) -> Option<(HostRequestKey, ServiceKind, ServiceTier)> {
        let mut state = self.state();
        match Self::pick_reserved_service(&mut state)? {
            NativeTurn::Service { key, tier } => Some((key, ServiceKind::NativeHost, tier)),
            NativeTurn::MainJob { key, tier } => Some((key, ServiceKind::MainJob, tier)),
            NativeTurn::Continuation(_) | NativeTurn::Pump => None,
        }
    }

    /// Test-only (`#22126` L1): transition a parallel `NativeHost` service
    /// entry to `ServicePhase::PendingNative` to test real `C-g` deferral.
    #[cfg(test)]
    pub(crate) fn mark_service_pending_native_for_test(&self, key: HostRequestKey) {
        let mut state = self.state();
        if let Some(meta) = state.services.get_mut(&key) {
            meta.phase = ServicePhase::PendingNative;
        }
    }

    /// Test-only (`#22126` L3): insert a live `HostRootState::Published` record
    /// into `Control::host_roots` without enqueueing it into `pending_services`,
    /// so a concurrent parallel `MainJob` probe can verify foreign-key refusal
    /// while the foreign record is genuinely live and `Published`.
    #[cfg(test)]
    pub(crate) fn prepare_live_foreign_host_root_for_test(
        &self,
        authority: &super::host_service::HostOwnerAuthority<'_>,
        owner: ThreadKey,
    ) -> HostRequestKey {
        let mut state = self.state();
        let next_id = state.next_serial_turn_id.checked_add(1).unwrap();
        let turn = super::host_service::SerialTurnId::new(NonZeroU64::new(next_id).unwrap());
        let target = super::host_service::ParallelTarget::new(owner, turn);
        let key = state
            .host_roots
            .prepare_parallel(authority, target, Vec::new())
            .expect("prepare live foreign host root record");
        state.next_serial_turn_id = next_id;
        key
    }

    #[cfg(test)]
    pub(crate) fn active_service_count_for_test(&self) -> usize {
        self.state().services.len()
    }

    #[cfg(test)]
    pub(crate) fn main_is_running_for_test(&self) -> bool {
        self.state().physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Running)
    }

    #[cfg(test)]
    pub(crate) fn pending_main_job_keys_for_test(&self) -> Vec<HostRequestKey> {
        let state = self.state();
        state
            .pending_services
            .iter()
            .copied()
            .filter(|key| {
                state.services.get(key).is_some_and(|m| {
                    m.kind == ServiceKind::MainJob && m.phase == ServicePhase::Reserved
                })
            })
            .collect()
    }

    /// Condvar half of a turn publish. Runs while `state` is still the mutex
    /// guard, so a waiter that rechecks under the same lock cannot miss it.
    fn take_turn_notify(&self, state: &mut ControlState) {
        if state.turn_changed {
            state.turn_changed = false;
            self.metadata_changed.notify_all();
        }
    }

    pub(super) fn state(&self) -> ControlStateGuard<'_> {
        // Every update is a few map/queue operations that leave the state
        // consistent; a panic while holding the lock cannot tear it.
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(debug_assertions)]
        self.state_holder_tid.store(
            current_thread_lock_token(),
            std::sync::atomic::Ordering::Release,
        );
        ControlStateGuard {
            control: self,
            guard: Some(guard),
        }
    }

    #[inline(always)]
    fn sync_pending_host_service(&self, state: &ControlState) {
        // Fast path (Step 11 P3 Green20): when both queues are empty and
        // `pending_host_service_fast` is already `false`, `queued_native_work`
        // is guaranteed `Idle` with no state transition needed. Keeping the
        // empty check inline and moving the slow path out-of-line avoids
        // spilling callee-saved registers or calling `queued_native_work` on
        // every `Control::state()` unlock.
        if state.pending_acquires.is_empty()
            && state.pending_services.is_empty()
            && !self
                .pending_host_service_fast
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        self.sync_pending_host_service_slow(state);
    }

    #[cold]
    #[inline(never)]
    fn sync_pending_host_service_slow(&self, state: &ControlState) {
        let pending = Self::queued_native_work(state) == NativeWork::Ready;
        // `Control.state` mutex serializes all writers to
        // `pending_host_service_fast`; skip the `Release` store when unchanged
        // so unrelated lock drops do not dirty the shared cache line.
        if self
            .pending_host_service_fast
            .load(std::sync::atomic::Ordering::Relaxed)
            == pending
        {
            return;
        }
        self.pending_host_service_fast
            .store(pending, std::sync::atomic::Ordering::Release);
    }

    #[inline]
    fn compute_main_owns_keyboard_quit(state: &ControlState) -> bool {
        !state.main_idle_in_read_char
            && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Running)
            && matches!(
                state.waits.get(&ThreadKey::Main),
                Some(Wait::Runnable | Wait::ParallelActive)
            )
    }

    #[inline]
    fn sync_main_owns_keyboard_quit(&self, state: &ControlState) {
        let owns = Self::compute_main_owns_keyboard_quit(state);
        // `Control.state` mutex serializes all writers to
        // `main_owns_keyboard_quit_fast`; skip the `SeqCst` RMW and shared
        // `QuitRequestCell` cache-line store when ownership did not change.
        if self
            .main_owns_keyboard_quit_fast
            .load(std::sync::atomic::Ordering::Relaxed)
            == owns
        {
            return;
        }
        // `SeqCst` pairs with `main_owns_keyboard_quit()`'s `SeqCst` load and
        // `request_n`'s `SeqCst` CAS so the "Main stopped owning C-g" handoff
        // has no store-buffering lost-wakeup window under Rust's memory model
        // (`#21864` item 3).
        let prev = self
            .main_owns_keyboard_quit_fast
            .swap(owns, std::sync::atomic::Ordering::SeqCst);
        if let Some(req) = self.quit_request_mirror.get() {
            req.set_main_owns_keyboard_quit(owns);
            if prev && !owns && req.owned_pending() != 0 {
                for entry in state.parallel_poll_entries.values() {
                    entry.set_quit_pending();
                }
            }
        }
    }

    /// Attach the World's shared `QuitRequest` so every `Control` state
    /// transition mirrors `main_owns_keyboard_quit` lock-free onto it, and
    /// install the `C-g` poll-word + parked-owner wakeup hook (`#21794` F5 /
    /// `PARALLEL-IN-HOSTED-r6` §3.2).
    /// Stores an untagged cell clone so `Control` holds only the shared
    /// `QuitRequestCell` with zero owner/idle tag bits (#18052 NIT 5).
    pub(crate) fn attach_quit_request(self: &Arc<Self>, request: neovm_value::quit::QuitRequest) {
        let untagged = request.untagged_cell_clone();
        let _ = self.quit_request_mirror.set(untagged.clone());
        let weak = Arc::downgrade(self);
        untagged.set_wake_hook_once(Box::new(move || {
            if let Some(control) = weak.upgrade() {
                control.notify_parallel_owners_of_quit();
            }
        }));
        let state = self.state();
        let owns = Self::compute_main_owns_keyboard_quit(&state);
        self.main_owns_keyboard_quit_fast
            .store(owns, std::sync::atomic::Ordering::SeqCst);
        untagged.set_main_owns_keyboard_quit(owns);
    }

    /// Test-only (`#21887` / `#21905`): inject `POLL_QUIT_PENDING` onto every
    /// registered parallel owner's poll word regardless of
    /// `main_owns_keyboard_quit`, simulating the race where Main reclaims
    /// keyboard ownership between `set_quit_pending()` and the owner's poll.
    #[cfg(test)]
    pub(crate) fn raise_quit_pending_on_parallel_owners_for_test(&self) {
        let state = self.state();
        for entry in state.parallel_poll_entries.values() {
            entry.set_quit_pending();
        }
    }

    /// Notify running and parked parallel owners when `C-g` arrives (or global
    /// `inhibit-quit` drops to `nil` with pending presses) while Main does NOT
    /// own keyboard `C-g` (`#21794` F5 / `PARALLEL-IN-HOSTED-r6` §3.2):
    ///
    /// - Raises `MutatorEntry::POLL_QUIT_PENDING` on every registered parallel
    ///   owner's compiled `nmjit` poll word.
    /// - Wakes parallel owners parked in `Wait::ParallelSelect` so they resume
    ///   promptly and evaluate `maybe_quit()` (honoring both global and local
    ///   `inhibit-quit`, triple-`C-g`, and single-claimant consumption).
    /// - Cancels pre-dispatch cancellable `Wait::HostRequest` (`Reserved` with
    ///   `!defers_cancellation`) via single-claimant `try_claim_quit`, and
    ///   marks/nudges cancellable in-flight `PendingNative` host requests.
    ///
    /// **Lock-order invariant (`#21864` item 4):** no store to global
    /// `inhibit-quit` (or `QuitRequest::request_n`) may run while the current
    /// thread already holds `Control.state`. Enforced by the debug assert below.
    pub(crate) fn notify_parallel_owners_of_quit(&self) {
        #[cfg(debug_assertions)]
        debug_assert_ne!(
            self.state_holder_tid
                .load(std::sync::atomic::Ordering::Acquire),
            current_thread_lock_token(),
            "lock-order violation (#21864 item 4): global inhibit-quit store or C-g wake hook called while holding Control.state"
        );
        if self.main_owns_keyboard_quit() {
            return;
        }
        let mut need_notify_select = false;
        {
            let mut state = self.state();
            if Self::compute_main_owns_keyboard_quit(&state) {
                return;
            }
            for entry in state.parallel_poll_entries.values() {
                entry.set_quit_pending();
            }

            let select_keys: Vec<ThreadKey> = state
                .participants
                .iter()
                .filter_map(|(&key, participant)| {
                    (participant.is_parallel()
                        && matches!(state.waits.get(&key), Some(Wait::ParallelSelect { .. })))
                    .then_some(key)
                })
                .collect();
            for key in select_keys {
                if Self::wake_parallel_select_owner_locked(&mut state, key) {
                    need_notify_select = true;
                }
            }

            let host_waiters: Vec<(ThreadKey, HostRequestKey)> = state
                .participants
                .iter()
                .filter_map(|(&key, participant)| {
                    if !participant.is_parallel() {
                        return None;
                    }
                    match state.waits.get(&key) {
                        Some(Wait::HostRequest(hk)) => Some((key, *hk)),
                        _ => None,
                    }
                })
                .collect();

            for (owner, hk) in host_waiters {
                let meta = state.services.get(&hk).copied();
                let is_reserved_cancellable =
                    meta.is_some_and(|m| m.phase == ServicePhase::Reserved)
                        && state.parallel_host_requests.get(&hk).is_some_and(|entry| {
                            entry.request.is_some() && !entry.defers_cancellation
                        });
                if is_reserved_cancellable {
                    // Ruling 6: NEVER consume the `C-g` press here using only
                    // global quit flags (which ignores an owner's `let`-bound
                    // `inhibit-quit`). Raise `POLL_QUIT_PENDING` (above),
                    // cancel the pre-dispatch cancellable request with
                    // `CancelReason::TargetQuit`, and wake the owner so it
                    // decides with its own live bindings at `maybe_quit()`
                    // (GNU `maybe_quit` runs inside the thread).
                    if let Some(removed) = state.parallel_host_requests.remove(&hk)
                        && let Some(req) = removed.request
                    {
                        state.parallel_host_cancelled_requests.insert(hk, req);
                    }
                    state.services.remove(&hk);
                    state.pending_services.retain(|k| *k != hk);
                    state.parallel_host_settlements.entry(hk).or_insert(
                        super::host_service::NativeSettlement::Completed(
                            super::host_service::NativeOutcome::Interrupted(
                                super::host_service::CancelReason::TargetQuit,
                            ),
                        ),
                    );
                    state.host_roots.mark_terminal(hk);
                    if let Some(parallel) = state
                        .participants
                        .get(&owner)
                        .and_then(Participant::as_parallel)
                    {
                        let wake = parallel.wake.clone();
                        Self::set_wait(&mut state, owner, Wait::ParallelActive);
                        wake.wake();
                    }
                    need_notify_select = true;
                } else {
                    let defer_native_in_flight = meta.is_some_and(|m| {
                        m.kind == ServiceKind::NativeHost
                            && matches!(
                                m.phase,
                                ServicePhase::Serving | ServicePhase::PendingNative
                            )
                    });
                    let defer_main_job = meta.is_some_and(|m| {
                        m.kind == ServiceKind::MainJob
                            && matches!(m.phase, ServicePhase::Reserved | ServicePhase::Serving)
                    });
                    if let Some(entry) = state.parallel_host_requests.get_mut(&hk)
                        && ((defer_native_in_flight && !entry.defers_cancellation)
                            || (defer_main_job && entry.defers_cancellation))
                    {
                        entry
                            .deferred_cancellation
                            .get_or_insert(super::host_service::CancelReason::TargetQuit);
                        need_notify_select = true;
                    }
                }
            }
        }
        if need_notify_select {
            self.notify_select();
        }
    }
    /// Mark whether Main is idle inside `read_char` (not executing Lisp).
    /// Returns the previous value for RAII restoration.
    pub(crate) fn set_main_idle_in_read_char(&self, idle: bool) -> bool {
        let mut state = self.state();
        let prev = state.main_idle_in_read_char;
        state.main_idle_in_read_char = idle;
        prev
    }

    /// Whether KEY is currently an actively running parallel owner.
    pub(crate) fn is_parallel_active(&self, key: ThreadKey) -> bool {
        matches!(self.state().waits.get(&key), Some(Wait::ParallelActive))
    }

    fn wait_metadata_changed<'a>(&'a self, state: ControlStateGuard<'a>) -> ControlStateGuard<'a> {
        let raw = state.into_raw_synced();
        let next = self
            .metadata_changed
            .wait(raw)
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(debug_assertions)]
        self.state_holder_tid.store(
            current_thread_lock_token(),
            std::sync::atomic::Ordering::Release,
        );
        ControlStateGuard {
            control: self,
            guard: Some(next),
        }
    }

    fn wait_metadata_changed_timeout<'a>(
        &'a self,
        state: ControlStateGuard<'a>,
        dur: std::time::Duration,
    ) -> ControlStateGuard<'a> {
        let raw = state.into_raw_synced();
        let (next, _) = self
            .metadata_changed
            .wait_timeout(raw, dur)
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(debug_assertions)]
        self.state_holder_tid.store(
            current_thread_lock_token(),
            std::sync::atomic::Ordering::Release,
        );
        ControlStateGuard {
            control: self,
            guard: Some(next),
        }
    }

    pub(crate) fn reserve_service(
        &self,
        registration: &HostParkRegistration,
    ) -> Result<ReservedServiceSlice, ServiceRefusal> {
        self.reserve_service_with_kind(registration, ServiceKind::NativeHost)
    }

    pub(super) fn reserve_main_job(
        &self,
        registration: &HostParkRegistration,
    ) -> Result<ReservedServiceSlice, ServiceRefusal> {
        self.reserve_service_with_kind(registration, ServiceKind::MainJob)
    }

    fn reserve_service_with_kind(
        &self,
        registration: &HostParkRegistration,
        kind: ServiceKind,
    ) -> Result<ReservedServiceSlice, ServiceRefusal> {
        let mut state = self.state();
        if state.closing {
            return Err(ServiceRefusal::Closing);
        }
        if registration.owner() == ThreadKey::Main {
            return Err(ServiceRefusal::MainIsRequester);
        }
        if !state.has_baton_participant(ThreadKey::Main)
            || matches!(state.waits.get(&ThreadKey::Main), Some(Wait::Exited) | None)
        {
            return Err(ServiceRefusal::MainUnavailable);
        }
        if matches!(
            state.waits.get(&registration.owner()),
            Some(Wait::Exited) | None
        ) {
            return Err(ServiceRefusal::RequesterUnavailable);
        }
        if state.services.contains_key(&registration.key()) {
            return Err(ServiceRefusal::DuplicateRequest);
        }
        // D1 (fail-closed policy): refuse a worker that requests a `MainJob`
        // while running an owner step for its own `NativeHost` service
        // (`Continuing`). Even though `Continuing` no longer pins main's OS
        // stack under `main_job_dispatch_eligible`, nesting a `MainJob` inside
        // the requester's own in-flight host-call continuation is prohibited
        // by policy and rejected cleanly with a typed error.
        if kind == ServiceKind::MainJob
            && state.services.values().any(|metadata| {
                metadata.requester == registration.owner()
                    && matches!(metadata.phase, ServicePhase::Continuing(_))
            })
        {
            return Err(ServiceRefusal::MainJobNestedInHostCall);
        }
        state.services.insert(
            registration.key(),
            ServiceMetadata {
                requester: registration.owner(),
                kind,
                tier: ServiceTier::Baton,
                phase: ServicePhase::Reserved,
            },
        );
        #[cfg(any(test, feature = "test-support"))]
        if kind == ServiceKind::MainJob && state.defer_main_job_until_queued > 0 {
            let queued = state
                .services
                .values()
                .filter(|metadata| {
                    metadata.kind == ServiceKind::MainJob
                        && metadata.phase == ServicePhase::Reserved
                })
                .count();
            if queued >= state.defer_main_job_until_queued {
                state.defer_main_job_until_queued = 0;
            }
        }
        Ok(ReservedServiceSlice {
            key: registration.key(),
            requester: registration.owner(),
            _confined: PhantomData,
        })
    }

    /// Sealed local-owner admission. Routed admission still refuses main.
    pub(crate) fn reserve_local_service(
        &self,
        registration: &HostParkRegistration,
    ) -> Result<ReservedServiceSlice, ServiceRefusal> {
        let mut state = self.state();
        if state.closing {
            return Err(ServiceRefusal::Closing);
        }
        if registration.owner() != ThreadKey::Main
            || state.main_os_thread != Some(std::thread::current().id())
        {
            return Err(ServiceRefusal::WrongMainThread);
        }
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Running) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        if state.services.contains_key(&registration.key()) {
            return Err(ServiceRefusal::DuplicateRequest);
        }
        state.services.insert(
            registration.key(),
            ServiceMetadata {
                requester: ThreadKey::Main,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::Reserved,
            },
        );
        Ok(ReservedServiceSlice {
            key: registration.key(),
            requester: ThreadKey::Main,
            _confined: PhantomData,
        })
    }

    pub(crate) fn transfer_local_metadata(
        state: &mut ControlState,
        key: HostRequestKey,
        requester: ThreadKey,
        main_os: std::thread::ThreadId,
    ) -> Result<(), ServiceRefusal> {
        if state.closing {
            return Err(ServiceRefusal::Closing);
        }
        if state.main_os_thread != Some(main_os) || requester != ThreadKey::Main {
            return Err(ServiceRefusal::WrongMainThread);
        }
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Running) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let Some(metadata) = state.services.get_mut(&key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != ThreadKey::Main || metadata.phase != ServicePhase::Reserved {
            return Err(ServiceRefusal::WrongServiceState);
        }
        metadata.phase = ServicePhase::Serving;
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Serving(key));
        Ok(())
    }

    /// Enter local native service after canonical owner/root publication.
    pub(crate) fn transfer_local_service(
        &self,
        slice: &ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<Wake, ServiceTransferRefusal> {
        let result = Self::transfer_local_metadata(
            &mut self.state(),
            slice.key,
            slice.requester,
            std::thread::current().id(),
        );
        match result {
            Ok(()) => Ok(Wake::ServiceTurn {
                key: slice.key,
                tier: ServiceTier::Baton,
                baton,
            }),
            Err(reason) => Err(ServiceTransferRefusal { reason, baton }),
        }
    }

    /// Consume the plan only after all registry/actor borrows have ended.
    /// Local service never sends to or receives from main's own channel.
    pub(crate) fn transfer_prepared_local_service(
        &self,
        plan: ServiceTransferPlan,
        baton: TurnRight,
    ) -> Result<Wake, ServiceTransferRefusal> {
        let result = Self::transfer_local_metadata(
            &mut self.state(),
            plan.key,
            plan.requester.green_owner(),
            std::thread::current().id(),
        );
        match result {
            Ok(()) => Ok(Wake::ServiceTurn {
                key: plan.key,
                tier: ServiceTier::Baton,
                baton,
            }),
            Err(reason) => Err(ServiceTransferRefusal { reason, baton }),
        }
    }

    pub(crate) fn intermediate_metadata(
        state: &mut ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        Self::intermediate_metadata_for(state, slice.key, slice.requester)
    }

    pub(crate) fn intermediate_metadata_for(
        state: &mut ControlState,
        key: HostRequestKey,
        requester: ThreadKey,
    ) -> Result<(), ServiceRefusal> {
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Serving(key)) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        if requester != ThreadKey::Main
            && state.waits.get(&requester) != Some(&Wait::HostRequest(key))
        {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let Some(metadata) = state.services.get_mut(&key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != requester {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let eligibility = match metadata.phase {
            ServicePhase::Serving => ContinuationEligibility::Reserved,
            ServicePhase::ServingAfterWait => ContinuationEligibility::Released,
            ServicePhase::Reserved
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::Continuing(_)
            | ServicePhase::Resuming(_)
            | ServicePhase::Ended(_) => {
                return Err(ServiceRefusal::WrongServiceState);
            }
        };
        metadata.phase = ServicePhase::Continuing(eligibility);
        if requester != ThreadKey::Main {
            Self::set_wait(state, requester, Wait::Runnable);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
        }
        state.physical.insert(requester, OwnerLocation::Running);
        Ok(())
    }

    /// The caller retains the linear slice beside its published owner step.
    /// Neither this hop nor its wake creates FIFO or signal eligibility.
    pub(crate) fn return_to_requester_intermediate(
        &self,
        slice: &ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<IntermediateReturn, ServiceTransferRefusal> {
        let plan = match self.prepare_intermediate_return(slice) {
            Ok(plan) => plan,
            Err(reason) => return Err(ServiceTransferRefusal { reason, baton }),
        };
        self.return_prepared_intermediate(plan, baton)
    }

    pub(crate) fn prepare_intermediate_return(
        &self,
        slice: &ReservedServiceSlice,
    ) -> Result<IntermediateReturnPlan, ServiceRefusal> {
        let state = self.state();
        let Some(metadata) = state.services.get(&slice.key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != slice.requester {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let eligibility = match metadata.phase {
            ServicePhase::Serving => ContinuationEligibility::Reserved,
            ServicePhase::ServingAfterWait => ContinuationEligibility::Released,
            ServicePhase::Reserved
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::Continuing(_)
            | ServicePhase::Resuming(_)
            | ServicePhase::Ended(_) => return Err(ServiceRefusal::WrongServiceState),
        };
        Ok(IntermediateReturnPlan {
            key: slice.key,
            requester: slice.requester,
            eligibility,
        })
    }

    pub(crate) fn return_prepared_intermediate(
        &self,
        plan: IntermediateReturnPlan,
        baton: TurnRight,
    ) -> Result<IntermediateReturn, ServiceTransferRefusal> {
        let mut state = self.state();
        let result = if state.main_os_thread != Some(std::thread::current().id()) {
            Err(ServiceRefusal::WrongMainThread)
        } else if !state.services.get(&plan.key).is_some_and(|metadata| {
            metadata.requester == plan.requester
                && metadata.phase
                    == match plan.eligibility {
                        ContinuationEligibility::Reserved => ServicePhase::Serving,
                        ContinuationEligibility::Released => ServicePhase::ServingAfterWait,
                    }
        }) {
            Err(ServiceRefusal::WrongServiceState)
        } else {
            Self::intermediate_metadata_for(&mut state, plan.key, plan.requester)
        };
        if let Err(reason) = result {
            return Err(ServiceTransferRefusal { reason, baton });
        }
        drop(state);
        if plan.requester == ThreadKey::Main {
            Ok(IntermediateReturn::LocalMain {
                key: plan.key,
                baton,
            })
        } else {
            self.send_wake(
                plan.requester,
                Wake::OwnerStep {
                    key: plan.key,
                    baton,
                },
            );
            Ok(IntermediateReturn::Sent)
        }
    }

    pub(crate) fn resume_owner_metadata(
        state: &mut ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        Self::resume_owner_metadata_for(state, slice.key, slice.requester)
    }

    pub(crate) fn resume_owner_metadata_for(
        state: &mut ControlState,
        key: HostRequestKey,
        requester: ThreadKey,
    ) -> Result<(), ServiceRefusal> {
        if state.physical.get(&requester) != Some(&OwnerLocation::Running)
            || state.waits.get(&requester) != Some(&Wait::Runnable)
        {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let Some(metadata) = state.services.get_mut(&key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != requester {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let eligibility = match metadata.phase {
            ServicePhase::Continuing(eligibility) => eligibility,
            ServicePhase::Reserved
            | ServicePhase::Serving
            | ServicePhase::ServingAfterWait
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::Resuming(_)
            | ServicePhase::Ended(_) => return Err(ServiceRefusal::WrongServiceState),
        };
        metadata.phase = ServicePhase::Resuming(eligibility);
        if requester != ThreadKey::Main {
            Self::set_wait(state, requester, Wait::HostRequest(key));
            state.physical.insert(requester, OwnerLocation::Receiving);
        }
        Ok(())
    }

    /// Continue an existing parent even after close; no new actor publication.
    /// A native main first reacquires physically before accepting this Baton.
    pub(crate) fn resume_owner_step(
        &self,
        slice: &ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<ServiceTransfer, ServiceTransferRefusal> {
        let plan = match self.prepare_owner_resume(slice) {
            Ok(plan) => plan,
            Err(reason) => return Err(ServiceTransferRefusal { reason, baton }),
        };
        self.resume_prepared_owner_step(plan, baton)
    }

    pub(crate) fn prepare_owner_resume(
        &self,
        slice: &ReservedServiceSlice,
    ) -> Result<OwnerResumePlan, ServiceRefusal> {
        let state = self.state();
        let Some(metadata) = state.services.get(&slice.key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != slice.requester {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let ServicePhase::Continuing(eligibility) = metadata.phase else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        Ok(OwnerResumePlan {
            key: slice.key,
            requester: slice.requester,
            eligibility,
        })
    }

    pub(crate) fn resume_prepared_owner_step(
        &self,
        plan: OwnerResumePlan,
        baton: TurnRight,
    ) -> Result<ServiceTransfer, ServiceTransferRefusal> {
        let mut state = self.state();
        if plan.requester == ThreadKey::Main {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::MainIsRequester,
                baton,
            });
        }
        if !state.services.get(&plan.key).is_some_and(|metadata| {
            metadata.requester == plan.requester
                && metadata.phase == ServicePhase::Continuing(plan.eligibility)
        }) {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::WrongServiceState,
                baton,
            });
        }
        if !matches!(
            state.physical.get(&ThreadKey::Main),
            Some(OwnerLocation::Receiving | OwnerLocation::NativeReleased)
        ) {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::MainUnavailable,
                baton,
            });
        }
        if let Err(reason) = Self::resume_owner_metadata_for(&mut state, plan.key, plan.requester) {
            return Err(ServiceTransferRefusal { reason, baton });
        }
        state.pending_services.push_back(plan.key);
        drop(state);
        self.metadata_changed.notify_all();
        self.nudge_main(crate::host_effect::wake::ControlNudge::HostServiceReady);
        let mut state = self.state();
        loop {
            if let Some(turn) = Self::pick_service(&mut state) {
                drop(state);
                self.send_wake(ThreadKey::Main, Self::native_wake(turn, baton));
                return Ok(ServiceTransfer::Dispatched);
            }
            state = self.wait_metadata_changed(state);
        }
    }

    pub(crate) fn resume_local_metadata(
        state: &mut ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        Self::resume_local_metadata_for(state, slice.key, slice.requester)
    }

    pub(crate) fn resume_local_metadata_for(
        state: &mut ControlState,
        key: HostRequestKey,
        requester: ThreadKey,
    ) -> Result<(), ServiceRefusal> {
        if requester != ThreadKey::Main {
            return Err(ServiceRefusal::MainIsRequester);
        }
        Self::resume_owner_metadata_for(state, key, requester)?;
        let Some(metadata) = state.services.get_mut(&key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        let eligibility = match metadata.phase {
            ServicePhase::Resuming(eligibility) => eligibility,
            ServicePhase::Reserved
            | ServicePhase::Serving
            | ServicePhase::ServingAfterWait
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::Continuing(_)
            | ServicePhase::Ended(_) => return Err(ServiceRefusal::WrongServiceState),
        };
        metadata.phase = match eligibility {
            ContinuationEligibility::Reserved => ServicePhase::Serving,
            ContinuationEligibility::Released => ServicePhase::ServingAfterWait,
        };
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Serving(key));
        Ok(())
    }

    pub(crate) fn resume_local_owner_step(
        &self,
        slice: &ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<Wake, ServiceTransferRefusal> {
        let plan = match self.prepare_owner_resume(slice) {
            Ok(plan) => plan,
            Err(reason) => return Err(ServiceTransferRefusal { reason, baton }),
        };
        self.resume_prepared_local_owner_step(plan, baton)
    }

    pub(crate) fn resume_prepared_local_owner_step(
        &self,
        plan: OwnerResumePlan,
        baton: TurnRight,
    ) -> Result<Wake, ServiceTransferRefusal> {
        let mut state = self.state();
        if plan.requester != ThreadKey::Main
            || state.main_os_thread != Some(std::thread::current().id())
        {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::WrongMainThread,
                baton,
            });
        }
        if !state.services.get(&plan.key).is_some_and(|metadata| {
            metadata.requester == plan.requester
                && metadata.phase == ServicePhase::Continuing(plan.eligibility)
        }) {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::WrongServiceState,
                baton,
            });
        }
        if let Err(reason) = Self::resume_local_metadata_for(&mut state, plan.key, plan.requester) {
            return Err(ServiceTransferRefusal { reason, baton });
        }
        Ok(Wake::ContinuationTurn {
            key: plan.key,
            baton,
        })
    }

    /// Only a semantically final local result clears the parent's reservation.
    pub(crate) fn return_from_local_service(
        &self,
        slice: ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<ServiceReturn, ServiceReturnRefusal> {
        let mut state = self.state();
        if slice.requester != ThreadKey::Main
            || state.main_os_thread != Some(std::thread::current().id())
            || state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Serving(slice.key))
            || !state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.requester == ThreadKey::Main
                    && matches!(
                        metadata.phase,
                        ServicePhase::Serving | ServicePhase::ServingAfterWait
                    )
            })
        {
            return Err(ServiceReturnRefusal {
                reason: ServiceRefusal::WrongServiceState,
                slice,
                baton,
            });
        }
        state.services.remove(&slice.key);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Running);
        let queued_service_ready = Self::queued_native_work(&state) == NativeWork::Ready;
        drop(state);
        if queued_service_ready {
            self.metadata_changed.notify_all();
            self.notify_select();
        }
        Ok(ServiceReturn::ResumeMain(baton))
    }

    /// Native settlement does not acknowledge a dead owner. It only removes
    /// the exact ended continuation's scheduler reservation before quiescent drain.
    pub(crate) fn ended_service_owner(
        &self,
        slice: &ReservedServiceSlice,
        baton: &TurnRight,
    ) -> Result<EndedServiceOwner, ServiceRefusal> {
        let runtime = baton.green_runtime();
        if !baton.held_here()
            || !runtime
                .as_ref()
                .is_some_and(|runtime| std::ptr::eq(self, std::sync::Arc::as_ptr(&runtime.control)))
        {
            return Err(ServiceRefusal::WrongServiceState);
        }
        Self::validate_ended_continuation(&self.state(), slice)?;
        Ok(EndedServiceOwner {
            key: slice.key,
            requester: slice.requester,
            _confined: PhantomData,
        })
    }

    #[cfg(test)]
    pub(crate) fn ended_service_owner_for_test(
        key: HostRequestKey,
        requester: ThreadKey,
        baton: &TurnRight,
    ) -> EndedServiceOwner {
        let runtime = baton.green_runtime();
        let control = &runtime.as_ref().unwrap().control;
        {
            let mut state = control.state();
            Self::set_wait(&mut state, requester, Wait::Exited);
            state.services.insert(
                key,
                ServiceMetadata {
                    requester,
                    kind: ServiceKind::NativeHost,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::Continuing(ContinuationEligibility::Released),
                },
            );
        }
        let slice = ReservedServiceSlice {
            key,
            requester,
            _confined: PhantomData,
        };
        control.ended_service_owner(&slice, baton).unwrap()
    }

    pub(crate) fn finish_ended_continuation(
        &self,
        slice: ReservedServiceSlice,
        settled: SettledHostCall,
        baton: &TurnRight,
    ) -> Result<(), ServiceCancelRefusal> {
        let mut state = self.state();
        let result = if !baton.held_here()
            || settled.key() != slice.key
            || settled.owner() != slice.requester
        {
            Err(ServiceRefusal::WrongServiceState)
        } else {
            Self::finish_ended_continuation_metadata(&mut state, &slice)
        };
        if let Err(reason) = result {
            return Err(ServiceCancelRefusal {
                reason,
                slice,
                settled,
            });
        }
        drop(state);
        self.notify_select();
        Ok(())
    }

    pub(crate) fn finish_ended_continuation_metadata(
        state: &mut ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        Self::validate_ended_continuation(state, slice)?;
        state.services.remove(&slice.key);
        // Queue entries are metadata, not roots; removing this exact key cannot
        // consume a different parent's continuation or ordinary ready ticket.
        state.pending_services.retain(|key| *key != slice.key);
        Ok(())
    }

    pub(crate) fn validate_ended_continuation(
        state: &ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        if !state.services.get(&slice.key).is_some_and(|metadata| {
            metadata.requester == slice.requester
                && Self::continuation_progress(&state.waits, metadata)
                    == ContinuationProgress::OwnerEnded
        }) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        Ok(())
    }

    /// GNU-real waits release every active parent in this owner's nested
    /// continuation ancestry. Artificial service/owner hops never call this.
    pub(crate) fn note_continuation_release(state: &mut ControlState, requester: ThreadKey) {
        for metadata in state.services.values_mut() {
            if metadata.requester == requester {
                if let ServicePhase::Continuing(eligibility) = &mut metadata.phase {
                    *eligibility = ContinuationEligibility::Released;
                }
            }
        }
    }

    pub(crate) fn prepare_service_transfer(
        &self,
        slice: &ReservedServiceSlice,
    ) -> Result<ServiceTransferPlan, ServiceRefusal> {
        let state = self.state();
        if state.closing {
            return Err(ServiceRefusal::Closing);
        }
        if !state.services.get(&slice.key).is_some_and(|metadata| {
            metadata.requester == slice.requester && metadata.phase == ServicePhase::Reserved
        }) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        Ok(ServiceTransferPlan {
            key: slice.key,
            requester: HostRequester::green(slice.requester),
            _confined: PhantomData,
        })
    }

    pub(crate) fn transfer_prepared_service(
        &self,
        slice: ServiceTransferPlan,
        baton: TurnRight,
    ) -> Result<ServiceTransfer, ServiceTransferRefusal> {
        let mut state = self.state();
        let valid = state.services.get(&slice.key).is_some_and(|metadata| {
            metadata.requester == slice.requester.green_owner()
                && metadata.phase == ServicePhase::Reserved
        });
        if !valid || state.closing {
            return Err(ServiceTransferRefusal {
                reason: if state.closing {
                    ServiceRefusal::Closing
                } else {
                    ServiceRefusal::WrongServiceState
                },
                baton,
            });
        }
        let main_location = state.physical.get(&ThreadKey::Main).copied();
        if !matches!(
            main_location,
            Some(OwnerLocation::Receiving | OwnerLocation::NativeReleased)
        ) {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::MainUnavailable,
                baton,
            });
        }
        Self::set_wait(
            &mut state,
            slice.requester.green_owner(),
            Wait::HostRequest(slice.key),
        );
        state.ready.discard(slice.requester.green_owner());
        Self::check_invariants(&state);
        state
            .physical
            .insert(slice.requester.green_owner(), OwnerLocation::Receiving);
        match main_location {
            Some(OwnerLocation::Receiving) => {
                if !state.pending_services.contains(&slice.key) {
                    state.pending_services.push_back(slice.key);
                }
                if let Some(turn) = Self::pick_service(&mut state) {
                    drop(state);
                    self.send_wake(ThreadKey::Main, Self::native_wake(turn, baton));
                    Ok(ServiceTransfer::Dispatched)
                } else {
                    drop(state);
                    // Fallback when main is `Receiving` but `pick_service`
                    // returns `None` (no dispatch-eligible service): return
                    // the Baton so `dispatch_host` hands it off via
                    // `handoff_deferred_service` (era-aware). Under the
                    // stack-pinning `main_job_dispatch_eligible` predicate
                    // this branch is unreachable end-to-end (exercised by the
                    // `handoff_deferred_service` unit row).
                    Ok(ServiceTransfer::Deferred(baton))
                }
            }
            Some(OwnerLocation::NativeReleased) => {
                state.pending_services.push_back(slice.key);
                drop(state);
                self.metadata_changed.notify_all();
                self.nudge_main(crate::host_effect::wake::ControlNudge::HostServiceReady);
                Ok(ServiceTransfer::Queued(baton))
            }
            Some(
                OwnerLocation::Running | OwnerLocation::NativeDriving | OwnerLocation::Serving(_),
            )
            | None => {
                // The sole-Baton protocol makes a simultaneously running main
                // impossible. Preserve the Baton and reservation for diagnosis.
                Err(ServiceTransferRefusal {
                    reason: ServiceRefusal::MainUnavailable,
                    baton,
                })
            }
        }
    }

    /// The service result was committed to the registry first. An immediate
    /// service returns its reserved slice; a real release completes through
    /// ordinary FIFO eligibility. Main's original Wait stays intact.
    pub(crate) fn return_from_service(
        &self,
        slice: ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<ServiceReturn, ServiceReturnRefusal> {
        let mut state = self.state();
        let reason = if state.main_os_thread != Some(std::thread::current().id()) {
            Some(ServiceRefusal::WrongMainThread)
        } else if slice.requester == ThreadKey::Main {
            Some(ServiceRefusal::MainIsRequester)
        } else if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Serving(slice.key))
            || state.waits.get(&slice.requester) != Some(&Wait::HostRequest(slice.key))
            || !state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.requester == slice.requester
                    && matches!(
                        metadata.phase,
                        ServicePhase::Serving | ServicePhase::ServingAfterWait
                    )
            })
        {
            Some(ServiceRefusal::WrongServiceState)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(ServiceReturnRefusal {
                reason,
                slice,
                baton,
            });
        }
        let completion_phase = state
            .services
            .remove(&slice.key)
            .map(|metadata| metadata.phase);
        // A held requester returns as after a native wait: queued, so the
        // scheduler picks the next owner (test-only, see the field).
        #[cfg(any(test, feature = "test-support"))]
        let completion_phase = match completion_phase {
            Some(ServicePhase::Serving)
                if std::mem::take(&mut state.hold_next_served_requester) =>
            {
                Some(ServicePhase::ServingAfterWait)
            }
            phase => phase,
        };
        Self::set_wait(&mut state, slice.requester, Wait::Runnable);
        // An acquire may have selected main's ordinary turn before noticing
        // the queued service. Preserve that eligibility, but the reserved
        // requester still receives the Baton first.
        if state.waits.get(&ThreadKey::Main) == Some(&Wait::Runnable) {
            Self::enqueue_ready_front(&mut state, ThreadKey::Main);
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        match completion_phase {
            Some(ServicePhase::Serving) => {
                state
                    .physical
                    .insert(slice.requester, OwnerLocation::Running);
                drop(state);
                self.send_wake(slice.requester, Wake::Resume(baton));
                Ok(ServiceReturn::Sent)
            }
            Some(ServicePhase::ServingAfterWait) => {
                Self::enqueue_ready(&mut state, slice.requester);
                drop(state);
                let next = match self.pick_next() {
                    PickNext::Owner(next) => next,
                    PickNext::NoRunnable(_) => {
                        return Err(ServiceReturnRefusal {
                            reason: ServiceRefusal::WrongServiceState,
                            slice,
                            baton,
                        });
                    }
                };
                let (target, wake) = Self::wake_for(next, baton);
                match wake {
                    Wake::Resume(baton) if target == ThreadKey::Main => {
                        self.state()
                            .physical
                            .insert(ThreadKey::Main, OwnerLocation::Running);
                        Ok(ServiceReturn::ResumeMain(baton))
                    }
                    Wake::Resume(baton) => {
                        self.send_wake(target, Wake::Resume(baton));
                        Ok(ServiceReturn::Sent)
                    }
                    Wake::ServiceTurn { key, tier, baton } => {
                        self.send_wake(target, Wake::ServiceTurn { key, tier, baton });
                        Ok(ServiceReturn::Sent)
                    }
                    Wake::NativePump { baton } => {
                        self.send_wake(target, Wake::NativePump { baton });
                        Ok(ServiceReturn::Sent)
                    }
                    Wake::ContinuationTurn { key, baton } => {
                        self.send_wake(target, Wake::ContinuationTurn { key, baton });
                        Ok(ServiceReturn::Sent)
                    }
                    Wake::MainJob { key, tier, baton } => {
                        // Target is always ThreadKey::Main, and return_from_service runs on Main.
                        Ok(ServiceReturn::ResumeMainJob { key, tier, baton })
                    }
                    Wake::OwnerStep { .. } => std::process::abort(),
                }
            }
            Some(
                ServicePhase::Reserved
                | ServicePhase::PendingNative
                | ServicePhase::RealWait
                | ServicePhase::ModalRealWait
                | ServicePhase::Reacquiring
                | ServicePhase::Continuing(_)
                | ServicePhase::Resuming(_)
                | ServicePhase::Ended(_),
            )
            | None => std::process::abort(),
        }
    }

    /// Hand off the Baton after queueing a `MainJob` that must wait behind an
    /// active `NativeHost` continuation while main is already `Receiving`, then
    /// await `me`'s wake. Routes era Batons through `transfer_era` (matching
    /// `Control::transfer`).
    pub(super) fn handoff_deferred_service(
        &self,
        me: ThreadKey,
        baton: TurnRight,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Result<Wake, TurnRight> {
        if baton.is_era() {
            return match self.transfer_era(me, baton, receiver) {
                Ok(wake) => Ok(wake),
                Err(Handoff::NoRunnable { baton, .. }) => Err(baton),
            };
        }
        match self.pick_next() {
            PickNext::Owner(next) => {
                let (target, wake) = Self::wake_for(next, baton);
                self.send_wake(target, wake);
                let wake = self.recv_wake(receiver, "handoff_deferred_service");
                wake.baton().enter();
                if matches!(&wake, Wake::Resume(_)) {
                    self.state().physical.insert(me, OwnerLocation::Running);
                }
                Ok(wake)
            }
            PickNext::NoRunnable(_) => Err(baton),
        }
    }

    /// Abort a claimed `MainJob` when main cannot execute it after restoring
    /// (e.g. shutdown `exit` or parked-root `retirement` failure in
    /// `green_park_impl`), settling scheduler state so neither `slice` nor its
    /// requester is stranded and main resumes `OwnerLocation::Running`.
    pub(super) fn abort_serving_main_job(&self, slice: ReservedServiceSlice, baton: &TurnRight) {
        let mut state = self.state();
        let valid = baton.held_here()
            && state.main_os_thread == Some(std::thread::current().id())
            && slice.requester != ThreadKey::Main
            && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Serving(slice.key))
            && state.waits.get(&slice.requester) == Some(&Wait::HostRequest(slice.key))
            && state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.kind == ServiceKind::MainJob
                    && metadata.requester == slice.requester
                    && matches!(
                        metadata.phase,
                        ServicePhase::Serving | ServicePhase::ServingAfterWait
                    )
            });
        if !valid {
            tracing::error!("abort_serving_main_job invariant failed");
            std::process::abort();
        }
        state.services.remove(&slice.key);
        state.pending_services.retain(|key| *key != slice.key);
        Self::set_wait(&mut state, slice.requester, Wait::Runnable);
        Self::enqueue_ready(&mut state, slice.requester);
        Self::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        state.ready.discard(ThreadKey::Main);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Running);
        Self::check_invariants(&state);
        drop(state);
        self.metadata_changed.notify_all();
        self.notify_select();
    }

    /// N1 abort seam: remove an aborted unfinished main-local `NativeHost`
    /// service (`PendingNative`, pump `RealWait`, `Continuing`, `Resuming`, or
    /// `Reserved`) when main exits `green_park_impl` via an abort arm while a
    /// nested `MainJob` was draining inside main's local host-call park.
    pub(super) fn abort_local_native_service(
        &self,
        slice: ReservedServiceSlice,
        settled: SettledHostCall,
        baton: &TurnRight,
    ) {
        let mut state = self.state();
        let valid = baton.held_here()
            && state.main_os_thread == Some(std::thread::current().id())
            && slice.requester == ThreadKey::Main
            && settled.key() == slice.key
            && settled.owner() == ThreadKey::Main
            && state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.kind == ServiceKind::NativeHost && metadata.requester == ThreadKey::Main
            });
        if !valid {
            tracing::error!("abort_local_native_service invariant failed");
            std::process::abort();
        }
        state.services.remove(&slice.key);
        state.pending_services.retain(|key| *key != slice.key);
        let has_other_native_host = state
            .services
            .values()
            .any(|metadata| metadata.kind == ServiceKind::NativeHost);
        state.pending_acquires.retain(|acquire| match acquire {
            NativeAcquire::Service(key) => *key != slice.key,
            NativeAcquire::Pump => has_other_native_host,
        });
        Self::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        state.ready.discard(ThreadKey::Main);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Running);
        Self::check_invariants(&state);
        drop(state);
        self.metadata_changed.notify_all();
        self.notify_select();
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.state().closing
    }

    /// Complete a `NativeReleased` handoff from Main after `state.physical`
    /// has been set to `OwnerLocation::NativeReleased`.
    ///
    /// Invariant (#877): a physical native wait must never outlive the earliest
    /// peer select deadline it was released with. All three native release
    /// sites (`release_main_wait`, `release_service`, `release_native_pump`)
    /// route through this single helper so no site can discard
    /// `Some((_, Some(deadline)))` from `Self::pick(&mut state)`.
    fn finish_native_release(
        &self,
        mut state: ControlStateGuard<'_>,
        baton: TurnRight,
        after_drop: impl FnOnce(),
    ) -> ReleasedNativeWait {
        use crate::host_effect::wake::native_wait::ReleaseWaitBound;

        let (next, earliest_sleep) = match Self::pick(&mut state) {
            Some((key, None)) => (Some(key), None),
            Some((_, Some(deadline))) => (None, Some(deadline)),
            None => (None, None),
        };
        let queued_service_ready = Self::queued_native_work(&state) == NativeWork::Ready;
        let end_era_to_idle = next.is_none() && baton.is_era();
        let mut baton = Some(baton);
        if end_era_to_idle {
            Self::release_group_turn_to_idle(&mut state, baton.take().expect("era baton held"));
        }
        drop(state);
        after_drop();
        if queued_service_ready {
            self.notify_select();
        }
        match next {
            Some(key) => {
                self.send_wake(key, Wake::Resume(baton.expect("baton held")));
                ReleasedNativeWait {
                    release: NativeRelease::Transferred,
                    wait_bound: ReleaseWaitBound::CallerDeadline,
                }
            }
            None if end_era_to_idle => ReleasedNativeWait {
                release: NativeRelease::EraIdle,
                wait_bound: match earliest_sleep {
                    Some(deadline) => ReleaseWaitBound::EarlierPeer(deadline),
                    None => ReleaseWaitBound::CallerDeadline,
                },
            },
            None => ReleasedNativeWait {
                release: NativeRelease::Idle(baton.expect("solo baton held")),
                wait_bound: match earliest_sleep {
                    Some(deadline) => ReleaseWaitBound::EarlierPeer(deadline),
                    None => ReleaseWaitBound::CallerDeadline,
                },
            },
        }
    }

    /// The owned native wrapper has reached a genuine GNU release point.
    /// The requester remains parked; only this permit admits ordinary peers.
    pub(crate) fn release_service(
        &self,
        slice: &ReservedServiceSlice,
        _permit: RealWaitPermit,
        baton: TurnRight,
    ) -> Result<ReleasedNativeWait, ServiceTransferRefusal> {
        let mut state = self.state();
        let valid = state.main_os_thread == Some(std::thread::current().id())
            && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Serving(slice.key))
            && state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.requester == slice.requester
                    && matches!(
                        metadata.phase,
                        ServicePhase::Serving | ServicePhase::ServingAfterWait
                    )
            });
        if !valid {
            return Err(ServiceTransferRefusal {
                reason: ServiceRefusal::WrongServiceState,
                baton,
            });
        }
        Self::note_continuation_release(&mut state, slice.requester);
        if let Some(metadata) = state.services.get_mut(&slice.key) {
            metadata.phase = ServicePhase::ModalRealWait;
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        Ok(self.finish_native_release(state, baton, || {}))
    }

    /// Called after the native wrapper returns. Main reacquires for native
    /// completion only; its suspended Lisp Wait is neither consumed nor read.
    pub(crate) fn reacquire_service(
        &self,
        slice: &ReservedServiceSlice,
        release: NativeRelease,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Result<TurnRight, ServiceAcquireRefusal> {
        let mut state = self.state();
        if state.main_os_thread != Some(std::thread::current().id())
            || !state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.requester == slice.requester
                    && metadata.phase == ServicePhase::ModalRealWait
            })
        {
            return Err(ServiceAcquireRefusal {
                reason: ServiceRefusal::WrongServiceState,
                release,
            });
        }
        match release {
            NativeRelease::Idle(baton) => {
                if let Some(metadata) = state.services.get_mut(&slice.key) {
                    metadata.phase = ServicePhase::ServingAfterWait;
                }
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Serving(slice.key));
                drop(state);
                baton.enter();
                Ok(baton)
            }
            NativeRelease::EraIdle => {
                if let Some(metadata) = state.services.get_mut(&slice.key) {
                    metadata.phase = ServicePhase::Reacquiring;
                }
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                state
                    .pending_acquires
                    .push_back(NativeAcquire::Service(slice.key));
                Self::coalesce_request_locked(&mut state);
                let port = Self::take_era_port_if_requested(&mut state);
                drop(state);
                self.metadata_changed.notify_all();
                let wake = self.reacquire_era_wake(ThreadKey::Main, port, receiver);
                match wake {
                    Wake::ServiceTurn { key, baton, .. } if key == slice.key => {
                        baton.enter();
                        Ok(baton)
                    }
                    Wake::Resume(baton)
                    | Wake::ServiceTurn { baton, .. }
                    | Wake::OwnerStep { baton, .. }
                    | Wake::ContinuationTurn { baton, .. }
                    | Wake::NativePump { baton }
                    | Wake::MainJob { baton, .. } => Err(ServiceAcquireRefusal {
                        reason: ServiceRefusal::WrongServiceState,
                        release: NativeRelease::Idle(baton),
                    }),
                }
            }
            NativeRelease::Transferred => {
                if let Some(metadata) = state.services.get_mut(&slice.key) {
                    metadata.phase = ServicePhase::Reacquiring;
                }
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                state
                    .pending_acquires
                    .push_back(NativeAcquire::Service(slice.key));
                Self::coalesce_request_locked(&mut state);
                let port = Self::take_era_port_if_requested(&mut state);
                drop(state);
                self.metadata_changed.notify_all();
                let wake = if port.is_some() {
                    self.reacquire_era_wake(ThreadKey::Main, port, receiver)
                } else {
                    self.notify_select();
                    self.recv_wake_and_enter(receiver)
                };
                match wake {
                    Wake::ServiceTurn { key, baton, .. } if key == slice.key => {
                        baton.enter();
                        Ok(baton)
                    }
                    Wake::Resume(baton)
                    | Wake::ServiceTurn { baton, .. }
                    | Wake::OwnerStep { baton, .. }
                    | Wake::ContinuationTurn { baton, .. }
                    | Wake::NativePump { baton }
                    | Wake::MainJob { baton, .. } => Err(ServiceAcquireRefusal {
                        reason: ServiceRefusal::WrongServiceState,
                        release: NativeRelease::Idle(baton),
                    }),
                }
            }
        }
    }

    /// Preserve this request's linear reservation while the owned driver
    /// serves another request. Deferral alone admits no ordinary Lisp owner.
    pub(crate) fn defer_native_service(
        &self,
        slice: &ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<TurnRight, ServiceTransferRefusal> {
        let mut state = self.state();
        let result = if state.main_os_thread != Some(std::thread::current().id()) {
            Err(ServiceRefusal::WrongMainThread)
        } else {
            Self::defer_native_metadata(&mut state, slice)
        };
        match result {
            Ok(()) => Ok(baton),
            Err(reason) => Err(ServiceTransferRefusal { reason, baton }),
        }
    }

    pub(crate) fn defer_native_metadata(
        state: &mut ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Serving(slice.key)) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let Some(metadata) = state.services.get_mut(&slice.key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != slice.requester {
            return Err(ServiceRefusal::WrongServiceState);
        }
        metadata.phase = match metadata.phase {
            ServicePhase::Serving => ServicePhase::PendingNative,
            ServicePhase::ServingAfterWait => ServicePhase::RealWait,
            ServicePhase::Reserved
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::Continuing(_)
            | ServicePhase::Resuming(_)
            | ServicePhase::Ended(_) => return Err(ServiceRefusal::WrongServiceState),
        };
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
        Ok(())
    }

    /// Called only after the owned native record has an actual completion.
    /// The record retains the request's dispatch and cancellation obligations.
    pub(crate) fn enter_native_completion(
        &self,
        slice: &ReservedServiceSlice,
        baton: TurnRight,
    ) -> Result<TurnRight, ServiceTransferRefusal> {
        let mut state = self.state();
        let result = if state.main_os_thread != Some(std::thread::current().id()) {
            Err(ServiceRefusal::WrongMainThread)
        } else {
            Self::enter_native_completion_metadata(&mut state, slice)
        };
        match result {
            Ok(()) => Ok(baton),
            Err(reason) => Err(ServiceTransferRefusal { reason, baton }),
        }
    }

    pub(crate) fn enter_native_completion_metadata(
        state: &mut ControlState,
        slice: &ReservedServiceSlice,
    ) -> Result<(), ServiceRefusal> {
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::NativeDriving) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        let Some(metadata) = state.services.get_mut(&slice.key) else {
            return Err(ServiceRefusal::WrongServiceState);
        };
        if metadata.requester != slice.requester {
            return Err(ServiceRefusal::WrongServiceState);
        }
        metadata.phase = match metadata.phase {
            ServicePhase::PendingNative => ServicePhase::Serving,
            ServicePhase::RealWait => ServicePhase::ServingAfterWait,
            ServicePhase::Reserved
            | ServicePhase::Serving
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::ServingAfterWait
            | ServicePhase::Continuing(_)
            | ServicePhase::Resuming(_)
            | ServicePhase::Ended(_) => return Err(ServiceRefusal::WrongServiceState),
        };
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Serving(slice.key));
        Ok(())
    }

    /// The sole physical executor lends ordinary eligibility to every newly
    /// pending call together. The driver owns one release, never one per key.
    pub(crate) fn release_native_pump(
        &self,
        _permit: RealWaitPermit,
        baton: TurnRight,
    ) -> Result<ReleasedNativeWait, ServiceTransferRefusal> {
        let mut state = self.state();
        let reason = if state.main_os_thread != Some(std::thread::current().id()) {
            Some(ServiceRefusal::WrongMainThread)
        } else if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::NativeDriving)
            || Self::pending_native(&state) == NativeWork::Idle
        {
            Some(ServiceRefusal::WrongServiceState)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(ServiceTransferRefusal { reason, baton });
        }
        let releasing: Vec<_> = state
            .services
            .values()
            .filter_map(|metadata| {
                (metadata.phase == ServicePhase::PendingNative).then_some(metadata.requester)
            })
            .collect();
        for requester in releasing {
            Self::note_continuation_release(&mut state, requester);
        }
        for metadata in state.services.values_mut() {
            if metadata.phase == ServicePhase::PendingNative {
                metadata.phase = ServicePhase::RealWait;
            }
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        Ok(self.finish_native_release(state, baton, || {}))
    }

    /// Physical completion first reacquires the native driver, not whichever
    /// request happened to arm the poll. A service wake for another key is valid.
    pub(crate) fn reacquire_native_pump(
        &self,
        release: NativeRelease,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Result<Wake, ServiceAcquireRefusal> {
        let mut state = self.state();
        let reason = if state.main_os_thread != Some(std::thread::current().id()) {
            Some(ServiceRefusal::WrongMainThread)
        } else if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::NativeReleased) {
            Some(ServiceRefusal::WrongServiceState)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(ServiceAcquireRefusal { reason, release });
        }
        match release {
            NativeRelease::Idle(baton) => {
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
                drop(state);
                baton.enter();
                Ok(Wake::NativePump { baton })
            }
            NativeRelease::EraIdle => {
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                if !state.pending_acquires.contains(&NativeAcquire::Pump) {
                    state.pending_acquires.push_back(NativeAcquire::Pump);
                }
                Self::coalesce_request_locked(&mut state);
                let port = Self::take_era_port_if_requested(&mut state);
                drop(state);
                self.metadata_changed.notify_all();
                Ok(self.reacquire_era_wake(ThreadKey::Main, port, receiver))
            }
            NativeRelease::Transferred => {
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                if !state.pending_acquires.contains(&NativeAcquire::Pump) {
                    state.pending_acquires.push_back(NativeAcquire::Pump);
                }
                Self::coalesce_request_locked(&mut state);
                let port = Self::take_era_port_if_requested(&mut state);
                drop(state);
                self.metadata_changed.notify_all();
                if port.is_some() {
                    Ok(self.reacquire_era_wake(ThreadKey::Main, port, receiver))
                } else {
                    self.notify_select();
                    Ok(self.recv_wake_and_enter(receiver))
                }
            }
        }
    }

    /// Service-only choices preserve main's original wait. A still-reserved
    /// PendingNative call cannot admit main's unrelated Lisp continuation.
    pub(crate) fn choose_native_pump_turn(
        &self,
        baton: TurnRight,
        purpose: NativePumpPurpose,
    ) -> Result<Wake, ServiceTransferRefusal> {
        let mut state = self.state();
        let reason = if state.main_os_thread != Some(std::thread::current().id()) {
            Some(ServiceRefusal::WrongMainThread)
        } else if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::NativeDriving) {
            Some(ServiceRefusal::WrongServiceState)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(ServiceTransferRefusal { reason, baton });
        }
        match Self::choose_native_metadata(&mut state, purpose) {
            NativePumpChoice::Native(turn) => Ok(Self::native_wake(turn, baton)),
            NativePumpChoice::OriginalMain => Ok(Wake::Resume(baton)),
        }
    }

    pub(crate) fn choose_native_metadata(
        state: &mut ControlState,
        purpose: NativePumpPurpose,
    ) -> NativePumpChoice {
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        if let Some(turn) = Self::pick_queued_native_service(state) {
            return NativePumpChoice::Native(turn);
        }
        if state.services.values().any(|metadata| {
            Self::continuation_progress(&state.waits, metadata) == ContinuationProgress::OwnerEnded
        }) {
            // A different request's genuine release cannot admit main's Lisp
            // ahead of an ended requester's retained native cleanup.
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
            return NativePumpChoice::Native(NativeTurn::Pump);
        }
        let released = state.services.values().any(|metadata| {
            matches!(
                metadata.phase,
                ServicePhase::RealWait | ServicePhase::ModalRealWait
            )
        });
        let reserved = state
            .services
            .values()
            .any(|metadata| metadata.phase == ServicePhase::PendingNative);
        let local_native = state.services.values().any(|metadata| {
            metadata.requester == ThreadKey::Main
                && !matches!(metadata.phase, ServicePhase::Continuing(_))
        });
        let active_native_host = state
            .services
            .values()
            .any(|metadata| metadata.kind == ServiceKind::NativeHost);
        let main_eligible = match purpose {
            NativePumpPurpose::Serving => released || !active_native_host,
            NativePumpPurpose::Draining => !active_native_host,
        };
        if Self::main_job_dispatch_eligible(state) {
            if let Some((key, tier)) = Self::pick_pending_main_job(state) {
                return NativePumpChoice::Native(NativeTurn::MainJob { key, tier });
            }
        }
        if main_eligible && !reserved && !local_native {
            if state.waits.get(&ThreadKey::Main) == Some(&Wait::Runnable) {
                let _ = Self::pop_ready(state, ReadySelection::NativeMainAcquire);
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Running);
                return NativePumpChoice::OriginalMain;
            }
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
        NativePumpChoice::Native(NativeTurn::Pump)
    }

    /// Existing owned process source; no host object or World borrow escapes.
    pub(crate) fn native_pump_source(
        &self,
    ) -> Result<std::sync::Arc<crate::host_effect::wake::ControlWake>, ServiceRefusal> {
        self.select
            .get()
            .and_then(Option::as_ref)
            .and_then(|select| {
                crate::emacs_core::eval::process_hooks::select_control_source(*select)
            })
            .ok_or(ServiceRefusal::MainUnavailable)
    }

    /// Recheck after registration, before committing to an actual OS wait.
    pub(crate) fn native_service_queued(&self) -> NativeWork {
        if Self::queued_native_pump_work(&self.state()) == NativeWork::Ready {
            NativeWork::Ready
        } else {
            NativeWork::Idle
        }
    }

    /// The requester keeps the Baton while main finishes an earlier native
    /// release. This metadata-only wait cannot run unrelated Lisp.
    pub(crate) fn wait_queued_prepared(
        &self,
        slice: ServiceTransferPlan,
        baton: TurnRight,
    ) -> Result<ServiceTransfer, ServiceTransferRefusal> {
        let mut state = self.state();
        loop {
            if state.closing {
                return Err(ServiceTransferRefusal {
                    reason: ServiceRefusal::Closing,
                    baton,
                });
            }
            if !state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.requester == slice.requester.green_owner()
                    && metadata.phase == ServicePhase::Reserved
            }) {
                return Err(ServiceTransferRefusal {
                    reason: ServiceRefusal::WrongServiceState,
                    baton,
                });
            }
            if let Some(turn) = Self::pick_service(&mut state) {
                drop(state);
                self.send_wake(ThreadKey::Main, Self::native_wake(turn, baton));
                return Ok(ServiceTransfer::Dispatched);
            }
            if state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Receiving) {
                drop(state);
                return Ok(ServiceTransfer::Deferred(baton));
            }
            state = self.wait_metadata_changed(state);
        }
    }

    /// Test-only helper announcing Main's physical release without altering
    /// its semantic Wait or making a peer runnable.
    #[cfg(test)]
    pub(crate) fn main_native_released(&self) -> Result<(), ServiceRefusal> {
        let mut state = self.state();
        if state.main_os_thread != Some(std::thread::current().id()) {
            return Err(ServiceRefusal::WrongMainThread);
        }
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Running) {
            return Err(ServiceRefusal::WrongServiceState);
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        Ok(())
    }

    /// Main has published its canonical parked roots and reached an actual
    /// native wait. Its Select remains distinct from its physical location:
    /// peers may run, but cannot resume main before the native observer returns.
    pub(crate) fn release_main_wait(
        &self,
        _permit: RealWaitPermit,
        baton: TurnRight,
        wait_end: Instant,
    ) -> ReleasedNativeWait {
        let mut state = self.state();
        if state.main_os_thread != Some(std::thread::current().id())
            || state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Running)
        {
            std::process::abort();
        }
        #[cfg(any(test, feature = "test-support"))]
        self.main_native_events
            .lock()
            .unwrap()
            .push(MainNativeWaitEvent::Released);
        Self::note_continuation_release(&mut state, ThreadKey::Main);
        Self::set_wait(&mut state, ThreadKey::Main, Wait::Select { wait_end });
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        self.finish_native_release(state, baton, || {
            #[cfg(any(test, feature = "test-support"))]
            self.observe_select_park_for_test(ThreadKey::Main, wait_end);
        })
    }

    /// The physical wait has returned. Publish main's readiness before waking
    /// an idle scheduler; owner restoration and all Lisp remain in switch.rs.
    pub(crate) fn reacquire_main_wait(
        &self,
        release: NativeRelease,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Wake {
        let mut state = self.state();
        if state.main_os_thread != Some(std::thread::current().id())
            || state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::NativeReleased)
        {
            std::process::abort();
        }
        #[cfg(any(test, feature = "test-support"))]
        self.main_native_events
            .lock()
            .unwrap()
            .push(MainNativeWaitEvent::Reacquired);
        match release {
            NativeRelease::Idle(baton) => {
                Self::finish_idle_main_acquire(&mut state);
                drop(state);
                baton.enter();
                Wake::Resume(baton)
            }
            NativeRelease::EraIdle => {
                Self::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                Self::enqueue_ready(&mut state, ThreadKey::Main);
                Self::coalesce_request_locked(&mut state);
                let port = Self::take_era_port_if_requested(&mut state);
                drop(state);
                self.reacquire_era_wake(ThreadKey::Main, port, receiver)
            }
            NativeRelease::Transferred => {
                Self::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                Self::enqueue_ready(&mut state, ThreadKey::Main);
                Self::coalesce_request_locked(&mut state);
                let port = Self::take_era_port_if_requested(&mut state);
                drop(state);
                if port.is_some() {
                    self.reacquire_era_wake(ThreadKey::Main, port, receiver)
                } else {
                    self.notify_select();
                    self.recv_wake_and_enter(receiver)
                }
            }
        }
    }

    pub(crate) fn finish_idle_main_acquire(state: &mut ControlState) {
        Self::set_wait(state, ThreadKey::Main, Wait::Runnable);
        // Readiness may have queued main while the physical wait excluded it.
        // Returning its idle Baton consumes that turn without selecting a peer.
        let _ = Self::pop_ready(state, ReadySelection::NativeMainAcquire);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Running);
    }

    /// Whether `key` is currently tracked in `ServicePhase::Reserved` (queued,
    /// not yet dispatched to main's executor).
    pub(crate) fn is_service_reserved(&self, key: HostRequestKey) -> bool {
        self.state()
            .services
            .get(&key)
            .is_some_and(|metadata| metadata.phase == ServicePhase::Reserved)
    }

    /// After recording a `TargetSignal` cancellation on an already-dispatched
    /// host request, wake main's native pump if the request is currently in a
    /// pump-driven wait (`PendingNative` or pump `RealWait`), so
    /// `MainNativePump::observe_controls` forwards cancellation to
    /// `PendingNativeOperation::request_cancel`.
    pub(crate) fn nudge_for_host_request_cancel(&self, key: HostRequestKey) {
        let should_notify = {
            let mut state = self.state();
            let Some(metadata) = state.services.get(&key) else {
                return;
            };
            match (metadata.kind, metadata.phase) {
                (ServiceKind::NativeHost, ServicePhase::PendingNative | ServicePhase::RealWait) => {
                    if !state.pending_acquires.contains(&NativeAcquire::Pump) {
                        state.pending_acquires.push_back(NativeAcquire::Pump);
                    }
                    let _ = Self::coalesce_request_locked(&mut state);
                    true
                }
                _ => false,
            }
        };
        if should_notify {
            self.metadata_changed.notify_all();
            self.notify_select();
        }
    }

    /// Cancellation before dispatch must first commit a durable terminal
    /// result in the World registry. In-flight native service keeps its
    /// reserved return path until main has finished with the owned request.
    pub(crate) fn cancel_before_service(
        &self,
        slice: ReservedServiceSlice,
        settled: SettledHostCall,
    ) -> Result<(), ServiceCancelRefusal> {
        self.cancel_service(slice, settled, CancelPlacement::OrdinaryCompletion)
    }

    /// A refused/queued transfer left the requester holding the Baton. Its
    /// existing restore path resumes directly, without another FIFO turn.
    pub(crate) fn cancel_current_service(
        &self,
        slice: ReservedServiceSlice,
        settled: SettledHostCall,
        _baton: &TurnRight,
    ) -> Result<(), ServiceCancelRefusal> {
        self.cancel_service(slice, settled, CancelPlacement::CurrentBatonOwner)
    }

    pub(crate) fn cancel_service(
        &self,
        slice: ReservedServiceSlice,
        settled: SettledHostCall,
        placement: CancelPlacement,
    ) -> Result<(), ServiceCancelRefusal> {
        let mut state = self.state();
        let matches = settled.key() == slice.key
            && settled.owner() == slice.requester
            && state.services.get(&slice.key).is_some_and(|metadata| {
                metadata.requester == slice.requester && metadata.phase == ServicePhase::Reserved
            });
        if !matches {
            return Err(ServiceCancelRefusal {
                reason: ServiceRefusal::WrongServiceState,
                slice,
                settled,
            });
        }
        let was_parked = match state.waits.get(&slice.requester).copied() {
            Some(Wait::HostRequest(key)) if key == slice.key => true,
            Some(Wait::Runnable) => false,
            Some(
                Wait::HostRequest(_)
                | Wait::Join(_)
                | Wait::Mutex(_)
                | Wait::Condition(_)
                | Wait::Select { .. }
                | Wait::ParallelActive
                | Wait::ParallelSelect { .. }
                | Wait::Native
                | Wait::Exited,
            )
            | None => {
                return Err(ServiceCancelRefusal {
                    reason: ServiceRefusal::WrongServiceState,
                    slice,
                    settled,
                });
            }
        };
        Self::set_wait(&mut state, slice.requester, Wait::Runnable);
        match placement {
            CancelPlacement::CurrentBatonOwner => {
                state.ready.discard(slice.requester);
                state
                    .physical
                    .insert(slice.requester, OwnerLocation::Running);
            }
            CancelPlacement::OrdinaryCompletion if was_parked => {
                Self::enqueue_ready(&mut state, slice.requester);
            }
            CancelPlacement::OrdinaryCompletion => {}
        }
        state.services.remove(&slice.key);
        state.pending_services.retain(|key| *key != slice.key);
        Self::check_invariants(&state);
        if matches!(placement, CancelPlacement::OrdinaryCompletion) && was_parked {
            let _ = Self::coalesce_request_locked(&mut state);
        }
        drop(state);
        self.notify_select();
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn after_next_select_park_for_test(
        &self,
        owner: ThreadKey,
        expectation: SelectParkExpectation,
        callback: impl FnOnce(SelectParked) + Send + 'static,
    ) {
        let mut slot = self
            .after_next_select_park
            .lock()
            .expect("select park gate lock");
        assert!(slot.is_none(), "select park gate already installed");
        *slot = Some(SelectParkGate::Armed {
            owner,
            expectation,
            callback: Box::new(callback),
        });
    }

    /// The live owner prepares only native facts immediately before its
    /// parked-root/Baton transfer. No process operation occurs during that
    /// transfer; the token itself is minted only after Select is committed.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn prepare_select_park_for_test(
        &self,
        owner: ThreadKey,
        processes: &crate::emacs_core::eval::data::process_state::ProcessManager,
    ) -> Result<(), SelectParkObservationError> {
        let mut slot = self
            .after_next_select_park
            .lock()
            .map_err(|_| SelectParkObservationError::GatePoisoned)?;
        let Some(gate) = slot.take() else {
            return Ok(());
        };
        match gate {
            SelectParkGate::Armed {
                owner: expected,
                expectation,
                callback,
            } => {
                if owner != expected {
                    *slot = Some(SelectParkGate::Armed {
                        owner: expected,
                        expectation,
                        callback,
                    });
                    return Ok(());
                }
                let facts = match expectation {
                    SelectParkExpectation::Ordinary => Ok(SelectParkFacts::Ordinary),
                    SelectParkExpectation::MainConnectPending(id) => match owner {
                        ThreadKey::Main => processes
                            .main_connect_pending_for_test(id)
                            .map(SelectParkFacts::MainConnectPending)
                            .map_err(SelectParkObservationError::PendingConnect),
                        ThreadKey::Worker(_) => Err(SelectParkObservationError::NotMain),
                    },
                };
                match facts {
                    Ok(facts) => {
                        *slot = Some(SelectParkGate::Prepared {
                            owner,
                            facts,
                            callback,
                        })
                    }
                    Err(error) => {
                        *slot = Some(SelectParkGate::Armed {
                            owner: expected,
                            expectation,
                            callback,
                        });
                        return Err(error);
                    }
                }
            }
            SelectParkGate::Prepared {
                owner: expected,
                facts,
                callback,
            } => {
                *slot = Some(SelectParkGate::Prepared {
                    owner: expected,
                    facts,
                    callback,
                });
                if owner == expected {
                    return Err(SelectParkObservationError::AlreadyPrepared);
                }
            }
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn observe_select_park_for_test(&self, owner: ThreadKey, wait_end: Instant) {
        let callback = {
            let mut slot = self
                .after_next_select_park
                .lock()
                .expect("select park gate lock");
            match slot.take() {
                Some(SelectParkGate::Prepared {
                    owner: expected,
                    facts,
                    callback,
                }) => {
                    if owner == expected {
                        Some((
                            callback,
                            SelectParked {
                                owner,
                                wait_end,
                                facts,
                            },
                        ))
                    } else {
                        *slot = Some(SelectParkGate::Prepared {
                            owner: expected,
                            facts,
                            callback,
                        });
                        None
                    }
                }
                Some(SelectParkGate::Armed {
                    owner,
                    expectation,
                    callback,
                }) => {
                    *slot = Some(SelectParkGate::Armed {
                        owner,
                        expectation,
                        callback,
                    });
                    None
                }
                None => None,
            }
        };
        // Never hold Control.state or the gate mutex while waiting for the
        // native writer's consumed acknowledgement. The Baton stays local.
        if let Some((callback, witness)) = callback {
            callback(witness);
        }
    }

    /// Register the main thread, which holds the Baton: its channel.
    pub(crate) fn register_main(&self) -> mpsc::Receiver<Wake> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (signal_tx, signal_rx) = mpsc::channel();
        {
            let mut state = self.state();
            state.participants.insert(
                ThreadKey::Main,
                Participant::Baton(WakeSlot::from_sender(ThreadKey::Main.id(), sender)),
            );
            state.era.insert_signal(ThreadKey::Main, signal_tx);
            Self::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
            state.main_os_thread = Some(std::thread::current().id());
        }
        self.era_signal_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(ThreadKey::Main, signal_rx);
        receiver
    }

    /// Register the new thread KEY, ready to run in its turn: its channel.
    pub(crate) fn register_worker(&self, key: ThreadKey) -> mpsc::Receiver<Wake> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (signal_tx, signal_rx) = mpsc::channel();
        {
            let mut state = self.state();
            state.participants.insert(
                key,
                Participant::Baton(WakeSlot::from_sender(key.id(), sender)),
            );
            state.era.insert_signal(key, signal_tx);
            Self::set_wait(&mut state, key, Wait::Runnable);
            state.physical.insert(key, OwnerLocation::Receiving);
            Self::enqueue_ready(&mut state, key);
        }
        self.era_signal_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, signal_rx);
        receiver
    }

    #[inline]
    fn sync_parallel_count(&self, state: &ControlState) {
        self.parallel_count.store(
            state.parallel_participant_count(),
            std::sync::atomic::Ordering::Release,
        );
    }

    /// Lock-free read of live `Participant::Parallel` count for `BetweenCommands`
    /// Q-A / Q-B (E7-P.2 B2 / MEDIUM #7).
    #[inline]
    pub(crate) fn live_parallel_participant_count_fast(&self) -> usize {
        self.parallel_count
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Lock-free `RingWaiter::raised()` probe for active `BetweenCommands` Q-A
    /// (1 Acquire load, zero mutex locks in the single-era production path).
    #[inline]
    pub(crate) fn era_ring_waiter_raised_fast(&self) -> bool {
        if !self
            .era_waiter_reused
            .load(std::sync::atomic::Ordering::Acquire)
            && let Some(waiter) = self.era_waiter_fast.get()
        {
            return waiter.raised();
        }
        let state = self.state();
        self.era_ring_waiter(&state)
    }

    /// Lock-free check for whether any `DisplayHost` (`NativeHost`) or
    /// dispatch-eligible `MainJob` service is queued for Main (`Step 11 P3`
    /// Condition 4).
    ///
    /// Synced under `Control::state`'s mutex in [`ControlStateGuard`] (on drop
    /// and before every `Condvar::wait`) so there is no lost-wake window
    /// between enqueueing a service and raising the flag. Used by both
    /// `BetweenCommands` (`between_commands.rs`) and
    /// `IdleWindow::BetweenCommands` (`transfer_era_idle_window`).
    #[inline]
    pub(crate) fn has_pending_host_service(&self) -> bool {
        self.pending_host_service_fast
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Register an opt-in parallel owner with Green `Control` (E5.3 D1, D2).
    /// Starts in `Wait::ParallelActive` (never `Wait::Runnable` and never
    /// pushed into Baton's `ReadyQueue`). Returns its `(OwnerWake, SignalHint)`.
    pub(crate) fn register_parallel(&self, key: ThreadKey) -> (OwnerWake, SignalHint) {
        let participant = ParallelParticipant::new();
        let wake = participant.wake.clone();
        let hint = participant.signal_hint.clone();
        {
            let mut state = self.state();
            state
                .participants
                .insert(key, Participant::Parallel(participant));
            Self::set_wait(&mut state, key, Wait::ParallelActive);
            self.sync_parallel_count(&state);
        }
        self.notify_select();
        (wake, hint)
    }

    /// Bind a parallel owner's rendezvous [`MutatorEntry`] so `Control` mirrors
    /// `POLL_SIGNAL_PENDING` and `POLL_CLOSING` into its per-owner `poll_word`
    /// (`JIT-MODERN-r1` Q4 / §9.2b).
    pub(crate) fn bind_parallel_poll_entry(
        &self,
        key: ThreadKey,
        entry: Arc<neovm_value::tagged::gc::MutatorEntry>,
    ) {
        let mut state = self.state();
        if state.closing {
            entry.set_closing();
        }
        if state
            .participants
            .get(&key)
            .and_then(Participant::as_parallel)
            .is_some_and(|p| p.signal_hint.check_acquire())
        {
            entry.set_signal_pending();
        }
        if !Self::compute_main_owns_keyboard_quit(&state)
            && self
                .quit_request_mirror
                .get()
                .is_some_and(|req| req.owned_pending() != 0)
        {
            entry.set_quit_pending();
        }
        state.parallel_poll_entries.insert(key, entry);
    }

    /// Unregister an exited parallel owner after publishing `Wait::Exited`.
    pub(crate) fn unregister_parallel(&self, key: ThreadKey) {
        let receiver = {
            let mut state = self.state();
            Self::set_wait(&mut state, key, Wait::Exited);
            state.physical.remove(&key);
            let joiners: Vec<ThreadKey> = state
                .waits
                .join_waiters
                .get(&key)
                .map(|set| set.iter().copied().collect())
                .unwrap_or_default();
            for joiner in joiners {
                Self::wake_locked(&mut state, joiner);
            }
            let receiver = self.remove_key(&mut state, key);
            state.parallel_poll_entries.remove(&key);
            state.block_mode_fd_waiters.remove(&key.id());
            state.fd_wait_table.release_dying_thread(key.id(), &[]);
            self.sync_parallel_count(&state);
            receiver
        };
        drop(receiver);
        self.metadata_changed.notify_all();
        self.notify_select();
    }

    /// G5 Step 6 (E5.3b): publish a retiring parallel owner's exit after
    /// Steps 1–5 (result + `specpdl` unwind + final detach + native completion
    /// root retirement + slab unregister + `Mutator::retire_rooted`) have all
    /// completed. Consumes `RetiredCompletion` as the typestate proof of root
    /// retirement, sets `Wait::Exited`, wakes all `join_waiters` (both
    /// `Participant::Baton` and `Participant::Parallel`), removes the retired
    /// participant record, syncs `Control::parallel_count`, and notifies idle
    /// selectors in one critical section.
    pub(crate) fn publish_parallel_owner_exit(
        &self,
        expected: ThreadKey,
        completion: crate::emacs_core::threads::RetiredCompletion,
    ) {
        let thread = completion.into_thread_id();
        let me = ThreadKey::from_id(thread.native_key());
        if me != expected {
            std::process::abort();
        }
        let receiver = {
            let mut state = self.state();
            Self::set_wait(&mut state, me, Wait::Exited);
            state.physical.remove(&me);
            let joiners: Vec<ThreadKey> = state
                .waits
                .join_waiters
                .get(&me)
                .map(|set| set.iter().copied().collect())
                .unwrap_or_default();
            for key in joiners {
                Self::wake_locked(&mut state, key);
            }
            let receiver = self.remove_key(&mut state, me);
            state.parallel_poll_entries.remove(&me);
            state.block_mode_fd_waiters.remove(&me.id());
            state.fd_wait_table.release_dying_thread(me.id(), &[]);
            self.sync_parallel_count(&state);
            receiver
        };
        drop(receiver);
        self.metadata_changed.notify_all();
        self.notify_select();
    }

    /// Whether KEY is registered as a parallel owner participant.
    pub(crate) fn is_parallel_participant(&self, key: ThreadKey) -> bool {
        self.state()
            .participants
            .get(&key)
            .is_some_and(Participant::is_parallel)
    }

    /// Set KEY's atomic `SignalHint` and `MutatorEntry::POLL_SIGNAL_PENDING`
    /// while holding `Control.state` lock so concurrent raise/clear cannot
    /// reorder (E5.3 D2 / Slice 3.1 `T4`).
    pub(crate) fn raise_parallel_signal_hint(&self, key: ThreadKey) {
        let state = self.state();
        if let Some(parallel) = state
            .participants
            .get(&key)
            .and_then(Participant::as_parallel)
        {
            parallel.signal_hint.raise();
        }
        if let Some(entry) = state.parallel_poll_entries.get(&key) {
            entry.set_signal_pending();
        }
    }

    /// Clear KEY's atomic `SignalHint` and `MutatorEntry::POLL_SIGNAL_PENDING`
    /// while holding `Control.state` lock after draining `ThreadManager`'s
    /// pending error inside a serial turn (E5.3 D2 / Slice 3.1 `T4`).
    pub(crate) fn clear_parallel_signal_hint(&self, key: ThreadKey) {
        let state = self.state();
        if let Some(parallel) = state
            .participants
            .get(&key)
            .and_then(Participant::as_parallel)
        {
            parallel.signal_hint.clear_release();
        }
        if let Some(entry) = state.parallel_poll_entries.get(&key) {
            entry.clear_signal_pending();
        }
    }

    /// Register a parallel owner's wait under `Control.state` lock BEFORE the
    /// owner returns its serial ticket (E5.3 D1/D3/D4/D5/Row 3). Clears any
    /// stale `OwnerWake` flag atomically under the same lock so subsequent
    /// wakes are never lost and stale wakes never fire spuriously.
    ///
    /// Lock discipline invariant for `Wait::Join(target)`: because parallel
    /// owners publish `Wait::Exited` and retire from `Control` concurrently
    /// without holding `WorldTurn`, checking `Control::exited(target)` before
    /// parking is a TOCTOU window. Under the same `Control.state` lock that
    /// `publish_parallel_owner_exit` / `unregister_parallel` acquire, we
    /// re-check whether `target` has already exited (or been removed) and, if
    /// so, keep `key` in `Wait::ParallelActive` with `OwnerWake` armed instead
    /// of parking on an already-exited thread.
    pub(crate) fn begin_parallel_wait(&self, key: ThreadKey, wait: Wait) {
        debug_assert!(
            !matches!(wait, Wait::Runnable | Wait::Exited),
            "parallel owners never enter Wait::Runnable or Wait::Exited via begin_parallel_wait"
        );
        {
            let mut state = self.state();
            let immediate_wake = matches!(
                wait,
                Wait::Join(target)
                    if matches!(state.waits.get(&target), Some(Wait::Exited) | None)
            ) || (state.closing
                && matches!(wait, Wait::ParallelSelect { .. }));
            if let Some(parallel) = state
                .participants
                .get(&key)
                .and_then(Participant::as_parallel)
            {
                if immediate_wake {
                    parallel.wake.wake();
                } else {
                    parallel.wake.clear();
                }
            }
            if immediate_wake {
                Self::set_wait(&mut state, key, Wait::ParallelActive);
            } else {
                Self::set_wait(&mut state, key, wait);
            }
        }
        self.notify_select();
    }

    /// Withhold level-triggered read interest on the OS poller for unclaimed
    /// ready process fds (leaf lock; call outside `Control.state` where possible).
    #[inline]
    fn withhold_processes_on_select(&self, pids: &[(u64, u64)]) {
        if pids.is_empty() {
            return;
        }
        if let Some(Some(select)) = self.select.get() {
            crate::emacs_core::eval::process_hooks::select_withhold_unclaimed_processes(
                *select, pids,
            );
        }
    }

    /// Re-arm previously withheld level-triggered process fds on the OS poller.
    #[inline]
    fn rearm_processes_on_select(&self, pids: &[(u64, u64)]) {
        if pids.is_empty() {
            return;
        }
        if let Some(Some(select)) = self.select.get() {
            crate::emacs_core::eval::process_hooks::select_rearm_withheld_processes(*select, pids);
        }
    }

    /// Return a parallel owner to `Wait::ParallelActive` (e.g., after a
    /// `Wait::Native` or `Wait::HostRequest` wait completes) and release any
    /// per-fd select claims it held.
    /// Single definition of the r6/r7 select-wake predicate (`#22272` NIT-A,
    /// LOW-A): a waiter may receive an fd readiness wake (and clear latches)
    /// ONLY when it is parked in `Wait::Select` or `Wait::ParallelSelect` or
    /// holds an active native Block-mode `FdWaitBlockGuard`.
    #[inline]
    fn waiter_parked_in_select(
        waits: &WaitMap,
        block_mode: &BTreeMap<u64, usize>,
        waiter_id: u64,
    ) -> bool {
        matches!(
            waits.get(&ThreadKey::from_id(waiter_id)),
            Some(Wait::Select { .. } | Wait::ParallelSelect { .. })
        ) || block_mode.contains_key(&waiter_id)
    }

    /// Mark `key` as actively waiting inside a native Block-mode `FdWaitBlockGuard`
    /// (`#22272` LOW-A). Paired with [`Self::leave_fd_wait_block_mode`].
    pub(crate) fn enter_fd_wait_block_mode(&self, key: ThreadKey) {
        let mut state = self.state();
        *state.block_mode_fd_waiters.entry(key.id()).or_insert(0) += 1;
    }

    /// Test-only: call [`Self::transfer`] and assert it returns `Wake::Resume`.
    #[cfg(test)]
    pub(crate) fn transfer_expect_resume_for_test(
        &self,
        me: ThreadKey,
        wait: Wait,
        baton: TurnRight,
    ) -> TurnRight {
        let (_tx, rx) = mpsc::sync_channel(1);
        match self.transfer(me, wait, baton, &rx) {
            Ok(Wake::Resume(b)) => b,
            other => panic!("expected Wake::Resume from transfer, got {other:?}"),
        }
    }

    /// Leave one nested native Block-mode `FdWaitBlockGuard` (`#22272` LOW-A).
    pub(crate) fn leave_fd_wait_block_mode(&self, key: ThreadKey) {
        let mut state = self.state();
        if let Some(depth) = state.block_mode_fd_waiters.get_mut(&key.id()) {
            *depth = depth.saturating_sub(1);
            if *depth == 0 {
                state.block_mode_fd_waiters.remove(&key.id());
            }
        }
    }

    /// Transition a parallel owner out of a parallel wait back to
    /// `Wait::ParallelActive`, releasing `key`'s `FdWaitTable` claims iff
    /// `claim_release == SelectClaimRelease::AtSelectExit` (standalone select
    /// wait; non-select waits and select waits inside `WaitFdClaimReleaseGuard`
    /// pass `SelectClaimRelease::AtWaitExit` so claims are released strictly
    /// when `wait_reading_process_output_inner` exits).
    pub(crate) fn end_parallel_wait(&self, key: ThreadKey, claim_release: SelectClaimRelease) {
        {
            let mut state = self.state();
            if state
                .participants
                .get(&key)
                .is_some_and(Participant::is_parallel)
            {
                Self::set_wait(&mut state, key, Wait::ParallelActive);
            }
            match claim_release {
                SelectClaimRelease::AtSelectExit => {
                    state.fd_wait_table.release_waiter(key.id());
                }
                SelectClaimRelease::AtWaitExit => {}
            }
        }
        self.notify_select();
    }

    /// Invoke the test-only `before_fd_wait_register` hook (if armed) right
    /// before claiming `waiting_thread` in `FdWaitTable` (`PARALLEL-IN-HOSTED-r6`
    /// §3.3, P2 row 4(f)).
    #[inline]
    fn fire_before_fd_wait_register_hook(&self) {
        #[cfg(any(test, feature = "test-support"))]
        {
            let hook = self
                .before_fd_wait_register
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(mut hook) = hook {
                hook();
            }
        }
    }

    /// Register a parallel owner's `Wait::ParallelSelect` AND claim eligible
    /// descriptors in `FdWaitTable` under `Control.state` lock (claim-before-poll
    /// step 1, `PARALLEL-IN-HOSTED-r6` §3.3).
    ///
    /// If any claimed fd already had latched `ready_pending == true` (or the
    /// session is closing), keeps `key` in `Wait::ParallelActive` with
    /// `OwnerWake` armed so the caller wakes immediately without parking.
    pub(crate) fn begin_parallel_select_wait(
        &self,
        key: ThreadKey,
        wait_end: Instant,
        interest: super::fd_wait_table::WaiterInterest,
        live_processes: &[(u64, super::fd_wait_table::FdOwnerLock)],
    ) -> super::fd_wait_table::ClaimOutcome {
        self.fire_before_fd_wait_register_hook();
        let (outcome, rearm_pids) = {
            let mut state = self.state();
            let claim = state
                .fd_wait_table
                .claim_for_waiter(key.id(), interest, live_processes);
            let immediate_wake = state.closing || claim.outcome.already_ready;
            if let Some(parallel) = state
                .participants
                .get(&key)
                .and_then(Participant::as_parallel)
            {
                if immediate_wake {
                    parallel.wake.wake();
                } else {
                    parallel.wake.clear();
                }
            }
            if immediate_wake {
                Self::set_wait(&mut state, key, Wait::ParallelActive);
            } else {
                #[cfg(any(test, feature = "test-support"))]
                self.parallel_select_parks
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Self::set_wait(&mut state, key, Wait::ParallelSelect { wait_end });
            }
            (claim.outcome, claim.rearm_pids)
        };
        self.rearm_processes_on_select(&rearm_pids);
        self.notify_select();
        outcome
    }

    /// Release ALL `FdWaitTable` claims and interest registrations held by
    /// `key`, matching GNU `clear_waiting_thread_info()`
    /// (`src/process.c:5265-5268, 5372, 682-692`, attested on GNU Emacs 31.1).
    /// Only clears `waiting_thread = None` without handing off or waking other
    /// waiters, while preserving `ready_pending` and `scheduler_withheld`.
    pub(crate) fn release_fd_wait(&self, key: ThreadKey) {
        let mut state = self.state();
        state.fd_wait_table.release_waiter(key.id());
    }

    pub(crate) fn claim_fd_wait(
        &self,
        key: ThreadKey,
        interest: super::fd_wait_table::WaiterInterest,
        live_processes: &[(u64, super::fd_wait_table::FdOwnerLock)],
    ) -> super::fd_wait_table::ClaimOutcome {
        self.fire_before_fd_wait_register_hook();
        let (outcome, rearm_pids) = {
            let mut state = self.state();
            let claim = state
                .fd_wait_table
                .claim_for_waiter(key.id(), interest, live_processes);
            (claim.outcome, claim.rearm_pids)
        };
        self.rearm_processes_on_select(&rearm_pids);
        outcome
    }

    /// Test-only: notify `FdWaitTable` of readiness on `fd`, waking strictly
    /// its single parked `waiting_thread` (or at most one eligible parked
    /// waiter) plus any parked explicit `just-this-one` target waiters
    /// (`N3`, `LOW-1`, `LOW-2`, `#22272` NIT-B).
    #[cfg(test)]
    pub(crate) fn fd_wait_notify_fd_ready(
        &self,
        fd: super::fd_wait_table::FdKey,
    ) -> Option<ThreadKey> {
        let (first_target, woke_any, withhold_seq) = {
            let mut state = self.state();
            let res = {
                let state = &mut *state;
                let waits = &state.waits;
                let block_mode = &state.block_mode_fd_waiters;
                state.fd_wait_table.notify_fd_ready_with(fd, |id| {
                    Self::waiter_parked_in_select(waits, block_mode, id)
                })
            };
            let first = res.waiters_to_wake.first().copied().map(ThreadKey::from_id);
            let mut woke_any = false;
            for w in res.waiters_to_wake {
                if Self::wake_select_or_parallel_locked(&mut state, ThreadKey::from_id(w)) {
                    woke_any = true;
                }
            }
            (first, woke_any, res.withhold_seq)
        };
        if let Some(seq) = withhold_seq
            && let super::fd_wait_table::FdKey::Process(pid) = fd
        {
            self.withhold_processes_on_select(&[(pid, seq)]);
        }
        if woke_any {
            self.notify_select();
        }
        first_target
    }

    /// Wake any thread explicitly waiting on `process_id` when another thread
    /// (`reader`) read bytes from `process_id` (`GNU p->nbytes_read`,
    /// `src/process.c:5868-5870, 6190-6192`).
    pub(crate) fn fd_wait_notify_target_bytes_read(&self, process_id: u64, reader: u64) {
        let woke_any = {
            let mut state = self.state();
            let to_wake = state
                .fd_wait_table
                .notify_target_bytes_read(process_id, reader);
            let mut woke_any = false;
            for w in to_wake {
                if Self::wake_select_or_parallel_locked(&mut state, ThreadKey::from_id(w)) {
                    woke_any = true;
                }
            }
            woke_any
        };
        if woke_any {
            self.notify_select();
        }
    }

    /// Incrementally sync one live process's read lock into `FdWaitTable`
    /// without waking anyone (called on process creation and accepted clients).
    pub(crate) fn fd_wait_sync_process_lock(
        &self,
        process_id: u64,
        lock: super::fd_wait_table::FdOwnerLock,
    ) {
        self.state()
            .fd_wait_table
            .sync_process_lock(process_id, lock);
    }

    /// Seed all currently live processes into `FdWaitTable` once when Green starts.
    pub(crate) fn sync_live_processes_to_fd_wait(
        &self,
        live_processes: &[(u64, super::fd_wait_table::FdOwnerLock)],
    ) {
        if live_processes.is_empty() {
            return;
        }
        let mut state = self.state();
        for &(pid, lock) in live_processes {
            state.fd_wait_table.sync_process_lock(pid, lock);
        }
    }

    /// Update a process's read lock in `FdWaitTable` (`set-process-thread`),
    /// matching attested GNU Emacs 31.1 `set_proc_thread` (`src/process.c:
    /// 1450-1484`): updates only `owner_lock` without evicting an existing
    /// `waiting_thread` or waking any parked waiter.
    pub(crate) fn fd_wait_set_process_lock(
        &self,
        process_id: u64,
        lock: super::fd_wait_table::FdOwnerLock,
    ) {
        self.state()
            .fd_wait_table
            .set_process_lock(process_id, lock);
    }

    /// Release all `FdWaitTable` claims and locks held by a dying thread,
    /// matching attested GNU Emacs 31.1 `update_processes_for_thread_death`
    /// (`src/process.c:969-989`): clears claims and unlocks processes without
    /// handing off to or waking any already-parked sibling.
    pub(crate) fn fd_wait_release_dying_thread(&self, dying_id: u64, unlocked_processes: &[u64]) {
        let mut state = self.state();
        state.block_mode_fd_waiters.remove(&dying_id);
        state
            .fd_wait_table
            .release_dying_thread(dying_id, unlocked_processes);
    }

    /// Remove a deactivated/deleted process from `FdWaitTable` (GNU
    /// `deactivate_process`, `src/process.c:4837-4838`).
    pub(crate) fn fd_wait_remove_process(&self, process_id: u64) {
        self.state().fd_wait_table.remove_process(process_id);
    }

    /// Clear latched `ready_pending` on `fd` after direct drain.
    pub(crate) fn fd_wait_clear_ready_pending(&self, fd: super::fd_wait_table::FdKey) {
        self.state().fd_wait_table.clear_ready_pending(fd);
    }

    /// Clear latched `ready_pending` for a batch of process ids under ONE lock.
    pub(crate) fn fd_wait_clear_ready_pending_batch(&self, pids: &[u64]) {
        if pids.is_empty() {
            return;
        }
        self.state().fd_wait_table.clear_ready_pending_batch(pids);
    }

    /// Single-lock read-admission check combining active in-flight select mask
    /// (R1B2 + B2), `owner_lock`, `just-this-one`, and `waiting_thread` exclusion
    /// (closes `#22524` B2 and N4).
    pub(crate) fn fd_wait_read_admission(
        &self,
        reader: ThreadKey,
        process_id: u64,
        just_this_one_target: Option<u64>,
        lock_excluding_owner: Option<u64>,
    ) -> Result<(), u64> {
        self.state().fd_wait_table.read_admission(
            reader.id(),
            process_id,
            just_this_one_target,
            lock_excluding_owner,
        )
    }

    /// Wake the existing parked claim holder of `process_id` iff it is parked
    /// in select AND its registered interest accepts `process_id` (used by
    /// `sieve_admitted_readiness` so sieving never wakes a thread that did not
    /// claim `process_id` or whose nested JTO wait excludes it).
    pub(crate) fn fd_wait_wake_parked_claim_holder(&self, process_id: u64) {
        let woke = {
            let mut state = self.state();
            let holder = {
                let state = &*state;
                let waits = &state.waits;
                let block_mode = &state.block_mode_fd_waiters;
                state
                    .fd_wait_table
                    .parked_claim_holder_for_process(process_id, |id| {
                        Self::waiter_parked_in_select(waits, block_mode, id)
                    })
            };
            if let Some(holder_id) = holder {
                Self::wake_select_or_parallel_locked(&mut state, ThreadKey::from_id(holder_id))
            } else {
                false
            }
        };
        if woke {
            self.notify_select();
        }
    }

    /// Mark `process_id` as withheld while another waiter's claim excludes the
    /// current reader, and withhold its read interest on the OS poller so
    /// `MainNative` / `pick_next` do not spin before the claimer runs.
    pub(crate) fn fd_wait_withhold_claimed_process(&self, process_id: u64) {
        // Bind outside `if let` so the `Control.state` guard drops before
        // `withhold_processes_on_select` acquires `SchedulerWithholdTable`
        // (strict lock-order hygiene in Rust 2024).
        let seq = { self.state().fd_wait_table.mark_process_withheld(process_id) };
        if let Some(seq) = seq {
            self.withhold_processes_on_select(&[(process_id, seq)]);
        }
    }

    /// Re-arm any scheduler-withheld process fds now admitted for `reader`.
    pub(crate) fn fd_wait_rearm_for_reader(&self, reader: ThreadKey) {
        let rearm_pids = self
            .state()
            .fd_wait_table
            .take_scheduler_withheld_for_reader(reader.id());
        self.rearm_processes_on_select(&rearm_pids);
    }

    /// Re-arm scheduler-withheld process fds ONLY within `reader`'s active
    /// select mask (returning that mask for post-`SelectTurn::Switched`
    /// filtering; attested GNU Emacs 31.1 R1B1 / R1C).
    pub(crate) fn fd_wait_rearm_for_select_mask(
        &self,
        reader: ThreadKey,
        jto_target: Option<u64>,
    ) -> Vec<u64> {
        let (mask_pids, rearm_pids) = self
            .state()
            .fd_wait_table
            .take_scheduler_withheld_for_select_mask(reader.id(), jto_target);
        self.rearm_processes_on_select(&rearm_pids);
        mask_pids
    }

    /// Observe `SIGNAL_KEY` and child-status `pidfd` events returned from a
    /// `MainNative` poll through the ONE canonical `GreenSelectHandle`
    /// drain point, and fan out `os_signal` to parked targeted waiters
    /// (`#22572` H1 + M1).
    pub(crate) fn observe_main_native_signal_events(&self, events: &polling::Events) {
        let saw_signal = self
            .select
            .get()
            .and_then(|opt| *opt)
            .is_some_and(|select| {
                crate::emacs_core::eval::process_hooks::select_observe_signal_events(select, events)
            });
        if saw_signal {
            self.wake_selects_for_os_signal();
        }
    }

    /// Fan out an OS-signal / child-status wakeup (`SIGCHLD` self-pipe or
    /// `pidfd`) through `wake_selects_for_activity` when a non-`IdleScheduler`
    /// poll owner (`MainNative` or `SelectTurn::Block`) observes it (`#22572` M1).
    pub(crate) fn wake_selects_for_os_signal(&self) {
        let activity = super::super::green_select::SelectWakeActivity::Ready {
            processes: Vec::new(),
            keyboard_or_notify: false,
            os_signal: true,
        };
        let to_withhold = {
            let mut state = self.state();
            Self::wake_selects_for_activity(&mut state, Instant::now(), &activity)
        };
        self.withhold_processes_on_select(&to_withhold);
        self.notify_select();
    }

    /// True iff another thread currently holds `FdKey::Keyboard(terminal_id)`.
    pub(crate) fn fd_wait_kbd_is_held_by_other(&self, key: ThreadKey, terminal_id: u64) -> bool {
        self.state()
            .fd_wait_table
            .kbd_is_held_by_other(key.id(), terminal_id)
    }

    /// True iff `key` currently holds `FdKey::Keyboard(terminal_id)` (GNU `kbd_is_ours`).
    pub(crate) fn fd_wait_kbd_is_owned_by(&self, key: ThreadKey, terminal_id: u64) -> bool {
        self.state()
            .fd_wait_table
            .kbd_is_owned_by(key.id(), terminal_id)
    }

    /// The thread currently holding `FdKey::Keyboard(terminal_id)`, if any.
    pub(crate) fn fd_wait_keyboard_waiting_thread(&self, terminal_id: u64) -> Option<ThreadKey> {
        self.state()
            .fd_wait_table
            .keyboard_waiting_thread(terminal_id)
            .map(ThreadKey::from_id)
    }

    /// Install the one-shot test hook that fires right before `FdWaitTable`
    /// publishes `waiting_thread` (`PARALLEL-IN-HOSTED-r6` §3.3, P2 row 4(f)).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_before_fd_wait_register_hook_for_test(
        &self,
        hook: Option<Box<dyn FnMut() + Send>>,
    ) {
        *self
            .before_fd_wait_register
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// Count of live process entries currently in `FdWaitTable` (Ruling 1 leak test).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn fd_wait_process_entry_count_for_test(&self) -> usize {
        self.state().fd_wait_table.process_entry_count()
    }

    /// Count of idle-scheduler OS-poller wait iterations in `pick_next` (Ruling 2 spin test).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn select_poll_iterations_for_test(&self) -> usize {
        self.select_poll_iterations
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Reset the `pick_next` OS-poller wait iteration counter for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn reset_select_poll_iterations_for_test(&self) {
        self.select_poll_iterations
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Count of transitions into `Wait::ParallelSelect` (Ruling 11 park proof).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn parallel_select_parks_for_test(&self) -> usize {
        self.parallel_select_parks
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Count of wakes delivered to `key` while parked in `Wait::ParallelSelect`.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn parallel_select_wake_count_for_test(&self, key: ThreadKey) -> usize {
        self.state()
            .parallel_select_wake_counts
            .get(&key)
            .copied()
            .unwrap_or(0)
    }

    /// Reset all `Wait::ParallelSelect` wake counters for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn reset_parallel_select_wake_counts_for_test(&self) {
        self.state().parallel_select_wake_counts.clear();
    }

    /// Inspect an `FdWaitTable` entry directly in tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn fd_wait_entry_for_test(
        &self,
        fd: super::fd_wait_table::FdKey,
    ) -> Option<super::fd_wait_table::FdWaitEntry> {
        self.state().fd_wait_table.entry(fd)
    }

    /// Drive `wake_selects_for_activity` directly in deterministic unit tests.
    #[cfg(test)]
    pub(crate) fn wake_selects_for_activity_for_test(
        &self,
        now: Instant,
        activity: &super::super::green_select::SelectWakeActivity,
    ) {
        let mut state = self.state();
        let _ = Self::wake_selects_for_activity(&mut state, now, activity);
    }

    /// Undo `register_worker` for a worker whose carrier OS thread never
    /// started (`make-thread` spawn refusal). The worker never held the
    /// Baton and its Lisp handle was never returned, so no joiner, mutex,
    /// condition, host request, or service can name it.
    ///
    /// The ready turn is invalidated through the seams: `set_wait` publishes
    /// the typed exit (releasing the wait's index entries and making its
    /// queued turn stale) and `remove_key` releases the whole record, so the
    /// stale turn is never selected. A stale Runnable turn would be picked
    /// and block the scheduler on a carrier that does not exist.
    pub(crate) fn unregister_worker(&self, key: ThreadKey) {
        let receiver = {
            let mut state = self.state();
            Self::set_wait(&mut state, key, Wait::Exited);
            // Whole-key removal goes through the seam; this path no longer writes
            // waits/senders/physical directly beside `set_wait`.
            self.remove_key(&mut state, key)
        };
        drop(receiver);
    }

    /// Test-only: whether any scheduler record still names KEY.
    #[cfg(test)]
    pub(crate) fn worker_registered_for_test(&self, key: ThreadKey) -> bool {
        let state = self.state();
        state.participants.contains_key(&key)
            || state.waits.contains_key(&key)
            || state.physical.contains_key(&key)
    }

    /// Test-only: how many threads the registry currently charges (wait
    /// entries, participants).
    #[cfg(test)]
    pub(crate) fn registry_sizes_for_test(&self) -> (usize, usize) {
        let state = self.state();
        (state.waits.len(), state.participants.len())
    }

    /// Test-only: Baton `select_index` length and `WaitMap::verify()` status.
    #[cfg(test)]
    pub(crate) fn baton_select_index_health_for_test(&self) -> (usize, bool) {
        let state = self.state();
        (state.waits.select_len(), state.waits.verify().is_ok())
    }

    /// Test-only: whether `peers(ThreadKey::Main, now)` observes a Baton
    /// `Peers::Sleeping(_)` peer.
    #[cfg(test)]
    pub(crate) fn main_sees_baton_sleeping_peer_for_test(&self, now: Instant) -> bool {
        matches!(self.peers(ThreadKey::Main, now), Peers::Sleeping(_))
    }

    /// Test-only: inspect parallel-select tracking without exposing `ControlState`.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn parallel_select_state_for_test(&self) -> (bool, Option<Instant>) {
        let state = self.state();
        (
            Self::has_parallel_select_locked(&state),
            Self::earliest_parallel_select_locked(&state),
        )
    }

    /// Whether KEY has ended.
    pub(crate) fn exited(&self, key: ThreadKey) -> bool {
        matches!(self.state().waits.get(&key), Some(Wait::Exited) | None)
    }

    /// `Wait::Runnable` entries other than ME's own contribution.
    pub(crate) fn runnable_excluding(state: &ControlState, me: ThreadKey) -> usize {
        state.waits.runnable_count() - usize::from(state.waits.get(&me) == Some(&Wait::Runnable))
    }

    /// Select waits other than ME's own contribution.
    pub(crate) fn selects_excluding(state: &ControlState, me: ThreadKey) -> usize {
        state.waits.select_len()
            - usize::from(matches!(state.waits.get(&me), Some(Wait::Select { .. })))
    }

    /// The earliest Select deadline other than ME's, in `(wait_end, key)`
    /// order. One index entry per key, so peeking at most two entries is the
    /// old skip-`me` scan.
    pub(crate) fn earliest_other_select(
        state: &ControlState,
        me: ThreadKey,
    ) -> Option<DeadlineKey> {
        let mut index = state.waits.select_index.keys();
        let first = index.next()?;
        if first.key == me {
            index.next().copied()
        } else {
            Some(*first)
        }
    }

    /// Queued ready turns other than ME's own contribution.
    pub(crate) fn ready_valid_excluding(state: &ControlState, me: ThreadKey) -> usize {
        state.ready.valid_excluding(&me)
    }

    /// Whether a thread other than ME is ready to run, or will be at a
    /// deadline.
    pub(crate) fn others_could_run(&self, me: ThreadKey) -> bool {
        let state = self.state();
        Self::service_ready(&state)
            || (me == ThreadKey::Main && Self::queued_native_work(&state) == NativeWork::Ready)
            || Self::runnable_excluding(&state, me) > 0
            || Self::selects_excluding(&state, me) > 0
    }

    /// Whether any peer other than ME is currently `Wait::ParallelActive`.
    /// Fast-paths to `false` with a single lock-free load when no parallel
    /// owners are live.
    #[inline]
    pub(crate) fn has_parallel_active_peer(&self, me: ThreadKey) -> bool {
        if self.live_parallel_participant_count_fast() == 0 {
            return false;
        }
        self.state()
            .waits
            .iter()
            .any(|(&key, wait)| key != me && matches!(wait, Wait::ParallelActive))
    }

    /// Whether a thread other than ME is currently `Wait::Runnable` (actively
    /// running/yielding Lisp rather than blocked or sleeping in select).
    pub(crate) fn has_runnable_peer(&self, me: ThreadKey) -> bool {
        Self::runnable_excluding(&self.state(), me) > 0
    }

    /// The first thread other than ME that is running Lisp or about to, in
    /// key order: a `Wait::Runnable` Baton thread, or a parallel owner in
    /// `Wait::ParallelActive`. The owner counts since phase 4 slice 1b: an
    /// admitted owner runs its thread function between tickets and polls
    /// `maybe_quit` at every back edge and call (`VmEscape::interrupt`), so
    /// it is a reader exactly as a runnable Baton peer is (GNU: the lock
    /// holder's `maybe_quit` drains the press, keyboard.c:3836). A parked
    /// owner (`Mutex`, `Condition`, `Join`, `ParallelSelect`, `Native`,
    /// `HostRequest`) is not: it polls nothing until woken.
    pub(crate) fn first_runnable_excluding_offered(
        state: &ControlState,
        me: ThreadKey,
        offered: &[ThreadKey],
    ) -> Option<ThreadKey> {
        state
            .waits
            .iter()
            .find(|(key, wait)| {
                **key != me
                    && !offered.contains(key)
                    && matches!(**wait, Wait::Runnable | Wait::ParallelActive)
            })
            .map(|(key, _)| *key)
    }

    pub(crate) fn first_runnable_excluding(
        state: &ControlState,
        me: ThreadKey,
    ) -> Option<ThreadKey> {
        Self::first_runnable_excluding_offered(state, me, &[])
    }

    /// Who owns the pending C-g presses, decided once by an idle reader.
    ///
    /// GNU: the thread that reads the quit decides (keyboard.c:3836
    /// `kbd_buffer_store_event_hold` -> `handle_interrupt`, which throws into
    /// `read_char` only when that thread's own `waiting_for_input` is set,
    /// thread.h:184-185, keyboard.c:12747). The reader is the lock holder: a
    /// main thread woken from its wait must reacquire the global lock after a
    /// runnable peer (thread.c `really_call_select`: release, select,
    /// reacquire), and that peer drains the input at its next QUIT check. So
    /// an idle `read_char` reader with a runnable peer offers the peer the
    /// turn instead of reading; a reader with no runnable peer owns the
    /// presses itself.
    ///
    /// The decision is one critical section of `Control.state`: the runnable
    /// set changes only under this lock (`set_wait`, `wake_locked`), the
    /// presses are observed together with it, and they are taken under the
    /// observed epoch (`QuitRequest::take_if_epoch`). A press landing after
    /// the observation misses the take and the claim decides again, so Main
    /// never consumes presses it did not decide on.
    pub(crate) fn claim_quit_for_idle_reader(
        &self,
        me: ThreadKey,
        request: &neovm_value::quit::QuitRequest,
    ) -> QuitClaim {
        let mut state = self.state();
        loop {
            let Some((seen, _owned)) = request.observe_owned() else {
                return QuitClaim::Nothing;
            };
            if state.quit_offered_epoch != Some(seen.epoch) {
                state.quit_offered_peers.clear();
            }
            if let Some(peer) =
                Self::first_runnable_excluding_offered(&state, me, &state.quit_offered_peers)
            {
                // An actively running `Wait::ParallelActive` owner owns the
                // pending C-g until it consumes it or parks/exits out of
                // `Wait::ParallelActive` — never exclude it on a timer or
                // offer count (GNU `eval.c:1887-1895`, #18352 item 4).
                // Only Baton `Wait::Runnable` peers (which explicitly yielded
                // via `thread-yield` or `green_yield`) participate in the
                // per-epoch round-robin offer list.
                if state.waits.get(&peer) != Some(&Wait::ParallelActive) {
                    state.quit_offered_epoch = Some(seen.epoch);
                    state.quit_offered_peers.push(peer);
                }
                return QuitClaim::PeerOwns(peer);
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hook) = self
                .between_quit_observe_and_take
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .as_mut()
            {
                hook();
            }
            match request.take_owned_if_epoch(seen.epoch) {
                Some(0) => return QuitClaim::Nothing,
                Some(presses) => return QuitClaim::MainOwns { presses },
                // A press landed after the observation: decide again against
                // the new epoch, under the same lock.
                None => continue,
            }
        }
    }

    /// Whether `ThreadKey::Main` is currently running Lisp (and NOT idle in
    /// `read_char` / `Wait::Select`, blocked in `Wait::Join` / `Wait::Mutex` /
    /// `Wait::Condition`, or yielded on the Baton).
    ///
    /// Closed C-g target rule (`#18095` / `#18096` / `#18099` / `#18100`):
    /// - Single source of truth: derived from `!main_idle_in_read_char &&
    ///   physical[Main] == Running && waits[Main] in {Runnable, ParallelActive}`
    ///   and mirrored lock-free onto `main_owns_keyboard_quit_fast` +
    ///   `QuitRequest::main_owns_keyboard_quit` on every `ControlStateGuard`
    ///   drop / condvar wait (zero mutex locks per poll, #18052 F7).
    #[inline]
    pub(crate) fn main_owns_keyboard_quit(&self) -> bool {
        self.main_owns_keyboard_quit_fast
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Install the test-only hook that runs between a quit claim's
    /// observation and its take.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_between_quit_observe_and_take_for_test(
        &self,
        hook: Option<Box<dyn FnMut() + Send>>,
    ) {
        *self
            .between_quit_observe_and_take
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = hook;
    }

    /// What the threads other than ME are doing at NOW.
    pub(crate) fn peers(&self, me: ThreadKey, now: Instant) -> Peers {
        let state = self.state();
        if Self::service_ready(&state) {
            return Peers::Ready;
        }
        if Self::runnable_excluding(&state, me) > 0 {
            return Peers::Ready;
        }
        match Self::earliest_other_select(&state, me) {
            Some(deadline) if deadline.wait_end <= now => Peers::Ready,
            Some(deadline) => Peers::Sleeping(deadline.wait_end),
            None => Peers::Blocked,
        }
    }

    /// Poll the selectors at a yield safepoint without taking an owner
    /// off the CPU. Preserve FIFO order: only readiness changes queue state.
    pub(crate) fn yield_peer_ready(&self, me: ThreadKey) -> bool {
        self.yield_peer_ready_at(me, Instant::now())
    }

    /// What an explicit `thread-yield` by ME hands its turn to.
    ///
    /// GNU's `thread-yield` releases the global lock, yields the CPU and
    /// takes the lock again (thread.c `yield_callback`, :724-731); a thread
    /// that wins the lock keeps it until its own next switch point. A parallel
    /// owner parked on the stop the open era's interval holds
    /// (`RingWaiter::owner_parked`) can run only once that interval ends, so
    /// the yield opens an idle window for it ([`IdleWindow::YieldHandBack`]),
    /// also when a Baton peer is ready: a yield between two Baton threads
    /// would otherwise hand the interval from one to the other inside the
    /// same stop and the parked owner would never run. Main's quit polls and
    /// its blocking waits do not come here.
    pub(crate) fn yield_target(&self, me: ThreadKey) -> YieldTarget {
        let peer_ready = self.yield_peer_ready(me);
        let state = self.state();
        match state.era.get() {
            EraState::EraOpen(era) if era.waiter.owner_parked() => YieldTarget::ParkedOwner {
                quantum: Self::yield_window_quantum(&state),
            },
            EraState::EraOpen(_) | EraState::SoloActive | EraState::SoloSurrendered => {
                if peer_ready {
                    YieldTarget::Peer
                } else {
                    YieldTarget::Stay
                }
            }
        }
    }

    fn yield_window_quantum(state: &ControlState) -> Duration {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(quantum) = state.yield_window_quantum_override {
            return quantum;
        }
        let _ = state;
        YIELD_WINDOW_QUANTUM
    }

    /// Open every later yield window for QUANTUM instead of
    /// [`YIELD_WINDOW_QUANTUM`] (test-only).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_yield_window_quantum_for_test(&self, quantum: Duration) {
        self.state().yield_window_quantum_override = Some(quantum);
    }

    /// Yield windows that released the group turn so far (test-only).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn yield_windows_opened_for_test(&self) -> u64 {
        self.state().yield_windows_opened
    }

    pub(crate) fn yield_peer_ready_at(&self, me: ThreadKey, now: Instant) -> bool {
        let (ready, to_withhold) = {
            let mut state = self.state();
            if state.closing
                || Self::service_ready(&state)
                || (me == ThreadKey::Main && Self::queued_native_work(&state) == NativeWork::Ready)
                || Self::ready_valid_excluding(&state, me) > 0
            {
                // The ensuing transfer handles I/O/deadline readiness. Avoid
                // scanning sleeping owners twice on an actual handoff.
                return true;
            }
            Self::expire_deadlines(&mut state, now);
            let mut to_withhold = Vec::new();
            if (state.waits.select_len() > 0 || Self::has_parallel_select_locked(&state))
                && let Some(Some(select)) = self.select.get()
            {
                let activity = crate::emacs_core::eval::process_hooks::select_poll_now(*select);
                if activity.has_activity() {
                    to_withhold = Self::wake_selects_for_activity(&mut state, now, &activity);
                }
            }
            (
                Self::ready_valid_excluding(&state, me) > 0 || self.era_ring_waiter(&state),
                to_withhold,
            )
        };
        self.withhold_processes_on_select(&to_withhold);
        ready
    }

    /// Make KEY the next thread to run, whatever it waits for.
    pub(crate) fn prioritize(&self, key: ThreadKey) {
        let notify = {
            let mut state = self.state();
            if matches!(
                state.waits.get(&key),
                Some(Wait::Exited | Wait::HostRequest(_)) | None
            ) {
                return;
            }
            Self::set_wait(&mut state, key, Wait::Runnable);
            state.ready.move_to_front(key);
            Self::check_invariants(&state);
            let main_native = key == ThreadKey::Main
                && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::NativeReleased);
            Self::coalesce_request_locked(&mut state) || main_native
        };
        if notify {
            self.notify_select();
        }
    }

    /// What KEY waits for.
    pub(crate) fn wait_of(&self, key: ThreadKey) -> Option<Wait> {
        self.state().waits.get(&key).copied()
    }

    /// Whether the runtime is shutting down.
    #[doc(hidden)]
    pub fn lifecycle(&self) -> Lifecycle {
        if self.state().closing {
            Lifecycle::Closing
        } else {
            Lifecycle::Running
        }
    }

    /// Make KEY runnable again if it waits for something.
    #[doc(hidden)]
    pub fn wake(&self, key: ThreadKey) {
        let mut state = self.state();
        Self::wake_locked(&mut state, key);
        drop(state);
        self.notify_select();
    }

    /// Make KEY runnable/active if, and only if, it waits in a Baton
    /// `Wait::Select` or parallel `Wait::ParallelSelect` (`LOCAL-ISSUES L907`).
    ///
    /// Readiness of a process locked to KEY reached another owner's wait,
    /// which leaves it unread; KEY's own wait reads it.  A join, mutex or
    /// condition wait is not ended by process output (GNU wakes only the
    /// select of the locking thread, src/process.c:585-676).
    pub(crate) fn wake_select_owner(&self, key: ThreadKey) {
        let woke = {
            let mut state = self.state();
            Self::wake_select_or_parallel_locked(&mut state, key)
        };
        if woke {
            self.notify_select();
        }
    }

    /// Test-only targeted quit cancellation for KEY (without touching the
    /// World-global `QuitRequest`): records KEY in `pending_test_owner_quit`,
    /// wakes KEY via `wake_locked`, and nudges the selector via `notify_select`.
    /// On resume, `green_raise_pending_signal` injects `(quit . nil)` into
    /// KEY's existing `ThreadManager` pending-signal slot for production
    /// `take_pending_thread_signal` consumption.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn signal_owner_quit_for_test(&self, key: ThreadKey) {
        {
            let mut state = self.state();
            if matches!(state.waits.get(&key), Some(Wait::Exited) | None) {
                return;
            }
            state.pending_test_owner_quit.insert(key);
            Self::wake_locked(&mut state, key);
        }
        self.notify_select();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn take_owner_quit_for_test(&self, key: ThreadKey) -> bool {
        self.state().pending_test_owner_quit.remove(&key)
    }

    /// Make every thread waiting for WAIT runnable (a mutex release, a
    /// notification to all, a thread's end).
    pub(crate) fn wake_waiting_for(&self, wait: Wait) -> usize {
        let (woken, notify) = {
            let mut state = self.state();
            let mut notify = false;
            let woken = match wait {
                Wait::Join(target) => {
                    let mut woken = 0;
                    while let Some(key) = state
                        .waits
                        .join_waiters
                        .get(&target)
                        .and_then(|set| set.first().copied())
                    {
                        notify |= Self::wake_locked(&mut state, key);
                        woken += 1;
                    }
                    woken
                }
                Wait::Mutex(id) => {
                    let mut woken = 0;
                    while let Some(key) = state
                        .waits
                        .mutex_waiters
                        .get(&id)
                        .and_then(|set| set.first().copied())
                    {
                        notify |= Self::wake_locked(&mut state, key);
                        woken += 1;
                    }
                    woken
                }
                Wait::Condition(id) => {
                    let mut woken = 0;
                    while let Some(key) = state
                        .waits
                        .condition_waiters
                        .get(&id)
                        .and_then(|set| set.first().copied())
                    {
                        notify |= Self::wake_locked(&mut state, key);
                        woken += 1;
                    }
                    woken
                }
                _ => {
                    // A wait with no object index (host requests): bounded by
                    // in-flight requests, so it stays a linear scan (cut 2 note).
                    let keys: Vec<ThreadKey> = state
                        .waits
                        .iter()
                        .filter(|(_, w)| **w == wait)
                        .map(|(key, _)| *key)
                        .collect();
                    for key in &keys {
                        notify |= Self::wake_locked(&mut state, *key);
                    }
                    keys.len()
                }
            };
            (woken, notify)
        };
        if notify {
            self.notify_select();
        }
        woken
    }

    /// Make the first thread (in key order) waiting for WAIT runnable.
    pub(crate) fn wake_one_waiting_for(&self, wait: Wait) -> bool {
        let (woken, notify) = {
            let mut state = self.state();
            let key = match wait {
                Wait::Join(target) => state
                    .waits
                    .join_waiters
                    .get(&target)
                    .and_then(|set| set.first().copied()),
                Wait::Mutex(id) => state
                    .waits
                    .mutex_waiters
                    .get(&id)
                    .and_then(|set| set.first().copied()),
                Wait::Condition(id) => state
                    .waits
                    .condition_waiters
                    .get(&id)
                    .and_then(|set| set.first().copied()),
                _ => state
                    .waits
                    .iter()
                    .find(|(_, w)| **w == wait)
                    .map(|(key, _)| *key),
            };
            match key {
                Some(key) => (true, Self::wake_locked(&mut state, key)),
                None => (false, false),
            }
        };
        if notify {
            self.notify_select();
        }
        woken
    }

    /// Returns `true` if waking `key` in an open era transitioned `GroupTurn`
    /// from `Idle -> Requested` (so the caller should notify waiters/select).
    pub(crate) fn wake_locked(state: &mut ControlState, key: ThreadKey) -> bool {
        match state.participants.get(&key) {
            Some(Participant::Parallel(parallel)) => match state.waits.get(&key) {
                Some(Wait::Join(_) | Wait::Mutex(_) | Wait::Condition(_)) => {
                    let wake = parallel.wake.clone();
                    Self::set_wait(state, key, Wait::ParallelActive);
                    wake.wake();
                    false
                }
                // Ordinary `thread-signal` / scheduler wakes do NOT interrupt
                // `Wait::ParallelSelect` early (`src/thread.c:974-982`), but
                // `Control::close()` during runtime teardown MUST wake sleeping
                // parallel owners promptly (`E6-P4-I2(a)` retire-by-wake).
                Some(Wait::ParallelSelect { .. }) if state.closing => {
                    let wake = parallel.wake.clone();
                    Self::set_wait(state, key, Wait::ParallelActive);
                    wake.wake();
                    false
                }
                // `Control::close()` MUST also wake parallel owners parked in
                // `Wait::HostRequest(_)` so shutdown unwinds cleanly without
                // hanging (`PARALLEL-IN-HOSTED-r6` §2.4).
                Some(Wait::HostRequest(_)) if state.closing => {
                    let wake = parallel.wake.clone();
                    Self::set_wait(state, key, Wait::ParallelActive);
                    wake.wake();
                    false
                }
                // `Wait::Native` and `Wait::HostRequest` are never interrupted
                // by `thread-signal` or scheduler wakes (E5.3 Row 3); parallel
                // owners never enter Baton's `ReadyQueue`.
                _ => false,
            },
            Some(Participant::Baton(_)) | None => match state.waits.get(&key) {
                Some(
                    Wait::Runnable
                    | Wait::ParallelActive
                    | Wait::ParallelSelect { .. }
                    | Wait::Native
                    | Wait::Exited
                    | Wait::HostRequest(_),
                )
                | None => false,
                Some(
                    prev @ (Wait::Join(_)
                    | Wait::Mutex(_)
                    | Wait::Condition(_)
                    | Wait::Select { .. }),
                ) => {
                    // LOW 5: clear a pending Main deadlock verdict ONLY on a
                    // real `Join | Mutex | Condition -> Runnable` transition,
                    // never on a no-op wake or `Select` wake.
                    if key == ThreadKey::Main {
                        let prev_kind = Self::main_wait_kind(prev);
                        state.main_deadlock.clear_on_real_wake(prev_kind);
                    }
                    Self::set_wait(state, key, Wait::Runnable);
                    Self::enqueue_ready(state, key);
                    if key == ThreadKey::Main && Self::main_excluded(state) {
                        false
                    } else {
                        Self::coalesce_request_locked(state)
                    }
                }
            },
        }
    }

    /// Whether any registered parallel owner is currently parked in
    /// `Wait::ParallelSelect`.
    pub(crate) fn has_parallel_select_locked(state: &ControlState) -> bool {
        state.participants.iter().any(|(key, participant)| {
            participant.is_parallel()
                && matches!(state.waits.get(key), Some(Wait::ParallelSelect { .. }))
        })
    }

    /// Earliest deadline among registered parallel owners parked in
    /// `Wait::ParallelSelect`, if any.
    pub(crate) fn earliest_parallel_select_locked(state: &ControlState) -> Option<Instant> {
        state
            .participants
            .iter()
            .filter_map(|(key, participant)| {
                participant.is_parallel().then_some(())?;
                match state.waits.get(key) {
                    Some(Wait::ParallelSelect { wait_end }) => Some(*wait_end),
                    _ => None,
                }
            })
            .min()
    }

    /// Wake strictly ONE parallel owner parked in `Wait::ParallelSelect`.
    fn wake_parallel_select_owner_locked(state: &mut ControlState, key: ThreadKey) -> bool {
        let Some(wake) = state
            .participants
            .get(&key)
            .and_then(Participant::as_parallel)
            .map(|p| p.wake.clone())
        else {
            return false;
        };
        if !matches!(state.waits.get(&key), Some(Wait::ParallelSelect { .. })) {
            return false;
        }
        Self::set_wait(state, key, Wait::ParallelActive);
        #[cfg(any(test, feature = "test-support"))]
        {
            *state.parallel_select_wake_counts.entry(key).or_insert(0) += 1;
        }
        wake.wake();
        true
    }

    /// Wake KEY if it is currently parked in either Baton `Wait::Select` or
    /// parallel `Wait::ParallelSelect`.
    fn wake_select_or_parallel_locked(state: &mut ControlState, key: ThreadKey) -> bool {
        match state.waits.get(&key) {
            Some(Wait::Select { .. }) => {
                Self::wake_locked(state, key);
                true
            }
            Some(Wait::ParallelSelect { .. }) => {
                Self::wake_parallel_select_owner_locked(state, key)
            }
            _ => false,
        }
    }

    /// Wake parallel owners parked in `Wait::ParallelSelect` whose deadline has
    /// elapsed. (Unconditional broadcast `wake_parallel_selects_locked(..., true)`
    /// is deleted in P2b; I/O readiness wakes strictly via `FdWaitTable`.)
    fn wake_parallel_selects_expired_locked(state: &mut ControlState, now: Instant) {
        let keys: Vec<ThreadKey> = state
            .participants
            .iter()
            .filter_map(|(&key, participant)| {
                participant.is_parallel().then_some(())?;
                match state.waits.get(&key) {
                    Some(Wait::ParallelSelect { wait_end }) if *wait_end <= now => Some(key),
                    _ => None,
                }
            })
            .collect();
        for key in keys {
            Self::wake_parallel_select_owner_locked(state, key);
        }
    }

    /// Move threads whose deadline passed into the ready queue, EARLIEST
    /// DEADLINE FIRST. The index is keyed by `(wait_end, ThreadKey)`, so the
    /// expired set comes out in exactly the order the independent per-thread
    /// timers would have produced; simultaneous deadlines keep `ThreadKey`
    /// order (the b262 pin).
    pub(crate) fn expire_deadlines(state: &mut ControlState, now: Instant) {
        while let Some(deadline) = state.waits.select_index.keys().next().copied() {
            if deadline.wait_end > now {
                break;
            }
            Self::wake_locked(state, deadline.key);
        }
        Self::wake_parallel_selects_expired_locked(state, now);
    }

    /// Wake selecting owners for a typed OS readiness batch (`SelectWakeActivity`)
    /// through the per-fd `FdWaitTable` sieve (`PARALLEL-IN-HOSTED-r6` §3.3).
    ///
    /// - Expired deadlines admit first in deadline order.
    /// - Each ready process fd wakes strictly its single `waiting_thread` (or at
    ///   most one eligible registered waiter).
    /// - Keyboard/notification readiness wakes strictly the terminal's
    ///   `FdKey::Keyboard` holder (or, when no keyboard waiter is registered and
    ///   no process fd fired, strictly one eligible process waiter).
    /// - Unregistered legacy Baton `Wait::Select` keys (e.g. direct scheduler
    ///   unit fixtures) still wake in `ThreadKey` order, while `Wait::ParallelSelect`
    ///   owners NEVER suffer unconditional broadcasts.
    /// Returns the list of ready process ids that had NO eligible waiter (and
    /// latched `ready_pending` + `scheduler_withheld`), so the caller can
    /// withhold their level-triggered read interest on the OS poller outside
    /// `Control.state` (Ruling 2: zero idle-scheduler busy-spin).
    #[must_use = "returned (pid, seq) pairs must be applied via withhold_processes_on_select outside Control.state"]
    pub(crate) fn wake_selects_for_activity(
        state: &mut ControlState,
        now: Instant,
        activity: &super::super::green_select::SelectWakeActivity,
    ) -> Vec<(u64, u64)> {
        use super::super::green_select::SelectWakeActivity;
        use super::fd_wait_table::FdKey;

        Self::expire_deadlines(state, now);
        let mut to_withhold: Vec<(u64, u64)> = Vec::new();
        match activity {
            SelectWakeActivity::None => {}
            SelectWakeActivity::Ready {
                processes,
                keyboard_or_notify,
                os_signal,
            } => {
                for &pid in processes {
                    let res = {
                        let waits = &state.waits;
                        let block_mode = &state.block_mode_fd_waiters;
                        state
                            .fd_wait_table
                            .notify_fd_ready_with(FdKey::Process(pid), |id| {
                                Self::waiter_parked_in_select(waits, block_mode, id)
                            })
                    };
                    for waiter in res.waiters_to_wake {
                        Self::wake_select_or_parallel_locked(state, ThreadKey::from_id(waiter));
                    }
                    if let Some(seq) = res.withhold_seq {
                        if let Some(slot) = to_withhold.iter_mut().find(|(p, _)| *p == pid) {
                            if seq > slot.1 {
                                slot.1 = seq;
                            }
                        } else {
                            to_withhold.push((pid, seq));
                        }
                    }
                }
                if *keyboard_or_notify {
                    let (kbd_waiters, absorbed_by_kbd) = {
                        let waits = &state.waits;
                        let block_mode = &state.block_mode_fd_waiters;
                        state.fd_wait_table.notify_keyboard_ready_with(|id| {
                            Self::waiter_parked_in_select(waits, block_mode, id)
                        })
                    };
                    if !kbd_waiters.is_empty() {
                        for waiter in kbd_waiters {
                            Self::wake_select_or_parallel_locked(state, ThreadKey::from_id(waiter));
                        }
                    } else if !absorbed_by_kbd && processes.is_empty() {
                        let waiter = {
                            let waits = &state.waits;
                            let block_mode = &state.block_mode_fd_waiters;
                            state.fd_wait_table.notify_single_process_waiter_with(|id| {
                                Self::waiter_parked_in_select(waits, block_mode, id)
                            })
                        };
                        if let Some(waiter) = waiter {
                            Self::wake_select_or_parallel_locked(state, ThreadKey::from_id(waiter));
                        }
                    }
                }
                if *os_signal {
                    // GNU `src/process.c:5629-5636` sets `child_signal_read_fd`
                    // in every thread's mask: wake any parked targeted process
                    // waiter (so `(accept-process-output p timeout)` observes
                    // stop/continue/exit immediately) plus a process waiter and
                    // Main if parked.
                    let (waiter, target_waiters) = {
                        let waits = &state.waits;
                        let block_mode = &state.block_mode_fd_waiters;
                        let one = state.fd_wait_table.notify_single_process_waiter_with(|id| {
                            Self::waiter_parked_in_select(waits, block_mode, id)
                        });
                        let targets = state.fd_wait_table.parked_target_waiter_ids(|id| {
                            Self::waiter_parked_in_select(waits, block_mode, id)
                        });
                        (one, targets)
                    };
                    if let Some(waiter) = waiter {
                        Self::wake_select_or_parallel_locked(state, ThreadKey::from_id(waiter));
                    }
                    for target_waiter in target_waiters {
                        Self::wake_select_or_parallel_locked(
                            state,
                            ThreadKey::from_id(target_waiter),
                        );
                    }
                    if matches!(state.waits.get(&ThreadKey::Main), Some(Wait::Select { .. })) {
                        Self::wake_locked(state, ThreadKey::Main);
                    }
                }
                let unregistered_baton: Vec<ThreadKey> = state
                    .waits
                    .select_keys
                    .iter()
                    .copied()
                    .filter(|k| !state.fd_wait_table.is_waiter_registered(k.id()))
                    .collect();
                for key in unregistered_baton {
                    Self::wake_locked(state, key);
                }
            }
            SelectWakeActivity::ControlWake => {
                // Targeted control nudges (`HostAttached`, `HostServiceReady`,
                // `MainMailboxReady`) wake ONLY the scheduler loop to service
                // control work — never broadcast-waking unrelated `FdWaitTable`
                // selectors.
            }
            SelectWakeActivity::Fallback => {
                // Ruling 7: wake ALL registered waiters (both Baton `Wait::Select`
                // and parallel `Wait::ParallelSelect`) on degraded/closure/error
                // fallback so no waiter sleeps until its ~365-day fallback deadline.
                for waiter in state.fd_wait_table.registered_waiter_ids() {
                    Self::wake_select_or_parallel_locked(state, ThreadKey::from_id(waiter));
                }
                let unregistered_baton: Vec<ThreadKey> = state
                    .waits
                    .select_keys
                    .iter()
                    .copied()
                    .filter(|k| !state.fd_wait_table.is_waiter_registered(k.id()))
                    .collect();
                for key in unregistered_baton {
                    Self::wake_locked(state, key);
                }
            }
        }
        to_withhold
    }

    /// Legacy Baton readiness helper retained for scheduler-index unit tests.
    /// Expires deadlines and wakes Baton `Wait::Select` keys; never broadcasts
    /// to parked `Wait::ParallelSelect` owners.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn wake_selects(state: &mut ControlState) {
        Self::wake_selects_at(state, Instant::now());
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn wake_selects_at(state: &mut ControlState, now: Instant) {
        Self::expire_deadlines(state, now);
        while let Some(key) = state.waits.select_keys.first().copied() {
            Self::wake_locked(state, key);
        }
    }

    pub(crate) fn pick_acquire(state: &mut ControlState) -> Option<NativeTurn> {
        while let Some(acquire) = state.pending_acquires.pop_front() {
            match acquire {
                NativeAcquire::Pump => {
                    if Self::pending_native(state) == NativeWork::Idle {
                        continue;
                    }
                    state
                        .physical
                        .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
                    return Some(NativeTurn::Pump);
                }
                NativeAcquire::Service(key) => {
                    let Some(metadata) = state.services.get_mut(&key) else {
                        continue;
                    };
                    match metadata.phase {
                        ServicePhase::Reacquiring => {
                            metadata.phase = ServicePhase::ServingAfterWait;
                            let tier = metadata.tier;
                            state
                                .physical
                                .insert(ThreadKey::Main, OwnerLocation::Serving(key));
                            return Some(NativeTurn::Service { key, tier });
                        }
                        ServicePhase::Reserved
                        | ServicePhase::Serving
                        | ServicePhase::PendingNative
                        | ServicePhase::RealWait
                        | ServicePhase::ModalRealWait
                        | ServicePhase::ServingAfterWait
                        | ServicePhase::Continuing(_)
                        | ServicePhase::Resuming(_)
                        | ServicePhase::Ended(_) => {}
                    }
                }
            }
        }
        None
    }

    /// Single shared eligibility predicate for dispatching a `Reserved`
    /// `MainJob`. Used identically by `pick_reserved_service`,
    /// `choose_native_metadata`, `queued_native_work`, and
    /// `queued_native_pump_work`.
    ///
    /// A `MainJob` requires main to unwind out of its receive loop and restore
    /// its Lisp owner in `green_park_impl`, so it must not dispatch while
    /// main's OS stack is occupied by an in-flight `NativeHost` turn or modal
    /// native wait (`Serving`, `ServingAfterWait`, `ModalRealWait`,
    /// `Reacquiring`), or while another `MainJob` is already in flight.
    ///
    /// Non-stack-pinning `NativeHost` phases (`Continuing`, `PendingNative`,
    /// pump `RealWait`, `Resuming`, `Ended`, `Reserved`) do NOT hold main's OS
    /// stack: main is in `green_park_impl` (`Receiving` / `NativeDriving`) and
    /// can safely restore, run the `MainJob`, and return — closing both
    /// cross-thread owner-step cycles (F2) and pending-op starvation (F3) as
    /// one class.
    ///
    /// N6 design decision: nesting a worker's `MainJob` inside main's own
    /// non-stack-pinning `NativeHost` call (`PendingNative`, pump `RealWait`,
    /// `Continuing`, `Resuming`) is explicitly intended. Refusing `MainJob`
    /// during main's own `Continuing` owner step would reintroduce F2 deadlock
    /// (main's owner step joining a worker requesting a `MainJob`), and
    /// refusing during main's own `PendingNative`/pump `RealWait` would starve
    /// workers behind slow external host waits (F3). Normal completion is
    /// protected by `choose_native_metadata`'s `local_native` guard and
    /// `pick_service` ordering (`Pump` before `Resume`); abort paths cancel
    /// any unfinished local call via `abort_pending_owner_resume` (N1).
    fn main_job_dispatch_eligible(state: &ControlState) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if state.defer_main_job_until_queued > 0 {
            return false;
        }
        !state.services.values().any(|metadata| match metadata.kind {
            ServiceKind::NativeHost => matches!(
                metadata.phase,
                ServicePhase::Serving
                    | ServicePhase::ServingAfterWait
                    | ServicePhase::ModalRealWait
                    | ServicePhase::Reacquiring
            ),
            ServiceKind::MainJob => metadata.phase != ServicePhase::Reserved,
        })
    }

    pub(crate) fn pick_reserved_service(state: &mut ControlState) -> Option<NativeTurn> {
        Self::pick_reserved_service_with_filter(state, Self::main_job_dispatch_eligible(state))
    }

    fn pick_reserved_native_service(state: &mut ControlState) -> Option<NativeTurn> {
        Self::pick_reserved_service_with_filter(state, false)
    }

    fn pick_reserved_service_with_filter(
        state: &mut ControlState,
        allow_main_job: bool,
    ) -> Option<NativeTurn> {
        let mut deferred_main_jobs = Vec::new();
        let mut chosen = None;
        while let Some(key) = state.pending_services.pop_front() {
            let Some(metadata) = state.services.get_mut(&key) else {
                continue;
            };
            match metadata.phase {
                ServicePhase::Reserved => {
                    if !allow_main_job && metadata.kind == ServiceKind::MainJob {
                        deferred_main_jobs.push(key);
                        continue;
                    }
                    metadata.phase = ServicePhase::Serving;
                    let kind = metadata.kind;
                    let tier = metadata.tier;
                    state
                        .physical
                        .insert(ThreadKey::Main, OwnerLocation::Serving(key));
                    chosen = Some(match kind {
                        ServiceKind::NativeHost => NativeTurn::Service { key, tier },
                        ServiceKind::MainJob => NativeTurn::MainJob { key, tier },
                    });
                    break;
                }
                ServicePhase::Resuming(eligibility) => {
                    if Self::continuation_progress(&state.waits, metadata)
                        == ContinuationProgress::OwnerEnded
                    {
                        // Preserve the exact phase until actual native cleanup
                        // consumes it. Never send an owner wake to an ended stack.
                        state
                            .physical
                            .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
                        chosen = Some(NativeTurn::Pump);
                        break;
                    }
                    metadata.phase = match eligibility {
                        ContinuationEligibility::Reserved => ServicePhase::Serving,
                        ContinuationEligibility::Released => ServicePhase::ServingAfterWait,
                    };
                    state
                        .physical
                        .insert(ThreadKey::Main, OwnerLocation::Serving(key));
                    chosen = Some(NativeTurn::Continuation(key));
                    break;
                }
                ServicePhase::Ended(_) => {
                    state
                        .physical
                        .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
                    chosen = Some(NativeTurn::Pump);
                    break;
                }
                ServicePhase::Serving
                | ServicePhase::Continuing(_)
                | ServicePhase::PendingNative
                | ServicePhase::RealWait
                | ServicePhase::ModalRealWait
                | ServicePhase::Reacquiring
                | ServicePhase::ServingAfterWait => {}
            }
        }
        for key in deferred_main_jobs.into_iter().rev() {
            state.pending_services.push_front(key);
        }
        chosen
    }

    fn pick_pending_main_job(state: &mut ControlState) -> Option<(HostRequestKey, ServiceTier)> {
        let pos = state.pending_services.iter().position(|key| {
            state.services.get(key).is_some_and(|metadata| {
                metadata.kind == ServiceKind::MainJob && metadata.phase == ServicePhase::Reserved
            })
        })?;
        let key = state.pending_services.remove(pos)?;
        let metadata = state.services.get_mut(&key)?;
        metadata.phase = ServicePhase::Serving;
        let tier = metadata.tier;
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Serving(key));
        Some((key, tier))
    }

    fn pick_queued_native_service(state: &mut ControlState) -> Option<NativeTurn> {
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Receiving) {
            return None;
        }
        Self::pick_acquire(state).or_else(|| Self::pick_reserved_native_service(state))
    }

    pub(crate) fn continuation_progress(
        waits: &BTreeMap<ThreadKey, Wait>,
        metadata: &ServiceMetadata,
    ) -> ContinuationProgress {
        match metadata.phase {
            ServicePhase::Ended(_) => ContinuationProgress::OwnerEnded,
            ServicePhase::Continuing(_) | ServicePhase::Resuming(_) => {
                match waits.get(&metadata.requester) {
                    Some(Wait::Exited) => ContinuationProgress::OwnerEnded,
                    Some(
                        Wait::Runnable
                        | Wait::ParallelActive
                        | Wait::ParallelSelect { .. }
                        | Wait::Native
                        | Wait::Join(_)
                        | Wait::Mutex(_)
                        | Wait::Condition(_)
                        | Wait::Select { .. }
                        | Wait::HostRequest(_),
                    )
                    | None => ContinuationProgress::AwaitingOwner,
                }
            }
            ServicePhase::Reserved
            | ServicePhase::Serving
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring
            | ServicePhase::ServingAfterWait => ContinuationProgress::NotContinuing,
        }
    }

    pub(crate) fn pending_native(state: &ControlState) -> NativeWork {
        if state.services.values().any(|metadata| {
            matches!(
                metadata.phase,
                ServicePhase::PendingNative | ServicePhase::RealWait
            ) || Self::continuation_progress(&state.waits, metadata)
                == ContinuationProgress::OwnerEnded
        }) {
            NativeWork::Ready
        } else {
            NativeWork::Idle
        }
    }

    /// Whether a modal `release_service` (`receive_native`) wait is still
    /// live on main's OS stack (distinct from pump-driven `pending_native`).
    fn has_modal_native_wait(state: &ControlState) -> bool {
        state
            .services
            .values()
            .any(|metadata| metadata.phase == ServicePhase::ModalRealWait)
    }

    pub(crate) fn pick_queued_service(state: &mut ControlState) -> Option<NativeTurn> {
        if state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::Receiving) {
            return None;
        }
        Self::pick_acquire(state).or_else(|| Self::pick_reserved_service(state))
    }

    /// Native acquire/service turns never complete main's semantic Wait.
    pub(crate) fn pick_service(state: &mut ControlState) -> Option<NativeTurn> {
        if let Some(turn) = Self::pick_queued_service(state) {
            return Some(turn);
        }
        if state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Receiving)
            && Self::pending_native(state) == NativeWork::Ready
        {
            // Pending native work remains a progress source even when no Lisp
            // owner is runnable. Reenter only the driver, never main's Lisp.
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
            return Some(NativeTurn::Pump);
        }
        None
    }

    #[inline(always)]
    pub(crate) fn queued_native_work(state: &ControlState) -> NativeWork {
        // Fast path (Step 11 P3 M6 + Green20): inline the empty-queue check
        // and keep the non-empty scan out-of-line so empty unlocks/checks
        // never pay the slow-path prologue.
        if state.pending_acquires.is_empty() && state.pending_services.is_empty() {
            return NativeWork::Idle;
        }
        Self::queued_native_work_nonempty(state)
    }

    #[cold]
    #[inline(never)]
    fn queued_native_work_nonempty(state: &ControlState) -> NativeWork {
        let main_job_eligible = Self::main_job_dispatch_eligible(state);
        if state.pending_acquires.iter().any(|acquire| match acquire {
            NativeAcquire::Pump => Self::pending_native(state) == NativeWork::Ready,
            NativeAcquire::Service(key) => state
                .services
                .get(key)
                .is_some_and(|metadata| metadata.phase == ServicePhase::Reacquiring),
        }) || state.pending_services.iter().any(|key| {
            state
                .services
                .get(key)
                .is_some_and(|metadata| match metadata.phase {
                    ServicePhase::Reserved => {
                        metadata.kind == ServiceKind::NativeHost || main_job_eligible
                    }
                    ServicePhase::Resuming(_) | ServicePhase::Ended(_) => true,
                    ServicePhase::Serving
                    | ServicePhase::PendingNative
                    | ServicePhase::RealWait
                    | ServicePhase::ModalRealWait
                    | ServicePhase::Reacquiring
                    | ServicePhase::ServingAfterWait
                    | ServicePhase::Continuing(_) => false,
                })
        }) {
            NativeWork::Ready
        } else {
            NativeWork::Idle
        }
    }

    pub(crate) fn service_ready(state: &ControlState) -> bool {
        state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Receiving)
            && Self::queued_native_work(state) == NativeWork::Ready
    }

    fn queued_native_pump_work(state: &ControlState) -> NativeWork {
        Self::queued_native_work(state)
    }

    pub(crate) fn native_wake(turn: NativeTurn, baton: TurnRight) -> Wake {
        match turn {
            NativeTurn::Service { key, tier } => Wake::ServiceTurn { key, tier, baton },
            NativeTurn::Continuation(key) => Wake::ContinuationTurn { key, baton },
            NativeTurn::Pump => Wake::NativePump { baton },
            NativeTurn::MainJob { key, tier } => Wake::MainJob { key, tier, baton },
        }
    }

    pub(crate) fn wake_for(next: NextOwner, baton: TurnRight) -> (ThreadKey, Wake) {
        match next {
            NextOwner::Resume(key) => (key, Wake::Resume(baton)),
            NextOwner::Native(turn) => (ThreadKey::Main, Self::native_wake(turn, baton)),
        }
    }

    pub(crate) fn intercept_ready(state: &mut ControlState, me: ThreadKey) -> Option<NativeTurn> {
        if me == ThreadKey::Main {
            state.physical.insert(me, OwnerLocation::Receiving);
        }
        // A pending-only driver is a scheduling fallback, not authority to
        // intercept a terminal's direct return to its reserved requester.
        if let Some(turn) = Self::pick_queued_service(state) {
            if me != ThreadKey::Main {
                state.physical.insert(me, OwnerLocation::Receiving);
                if state.waits.get(&me) == Some(&Wait::Runnable) {
                    // Its selected turn was already removed from FIFO. A
                    // native-only interception must not forfeit that turn.
                    Self::enqueue_ready_front(state, me);
                }
            }
            Some(turn)
        } else {
            state.physical.insert(me, OwnerLocation::Running);
            None
        }
    }

    /// A Resume may already be in flight when main announces its native
    /// acquire. Run that service first, before restoring any Context/JIT state.
    /// The loop holds scheduler metadata only while forwarding the Baton.
    pub(crate) fn intercept_acquire(
        &self,
        me: ThreadKey,
        mut wake: Wake,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Wake {
        loop {
            match wake {
                Wake::ServiceTurn { key, tier, baton } => {
                    return Wake::ServiceTurn { key, tier, baton };
                }
                Wake::NativePump { baton } => return Wake::NativePump { baton },
                Wake::OwnerStep { key, baton } => return Wake::OwnerStep { key, baton },
                Wake::ContinuationTurn { key, baton } => {
                    return Wake::ContinuationTurn { key, baton };
                }
                Wake::MainJob { key, tier, baton } => {
                    return Wake::MainJob { key, tier, baton };
                }
                Wake::Resume(baton) => {
                    let key = Self::intercept_ready(&mut self.state(), me);
                    match key {
                        None => return Wake::Resume(baton),
                        Some(turn) if me == ThreadKey::Main => {
                            return Self::native_wake(turn, baton);
                        }
                        Some(turn) => {
                            self.send_wake(ThreadKey::Main, Self::native_wake(turn, baton));
                            wake = self.recv_wake(receiver, "intercept_acquire");
                            wake.baton().enter();
                        }
                    }
                }
            }
        }
    }

    /// Linearly surrender Green's unique `TurnRight::Solo(Baton)` so the caller
    /// can escrow the `Baton` in a parallel era (QD1). Refused if the runtime
    /// is closing, an era is already open, or `Solo` was already surrendered.
    pub(crate) fn surrender_solo_for_era(
        &self,
        right: TurnRight,
    ) -> Result<Baton, (TurnRight, EraOpenError)> {
        let mut state = self.state();
        if state.closing {
            return Err((right, EraOpenError::Closing));
        }
        match state.era.get() {
            EraState::SoloActive => {}
            EraState::SoloSurrendered => return Err((right, EraOpenError::AlreadySurrendered)),
            EraState::EraOpen(_) => return Err((right, EraOpenError::AlreadyOpen)),
        }
        let baton = match right.into_solo() {
            Ok(baton) => baton,
            Err(right) => return Err((right, EraOpenError::AlreadyOpen)),
        };
        state.install_era(EraState::SoloSurrendered);
        Ok(baton)
    }

    /// Restore a previously surrendered `Baton` back into Green if era
    /// admission fails before [`Control::open_era`].
    pub(crate) fn restore_surrendered_solo(&self, baton: Baton) -> Result<TurnRight, Baton> {
        let mut state = self.state();
        if !matches!(state.era.get(), EraState::SoloSurrendered) {
            return Err(baton);
        }
        state.install_era(EraState::SoloActive);
        Ok(TurnRight::Solo(baton))
    }

    /// Open a parallel era on this `Control` (QD1 guard).
    ///
    /// Refused with [`EraOpenError::SoloBatonHeld`] if Green has not linearly
    /// surrendered its unique `TurnRight::Solo(Baton)` via
    /// [`Control::surrender_solo_for_era`].
    pub(crate) fn open_era(
        &self,
        world: EraWorldHandle,
        port: GroupPort,
    ) -> Result<(), (EraWorldHandle, GroupPort, EraOpenError)> {
        let mut state = self.state();
        if state.closing {
            return Err((world, port, EraOpenError::Closing));
        }
        match state.era.get() {
            EraState::SoloActive => return Err((world, port, EraOpenError::SoloBatonHeld)),
            EraState::EraOpen(_) => return Err((world, port, EraOpenError::AlreadyOpen)),
            EraState::SoloSurrendered => {}
        }
        let waiter = port.waiter_handle();
        let requester = port.request_sender();
        if self.era_waiter_fast.set(Arc::clone(&waiter)).is_err() {
            self.era_waiter_reused
                .store(true, std::sync::atomic::Ordering::Release);
        }
        state.install_era(EraState::EraOpen(era_turn::idle_era_link(
            world,
            waiter,
            Some(requester),
            Some(port),
        )));
        Ok(())
    }

    /// Lock-free clone of the open era's `RingWaiter` handle for Main's `nmjit`
    /// safepoint poll (`S1`) and for each parallel owner's park count
    /// (`ChannelPort::with_park_waiter`), falling back to `self.state()` only
    /// after era reuse.
    pub(crate) fn era_ring_waiter_handle(&self) -> Option<Arc<RingWaiter>> {
        if !self
            .era_waiter_reused
            .load(std::sync::atomic::Ordering::Acquire)
            && let Some(waiter) = self.era_waiter_fast.get()
        {
            return Some(Arc::clone(waiter));
        }
        let state = self.state();
        match state.era.get() {
            EraState::EraOpen(era) => Some(Arc::clone(&era.waiter)),
            EraState::SoloActive | EraState::SoloSurrendered => None,
        }
    }

    /// Clone lock-free handles to the open era's `RingWaiter`, `idle_epoch`,
    /// and live parallel-participant count for `BetweenCommands` (E7-P.2 Q-A/Q-B).
    pub(crate) fn era_between_commands_handles(
        &self,
    ) -> Option<(
        Arc<RingWaiter>,
        Arc<std::sync::atomic::AtomicU64>,
        Arc<std::sync::atomic::AtomicUsize>,
    )> {
        let state = self.state();
        match state.era.get() {
            EraState::EraOpen(era) => Some((
                Arc::clone(&era.waiter),
                Arc::clone(&era.idle_epoch),
                Arc::clone(&self.parallel_count),
            )),
            EraState::SoloActive | EraState::SoloSurrendered => None,
        }
    }

    /// Acquire the Baton group's initial `WorldTurn` right after [`Self::open_era`].
    pub(crate) fn acquire_initial_era_turn(&self) -> Result<TurnRight, PortRefusal> {
        let (requester, port) = {
            let mut state = self.state();
            let prepared = {
                let Some(era) = state.era.link_mut() else {
                    return Err(PortRefusal::Poisoned);
                };
                if era.turn.get() != GroupTurn::Idle {
                    return Err(PortRefusal::Retry);
                }
                let Some(requester) = era.requester.clone() else {
                    return Err(PortRefusal::Poisoned);
                };
                let Some(port) = era.port.take() else {
                    return Err(PortRefusal::Retry);
                };
                (requester, port)
            };
            state.set_era_turn(GroupTurn::Requested);
            prepared
        };
        if let Err(err) = requester.request_tail() {
            let mut state = self.state();
            if matches!(state.era.get(), EraState::EraOpen(_)) {
                if let Some(era) = state.era.link_mut() {
                    era.port = Some(port);
                }
                state.set_era_turn(GroupTurn::Idle);
            }
            return Err(err);
        }
        self.await_era_world_with_port(port)
    }

    /// End a held Baton-group era interval (`GroupTurn::Holding -> GroupTurn::Idle`).
    ///
    /// Ordering proof (mutex release/acquire + `mpsc` per-channel FIFO):
    /// - Taking `state: &mut ControlState` requires `Control.state` to be held
    ///   by construction.
    /// - [`Self::give_back_era_turn`] calls [`WorldLend::give_back`]
    ///   (`keeper_driver.rs:660-666`), which sends `KeeperMsg::WorldReturn`
    ///   into the same unbounded `mpsc::Sender<KeeperMsg>` that
    ///   [`GroupRequestSender::request_tail`] (`keeper_driver.rs:693-697`) uses
    ///   for `KeeperMsg::BatonRequest`, without taking any locks.
    /// - `KeeperMsg::BatonRequest` is only enqueued from
    ///   [`Self::coalesce_request_locked`], whose callers hold `Control.state`
    ///   and require `era.turn.get() == GroupTurn::Idle`.
    /// - Enqueuing `WorldReturn` FIRST and storing `GroupTurn::Idle` SECOND
    ///   under `Control.state` guarantees that no peer can observe
    ///   `GroupTurn::Idle` and enqueue `BatonRequest` ahead of `WorldReturn`
    ///   (which would otherwise poison `Driver::await_world` with
    ///   `Breach::GroupUnexpected`).
    ///
    /// This helper and [`Self::release_group_turn_to_idle_as`] are the sole
    /// `Holding -> Idle` transition sites on `Control`.
    fn release_group_turn_to_idle(state: &mut ControlState, right: TurnRight) {
        Self::release_group_turn_to_idle_as(state, right, GroupGiveBack::Done);
    }

    /// [`Self::release_group_turn_to_idle`], saying why the interval ended.
    fn release_group_turn_to_idle_as(
        state: &mut ControlState,
        right: TurnRight,
        how: GroupGiveBack,
    ) {
        debug_assert!(
            matches!(state.era.get(), EraState::EraOpen(era) if era.turn.get() == GroupTurn::Holding),
            "release_group_turn_to_idle requires EraOpen(GroupTurn::Holding), got {:?}",
            match state.era.get() {
                EraState::SoloActive | EraState::SoloSurrendered => None,
                EraState::EraOpen(era) => Some(era.turn.get()),
            }
        );
        Self::give_back_era_turn_as(right, how);
        state.set_era_turn(GroupTurn::Idle);
    }

    /// End the group's final active interval (`Holding -> Idle`) before
    /// leaving the era.
    pub(crate) fn release_era_turn_to_idle(&self, right: TurnRight) {
        let mut state = self.state();
        Self::release_group_turn_to_idle(&mut state, right);
    }

    /// Remove the `GroupPort` (and drop the cloned inbox request sender) from
    /// an idle open era so the caller can invoke `GroupPort::exit()` and allow
    /// the keeper's `Driver::run()` to observe channel disconnect and drain.
    pub(crate) fn take_era_port_for_exit(&self) -> Option<GroupPort> {
        let mut state = self.state();
        let Some(era) = state.era.link_mut() else {
            return None;
        };
        era.requester = None;
        era.port.take()
    }

    /// Close the active parallel era, restoring the keeper's escrowed `Baton`
    /// back into Green as `TurnRight::Solo(Baton)`.
    ///
    /// Enforces `E6-P4-I2(b)` (exit-gated `close_era`): refuses with
    /// [`EraCloseError::LiveOwnersRemaining`] while any `Participant::Parallel`
    /// owner remains registered on `Control`.
    pub(crate) fn close_era(
        &self,
        baton: Baton,
    ) -> Result<(TurnRight, EraWorldHandle, Option<GroupPort>), (Baton, EraCloseError)> {
        let mut state = self.state();
        if !matches!(state.era.get(), EraState::EraOpen(_)) {
            return Err((baton, EraCloseError::NotOpen));
        }
        if state.parallel_participant_count() > 0 {
            return Err((baton, EraCloseError::LiveOwnersRemaining));
        }
        let EraState::EraOpen(link) = state.install_era(EraState::SoloActive) else {
            unreachable!("checked EraOpen above");
        };
        // Retire the fast-path `OnceLock<Arc<RingWaiter>>` slot so
        // `era_ring_waiter_raised_fast()` cannot observe a closed era's stale
        // waiter.
        self.era_waiter_reused
            .store(true, std::sync::atomic::Ordering::Release);
        Ok((TurnRight::Solo(baton), link.world, link.port))
    }

    /// Whether a parallel era is currently open on this `Control`.
    #[cfg(test)]
    pub(crate) fn era_is_open(&self) -> bool {
        matches!(self.state().era.get(), EraState::EraOpen(_))
    }

    /// Clone the open era's inert [`EraWorldHandle`] (used when enrolling a
    /// newly admitted opt-in parallel owner into an already-open era, E6-P.4).
    pub(crate) fn try_clone_era_world_handle(&self) -> Option<EraWorldHandle> {
        let state = self.state();
        match state.era.get() {
            EraState::EraOpen(era) => era.world.try_clone().ok(),
            EraState::SoloActive | EraState::SoloSurrendered => None,
        }
    }

    /// Whether this `Control` is back in `EraState::SoloActive`.
    #[cfg(test)]
    pub(crate) fn era_state_is_solo_active(&self) -> bool {
        matches!(self.state().era.get(), EraState::SoloActive)
    }

    /// Count of admitted `Participant::Parallel` owners that have not yet
    /// retired from `Control` (`E6-P4-I2(b)`).
    pub(crate) fn live_parallel_participant_count(&self) -> usize {
        self.state().parallel_participant_count()
    }

    /// Wait up to `timeout` until every admitted `Participant::Parallel` owner
    /// has retired from `Control` (`E6-P4-I2(b)` exit-gated `close_era`).
    pub(crate) fn wait_all_parallel_participants_exited(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state();
        while state.parallel_participant_count() > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            state = self.wait_metadata_changed_timeout(state, remaining);
        }
        true
    }

    /// Return a held `TurnRight::Era` back to the keeper (Case i / Case ii).
    /// Alloc regions must be closed, parked roots published, World carriers
    /// `CarriedHolder::Stowed`, and carrier TLS parked before calling (Nit 6).
    fn give_back_era_turn(right: TurnRight) {
        Self::give_back_era_turn_as(right, GroupGiveBack::Done);
    }

    /// [`Self::give_back_era_turn`], saying why the interval ended.
    fn give_back_era_turn_as(right: TurnRight, how: GroupGiveBack) {
        let era = match right.into_era() {
            Ok(era) => era,
            Err(_) => {
                debug_assert!(
                    false,
                    "QD1 violation: non-Era TurnRight passed to give_back_era_turn"
                );
                std::process::abort();
            }
        };
        let (turn, lend, _world, stowed) = era.into_parts_with_stowed();
        let proof = stowed.expect(
            "Nit 6 violation: EraTurnRight must carry StowedForReturn before returning to keeper",
        );
        lend.give_back_as(WorldReturned::from_stowed_seat(turn, proof), how);
    }

    /// Synchronous collection inside an open parallel era (L6.7b b4.4 / b5 QB3):
    /// keeps `EraLink.turn` in [`GroupTurn::Collecting`] (NOT `Idle`) while
    /// `Control.state` is unlocked across `GroupPort::collect`, so concurrently
    /// woken sibling Baton threads join the FIFO and never emit a duplicate
    /// `BatonRequest` (`Identity` refusal).
    pub(crate) fn collect_era_interval(
        &self,
        lend: WorldLend,
        returned: WorldReturned,
        reply: Option<mpsc::SyncSender<Result<CollectionReport, CollectRefusal>>>,
    ) -> Result<(WorldTurn, NonZeroU64, WorldLend), PortRefusal> {
        let mut port = {
            let mut state = self.state();
            let port = {
                let Some(era) = state.era.link_mut() else {
                    return Err(PortRefusal::Poisoned);
                };
                if era.turn.get() != GroupTurn::Holding {
                    return Err(PortRefusal::Retry);
                }
                let Some(port) = era.port.take() else {
                    return Err(PortRefusal::Retry);
                };
                port
            };
            state.set_era_turn(GroupTurn::Collecting);
            port
        };
        let result = port.collect(lend, returned, reply);
        let mut state = self.state();
        {
            let Some(era) = state.era.link_mut() else {
                std::process::abort();
            };
            debug_assert!(
                era.port.is_none(),
                "GroupPort duplicated while collecting in open era"
            );
            era.port = Some(port);
        }
        state.set_era_turn(if result.is_ok() {
            GroupTurn::Holding
        } else {
            GroupTurn::Idle
        });
        result
    }

    /// Coalesced re-request on wake (L6.7b r1 §3): if an era is open and
    /// `GroupTurn` is `Idle`, send ONE `BatonRequest` at the ring tail and
    /// transition `Idle -> Requested` only if the send succeeds (NIT-1). Later
    /// wakes only join the FIFO.
    fn coalesce_request_locked(state: &mut ControlState) -> bool {
        let sent = {
            let EraState::EraOpen(era) = state.era.get() else {
                return false;
            };
            if era.turn.get() != GroupTurn::Idle {
                return false;
            }
            match &era.requester {
                Some(requester) => requester.request_tail().is_ok(),
                None => false,
            }
        };
        if sent {
            // Same store as every other turn change, so the parked-set signal
            // and the condvar notify cannot be skipped on `Idle -> Requested`.
            state.set_era_turn(GroupTurn::Requested);
        }
        sent
    }

    /// Number of `Wait::Runnable` threads currently eligible to run, excluding
    /// `ThreadKey::Main` while `Self::main_excluded(state)` is true (HIGH-2a).
    pub(super) fn eligible_runnable_count(state: &ControlState) -> usize {
        let excluded_main = usize::from(
            Self::main_excluded(state)
                && state.waits.get(&ThreadKey::Main) == Some(&Wait::Runnable),
        );
        state.waits.runnable_count().saturating_sub(excluded_main)
    }

    /// Non-blocking check for whether any Baton owner or native service turn is
    /// immediately eligible to run right now (after polling non-blocking select
    /// readiness and expiring elapsed deadlines).
    pub(super) fn has_eligible_owner_now(
        &self,
        state: &mut ControlState,
    ) -> (bool, Vec<(u64, u64)>) {
        let mut to_withhold = Vec::new();
        if (state.waits.select_len() > 0 || Self::has_parallel_select_locked(state))
            && let Some(Some(select)) = self.select.get()
        {
            let activity = crate::emacs_core::eval::process_hooks::select_poll_now(*select);
            if activity.has_activity() {
                to_withhold = Self::wake_selects_for_activity(state, Instant::now(), &activity);
            }
        }
        Self::expire_deadlines(state, Instant::now());
        let main_receiving =
            state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Receiving);
        let service_eligible = main_receiving
            && (Self::queued_native_work(state) == NativeWork::Ready
                || Self::pending_native(state) == NativeWork::Ready);
        (
            service_eligible || Self::eligible_runnable_count(state) > 0,
            to_withhold,
        )
    }

    #[cfg(test)]
    pub(crate) fn mark_main_native_released_for_test(&self, wait: Wait) {
        let mut state = self.state();
        Self::set_wait(&mut state, ThreadKey::Main, wait);
        if wait == Wait::Runnable {
            Self::enqueue_ready(&mut state, ThreadKey::Main);
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
    }

    #[cfg(test)]
    pub(crate) fn eligible_runnable_count_for_test(&self) -> usize {
        Self::eligible_runnable_count(&self.state())
    }

    /// Claim the `GroupPort` receiver if `GroupTurn::Requested` and no other
    /// Baton thread is currently blocked in `await_world()`.
    fn take_era_port_if_requested(state: &mut ControlState) -> Option<GroupPort> {
        let Some(era) = state.era.link_mut() else {
            return None;
        };
        if era.turn.get() == GroupTurn::Requested {
            era.port.take()
        } else {
            None
        }
    }

    /// Above nextest's 600s slow-timeout, so a live harness still kills first.
    /// An orphaned test process, whose parent is already gone, panics here
    /// instead of parking for days. Production waits stay unbounded.
    #[cfg(test)]
    const TEST_WAKE_DEADLINE: Duration = Duration::from_secs(700);

    /// Receive one `Wake`. Tests panic with scheduler state if nothing
    /// arrives before [`Self::TEST_WAKE_DEADLINE`]. Production blocks until a
    /// wake or a disconnect, and abort on disconnect is unchanged.
    fn recv_wake(&self, receiver: &mpsc::Receiver<Wake>, site: &'static str) -> Wake {
        #[cfg(test)]
        match receiver.recv_timeout(Self::TEST_WAKE_DEADLINE) {
            Ok(wake) => wake,
            Err(mpsc::RecvTimeoutError::Timeout) => self.panic_wake_deadline(site),
            Err(mpsc::RecvTimeoutError::Disconnected) => std::process::abort(),
        }
        #[cfg(not(test))]
        {
            let _ = site;
            match receiver.recv() {
                Ok(wake) => wake,
                Err(_) => std::process::abort(),
            }
        }
    }

    fn recv_wake_and_enter(&self, receiver: &mpsc::Receiver<Wake>) -> Wake {
        let wake = self.recv_wake(receiver, "recv_wake_and_enter");
        wake.baton().enter();
        wake
    }

    #[cfg(test)]
    fn panic_wake_deadline(&self, site: &'static str) -> ! {
        let state = self.state();
        let era = match state.era.get() {
            EraState::EraOpen(era) => format!("{:?}", era.turn.get()),
            EraState::SoloActive => "SoloActive".to_string(),
            EraState::SoloSurrendered => "SoloSurrendered".to_string(),
        };
        let waits: Vec<String> = state
            .waits
            .by_key
            .iter()
            .map(|(key, wait)| format!("{key:?}={wait:?}"))
            .collect();
        let physical: Vec<String> = state
            .physical
            .iter()
            .map(|(key, location)| format!("{key:?}={location:?}"))
            .collect();
        panic!(
            "wake deadline exceeded at {site} after {}s: era={era} deadlock_epoch={} waits=[{}] physical=[{}]",
            Self::TEST_WAKE_DEADLINE.as_secs(),
            state.deadlock_epoch,
            waits.join(", "),
            physical.join(", "),
        );
    }

    /// Block in `GroupPort::await_world()` without holding `Control.state`,
    /// then reinstall the port, set `GroupTurn::Holding`, and build
    /// `TurnRight::Era`.
    fn await_era_world_with_port(&self, mut port: GroupPort) -> Result<TurnRight, PortRefusal> {
        let result = port.await_world();
        let mut state = self.state();
        let world = {
            let Some(era) = state.era.link_mut() else {
                std::process::abort();
            };
            debug_assert!(
                era.port.is_none(),
                "GroupPort duplicated while awaiting World"
            );
            era.port = Some(port);
            era.world
                .try_clone()
                .expect("era WorldHandle retains facade epoch while era is open")
        };
        match result {
            Ok((turn, _epoch, lend)) => {
                state.set_era_turn(GroupTurn::Holding);
                let proof = prove_lent_world_stowed(&turn, &world);
                let mut right = match TurnRight::from_era(turn, lend, world) {
                    Ok(right) => right,
                    Err(_) => std::process::abort(),
                };
                right.set_stowed_for_return(proof);
                Ok(right)
            }
            Err(refusal) => {
                state.set_era_turn(GroupTurn::Idle);
                Err(refusal)
            }
        }
    }

    /// Reacquire path for `NativeRelease::EraIdle` (and `Transferred` when a
    /// wake transitioned `Idle -> Requested` and left `port` unclaimed).
    fn reacquire_era_wake(
        &self,
        me: ThreadKey,
        port: Option<GroupPort>,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Wake {
        let Some(port) = port else {
            self.notify_select();
            return self.recv_wake_and_enter(receiver);
        };
        let baton = match self.await_era_world_with_port(port) {
            Ok(right) => right,
            Err(_) => std::process::abort(),
        };
        let next = {
            let mut state = self.state();
            if let Some(turn) = Self::pick_service(&mut state) {
                Some(NextOwner::Native(turn))
            } else {
                match Self::pick(&mut state) {
                    Some((key, None)) => Some(NextOwner::Resume(key)),
                    Some((_, Some(_))) | None => None,
                }
            }
        };
        let Some(next) = next else {
            std::process::abort();
        };
        let (target, wake) = Self::wake_for(next, baton);
        if target == me {
            if matches!(&wake, Wake::Resume(_)) {
                let mut state = self.state();
                Self::set_wait(&mut state, me, Wait::Runnable);
                state.physical.insert(me, OwnerLocation::Running);
            }
            wake.baton().enter();
            return wake;
        }
        self.send_wake(target, wake);
        self.recv_wake_and_enter(receiver)
    }

    /// Whether every registered `Participant::Parallel` is currently parked in
    /// a deadlock wait (`Wait::Join | Wait::Mutex | Wait::Condition`) with no
    /// pending `OwnerWake` (E5.3 D8, Q2a). Returns `true` vacuously when no
    /// parallel participants are registered (Baton-only worlds).
    pub(super) fn all_parallel_deadlock_parked_locked(state: &ControlState) -> bool {
        state
            .participants
            .iter()
            .all(|(key, participant)| match participant {
                Participant::Baton(_) => true,
                Participant::Parallel(parallel) => {
                    !parallel.wake.is_pending()
                        && matches!(
                            state.waits.get(key),
                            Some(Wait::Join(_) | Wait::Mutex(_) | Wait::Condition(_))
                        )
                }
            })
    }

    /// Whether no Baton participant can currently make progress (E5.3 D8 / QD2).
    pub(super) fn no_baton_progress_locked(state: &ControlState) -> bool {
        Self::eligible_runnable_count(state) == 0
            && Self::queued_native_work(state) != NativeWork::Ready
            && state.waits.select_len() == 0
            && state.physical.get(&ThreadKey::Main) != Some(&OwnerLocation::NativeReleased)
    }

    /// D8 BEFORE + `IdleQuery` step (E5.3 D8, Q2a): under `Control.state` lock,
    /// verifies that the era is `GroupTurn::Idle`, no Baton progress exists, and
    /// every registered `Participant::Parallel` is in `Join|Mutex|Condition`
    /// with no pending `OwnerWake`, capturing `(deadlock_epoch, requester)`.
    /// Then drops the lock and sends `KeeperMsg::IdleQuery` with a bounded wait.
    /// Returns `Some((epoch_before, enrolled_owners))` only when BOTH the
    /// BEFORE check and the keeper's `IdleStatus::Idle` succeeded. Callers MUST
    /// re-verify under `Control.state` lock via [`Self::confirm_era_deadlock_after`].
    pub(super) fn query_era_idle_for_deadlock(&self) -> Option<(u64, usize)> {
        const IDLE_QUERY_BOUND: Duration = Duration::from_millis(50);
        let (epoch_before, requester) = {
            let state = self.state();
            let requester = match state.era.get() {
                EraState::EraOpen(era) if era.turn.get() == GroupTurn::Idle => {
                    era.requester.clone()?
                }
                _ => return None,
            };
            if !Self::no_baton_progress_locked(&state)
                || !Self::all_parallel_deadlock_parked_locked(&state)
            {
                return None;
            }
            (state.deadlock_epoch, requester)
        };
        match requester.idle_status_for_deadlock(IDLE_QUERY_BOUND) {
            Ok(IdleStatus::Idle { enrolled_owners }) => Some((epoch_before, enrolled_owners)),
            _ => None,
        }
    }

    /// D8 AFTER check under `Control.state` lock (E5.3 D8, Q2a): verifies that
    /// `deadlock_epoch` did not advance during `IdleQuery`, `GroupTurn` is still
    /// `Idle`, no Baton progress exists, every registered parallel participant is
    /// still in a deadlock wait with no pending `OwnerWake`, and every enrolled
    /// owner reported by the keeper is accounted for in `Control`.
    pub(super) fn confirm_era_deadlock_after(
        state: &ControlState,
        epoch_before: u64,
        enrolled_owners: usize,
    ) -> bool {
        let still_idle = matches!(
            state.era.get(),
            EraState::EraOpen(era) if era.turn.get() == GroupTurn::Idle
        );
        !state.closing
            && still_idle
            && state.deadlock_epoch == epoch_before
            && Self::no_baton_progress_locked(state)
            && Self::all_parallel_deadlock_parked_locked(state)
            && enrolled_owners <= state.parallel_participant_count()
    }

    #[cfg(test)]
    pub(crate) fn deadlock_epoch_for_test(&self) -> u64 {
        self.state().deadlock_epoch
    }

    #[cfg(test)]
    pub(crate) fn all_parallel_deadlock_parked_for_test(&self) -> bool {
        Self::all_parallel_deadlock_parked_locked(&self.state())
    }

    #[cfg(test)]
    pub(crate) fn confirm_era_deadlock_after_for_test(
        &self,
        epoch_before: u64,
        enrolled_owners: usize,
    ) -> bool {
        Self::confirm_era_deadlock_after(&self.state(), epoch_before, enrolled_owners)
    }

    #[cfg(test)]
    pub(crate) fn set_main_wait_for_test(&self, wait: Wait) {
        let mut state = self.state();
        Self::set_wait(&mut state, ThreadKey::Main, wait);
    }

    /// Wait for a parked parallel owner (`Wait::Mutex`, `Wait::Condition`, or
    /// `Wait::Join`) after it has returned its serial ticket, running E5.3 D8
    /// mixed/parallel-only deadlock detection (Q2b).
    pub(crate) fn wait_parallel_parked<P: KeeperPort>(
        &self,
        key: ThreadKey,
        wake: &OwnerWake,
        port: &P,
    ) -> ParallelWaitOutcome {
        const IDLE_QUERY_BOUND: Duration = Duration::from_millis(50);
        const DEADLOCK_POLL: Duration = Duration::from_millis(5);
        loop {
            if wake.try_take() {
                return ParallelWaitOutcome::Woken;
            }
            // BEFORE check under Control.state lock.
            let candidate_epoch = {
                let mut state = self.state();
                if state.closing {
                    if state
                        .participants
                        .get(&key)
                        .is_some_and(Participant::is_parallel)
                    {
                        Self::set_wait(&mut state, key, Wait::ParallelActive);
                    }
                    return ParallelWaitOutcome::Woken;
                }
                // If another thread already moved us out of our wait (e.g. wake
                // landed right before we checked), exit promptly.
                if !matches!(
                    state.waits.get(&key),
                    Some(Wait::Join(_) | Wait::Mutex(_) | Wait::Condition(_))
                ) {
                    return ParallelWaitOutcome::Woken;
                }
                let era_idle = match state.era.get() {
                    EraState::EraOpen(era) => era.turn.get() == GroupTurn::Idle,
                    EraState::SoloActive | EraState::SoloSurrendered => {
                        state.baton_participants_empty()
                    }
                };
                if era_idle
                    && Self::no_baton_progress_locked(&state)
                    && Self::all_parallel_deadlock_parked_locked(&state)
                {
                    Some(state.deadlock_epoch)
                } else {
                    None
                }
            };
            if let Some(epoch_before) = candidate_epoch
                && let Ok(IdleStatus::Idle { enrolled_owners }) =
                    port.idle_status_for_deadlock(IDLE_QUERY_BOUND)
            {
                // AFTER check under Control.state lock (mandatory Q2a).
                let mut state = self.state();
                if state.closing {
                    if state
                        .participants
                        .get(&key)
                        .is_some_and(Participant::is_parallel)
                    {
                        Self::set_wait(&mut state, key, Wait::ParallelActive);
                    }
                    return ParallelWaitOutcome::Woken;
                }
                let still_era_idle = match state.era.get() {
                    EraState::EraOpen(era) => era.turn.get() == GroupTurn::Idle,
                    EraState::SoloActive | EraState::SoloSurrendered => {
                        state.baton_participants_empty()
                    }
                };
                if still_era_idle
                    && state.deadlock_epoch == epoch_before
                    && Self::no_baton_progress_locked(&state)
                    && Self::all_parallel_deadlock_parked_locked(&state)
                    && enrolled_owners <= state.parallel_participant_count()
                    && !wake.is_pending()
                {
                    let invariant = Self::verify_invariants(&state);
                    // Transition this owner out of the deadlock wait (bumping
                    // `deadlock_epoch`) so exactly one owner reports deadlock.
                    Self::set_wait(&mut state, key, Wait::ParallelActive);
                    return ParallelWaitOutcome::Deadlock { invariant };
                }
            }
            if wake.wait_timeout(DEADLOCK_POLL) {
                return ParallelWaitOutcome::Woken;
            }
        }
    }

    /// Wait for a parallel owner parked in `Wait::ParallelSelect { wait_end }`
    /// after returning its serial ticket. Wakes on OS I/O readiness
    /// (`wake_selects_at`), deadline expiry (`expire_deadlines` or local
    /// `wait_end`), or `Control::close()` (`E6-P4-I2(a)` retire-by-wake).
    ///
    /// A bounded `Wait::ParallelSelect` owner is a live progress source, never
    /// deadlock-parked, so this loop does not run D8 deadlock detection.
    /// Wait in `Wait::ParallelSelect` and release `key`'s `FdWaitTable` claims
    /// on exit according to `claim_release` (`AtSelectExit` for standalone
    /// select waits; `AtWaitExit` when claims remain owned by the enclosing
    /// `WaitFdClaimReleaseGuard`).
    pub(crate) fn wait_parallel_select(
        &self,
        key: ThreadKey,
        wake: &OwnerWake,
        wait_end: Instant,
        claim_release: SelectClaimRelease,
    ) -> ParallelWaitOutcome {
        loop {
            if wake.try_take() || self.lifecycle() == Lifecycle::Closing {
                break;
            }
            let now = Instant::now();
            if now >= wait_end {
                break;
            }
            {
                let state = self.state();
                if state.closing
                    || !matches!(state.waits.get(&key), Some(Wait::ParallelSelect { .. }))
                {
                    break;
                }
            }
            let remaining = wait_end.saturating_duration_since(now);
            if wake.wait_timeout(remaining) {
                break;
            }
        }
        self.end_parallel_wait(key, claim_release);
        ParallelWaitOutcome::Woken
    }

    /// QD1 typed check: validate that `right` matches the scheduler's current
    /// era state (`EraOpen` requires `TurnRight::Era`; `SoloActive` requires
    /// `TurnRight::Solo`).
    fn check_turn_authority(
        state: &ControlState,
        right: &TurnRight,
    ) -> Result<(), WakeAuthorityError> {
        state.era.check_authority(right)
    }

    /// Debug-only QD1 guard for turn entry and seat restoration. Compiles to
    /// nothing in release builds so the Baton-only hot path adds zero loads.
    #[inline]
    pub(crate) fn debug_assert_turn_authority(&self, right: &TurnRight) {
        #[cfg(debug_assertions)]
        {
            let state = self.state();
            let check = Self::check_turn_authority(&state, right);
            debug_assert!(
                check.is_ok(),
                "QD1 violation: Green thread holds wrong TurnRight authority for era state: {check:?}"
            );
        }
        #[cfg(not(debug_assertions))]
        let _ = right;
    }

    /// Validate `wake` against the current era state (QD1) and send it to
    /// `target`. Returns `Err((wake, error))` without sending if the `Wake`
    /// carries the wrong `TurnRight` variant (e.g. `TurnRight::Solo` while an
    /// era is open).
    pub(crate) fn try_send_wake(
        &self,
        target: ThreadKey,
        wake: Wake,
    ) -> Result<(), (Wake, WakeAuthorityError)> {
        // A non-Baton target aborts before the authority check. Lisp reaches
        // this function through `send_wake`. `deliver_era_wake` queues under
        // the lock when the target is parked, drops the guard, and runs the
        // futex after. The authority check is inside `EraSlot::wake_plan`.
        let state = self.state();
        let slot = {
            let Some(slot) = state
                .participants
                .get(&target)
                .and_then(Participant::as_baton)
            else {
                std::process::abort()
            };
            slot.duplicate()
        };
        self.deliver_era_wake(slot, wake, state, target)
    }

    /// Queue `wake` for `slot` and signal a parked target.
    ///
    /// `wake_plan` checks turn authority while `state` is held and returns the
    /// plan. The plan's right names the target, and `queue` aborts when the
    /// slot key differs. A parked target is queued before the unlock, and its
    /// signal is sent after the unlock. An unparked target is queued after
    /// the unlock. The relock only reads a sender if that target published
    /// parked in the gap; the send runs after that guard drops.
    fn deliver_era_wake(
        &self,
        slot: wait_core::WakeSlot<Wake>,
        wake: Wake,
        state: ControlStateGuard<'_>,
        target: ThreadKey,
    ) -> Result<(), (Wake, WakeAuthorityError)> {
        let plan = match state.era.wake_plan(target, wake.baton()) {
            Ok(plan) => plan,
            Err(error) => return Err((wake, error)),
        };
        if plan.is_parked() {
            let (right, signal) = plan.into_parts();
            slot.queue(wake, right);
            drop(state);
            if let Some(signal) = signal {
                let _ = signal.send(());
            }
        } else {
            drop(state);
            #[cfg(test)]
            if let Some(hook) = self.take_deliver_after_unlock() {
                hook();
            }
            // The plan's sender is the one observed before the unlock. This
            // arm re-reads the parked set after the queue, so that sender is
            // dropped here.
            let (right, _signal) = plan.into_parts();
            slot.queue(wake, right);
            // The temporary guard ends at this statement. The send below
            // does not hold `Control.state`.
            let signal = self.state().era.signal_if_parked(target);
            if let Some(signal) = signal {
                let _ = signal.send(());
            }
        }
        Ok(())
    }

    pub(crate) fn send_wake(&self, target: ThreadKey, wake: Wake) {
        if let Err((_wake, error)) = self.try_send_wake(target, wake) {
            debug_assert!(
                false,
                "QD1 violation: send_wake received wrong TurnRight authority: {error:?}"
            );
            tracing::error!(
                ?target,
                ?error,
                "QD1 violation: send_wake received wrong TurnRight authority"
            );
            std::process::abort();
        }
    }

    /// Choose an owner, blocking only while every owner is parked. The
    /// Baton stays local and no World cell is read during this OS wait.
    pub(crate) fn pick_next(&self) -> PickNext {
        loop {
            // Register BEFORE checking scheduler predicates. A transition
            // between this check and the OS block advances the same snapshot;
            // arming after dropping state would discard that durable nudge.
            let select = self.select.get().and_then(Option::as_ref).copied();
            let mut registration =
                select.map(crate::emacs_core::eval::process_hooks::SelectArmGuard::arm);
            let (deadline, pre_withhold) = {
                let mut state = self.state();
                let mut pre_withhold = Vec::new();
                if (state.waits.select_len() > 0 || Self::has_parallel_select_locked(&state))
                    && let Some(Some(select)) = self.select.get()
                {
                    let activity = crate::emacs_core::eval::process_hooks::select_poll_now(*select);
                    if activity.has_activity() {
                        pre_withhold =
                            Self::wake_selects_for_activity(&mut state, Instant::now(), &activity);
                    }
                }
                if let Some(turn) = Self::pick_service(&mut state) {
                    drop(state);
                    self.withhold_processes_on_select(&pre_withhold);
                    return PickNext::Owner(NextOwner::Native(turn));
                }
                match Self::pick(&mut state) {
                    Some((key, None)) => {
                        drop(state);
                        self.withhold_processes_on_select(&pre_withhold);
                        return PickNext::Owner(NextOwner::Resume(key));
                    }
                    Some((_, Some(deadline))) => (deadline, pre_withhold),
                    None => {
                        if state.physical.get(&ThreadKey::Main)
                            == Some(&OwnerLocation::NativeReleased)
                            && (!state.closing
                                || Self::pending_native(&state) == NativeWork::Ready
                                || Self::has_modal_native_wait(&state))
                        {
                            // No ordinary owner can run, but main's actual
                            // native wait can still complete. Closing cannot
                            // drop the last Baton while native settlements and
                            // their parked roots remain live. Keep it out of
                            // Lisp until the driver's acquire is announced.
                            drop(self.wait_metadata_changed(state));
                            self.withhold_processes_on_select(&pre_withhold);
                            continue;
                        }
                        let verdict = Self::verify_invariants(&state);
                        drop(state);
                        self.withhold_processes_on_select(&pre_withhold);
                        return PickNext::NoRunnable(verdict);
                    }
                }
            };
            self.withhold_processes_on_select(&pre_withhold);
            #[cfg(any(test, feature = "test-support"))]
            self.select_poll_iterations
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let activity = if let Some(select) = select {
                match &mut registration {
                    Some(guard) => guard.wait(select, deadline),
                    None => super::super::green_select::SelectWakeActivity::None,
                }
            } else {
                let mut state = self.state();
                // Recheck under the same lock used by the notifier: an acquire
                // between the initial scan and this wait must not be lost.
                if let Some(turn) = Self::pick_service(&mut state) {
                    return PickNext::Owner(NextOwner::Native(turn));
                }
                if let Some((key, None)) = Self::pick(&mut state) {
                    return PickNext::Owner(NextOwner::Resume(key));
                }
                drop(self.wait_metadata_changed_timeout(
                    state,
                    deadline.saturating_duration_since(Instant::now()),
                ));
                super::super::green_select::SelectWakeActivity::None
            };
            if activity.has_activity() {
                let to_withhold = {
                    let mut state = self.state();
                    Self::wake_selects_for_activity(&mut state, Instant::now(), &activity)
                };
                self.withhold_processes_on_select(&to_withhold);
            }
            // An eventless/spurious return never expires a deadline early.
            // Activity wakes may expire deadlines (`wake_selects`), but only
            // ones a monotonic now shows already passed; pick's monotonic
            // check remains the sole clock-based wake.
        }
    }

    /// Maintenance seams shared with the scheduler-index implementation.
    /// New transitions must not mutate the wait map or ready queue elsewhere.
    ///
    /// `set_wait` moves KEY's wait and every wait-derived index together. A
    /// transition away from `Runnable` also makes KEY's queued turn stale;
    /// a later `Runnable` transition queues a fresh turn via `enqueue_ready`.
    pub(crate) fn set_wait(state: &mut ControlState, key: ThreadKey, wait: Wait) {
        state.waits.insert(key, wait);
        if !matches!(wait, Wait::Runnable) {
            state.ready.invalidate(key);
        }
        state.bump_deadlock_epoch();
        Self::check_invariants(state);
    }

    /// Remove every scheduler record that names an ended thread. This is the
    /// single whole-key removal seam: `unregister_worker` and `finish` call it
    /// only after publishing `Wait::Exited` through [`Self::set_wait`], so the
    /// ended fact stays typed (`exited` reads an absent wait as ended) and
    /// joiners keep observing it. No production code removes a key piecemeal
    /// beside `set_wait`: this seam releases the wait, its index entries and
    /// counts, the sender and the physical location together. Before discarding
    /// an observed exit, retain in-flight continuation authority in its service
    /// record. Arbitrary absence cannot authorize native cleanup.
    pub(crate) fn remove_key<'a>(
        &self,
        state: &mut ControlStateGuard<'a>,
        key: ThreadKey,
    ) -> EraReceiverDrop<'a> {
        debug_assert!(
            matches!(state.waits.get(&key), Some(Wait::Exited) | None),
            "remove_key follows the exit publication, not a pause"
        );
        if state.waits.get(&key) == Some(&Wait::Exited) {
            for metadata in state.services.values_mut() {
                if metadata.requester == key {
                    metadata.phase = match metadata.phase {
                        ServicePhase::Continuing(eligibility) => {
                            ServicePhase::Ended(EndedContinuationPhase::Continuing(eligibility))
                        }
                        ServicePhase::Resuming(eligibility) => {
                            ServicePhase::Ended(EndedContinuationPhase::Resuming(eligibility))
                        }
                        ServicePhase::Reserved
                        | ServicePhase::Serving
                        | ServicePhase::PendingNative
                        | ServicePhase::RealWait
                        | ServicePhase::ModalRealWait
                        | ServicePhase::Reacquiring
                        | ServicePhase::ServingAfterWait
                        | ServicePhase::Ended(_) => metadata.phase,
                    };
                }
            }
        }
        state.waits.remove(&key);
        state.participants.remove(&key);
        // Dropping the signal sender disconnects a parked era-idle `recv`,
        // which aborts. The receiver map entry is removed after this guard
        // drops (`drop_era_signal_receiver`).
        state.era.detach_thread(key);
        state.physical.remove(&key);
        #[cfg(any(test, feature = "test-support"))]
        state.pending_test_owner_quit.remove(&key);
        state.ready.invalidate(key);
        state.bump_deadlock_epoch();
        Self::check_invariants(state);
        // The caller drops this after `state`. Dropping it here would lock
        // `era_signal_rx` while `Control.state` is still held. The receiver
        // belongs to the control that owns this guard.
        debug_assert!(std::ptr::eq(self, state.control));
        EraReceiverDrop {
            control: state.control,
            key,
        }
    }

    /// Queue KEY's ready turn at the back if it has none. The caller already
    /// made KEY `Runnable` through [`Self::set_wait`].
    pub(crate) fn enqueue_ready(state: &mut ControlState, key: ThreadKey) {
        debug_assert!(
            !state
                .participants
                .get(&key)
                .is_some_and(Participant::is_parallel),
            "parallel owners must never enter Baton ReadyQueue"
        );
        state.ready.enqueue_back(key);
        Self::check_invariants(state);
    }

    /// Queue KEY's ready turn at the front if it has none (the native
    /// interception requeue preserves the turn it is about to use).
    pub(crate) fn enqueue_ready_front(state: &mut ControlState, key: ThreadKey) {
        debug_assert!(
            !state
                .participants
                .get(&key)
                .is_some_and(Participant::is_parallel),
            "parallel owners must never enter Baton ReadyQueue"
        );
        state.ready.enqueue_front(key);
        Self::check_invariants(state);
    }

    pub(crate) fn pop_ready(
        state: &mut ControlState,
        selection: ReadySelection,
    ) -> Option<ThreadKey> {
        match selection {
            ReadySelection::NativeMainAcquire => return state.ready.pop_main(),
            ReadySelection::NextEligible => {}
        }
        // Keep a suspended main's exact FIFO position while selecting peers.
        // Its ordinary turn becomes eligible only after native completion.
        let main_excluded = Self::main_excluded(state);
        let ControlState { waits, ready, .. } = state;
        let waits = &*waits;
        let key = ready.pop_valid(
            |key| waits.get(&key) == Some(&Wait::Runnable),
            |key| key != ThreadKey::Main || !main_excluded,
        );
        Self::check_invariants(state);
        key
    }

    /// Whether main's ordinary ready turn is ineligible: its physical wait
    /// owns the Baton until native completion.
    pub(crate) fn main_excluded(state: &ControlState) -> bool {
        matches!(
            state.physical.get(&ThreadKey::Main),
            Some(
                OwnerLocation::NativeReleased
                    | OwnerLocation::NativeDriving
                    | OwnerLocation::Serving(_)
            )
        )
    }

    /// The next thread to hold the Baton, if any can run; with no ready
    /// thread but one waiting for a deadline, the earliest deadline.
    pub(crate) fn pick(state: &mut ControlState) -> Option<(ThreadKey, Option<Instant>)> {
        Self::pick_at(state, Instant::now())
    }

    /// `pick` at an explicit clock instant (the differential harness drives
    /// the same instants through both the reference scans and this code).
    pub(crate) fn pick_at(
        state: &mut ControlState,
        now: Instant,
    ) -> Option<(ThreadKey, Option<Instant>)> {
        Self::expire_deadlines(state, now);
        if let Some(key) = Self::pop_ready(state, ReadySelection::NextEligible) {
            return Some((key, None));
        }
        let main_excluded = Self::main_excluded(state);
        for deadline in state.waits.select_index.keys() {
            if deadline.key == ThreadKey::Main && main_excluded {
                continue;
            }
            return Some((deadline.key, Some(deadline.wait_end)));
        }
        None
    }

    /// Debug per-transition contract: the same predicate the release deadlock
    /// verdict runs, so both builds agree on what an inconsistent index is.
    #[cfg(debug_assertions)]
    pub(crate) fn check_invariants(state: &ControlState) {
        if let Err(error) = state.verify_invariants() {
            panic!("scheduler wait-index invariant violated: {error}");
        }
    }

    #[cfg(not(debug_assertions))]
    pub(crate) fn check_invariants(state: &ControlState) {
        let _ = state;
    }

    /// Cold verdict check: every build runs the same predicate when the
    /// scheduler decides no owner can run. The caller passes the state it
    /// decided on, so the verdict and the predicate share one lock
    /// acquisition; it never repairs the index.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn verify_invariants(state: &ControlState) -> Result<(), SchedulerIndexInconsistency> {
        state.verify_invariants()
    }

    #[inline]
    fn main_wait_kind(wait: &Wait) -> MainWaitKind {
        match wait {
            Wait::Runnable => MainWaitKind::Runnable,
            Wait::Join(_) | Wait::Mutex(_) | Wait::Condition(_) => MainWaitKind::Deadlockable,
            _ => MainWaitKind::Other,
        }
    }

    /// Classify an exit-time `NoRunnable` state through the shared
    /// `main_deadlock_core` state machine (`Control::finish` and `finish_era`).
    pub(super) fn should_deliver_main_deadlock_on_exit_locked(state: &ControlState) -> bool {
        let main_wait = state.waits.get(&ThreadKey::Main).map(Self::main_wait_kind);
        matches!(
            main_deadlock_core::classify_exit_no_runnable(
                state.closing,
                Self::main_excluded(state),
                main_wait,
            ),
            ExitNoRunnableAction::DeliverMainDeadlock
        )
    }

    /// Record a deadlock verdict for a live `ThreadKey::Main` parked in a
    /// deadlockable wait (`Wait::Join | Wait::Mutex | Wait::Condition`) and
    /// wake ONLY `ThreadKey::Main` (leaving `closing == false` and all sibling
    /// blocked threads waiting, as in GNU `src/thread.c:838-863`).
    pub(super) fn record_main_deadlock_locked(
        state: &mut ControlState,
        invariant: Result<(), SchedulerIndexInconsistency>,
    ) {
        Self::wake_locked(state, ThreadKey::Main);
        state
            .main_deadlock
            .record(DeadlockVerdict::from_invariant(invariant));
    }

    /// Claim and clear a pending Main deadlock verdict when Main resumes via a
    /// plain `Wake::Resume`. Returns `Some(verdict)` at most once.
    pub(crate) fn take_main_deadlock(&self) -> Option<DeadlockVerdict> {
        self.state().main_deadlock.take()
    }

    #[cfg(test)]
    pub(crate) fn record_main_deadlock_for_test(&self) {
        let mut state = self.state();
        Self::record_main_deadlock_locked(&mut state, Ok(()));
    }

    #[cfg(test)]
    pub(crate) fn set_main_condition_wait_with_deadlock_for_test(&self, cond: ConditionId) {
        let mut state = self.state();
        Self::set_wait(&mut state, ThreadKey::Main, Wait::Condition(cond));
        state.main_deadlock.record(DeadlockVerdict::Blocked);
    }

    #[cfg(test)]
    pub(crate) fn has_main_deadlock_for_test(&self) -> bool {
        self.state().main_deadlock.is_pending()
    }

    /// Turn the plain `Wake::Resume` sent by `Control::finish` / `finish_era`
    /// to a deadlocked Main into the `Handoff::NoRunnable` verdict Main's own
    /// park would have reached.
    fn claim_main_deadlock(&self, me: ThreadKey, wake: Wake) -> Result<Wake, Handoff> {
        if me != ThreadKey::Main {
            return Ok(wake);
        }
        match wake {
            Wake::Resume(baton) => match self.take_main_deadlock() {
                Some(verdict) => Err(Handoff::NoRunnable { baton, verdict }),
                None => Ok(Wake::Resume(baton)),
            },
            other => Ok(other),
        }
    }

    /// Hand the Baton on from ME, which waits for WAIT, and block until it
    /// comes back. Returns it at once when ME is the next to run.
    #[doc(hidden)]
    pub fn transfer(
        &self,
        me: ThreadKey,
        wait: Wait,
        baton: TurnRight,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Result<Wake, Handoff> {
        if matches!(wait, Wait::HostRequest(_)) {
            // Host parks require their linear reservation and publication
            // plan. In particular, NoRunnable must not revive a host waiter.
            // This refusal is itself a deadlock verdict, so check the index
            // under the state that produces it.
            let invariant = {
                let state = self.state();
                Self::verify_invariants(&state)
            };
            return Err(Handoff::NoRunnable {
                baton,
                verdict: DeadlockVerdict::from_invariant(invariant),
            });
        }
        let (effective_wait, rearm_pids) = {
            let mut state = self.state();
            Self::note_continuation_release(&mut state, me);
            // Lock discipline invariants under `Control.state`:
            // 1. `Wait::Join(target)`: a parallel owner can retire concurrently
            //    between `green_thread_join` and `Control::transfer`; re-check
            //    under `Control.state` so we never park for an exited target.
            // 2. `Wait::Select { .. }` (`#22272` LOW-A): a Baton waiter claims
            //    fds in `claim_fd_wait` before entering `Control::transfer`;
            //    atomically consume any `ready_pending` latched in the gap
            //    under the same `Control.state` lock that publishes `Wait::Select`
            //    so a withheld/latched fd can never strand a no-timeout wait.
            let mut rearm_pids = Vec::new();
            let effective_wait = match wait {
                Wait::Join(target)
                    if matches!(state.waits.get(&target), Some(Wait::Exited) | None) =>
                {
                    Wait::Runnable
                }
                Wait::Select { .. } => {
                    let (already_ready, pids) = state
                        .fd_wait_table
                        .consume_latched_ready_for_waiter(me.id());
                    rearm_pids = pids;
                    if already_ready { Wait::Runnable } else { wait }
                }
                other => other,
            };
            Self::set_wait(&mut state, me, effective_wait);
            // A verdict left for an earlier park (one whose wake was not the
            // plain resume that claims it) must not misread this one.
            if me == ThreadKey::Main {
                state.main_deadlock.clear_on_fresh_park();
            }
            state.physical.insert(me, OwnerLocation::Receiving);
            if effective_wait == Wait::Runnable {
                Self::enqueue_ready(&mut state, me);
            }
            (effective_wait, rearm_pids)
        };
        if !rearm_pids.is_empty() {
            self.rearm_processes_on_select(&rearm_pids);
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Wait::Select { wait_end } = effective_wait {
            self.observe_select_park_for_test(me, wait_end);
        }
        if baton.is_era() {
            return self
                .transfer_era(me, baton, receiver)
                .and_then(|wake| self.claim_main_deadlock(me, wake));
        }
        let next = match self.pick_next() {
            PickNext::Owner(next) => next,
            PickNext::NoRunnable(invariant) => {
                let mut state = self.state();
                Self::set_wait(&mut state, me, Wait::Runnable);
                state.physical.insert(me, OwnerLocation::Running);
                return Err(Handoff::NoRunnable {
                    baton,
                    verdict: DeadlockVerdict::from_invariant(invariant),
                });
            }
        };
        let (target, wake) = Self::wake_for(next, baton);
        if target == me {
            if matches!(&wake, Wake::Resume(_)) {
                let mut state = self.state();
                Self::set_wait(&mut state, me, Wait::Runnable);
                state.physical.insert(me, OwnerLocation::Running);
            }
            return Ok(wake);
        }
        self.send_wake(target, wake);
        let wake = self.recv_wake(receiver, "transfer");
        wake.baton().enter();
        if matches!(&wake, Wake::Resume(_)) {
            self.state().physical.insert(me, OwnerLocation::Running);
        }
        self.claim_main_deadlock(me, wake)
    }

    /// Release `WorldTurn` to `GroupTurn::Idle` for one [`IdleWindow`] and
    /// keep ME (Main, or the Baton thread that holds the turn) out of the
    /// group until the window ends, so the keeper finishes its stop and
    /// parallel owners run in `Phase::Idle`, outside `AllStopped`. ME waits
    /// in `Wait::Select { wait_end }` (not eligible), then re-acquires
    /// `WorldTurn` through the single `wait_while_era_idle` + `transfer_era`
    /// substrate and resumes in normal round-robin order.
    ///
    /// - [`IdleWindow::BetweenCommands`] (E7-P.2 §1.7 Q-B / HIGH #4): pauses
    ///   the Baton group for the slice even when a sibling Baton thread is
    ///   runnable; ends early only if parallel owners finish, a ring waiter is
    ///   raised, or shutdown begins. Never consults `select_poll_now`, so a
    ///   saturated queued input stream cannot collapse the fairness window.
    /// - [`IdleWindow::YieldHandBack`]: an explicit `thread-yield` with a
    ///   parallel owner parked on the stop. The give-back ends the keeper's
    ///   stop (`GroupGiveBack::ForParkedOwner`), so the owner runs even when
    ///   the window ends at once. The window lasts until `until` and ends
    ///   early when no other parallel owner is running
    ///   ([`Self::yield_window_ends_early`]). It watches no input: GNU's
    ///   `thread-yield` services neither input nor timers, and readiness that
    ///   Main's loop never consumes would end every window. Owner tickets,
    ///   reserve grants and collections do not end it: with the group Idle
    ///   the keeper serves them without Main.
    pub(crate) fn transfer_era_idle_window(
        &self,
        me: ThreadKey,
        baton: TurnRight,
        receiver: &mpsc::Receiver<Wake>,
        window: IdleWindow,
    ) -> Result<Wake, Handoff> {
        if !baton.is_era() {
            return self.transfer(me, Wait::Runnable, baton, receiver);
        }
        let floor = super::super::parallel_entry::between_commands::MIN_FAIRNESS_SLICE_FLOOR;
        let deadline = match &window {
            IdleWindow::BetweenCommands { slice } => Instant::now() + (*slice).max(floor),
            IdleWindow::YieldHandBack { until, .. } => *until,
        };

        let mut baton = Some(baton);
        let released_to_idle = {
            let mut state = self.state();
            Self::note_continuation_release(&mut state, me);
            if me == ThreadKey::Main {
                state.main_deadlock.clear_on_fresh_park();
            }
            Self::set_wait(&mut state, me, Wait::Select { wait_end: deadline });
            state.physical.insert(me, OwnerLocation::Receiving);
            self.sync_pending_host_service(&state);
            let keep_turn = state.closing
                || state.parallel_participant_count() == 0
                || match &window {
                    // A parallel serial turn already queued on the ring, or a
                    // queued DisplayHost / MainJob service waiting for Main:
                    // `transfer_era` yields directly to the keeper / drains the
                    // service without releasing into a FairnessSlice stall.
                    IdleWindow::BetweenCommands { .. } => {
                        debug_assert_eq!(
                            self.has_pending_host_service(),
                            Self::queued_native_work(&state) == NativeWork::Ready,
                        );
                        self.era_ring_waiter(&state) || self.has_pending_host_service()
                    }
                    IdleWindow::YieldHandBack { .. } => false,
                };
            if keep_turn {
                Self::set_wait(&mut state, me, Wait::Runnable);
                Self::enqueue_ready(&mut state, me);
                false
            } else {
                // Release the Baton group to `GroupTurn::Idle` even if a
                // sibling Baton thread is runnable so `AllStopped::complete()`
                // opens `Phase::Idle` for parallel owners.
                let how = match &window {
                    IdleWindow::BetweenCommands { .. } => GroupGiveBack::Done,
                    IdleWindow::YieldHandBack { .. } => {
                        #[cfg(any(test, feature = "test-support"))]
                        {
                            state.yield_windows_opened += 1;
                        }
                        GroupGiveBack::ForParkedOwner
                    }
                };
                Self::release_group_turn_to_idle_as(
                    &mut state,
                    baton.take().expect("era baton held"),
                    how,
                );
                true
            }
        };

        if !released_to_idle {
            return self.transfer_era(me, baton.expect("era baton held"), receiver);
        }

        let mut waited_once = false;
        loop {
            let mut state = self.state();
            let idle = matches!(state.era.get(), EraState::EraOpen(era) if era.turn.get() == GroupTurn::Idle);
            if !idle || state.closing || state.parallel_participant_count() == 0 {
                break;
            }
            let now = Instant::now();
            let wait_step = match &window {
                IdleWindow::BetweenCommands { .. } => {
                    debug_assert_eq!(
                        self.has_pending_host_service(),
                        Self::queued_native_work(&state) == NativeWork::Ready,
                    );
                    if self.era_ring_waiter(&state)
                        || self.has_pending_host_service()
                        || (now >= deadline && waited_once)
                    {
                        break;
                    }
                    let remaining = if now < deadline {
                        deadline.saturating_duration_since(now)
                    } else {
                        floor
                    };
                    remaining.min(floor)
                }
                IdleWindow::YieldHandBack { attention, .. } => {
                    let (ends_early, to_withhold) =
                        self.yield_window_ends_early(&mut state, me, attention, now);
                    if now >= deadline || ends_early {
                        drop(state);
                        self.withhold_processes_on_select(&to_withhold);
                        break;
                    }
                    if !to_withhold.is_empty() {
                        drop(state);
                        self.withhold_processes_on_select(&to_withhold);
                        continue;
                    }
                    deadline
                        .saturating_duration_since(now)
                        .min(YIELD_WINDOW_ATTENTION_STEP)
                }
            };
            let _ = self.wait_metadata_changed_timeout(state, wait_step);
            waited_once = true;
        }

        // Mark `me` runnable again and re-acquire `WorldTurn` via the single
        // existing `wait_while_era_idle` + `transfer_era` substrate.
        {
            let mut state = self.state();
            if state.waits.get(&me) == Some(&Wait::Select { wait_end: deadline }) {
                Self::set_wait(&mut state, me, Wait::Runnable);
                Self::enqueue_ready(&mut state, me);
            }
        }
        match self.wait_while_era_idle(me, receiver) {
            EraIdleWait::Acquired(new_baton) => self.transfer_era(me, new_baton, receiver),
            EraIdleWait::WokenByPeer(wake) => {
                if matches!(&wake, Wake::Resume(_)) {
                    self.state().physical.insert(me, OwnerLocation::Running);
                }
                Ok(wake)
            }
            EraIdleWait::Deadlock { baton, invariant } => {
                let mut state = self.state();
                Self::set_wait(&mut state, me, Wait::Runnable);
                state.physical.insert(me, OwnerLocation::Running);
                Err(Handoff::NoRunnable {
                    baton,
                    verdict: DeadlockVerdict::from_invariant(invariant),
                })
            }
        }
    }

    /// Whether a yield window ([`IdleWindow::YieldHandBack`]) ends before its
    /// deadline:
    /// - no parallel owner other than ME is running: every one has finished,
    ///   blocked or exited (GNU's winner runs until its own switch point);
    /// - a Baton peer or native work for Main is ready (GNU's `thread-yield`
    ///   lets every other thread run). Like [`Self::yield_peer_ready_at`],
    ///   this first expires elapsed `sleep-for` deadlines and polls the
    ///   selectors, so a peer whose wait ends inside the window is seen;
    /// - a C-g press or an OS signal arrived during the window (ATTENTION).
    /// The owner transitions that end it (`begin_parallel_wait`,
    /// `unregister_parallel`) notify `metadata_changed`; deadlines and the
    /// attention word do not, so the window waits in steps of
    /// [`YIELD_WINDOW_ATTENTION_STEP`].
    fn yield_window_ends_early(
        &self,
        state: &mut ControlState,
        me: ThreadKey,
        attention: &YieldAttention,
        now: Instant,
    ) -> (bool, Vec<(u64, u64)>) {
        Self::expire_deadlines(state, now);
        let mut to_withhold = Vec::new();
        if (state.waits.select_len() > 0 || Self::has_parallel_select_locked(state))
            && let Some(Some(select)) = self.select.get()
        {
            let activity = crate::emacs_core::eval::process_hooks::select_poll_now(*select);
            if activity.has_activity() {
                to_withhold = Self::wake_selects_for_activity(state, now, &activity);
            }
        }
        let owner_running = state
            .waits
            .iter()
            .any(|(&key, wait)| key != me && matches!(wait, Wait::ParallelActive));
        (
            !owner_running
                || Self::ready_valid_excluding(state, me) > 0
                || Self::queued_native_work(state) == NativeWork::Ready
                || attention.arrived(),
            to_withhold,
        )
    }

    /// Era-mode switch point for [`Self::transfer`] (L6.7b b4.3):
    /// - Case (ii): `ring_waiter()` is true before `pick_next` -> end the
    ///   interval, re-request at the ring TAIL (QD3), await the next
    ///   `WorldTurn`, then dispatch to the FIFO head.
    /// - Case (i): no runnable Baton owner right now -> end the interval
    ///   (`GroupTurn::Idle`), give back `WorldTurn`, wait without holding the
    ///   World until a wake/deadline arrives or conservative QD2 confirms
    ///   deadlock.
    fn transfer_era(
        &self,
        me: ThreadKey,
        mut baton: TurnRight,
        receiver: &mpsc::Receiver<Wake>,
    ) -> Result<Wake, Handoff> {
        loop {
            enum EraTransferStep {
                CaseIi {
                    baton: TurnRight,
                    requester: GroupRequestSender,
                    port: Option<GroupPort>,
                },
                Owner {
                    baton: TurnRight,
                    next: NextOwner,
                },
                EndIntervalToIdle,
            }
            // Check eligibility before choosing Case (ii) vs Case (i) so when
            // the last runnable Baton thread blocks while `ring_waiter()` is
            // raised, we enter Case (i) directly without emitting a spurious
            // empty `BatonRequest` round-trip (MEDIUM-2).
            let (step, to_withhold) = {
                let mut state = self.state();
                let (eligible_now, to_withhold) = self.has_eligible_owner_now(&mut state);
                let step = if self.era_ring_waiter(&state) {
                    if eligible_now {
                        let (requester, port) = {
                            let Some(era) = state.era.link_mut() else {
                                std::process::abort();
                            };
                            let Some(requester) = era.requester.clone() else {
                                std::process::abort();
                            };
                            let port = era.port.take();
                            (requester, port)
                        };
                        state.set_era_turn(GroupTurn::Requested);
                        EraTransferStep::CaseIi {
                            baton,
                            requester,
                            port,
                        }
                    } else {
                        Self::release_group_turn_to_idle(&mut state, baton);
                        EraTransferStep::EndIntervalToIdle
                    }
                } else if let Some(turn) = Self::pick_service(&mut state) {
                    EraTransferStep::Owner {
                        baton,
                        next: NextOwner::Native(turn),
                    }
                } else {
                    match Self::pick(&mut state) {
                        Some((key, None)) => EraTransferStep::Owner {
                            baton,
                            next: NextOwner::Resume(key),
                        },
                        Some((_, Some(_))) | None => {
                            Self::release_group_turn_to_idle(&mut state, baton);
                            EraTransferStep::EndIntervalToIdle
                        }
                    }
                };
                (step, to_withhold)
            };
            self.withhold_processes_on_select(&to_withhold);
            match step {
                EraTransferStep::CaseIi {
                    baton: returning,
                    requester,
                    port,
                } => {
                    Self::give_back_era_turn(returning);
                    if requester.request_tail().is_err() {
                        std::process::abort();
                    }
                    let Some(port) = port else {
                        let wake = self.recv_wake_and_enter(receiver);
                        if matches!(&wake, Wake::Resume(_)) {
                            self.state().physical.insert(me, OwnerLocation::Running);
                        }
                        return Ok(wake);
                    };
                    baton = match self.await_era_world_with_port(port) {
                        Ok(right) => right,
                        Err(_) => std::process::abort(),
                    };
                    continue;
                }
                EraTransferStep::Owner { baton, next } => {
                    let (target, wake) = Self::wake_for(next, baton);
                    if target == me {
                        if matches!(&wake, Wake::Resume(_)) {
                            let mut state = self.state();
                            Self::set_wait(&mut state, me, Wait::Runnable);
                            state.physical.insert(me, OwnerLocation::Running);
                        }
                        wake.baton().enter();
                        return Ok(wake);
                    }
                    self.send_wake(target, wake);
                    let wake = self.recv_wake_and_enter(receiver);
                    if matches!(&wake, Wake::Resume(_)) {
                        self.state().physical.insert(me, OwnerLocation::Running);
                    }
                    return Ok(wake);
                }
                EraTransferStep::EndIntervalToIdle => {
                    // Case (i): `release_group_turn_to_idle` already sent
                    // `WorldReturn` before storing `GroupTurn::Idle` under
                    // `Control.state`, so parallel owners run freely while
                    // Baton threads sleep/wait.
                    match self.wait_while_era_idle(me, receiver) {
                        EraIdleWait::Acquired(new_baton) => {
                            baton = new_baton;
                            continue;
                        }
                        EraIdleWait::WokenByPeer(wake) => {
                            if matches!(&wake, Wake::Resume(_)) {
                                self.state().physical.insert(me, OwnerLocation::Running);
                            }
                            return Ok(wake);
                        }
                        EraIdleWait::Deadlock { baton, invariant } => {
                            let mut state = self.state();
                            Self::set_wait(&mut state, me, Wait::Runnable);
                            state.physical.insert(me, OwnerLocation::Running);
                            return Err(Handoff::NoRunnable {
                                baton,
                                verdict: DeadlockVerdict::from_invariant(invariant),
                            });
                        }
                    }
                }
            }
        }
    }

    /// Block until this thread's era-idle signal arrives. Production blocks
    /// with no poll. A dropped sender aborts: that is the old `Wake` channel
    /// disconnect, now observed on the same wait object.
    fn drop_era_signal_receiver(&self, key: ThreadKey) {
        self.era_signal_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
    }

    fn recv_era_signal(&self, signal: &mpsc::Receiver<()>) {
        #[cfg(test)]
        match signal.recv_timeout(Self::TEST_WAKE_DEADLINE) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.panic_wake_deadline("wait_while_era_idle:signal")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => std::process::abort(),
        }
        #[cfg(not(test))]
        if signal.recv().is_err() {
            std::process::abort();
        }
    }

    fn take_era_signal(&self, me: ThreadKey) -> era_turn::EraSignalRx<'_> {
        era_turn::EraSignalRx::take(self, me)
    }

    #[cfg(test)]
    fn take_era_idle_before_lock(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.era_idle_before_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Wait without holding a `WorldTurn` while `GroupTurn` is `Idle` (Case i).
    fn wait_while_era_idle(&self, me: ThreadKey, receiver: &mpsc::Receiver<Wake>) -> EraIdleWait {
        const DEADLOCK_POLL: Duration = Duration::from_millis(5);
        let signal = self.take_era_signal(me);
        #[cfg(test)]
        let started = Instant::now();
        loop {
            #[cfg(test)]
            if started.elapsed() >= Self::TEST_WAKE_DEADLINE {
                self.panic_wake_deadline("wait_while_era_idle:loop");
            }
            #[cfg(test)]
            if let Some(hook) = self.take_era_idle_before_lock() {
                hook();
            }
            let select = self.select.get().and_then(Option::as_ref).copied();
            let mut registration =
                select.map(crate::emacs_core::eval::process_hooks::SelectArmGuard::arm);
            enum Action {
                AwaitWorld(GroupPort),
                BlockOnChannel,
                WaitDeadline(Instant),
                WaitNativeMain,
                CheckDeadlock,
            }
            let (action, pre_withhold, held) = {
                let mut state = self.state();
                let mut pre_withhold = Vec::new();
                if (state.waits.select_len() > 0 || Self::has_parallel_select_locked(&state))
                    && let Some(Some(select)) = self.select.get()
                {
                    let activity = crate::emacs_core::eval::process_hooks::select_poll_now(*select);
                    if activity.has_activity() {
                        pre_withhold =
                            Self::wake_selects_for_activity(&mut state, Instant::now(), &activity);
                    }
                }
                // Join the parked set before reading the slot or the turn.
                // A producer that runs after this lock signals `me`. A Wake
                // that was queued before this lock is still in the slot.
                let seat = state.era.park(me);
                match receiver.try_recv() {
                    Ok(wake) => {
                        state.era.leave(seat, &signal);
                        drop(state);
                        self.withhold_processes_on_select(&pre_withhold);
                        wake.baton().enter();
                        return EraIdleWait::WokenByPeer(wake);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => std::process::abort(),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                // A closed era used to leave this waiter on the Wake receiver.
                // Signaling it and then aborting on the next pass turned that
                // into a process abort. Resume on the Wake slot instead.
                let Some(turn) = state.era.open_turn() else {
                    state.era.leave(seat, &signal);
                    drop(state);
                    self.withhold_processes_on_select(&pre_withhold);
                    #[cfg(test)]
                    if let Some(hook) = self.take_closed_era_before_recv() {
                        hook();
                    }
                    let wake = self.recv_wake(receiver, "wait_while_era_idle:closed");
                    wake.baton().enter();
                    return EraIdleWait::WokenByPeer(wake);
                };
                let action = match turn {
                    GroupTurn::Holding | GroupTurn::Collecting => Action::BlockOnChannel,
                    GroupTurn::Requested => match Self::take_era_port_if_requested(&mut state) {
                        Some(port) => Action::AwaitWorld(port),
                        None => Action::BlockOnChannel,
                    },
                    GroupTurn::Idle => {
                        Self::expire_deadlines(&mut state, Instant::now());
                        let now_requested = matches!(
                            state.era.get(),
                            EraState::EraOpen(era) if era.turn.get() == GroupTurn::Requested
                        );
                        if now_requested {
                            match Self::take_era_port_if_requested(&mut state) {
                                Some(port) => Action::AwaitWorld(port),
                                None => Action::BlockOnChannel,
                            }
                        } else if Self::queued_native_work(&state) == NativeWork::Ready
                            || Self::eligible_runnable_count(&state) > 0
                        {
                            Self::coalesce_request_locked(&mut state);
                            match Self::take_era_port_if_requested(&mut state) {
                                Some(port) => Action::AwaitWorld(port),
                                None => Action::BlockOnChannel,
                            }
                        } else {
                            let main_excluded = Self::main_excluded(&state);
                            let baton_deadline = state
                                .waits
                                .select_index
                                .keys()
                                .find(|d| !(d.key == ThreadKey::Main && main_excluded))
                                .map(|d| d.wait_end);
                            let parallel_deadline =
                                select.and_then(|_| Self::earliest_parallel_select_locked(&state));
                            let next_deadline = match (baton_deadline, parallel_deadline) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (Some(a), None) => Some(a),
                                (None, Some(b)) => Some(b),
                                (None, None) => None,
                            };
                            if let Some(deadline) = next_deadline {
                                Action::WaitDeadline(deadline)
                            } else if state.physical.get(&ThreadKey::Main)
                                == Some(&OwnerLocation::NativeReleased)
                                && (!state.closing
                                    || Self::pending_native(&state) == NativeWork::Ready
                                    || Self::has_modal_native_wait(&state))
                            {
                                Action::WaitNativeMain
                            } else {
                                Action::CheckDeadlock
                            }
                        }
                    }
                };
                let held = if matches!(action, Action::BlockOnChannel) {
                    Some(seat)
                } else {
                    state.era.leave(seat, &signal);
                    None
                };
                (action, pre_withhold, held)
            };
            self.withhold_processes_on_select(&pre_withhold);
            match action {
                Action::AwaitWorld(port) => {
                    let baton = match self.await_era_world_with_port(port) {
                        Ok(right) => right,
                        Err(_) => std::process::abort(),
                    };
                    return EraIdleWait::Acquired(baton);
                }
                Action::BlockOnChannel => {
                    // Still parked. The hook runs after the lock drop and
                    // before the park. A publish in that window queues on the
                    // signal, so the following `recv` observes it. The signal
                    // is the park object because this hook, and the select
                    // withhold above it, run without the mutex: a condvar
                    // notify issued in that window would be lost, while a
                    // channel send is not. Re-checking the predicate under
                    // the same mutex (`wait`) would also be sound, and is
                    // what the condvar arms below do.
                    #[cfg(test)]
                    if let Some(hook) = self.take_block_on_channel_hook() {
                        hook();
                    }
                    self.recv_era_signal(signal.recv());
                    {
                        let mut state = self.state();
                        state
                            .era
                            .leave(held.unwrap_or_else(|| std::process::abort()), &signal);
                    }
                    match receiver.try_recv() {
                        Ok(wake) => {
                            wake.baton().enter();
                            return EraIdleWait::WokenByPeer(wake);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => std::process::abort(),
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }
                Action::WaitDeadline(deadline) => {
                    #[cfg(any(test, feature = "test-support"))]
                    self.select_poll_iterations
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let activity = if let Some(select) = select {
                        match &mut registration {
                            Some(guard) => guard.wait(select, deadline),
                            None => super::super::green_select::SelectWakeActivity::None,
                        }
                    } else {
                        let state = self.state();
                        if !matches!(state.era.get(), EraState::EraOpen(era) if era.turn.get() == GroupTurn::Idle)
                        {
                            continue;
                        }
                        drop(self.wait_metadata_changed_timeout(
                            state,
                            deadline.saturating_duration_since(Instant::now()),
                        ));
                        super::super::green_select::SelectWakeActivity::None
                    };
                    if activity.has_activity() {
                        let to_withhold = {
                            let mut state = self.state();
                            Self::wake_selects_for_activity(&mut state, Instant::now(), &activity)
                        };
                        self.withhold_processes_on_select(&to_withhold);
                    }
                }
                Action::WaitNativeMain => {
                    let state = self.state();
                    if !matches!(state.era.get(), EraState::EraOpen(era) if era.turn.get() == GroupTurn::Idle)
                    {
                        continue;
                    }
                    drop(self.wait_metadata_changed(state));
                }
                Action::CheckDeadlock => {
                    // D8 (Q2a): BEFORE check under lock -> IdleQuery outside
                    // lock -> AFTER check under lock verifying unchanged
                    // `deadlock_epoch`, all Baton threads blocked, all
                    // registered parallel owners in deadlock waits with no
                    // pending `OwnerWake`, and `enrolled_owners <= parallel`.
                    if let Some((epoch_before, enrolled_owners)) =
                        self.query_era_idle_for_deadlock()
                    {
                        let confirmed = {
                            let mut state = self.state();
                            if Self::confirm_era_deadlock_after(
                                &state,
                                epoch_before,
                                enrolled_owners,
                            ) {
                                let invariant = Self::verify_invariants(&state);
                                if !Self::coalesce_request_locked(&mut state) {
                                    // Requester channel closed / keeper poisoned: fail closed
                                    // instead of spinning in CheckDeadlock (LOW-3).
                                    std::process::abort();
                                }
                                let port = Self::take_era_port_if_requested(&mut state);
                                Some((port, invariant))
                            } else {
                                None
                            }
                        };
                        if let Some((Some(port), invariant)) = confirmed {
                            let baton = match self.await_era_world_with_port(port) {
                                Ok(right) => right,
                                Err(_) => std::process::abort(),
                            };
                            baton.enter();
                            return EraIdleWait::Deadlock { baton, invariant };
                        }
                        // Fall through to the 5 ms `metadata_changed` wait below rather
                        // than spinning immediately when `confirmed` is `None` (e.g.
                        // `closing` with `Main == NativeReleased`) or `Some((None, _))`
                        // (another waiter took the port) (LOW-3).
                    }
                    let state = self.state();
                    if !matches!(state.era.get(), EraState::EraOpen(era) if era.turn.get() == GroupTurn::Idle)
                    {
                        continue;
                    }
                    drop(self.wait_metadata_changed_timeout(state, DEADLOCK_POLL));
                }
            }
        }
    }

    /// Publish exit and join readiness before entering a scheduler/native wait.
    /// A released native main may be the only owner that can make progress.
    pub(crate) fn publish_owner_exit(&self, me: ThreadKey) {
        {
            let mut state = self.state();
            Self::set_wait(&mut state, me, Wait::Exited);
            state.physical.remove(&me);
            let joiners: Vec<ThreadKey> = state
                .waits
                .join_waiters
                .get(&me)
                .map(|set| set.iter().copied().collect())
                .unwrap_or_default();
            for key in joiners {
                Self::wake_locked(&mut state, key);
            }
        }
        // NativeMain observes a different arm from the idle selector. Wake it
        // before pick_next can wait for that owner's physical reacquisition.
        self.notify_select();
    }

    /// Start closing: every waiting thread is woken, to signal and end.
    #[doc(hidden)]
    pub fn close(&self) {
        let mut state = self.state();
        state.closing = true;
        state.host_roots.begin_closing();
        state.parallel_host_cancelled_requests.clear();
        state.abandoned_parallel_requests.clear();
        #[cfg(any(test, feature = "test-support"))]
        {
            state.hold_next_parallel_settlement = false;
            state.held_parallel_settlements.clear();
        }
        let pending_parallel = std::mem::take(&mut state.parallel_host_requests);
        for (key, _) in pending_parallel {
            state.pending_services.retain(|k| *k != key);
            state.services.remove(&key);
            state.parallel_host_settlements.entry(key).or_insert(
                super::host_service::NativeSettlement::Completed(
                    super::host_service::NativeOutcome::HostClosed,
                ),
            );
            state.host_roots.mark_terminal(key);
        }
        if let EraState::EraOpen(era) = state.era.get() {
            era.waiter.set_closing();
        }
        for entry in state.parallel_poll_entries.values() {
            entry.set_closing();
        }
        let blocked: Vec<ThreadKey> = state
            .waits
            .iter()
            .filter(|(_, wait)| !matches!(wait, Wait::Exited | Wait::Runnable))
            .map(|(key, _)| *key)
            .collect();
        for key in blocked {
            Self::wake_locked(&mut state, key);
        }
        drop(state);
        self.notify_select();
    }

    // =========================================================================
    // Hosted parallel-owner host-service routing (`PARALLEL-IN-HOSTED-r6` §2.4-2.5)
    // =========================================================================

    /// Submit one typed host request from a hosted parallel owner holding a
    /// `SerialTurn` (`HostOwnerAuthority`), atomically registering
    /// `Wait::HostRequest(key)`, `OwnerLocation::Receiving`, `pending_services`,
    /// and nudging Main (`HostServiceReady` + `notify_select`).
    pub(super) fn submit_parallel_host_request(
        &self,
        authority: &super::host_service::HostOwnerAuthority<'_>,
        owner: ThreadKey,
        request: crate::host_effect::contracts::OwnedNativeData,
        defer_quit: bool,
    ) -> Result<
        (super::host_service::ParallelTarget, HostRequestKey),
        super::host_service::HostRootError,
    > {
        let (target, key) = {
            let mut state = self.state();
            if state.closing {
                return Err(super::host_service::HostRootError::Closed);
            }
            let next_id = state
                .next_serial_turn_id
                .checked_add(1)
                .ok_or(super::host_service::HostRootError::IdentityExhausted)?;
            let turn = super::host_service::SerialTurnId::new(
                NonZeroU64::new(next_id)
                    .ok_or(super::host_service::HostRootError::IdentityExhausted)?,
            );
            let target = super::host_service::ParallelTarget::new(owner, turn);
            let key = state
                .host_roots
                .prepare_parallel(authority, target, Vec::new())?;
            state.next_serial_turn_id = next_id;
            let defers_cancellation = request.defers_cancellation() || defer_quit;
            let kind = if request.is_main_job() {
                ServiceKind::MainJob
            } else {
                ServiceKind::NativeHost
            };
            state.services.insert(
                key,
                ServiceMetadata {
                    requester: owner,
                    kind,
                    tier: ServiceTier::Parallel,
                    phase: ServicePhase::Reserved,
                },
            );
            #[cfg(any(test, feature = "test-support"))]
            if kind == ServiceKind::MainJob && state.defer_main_job_until_queued > 0 {
                let queued = state
                    .services
                    .values()
                    .filter(|metadata| {
                        metadata.kind == ServiceKind::MainJob
                            && metadata.phase == ServicePhase::Reserved
                    })
                    .count();
                if queued >= state.defer_main_job_until_queued {
                    state.defer_main_job_until_queued = 0;
                }
            }
            state.parallel_host_requests.insert(
                key,
                ParallelHostRequestEntry {
                    target,
                    request: Some(request),
                    defers_cancellation,
                    deferred_cancellation: None,
                },
            );
            state.pending_services.push_back(key);
            if let Some(parallel) = state
                .participants
                .get(&owner)
                .and_then(Participant::as_parallel)
            {
                parallel.wake.clear();
            }
            Self::set_wait(&mut state, owner, Wait::HostRequest(key));
            state.physical.insert(owner, OwnerLocation::Receiving);
            Self::coalesce_request_locked(&mut state);
            (target, key)
        };
        self.metadata_changed.notify_all();
        self.nudge_main(crate::host_effect::wake::ControlNudge::HostServiceReady);
        self.notify_select();
        Ok((target, key))
    }

    /// Roll back an unstarted parallel host request if pre-park detach failed
    /// before giving back `SerialTurn` (`#22126` M1).
    ///
    /// Refuses (`AbortUnstartedOutcome::AlreadyClaimed`) if Main has already
    /// moved `services[key]` out of `ServicePhase::Reserved`, leaving
    /// `services[key]`, `parallel_host_requests[key]`, and `host_roots[key]`
    /// intact so Main can finish and settle cleanly without aborting.
    pub(crate) fn abort_unstarted_parallel_host_request(
        &self,
        owner: ThreadKey,
        key: HostRequestKey,
    ) -> AbortUnstartedOutcome {
        let outcome = {
            let mut state = self.state();
            if state
                .services
                .get(&key)
                .is_some_and(|meta| meta.phase != ServicePhase::Reserved)
            {
                return AbortUnstartedOutcome::AlreadyClaimed;
            }
            state.pending_services.retain(|k| *k != key);
            state.services.remove(&key);
            state.parallel_host_requests.remove(&key);
            state.parallel_host_settlements.remove(&key);
            state.parallel_host_cancelled_requests.remove(&key);
            let leases = state.host_roots.abort_unstarted_and_take_leases(owner, key);
            if state
                .participants
                .get(&owner)
                .is_some_and(Participant::is_parallel)
            {
                Self::set_wait(&mut state, owner, Wait::ParallelActive);
                state.physical.insert(owner, OwnerLocation::Running);
            }
            AbortUnstartedOutcome::Aborted(leases)
        };
        self.notify_select();
        outcome
    }

    /// Record that a parallel requester whose pre-park detach failed cannot
    /// detach to wait for an already-claimed request (`#22126` M1, `#22269`
    /// L-A / L-B).
    ///
    /// Leaves `services[key]` and `parallel_host_requests[key]` intact so Main
    /// still executes/settles on `ServiceTier::Parallel` without aborting,
    /// restores `owner` to `Wait::ParallelActive` / `Running`, and retires any
    /// already-settled record immediately (or delegates lease cleanup to Main
    /// on settlement if `services[key]` is still live).
    ///
    /// **Side-effect note (`#22269` L-B):** because Main already claimed `key`
    /// before detach failed, Main still executes the job's side effect (e.g.
    /// `OpenTty` installing a terminal on the World) while the requester
    /// observes the `PreDetach` error and receives no reply; `PreDetach`
    /// failures are rare fail-closed transitions and leases/settlements are
    /// retired cleanly on Main without double-free or leaks.
    pub(crate) fn abandon_claimed_parallel_host_request(
        &self,
        owner: ThreadKey,
        key: HostRequestKey,
    ) -> Vec<neovm_value::tagged::transport::RootBatchLease> {
        let leases = {
            let mut state = self.state();
            if state
                .participants
                .get(&owner)
                .is_some_and(Participant::is_parallel)
            {
                Self::set_wait(&mut state, owner, Wait::ParallelActive);
                state.physical.insert(owner, OwnerLocation::Running);
            }
            if state.parallel_host_settlements.remove(&key).is_some() {
                state.abandoned_parallel_requests.remove(&key);
                state.host_roots.abandon_and_take_leases(key)
            } else if state.services.contains_key(&key) {
                state.abandoned_parallel_requests.insert(key);
                Vec::new()
            } else {
                // Already settled and retired (or closed): never leave a stale
                // entry in `abandoned_parallel_requests` (`#22269` L-A).
                state.abandoned_parallel_requests.remove(&key);
                Vec::new()
            }
        };
        self.notify_select();
        leases
    }

    /// Block a detached parallel owner outside its `SerialTurn` until Main
    /// settles `key` or `Control::close()` terminates the session.
    pub(crate) fn wait_parallel_host_settlement(
        &self,
        owner: ThreadKey,
        key: HostRequestKey,
        wake: &OwnerWake,
    ) -> ParallelWaitOutcome {
        loop {
            {
                let mut state = self.state();
                #[cfg(any(test, feature = "test-support"))]
                let held_for_test = state.held_parallel_settlements.contains_key(&key);
                #[cfg(not(any(test, feature = "test-support")))]
                let held_for_test = false;
                if !held_for_test && state.parallel_host_settlements.contains_key(&key) {
                    return ParallelWaitOutcome::Woken;
                }
                if state.closing {
                    state.pending_services.retain(|k| *k != key);
                    state.services.remove(&key);
                    state.parallel_host_requests.remove(&key);
                    state.parallel_host_settlements.entry(key).or_insert(
                        super::host_service::NativeSettlement::Completed(
                            super::host_service::NativeOutcome::HostClosed,
                        ),
                    );
                    state.host_roots.mark_terminal(key);
                    if state
                        .participants
                        .get(&owner)
                        .is_some_and(Participant::is_parallel)
                    {
                        Self::set_wait(&mut state, owner, Wait::ParallelActive);
                    }
                    return ParallelWaitOutcome::Woken;
                }
            }
            wake.wait();
        }
    }

    /// Take the owned native request payload for Main's `OwnerReceive::serve`
    /// if `key` belongs to a parallel owner (`None` for Green Baton requests).
    pub(super) fn take_parallel_host_request(
        &self,
        key: HostRequestKey,
    ) -> Option<crate::host_effect::contracts::OwnedNativeData> {
        let mut state = self.state();
        state
            .parallel_host_requests
            .get_mut(&key)
            .and_then(|entry| entry.request.take())
    }

    /// Complete Main's native service for a parallel host request: publish its
    /// `NativeSettlement`, wake the parked parallel owner's `OwnerWake`, and
    /// hand off `baton` through `transfer_era`.
    pub(super) fn complete_parallel_host_service(
        &self,
        key: HostRequestKey,
        outcome: super::host_service::NativeOutcome,
        baton: TurnRight,
        receiver: &mpsc::Receiver<Wake>,
    ) -> ServiceReturn {
        let abandoned_leases = {
            let mut state = self.state();
            let entry = state.parallel_host_requests.remove(&key);
            let requester = state
                .services
                .remove(&key)
                .map(|m| m.requester)
                .or_else(|| entry.as_ref().map(|e| e.target.owner()));
            state.pending_services.retain(|k| *k != key);
            let leases = if state.abandoned_parallel_requests.remove(&key) {
                state.parallel_host_settlements.remove(&key);
                state.host_roots.abandon_and_take_leases(key)
            } else {
                let settlement = if let Some(cancellation) =
                    entry.as_ref().and_then(|e| e.deferred_cancellation)
                    && matches!(outcome, super::host_service::NativeOutcome::Reply(_))
                {
                    super::host_service::NativeSettlement::CompletedAfterCancellation {
                        outcome,
                        cancellation,
                    }
                } else {
                    super::host_service::NativeSettlement::Completed(outcome)
                };
                state
                    .parallel_host_settlements
                    .entry(key)
                    .or_insert(settlement);
                state.host_roots.mark_terminal(key);
                if let Some(requester) = requester
                    && let Some(parallel) = state
                        .participants
                        .get(&requester)
                        .and_then(Participant::as_parallel)
                {
                    let wake = parallel.wake.clone();
                    Self::set_wait(&mut state, requester, Wait::ParallelActive);
                    wake.wake();
                }
                Vec::new()
            };
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
            leases
        };
        for lease in abandoned_leases {
            if let Err(failure) = super::root_registry::finish(lease) {
                let (lease, _) = failure.into_parts();
                if let Some(runtime) = baton.green_runtime().as_ref() {
                    runtime.parked.borrow_mut().push_retained(lease);
                }
            }
        }
        self.notify_select();
        if !baton.is_era() {
            return ServiceReturn::ResumeMain(baton);
        }
        match self.transfer_era(ThreadKey::Main, baton, receiver) {
            Ok(Wake::Resume(baton)) => ServiceReturn::ResumeMain(baton),
            Ok(Wake::MainJob { key, tier, baton }) => {
                ServiceReturn::ResumeMainJob { key, tier, baton }
            }
            Ok(Wake::OwnerStep { key, baton }) => ServiceReturn::ResumeOwnerStep { key, baton },
            Ok(other) => ServiceReturn::WakeNext(other),
            Err(Handoff::NoRunnable { baton, .. }) => ServiceReturn::ResumeMain(baton),
        }
    }

    /// Take the owned [`MainJobRequest`] payload for Main's
    /// `execute_restored_main_job` if `key` belongs to a parallel owner
    /// (`None` for Green Baton `MainJob` requests; Step 11 P4).
    pub(super) fn take_parallel_main_job_request(
        &self,
        key: HostRequestKey,
    ) -> Option<crate::host_effect::contracts::MainJobRequest> {
        let mut state = self.state();
        if !state
            .services
            .get(&key)
            .is_some_and(|m| m.kind == ServiceKind::MainJob && m.tier == ServiceTier::Parallel)
        {
            return None;
        }
        let entry = state.parallel_host_requests.get_mut(&key)?;
        match entry.request.take() {
            Some(crate::host_effect::contracts::OwnedNativeData::MainJobRequest(req)) => Some(req),
            other => {
                entry.request = other;
                None
            }
        }
    }

    /// True when `Control::host_roots` holds a live `Published` record for
    /// `key` (used by `Context::register_main_job_result` before building a
    /// `RootBatchLease` outside `Control::state()` lock).
    pub(super) fn has_published_parallel_host_record(&self, key: HostRequestKey) -> bool {
        self.state().host_roots.has_published_record(key)
    }

    /// Step 3 of `HostRootRecords` lock order for parallel `MainJob` result
    /// registration: attach a pre-published `RootBatchLease` +
    /// `RegisteredPayload` to `key`. On refusal returns the unused lease so
    /// the caller retires it AFTER unlocking `Control::state()`.
    pub(super) fn register_parallel_main_job_result(
        &self,
        key: HostRequestKey,
        lease: neovm_value::tagged::transport::RootBatchLease,
        payload: super::host_service::RegisteredPayload,
    ) -> Result<
        crate::host_effect::contracts::RootedMainJobResult,
        (
            super::host_service::HostRootError,
            neovm_value::tagged::transport::RootBatchLease,
        ),
    > {
        self.state()
            .host_roots
            .register_parallel_main_job_result(key, lease, payload)
    }

    /// Settle a parallel `MainJob`'s outcome into `Control::parallel_host_settlements`,
    /// mark its `host_roots` terminal, and wake the parked parallel requester,
    /// leaving `services[key]` and `physical[Main] = Serving(key)` intact until
    /// Main's `green_park_impl` completes `return_from_parallel_main_job` (or
    /// `abort_serving_parallel_main_job` on re-park failure, F6/N1).
    #[must_use]
    pub(super) fn settle_parallel_main_job_outcome(
        &self,
        key: HostRequestKey,
        outcome: super::host_service::NativeOutcome,
    ) -> Vec<neovm_value::tagged::transport::RootBatchLease> {
        let abandoned_leases = {
            let mut state = self.state();
            let entry = state.parallel_host_requests.remove(&key);
            let requester = state
                .services
                .get(&key)
                .map(|m| m.requester)
                .or_else(|| entry.as_ref().map(|e| e.target.owner()));
            state.pending_services.retain(|k| *k != key);
            if state.abandoned_parallel_requests.remove(&key) {
                state.parallel_host_settlements.remove(&key);
                state.host_roots.abandon_and_take_leases(key)
            } else {
                let settlement = if let Some(cancellation) =
                    entry.as_ref().and_then(|e| e.deferred_cancellation)
                    && matches!(outcome, super::host_service::NativeOutcome::Reply(_))
                {
                    super::host_service::NativeSettlement::CompletedAfterCancellation {
                        outcome,
                        cancellation,
                    }
                } else {
                    super::host_service::NativeSettlement::Completed(outcome)
                };
                state
                    .parallel_host_settlements
                    .entry(key)
                    .or_insert(settlement);
                state.host_roots.mark_terminal(key);
                #[cfg(any(test, feature = "test-support"))]
                let held = if state.hold_next_parallel_settlement
                    && let Some(req) = requester
                {
                    state.hold_next_parallel_settlement = false;
                    state.held_parallel_settlements.insert(key, req);
                    true
                } else {
                    false
                };
                #[cfg(not(any(test, feature = "test-support")))]
                let held = false;
                if !held
                    && let Some(requester) = requester
                    && let Some(parallel) = state
                        .participants
                        .get(&requester)
                        .and_then(Participant::as_parallel)
                {
                    let wake = parallel.wake.clone();
                    Self::set_wait(&mut state, requester, Wait::ParallelActive);
                    wake.wake();
                }
                Vec::new()
            }
        };
        self.notify_select();
        abandoned_leases
    }

    /// Re-park Main after settling a parallel `MainJob` in `green_park_impl`,
    /// releasing `services[key]` and handing `baton` through `transfer_era`
    /// (Step 11 P4).
    pub(super) fn return_from_parallel_main_job(
        &self,
        key: HostRequestKey,
        baton: TurnRight,
        receiver: &mpsc::Receiver<Wake>,
    ) -> ServiceReturn {
        {
            let mut state = self.state();
            let valid = state.main_os_thread == Some(std::thread::current().id())
                && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Serving(key))
                && state.services.get(&key).is_some_and(|metadata| {
                    metadata.kind == ServiceKind::MainJob
                        && metadata.tier == ServiceTier::Parallel
                        && matches!(
                            metadata.phase,
                            ServicePhase::Serving | ServicePhase::ServingAfterWait
                        )
                });
            if !valid {
                tracing::error!(?key, "return_from_parallel_main_job invariant failed");
                std::process::abort();
            }
            state.services.remove(&key);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
        }
        self.notify_select();
        if !baton.is_era() {
            return ServiceReturn::ResumeMain(baton);
        }
        match self.transfer_era(ThreadKey::Main, baton, receiver) {
            Ok(Wake::Resume(baton)) => ServiceReturn::ResumeMain(baton),
            Ok(Wake::MainJob { key, tier, baton }) => {
                ServiceReturn::ResumeMainJob { key, tier, baton }
            }
            Ok(Wake::OwnerStep { key, baton }) => ServiceReturn::ResumeOwnerStep { key, baton },
            Ok(other) => ServiceReturn::WakeNext(other),
            Err(Handoff::NoRunnable { baton, .. }) => ServiceReturn::ResumeMain(baton),
        }
    }

    /// Release Main's serving reservation when Main's re-park fails AFTER
    /// `settle_parallel_main_job_outcome` already settled and woke the parallel
    /// requester (F6 / N1; Step 11 P4).
    pub(super) fn abort_serving_parallel_main_job(&self, key: HostRequestKey, baton: &TurnRight) {
        {
            let mut state = self.state();
            let valid = baton.held_here()
                && state.main_os_thread == Some(std::thread::current().id())
                && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Serving(key))
                && state.services.get(&key).is_some_and(|metadata| {
                    metadata.kind == ServiceKind::MainJob
                        && metadata.tier == ServiceTier::Parallel
                        && matches!(
                            metadata.phase,
                            ServicePhase::Serving | ServicePhase::ServingAfterWait
                        )
                });
            if !valid {
                tracing::error!(?key, "abort_serving_parallel_main_job invariant failed");
                std::process::abort();
            }
            state.services.remove(&key);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
        }
        self.notify_select();
    }

    /// Abort a claimed parallel `MainJob` when Main cannot execute it after
    /// restoring (shutdown `exit` or parked-root `retirement` failure in
    /// `green_park_impl`): settles `outcome` into `parallel_host_settlements`,
    /// wakes the parallel requester, removes `services[key]`, and restores
    /// `physical[Main] = OwnerLocation::Running`.
    #[must_use]
    pub(super) fn abort_unrun_parallel_main_job(
        &self,
        key: HostRequestKey,
        outcome: super::host_service::NativeOutcome,
        baton: &TurnRight,
    ) -> Vec<neovm_value::tagged::transport::RootBatchLease> {
        let abandoned_leases = {
            let mut state = self.state();
            let valid = baton.held_here()
                && state.main_os_thread == Some(std::thread::current().id())
                && state.physical.get(&ThreadKey::Main) == Some(&OwnerLocation::Serving(key))
                && state.services.get(&key).is_some_and(|metadata| {
                    metadata.kind == ServiceKind::MainJob
                        && metadata.tier == ServiceTier::Parallel
                        && matches!(
                            metadata.phase,
                            ServicePhase::Serving | ServicePhase::ServingAfterWait
                        )
                });
            if !valid {
                tracing::error!(?key, "abort_unrun_parallel_main_job invariant failed");
                std::process::abort();
            }
            let entry = state.parallel_host_requests.remove(&key);
            let requester = state
                .services
                .remove(&key)
                .map(|m| m.requester)
                .or_else(|| entry.as_ref().map(|e| e.target.owner()));
            state.pending_services.retain(|k| *k != key);
            let leases = if state.abandoned_parallel_requests.remove(&key) {
                state.parallel_host_settlements.remove(&key);
                state.host_roots.abandon_and_take_leases(key)
            } else {
                state
                    .parallel_host_settlements
                    .entry(key)
                    .or_insert(super::host_service::NativeSettlement::Completed(outcome));
                state.host_roots.mark_terminal(key);
                if let Some(requester) = requester
                    && let Some(parallel) = state
                        .participants
                        .get(&requester)
                        .and_then(Participant::as_parallel)
                {
                    let wake = parallel.wake.clone();
                    Self::set_wait(&mut state, requester, Wait::ParallelActive);
                    wake.wake();
                }
                Vec::new()
            };
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
            leases
        };
        self.notify_select();
        abandoned_leases
    }

    /// Acknowledge a settled parallel host request after the parallel owner
    /// reattached under a fresh `SerialTurn`, returning the settlement and any
    /// `RootBatchLease`s to retire AFTER unlocking `Control::state()`.
    pub(super) fn take_parallel_host_settlement(
        &self,
        authority: &super::host_service::HostOwnerAuthority<'_>,
        target: super::host_service::ParallelTarget,
        key: HostRequestKey,
    ) -> Result<
        (
            super::host_service::NativeSettlement,
            Vec<neovm_value::tagged::transport::RootBatchLease>,
        ),
        super::host_service::HostRootError,
    > {
        let (settlement, leases, _registered) =
            self.take_parallel_host_settlement_with_results(authority, target, key)?;
        Ok((settlement, leases))
    }

    /// Acknowledge a settled parallel `MainJob` after the parallel owner
    /// reattached under a fresh `SerialTurn`, returning the settlement,
    /// `RootBatchLease`s, AND registered result metadata so the caller decodes
    /// `RootedMainJobResult` values and retires leases AFTER unlocking
    /// `Control::state()` (Step 3 -> Step 4; Step 11 P4).
    pub(super) fn take_parallel_host_settlement_with_results(
        &self,
        authority: &super::host_service::HostOwnerAuthority<'_>,
        target: super::host_service::ParallelTarget,
        key: HostRequestKey,
    ) -> Result<
        (
            super::host_service::NativeSettlement,
            Vec<neovm_value::tagged::transport::RootBatchLease>,
            BTreeMap<
                crate::host_effect::contracts::RootRecordId,
                super::host_service::ParallelRegisteredSlot,
            >,
        ),
        super::host_service::HostRootError,
    > {
        let mut state = self.state();
        let (leases, registered) = state
            .host_roots
            .acknowledge_and_take_results(authority, target, key)?;
        let settlement = state.parallel_host_settlements.remove(&key).unwrap_or(
            super::host_service::NativeSettlement::Completed(
                super::host_service::NativeOutcome::HostClosed,
            ),
        );
        let _ = state.parallel_host_cancelled_requests.remove(&key);
        state
            .physical
            .insert(target.owner(), OwnerLocation::Running);
        if matches!(state.waits.get(&target.owner()), Some(Wait::HostRequest(k)) if *k == key) {
            Self::set_wait(&mut state, target.owner(), Wait::ParallelActive);
        }
        Ok((settlement, leases, registered))
    }

    /// Take back an unexecuted request payload saved when
    /// `notify_parallel_owners_of_quit` cancelled a pre-dispatch `Reserved`
    /// request without consuming `C-g` (Ruling 6).
    pub(super) fn take_cancelled_parallel_host_request(
        &self,
        key: HostRequestKey,
    ) -> Option<crate::host_effect::contracts::OwnedNativeData> {
        self.state().parallel_host_cancelled_requests.remove(&key)
    }

    /// F8 `thread-signal` cancellation for a parallel host request under
    /// `Control::state()` (`#22269` L-C: discriminated by typed
    /// `services[key].tier`, never falling through to Baton by payload absence).
    ///
    /// Returns `true` if `key` belongs to `ServiceTier::Parallel` (or already
    /// settled on the parallel tier) so callers do NOT fall through to the
    /// Baton `cancel_host_request_for_signal`; returns `false` for Baton keys.
    pub(super) fn cancel_parallel_host_request_for_signal(
        &self,
        requester: ThreadKey,
        key: HostRequestKey,
    ) -> bool {
        let (is_parallel, notify) = {
            let mut state = self.state();
            let is_reserved = match state.services.get(&key).copied() {
                Some(meta) if meta.tier == ServiceTier::Baton => return false,
                Some(meta) => meta.phase == ServicePhase::Reserved,
                None => {
                    // Already settled on the parallel tier (not Baton) vs unknown.
                    return state.parallel_host_settlements.contains_key(&key);
                }
            };
            let Some(entry) = state.parallel_host_requests.get_mut(&key) else {
                // Parallel key already settled (between settle and
                // `return_from_parallel_main_job`): do NOT fall through to Baton.
                return true;
            };
            if entry.target.owner() != requester {
                return true;
            }
            if is_reserved && entry.request.is_some() && !entry.defers_cancellation {
                state.parallel_host_requests.remove(&key);
                state.services.remove(&key);
                state.pending_services.retain(|k| *k != key);
                state.parallel_host_settlements.entry(key).or_insert(
                    super::host_service::NativeSettlement::Completed(
                        super::host_service::NativeOutcome::Interrupted(
                            super::host_service::CancelReason::TargetSignal,
                        ),
                    ),
                );
                state.host_roots.mark_terminal(key);
                if let Some(parallel) = state
                    .participants
                    .get(&requester)
                    .and_then(Participant::as_parallel)
                {
                    let wake = parallel.wake.clone();
                    Self::set_wait(&mut state, requester, Wait::ParallelActive);
                    wake.wake();
                }
            } else {
                entry
                    .deferred_cancellation
                    .get_or_insert(super::host_service::CancelReason::TargetSignal);
            }
            (true, true)
        };
        if notify {
            self.notify_select();
        }
        is_parallel
    }

    /// True when no parallel host-root records remain under `Control`.
    pub(super) fn host_roots_is_empty(&self) -> bool {
        self.state().host_roots.is_empty()
    }

    /// Close and drain all remaining parallel `HostRootRecords` leases for
    /// World teardown; caller retires them AFTER unlocking `Control::state()`.
    pub(super) fn close_and_drain_host_roots(
        &self,
    ) -> Vec<neovm_value::tagged::transport::RootBatchLease> {
        self.state().host_roots.close_and_drain()
    }

    #[cfg(test)]
    pub(crate) fn parallel_host_wait_registered_for_test(
        &self,
        owner: ThreadKey,
        key: HostRequestKey,
    ) -> bool {
        self.state().waits.get(&owner) == Some(&Wait::HostRequest(key))
    }
}

#[cfg(test)]
#[path = "../tests/green_scheduler_index_test.rs"]
mod index_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn host_key() -> HostRequestKey {
        HostRequestKey::for_test(NonZeroU64::MIN)
    }

    fn continuation_slice(key: HostRequestKey, requester: ThreadKey) -> ReservedServiceSlice {
        ReservedServiceSlice {
            key,
            requester,
            _confined: PhantomData,
        }
    }

    /// A Green Control with Main seated and one registered worker, for the
    /// quit-claim rows. The receiver keeps the worker's participant alive.
    fn control_with_worker() -> (
        crate::emacs_core::eval::Context,
        std::sync::Arc<Control>,
        ThreadKey,
        mpsc::Receiver<Wake>,
    ) {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let _baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let worker = ThreadKey::Worker(NonZeroU64::new(7).unwrap());
        let receiver = control.register_worker(worker);
        (owner, control, worker, receiver)
    }

    fn make_runnable(control: &Control, key: ThreadKey) {
        let mut state = control.state();
        Control::set_wait(&mut state, key, Wait::Runnable);
        Control::enqueue_ready(&mut state, key);
    }

    fn park_in_select(control: &Control, key: ThreadKey) {
        let mut state = control.state();
        Control::set_wait(
            &mut state,
            key,
            Wait::Select {
                wait_end: Instant::now() + Duration::from_secs(60),
            },
        );
    }

    #[test]
    fn quit_claim_is_nothing_without_a_pending_press() {
        let (_owner, control, worker, _rx) = control_with_worker();
        let request = neovm_value::quit::QuitRequest::new();
        make_runnable(&control, worker);
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::Nothing
        );
        assert_eq!(control.state().quit_offered_epoch, None);
    }

    #[test]
    fn quit_claim_with_no_runnable_peer_is_mains_and_takes_the_presses() {
        let (_owner, control, worker, _rx) = control_with_worker();
        let request = neovm_value::quit::QuitRequest::new();
        park_in_select(&control, worker);
        request.request_n(2);
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::MainOwns { presses: 2 }
        );
        assert!(!request.is_requested(), "taken inside the decision");
        assert_eq!(control.state().quit_offered_epoch, None);
    }

    #[test]
    fn quit_claim_offers_a_runnable_peer_once_per_epoch_then_main_owns() {
        let (_owner, control, worker, _rx) = control_with_worker();
        let request = neovm_value::quit::QuitRequest::new();
        make_runnable(&control, worker);
        request.request();
        let epoch = request.observe().epoch;
        // The peer is the reader: nothing is taken, the offer is recorded.
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::PeerOwns(worker)
        );
        assert!(request.is_requested(), "the peer's maybe_quit takes it");
        assert_eq!(control.state().quit_offered_epoch, Some(epoch));
        // The peer had its turn and did not consume (inhibit-quit, or it never
        // polls): the same epoch is now Main's. No livelock.
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::MainOwns { presses: 1 }
        );
        assert!(!request.is_requested());
    }

    /// Closed C-g target rule (`#18095` / `#18096` / `#18099` / `#18100`),
    /// UNATTESTED-BY-CONSTRUCTION (GNU cannot run Main and a parallel owner
    /// simultaneously): `Control::main_owns_keyboard_quit` reads ONE
    /// authoritative state (`ControlState::physical[Main]` + `waits[Main]`),
    /// returning `true` iff Main is running Lisp (`Running` +
    /// `Runnable|ParallelActive`) and `false` whenever Main is idle in
    /// `read_char`, blocked in `thread-join`/`mutex-lock`/`condition-wait`,
    /// or yielded (`Receiving`). When `true`, a non-Main owner's
    /// `maybe_quit()` refuses keyboard `quit_requested` (leaving it for Main)
    /// while explicit `quit-flag` / `thread-signal` still delivers.
    #[test]
    fn main_owns_keyboard_quit_rule_defers_non_main_owner_only_while_main_runs_lisp() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
        let control = ctx.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let worker = ThreadKey::Worker(NonZeroU64::new(7).unwrap());
        let receiver = control.register_worker(worker);
        let mtx = MutexId::new(1);
        let cv = ConditionId::new(1);

        // Main Running + Runnable => Main owns keyboard C-g.
        {
            let mut state = control.state();
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        }
        assert!(control.main_owns_keyboard_quit());

        // Main Running + ParallelActive => Main owns keyboard C-g.
        {
            let mut state = control.state();
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
            Control::set_wait(&mut state, ThreadKey::Main, Wait::ParallelActive);
        }
        assert!(control.main_owns_keyboard_quit());

        // Every parked / blocked / yielded Main state yields keyboard C-g to workers.
        for (loc, wait, label) in [
            (
                OwnerLocation::Receiving,
                Wait::Runnable,
                "yielded on Baton / QuitClaim::PeerOwns",
            ),
            (
                OwnerLocation::Receiving,
                Wait::Select {
                    wait_end: Instant::now() + Duration::from_secs(60),
                },
                "idle in read_char or accept-process-output",
            ),
            (
                OwnerLocation::Receiving,
                Wait::Join(worker),
                "blocked in thread-join",
            ),
            (
                OwnerLocation::Receiving,
                Wait::Mutex(mtx),
                "blocked in mutex-lock",
            ),
            (
                OwnerLocation::Receiving,
                Wait::Condition(cv),
                "blocked in condition-wait",
            ),
            (OwnerLocation::Receiving, Wait::Exited, "Main exited"),
        ] {
            let mut state = control.state();
            state.physical.insert(ThreadKey::Main, loc);
            Control::set_wait(&mut state, ThreadKey::Main, wait);
            drop(state);
            assert!(
                !control.main_owns_keyboard_quit(),
                "Main must NOT own keyboard C-g when {label}"
            );
        }

        // Seat `ctx` as the non-Main owner (`worker`) while Main is
        // `Running + ParallelActive` (simulating a parallel owner polling
        // `maybe_quit()` under its World ticket while Main runs a command).
        ctx.take_green_seat(worker, std::sync::Arc::clone(&control), receiver, baton);
        {
            let mut state = control.state();
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
            Control::set_wait(&mut state, ThreadKey::Main, Wait::ParallelActive);
        }
        ctx.quit_requested.request();
        assert!(ctx.quit_requested.is_non_main_owner(), "non-main flag");
        assert!(control.main_owns_keyboard_quit(), "control main_owns");
        assert!(
            ctx.quit_requested.main_owns_keyboard_quit(),
            "quit_requested mirror main_owns"
        );
        assert_eq!(
            ctx.raw_quit_flag_value(),
            neovm_value::value::Value::NIL,
            "raw quit_flag before maybe_quit"
        );
        assert!(ctx.keyboard_quit_deferred_to_main(), "ctx deferred");
        ctx.maybe_quit()
            .expect("non-Main owner must defer keyboard C-g while Main runs Lisp");
        assert!(
            ctx.quit_requested.is_requested(),
            "keyboard C-g must remain pending in shared World for Main"
        );
        assert!(ctx.quit_flag_value().is_nil());
        assert_eq!(
            ctx.eval_str("quit-flag").unwrap(),
            neovm_value::value::Value::NIL,
            "deferred keyboard C-g must not appear as quit-flag on non-Main owner"
        );

        // F3: while keyboard quit is deferred to Main, a non-Main owner's
        // `(setq quit-flag nil)` / `(let ((quit-flag nil)) ...)` /
        // `(set-default 'quit-flag nil)` MUST NOT erase Main's pending C-g!
        assert_eq!(
            ctx.eval_str("(prog1 quit-flag (setq quit-flag nil))")
                .unwrap(),
            neovm_value::value::Value::NIL
        );
        assert!(
            ctx.quit_requested.is_requested(),
            "F3: non-Main (setq quit-flag nil) must NOT erase Main's pending C-g"
        );
        assert_eq!(
            ctx.eval_str("(let ((quit-flag nil)) quit-flag)").unwrap(),
            neovm_value::value::Value::NIL
        );
        assert!(
            ctx.quit_requested.is_requested(),
            "F3: non-Main (let ((quit-flag nil))) must NOT erase Main's pending C-g"
        );
        ctx.eval_str("(set-default 'quit-flag nil)").unwrap();
        assert!(
            ctx.quit_requested.is_requested(),
            "F3: non-Main (set-default 'quit-flag nil) must NOT erase Main's pending C-g"
        );

        // F7: lock-free `QuitRequest::main_owns_keyboard_quit()` mirrors every
        // `Control` state transition (including `main_idle_in_read_char`).
        assert!(ctx.quit_requested.main_owns_keyboard_quit());
        let prev_idle = control.set_main_idle_in_read_char(true);
        assert!(!prev_idle);
        assert!(!control.main_owns_keyboard_quit());
        assert!(!ctx.quit_requested.main_owns_keyboard_quit());
        control.set_main_idle_in_read_char(false);
        assert!(control.main_owns_keyboard_quit());
        assert!(ctx.quit_requested.main_owns_keyboard_quit());

        // Explicit per-owner `quit-flag` / `thread-signal` MUST still deliver
        // on the non-Main owner even while Main is running Lisp (#18099 (b)).
        ctx.set_quit_flag_value(neovm_value::value::Value::T);
        let err = ctx
            .maybe_quit()
            .expect_err("explicit quit-flag / thread-signal must still signal on non-Main owner");
        assert!(format!("{err:?}").contains("quit"), "{err:?}");
        assert!(
            ctx.quit_requested.is_requested(),
            "keyboard C-g for Main must still be untouched after explicit owner quit"
        );

        // Once Main blocks in `Wait::Join(worker)` (attested GNU 31.1 rule),
        // the non-Main owner claims the pending keyboard C-g and signals `(quit)`.
        {
            let mut state = control.state();
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Join(worker));
        }
        let err = ctx
            .maybe_quit()
            .expect_err("non-Main owner must claim keyboard C-g once Main blocks in thread-join");
        assert!(format!("{err:?}").contains("quit"), "{err:?}");
        assert!(!ctx.quit_requested.is_requested());
    }

    /// #18052 F5 + N3: Main idle in `read_char` (`claim_pending_quit_for_idle_reader`)
    /// with a real `ParallelActive` owner (`register_parallel` + `Context` running
    /// its real `maybe_quit()` poll on another OS thread) MUST flip
    /// `main_idle_in_read_char = true` and let the parallel owner take the `C-g`,
    /// rather than Main stealing it or starving it.
    #[test]
    fn f5_idle_main_in_read_char_yields_cg_to_parallel_active_owner() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Barrier, mpsc};

        // Construct the peer owner's `Context` on its own OS carrier BEFORE
        // Main calls `start_green_runtime()` (which freezes native subr tables)
        // so it exercises the real `Context::maybe_quit()` poll on another OS thread.
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let created_barrier = Arc::new(Barrier::new(2));
        let created_bg = Arc::clone(&created_barrier);
        let ready_barrier = Arc::new(Barrier::new(2));
        let ready_bg = Arc::clone(&ready_barrier);
        let done_barrier = Arc::new(Barrier::new(2));
        let done_bg = Arc::clone(&done_barrier);
        let worker_caught = Arc::new(AtomicBool::new(false));
        let worker_caught_bg = Arc::clone(&worker_caught);
        let (req_tx, req_rx) = mpsc::channel::<neovm_value::quit::QuitRequest>();
        let bg = std::thread::spawn(move || {
            let mut worker_ctx = Context::new(crate::test_utils::unit_runtime());
            created_bg.wait();
            let worker_req = req_rx.recv().expect("receive worker QuitRequest");
            worker_ctx.quit_requested = worker_req;
            neovm_value::quit::install_quit_requested_tls(worker_ctx.quit_requested.clone());
            // Before Main enters idle read_char, worker's real `maybe_quit()`
            // MUST defer to Main and leave `quit_requested` intact.
            worker_ctx
                .maybe_quit()
                .expect("worker must defer C-g while Main is active");
            ready_bg.wait();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if worker_ctx.maybe_quit().is_err() {
                    worker_caught_bg.store(true, Ordering::Release);
                    break;
                }
                std::thread::yield_now();
            }
            done_bg.wait();
        });
        created_barrier.wait();

        let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
        let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        ctx.take_green_seat(ThreadKey::Main, Arc::clone(&control), main_rx, baton);

        let worker = ThreadKey::Worker(NonZeroU64::new(42).unwrap());
        let (_wake, _hint) = control.register_parallel(worker);
        assert_eq!(control.wait_of(worker), Some(Wait::ParallelActive));

        // Main starts Running + Runnable (not yet idle in read_char).
        assert!(control.main_owns_keyboard_quit());
        assert!(ctx.quit_requested.main_owns_keyboard_quit());

        // Raise one C-g; send the tagged handle to the real non-Main owner on
        // its OS thread, which can only take `C-g` once Main enters idle
        // `read_char` (`!keyboard_quit_deferred_to_main`).
        ctx.quit_requested.request();
        let worker_req = ctx.quit_requested.with_non_main_owner(true);
        assert!(
            worker_req.keyboard_quit_deferred_to_main(),
            "before Main enters idle read_char, parallel owner must defer C-g to Main"
        );
        req_tx.send(worker_req).expect("send worker QuitRequest");

        ready_barrier.wait();
        let prev_idle = ctx.set_read_char_idle_state(true);
        ctx.claim_pending_quit_for_idle_reader()
            .expect("idle read_char claim must succeed");
        done_barrier.wait();
        bg.join().expect("parallel owner thread join");
        ctx.set_read_char_idle_state(prev_idle);

        assert!(
            worker_caught.load(Ordering::Acquire),
            "F5: ParallelActive owner must catch C-g via maybe_quit while Main is idle in read_char"
        );
        assert!(
            ctx.raw_quit_flag_value().is_nil(),
            "F5: Main idle in read_char must NOT steal C-g from a ParallelActive owner"
        );
        assert!(
            !ctx.quit_requested.is_requested(),
            "C-g was consumed by ParallelActive owner"
        );
    }

    /// #18052 F6: Main running ANY Lisp inside idle `read_char` (process filter
    /// without timer, timer without post-timer redisplay, or a 2nd C-g while a 1st
    /// was already pending) flips `main_owns_keyboard_quit` to `true` for the
    /// callback and claims every press whose epoch moved during the callback.
    #[test]
    fn f6_main_lisp_inside_read_char_claims_cg_for_filter_timer_without_redisplay_and_second_press()
    {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        use neovm_value::value::Value;
        use std::sync::Arc;

        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
        let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        ctx.take_green_seat(ThreadKey::Main, Arc::clone(&control), main_rx, baton);

        // Enter idle-in-`read_char` state on Main (as `read_char_event_with_timeout_policy` does).
        let prev = ctx.set_read_char_idle_state(true);
        assert!(!prev);
        assert!(
            !control.main_owns_keyboard_quit(),
            "F5/F6: Main idle in read_char must NOT own keyboard C-g"
        );

        // F6(a)/(b): Lisp callback runs inside idle `read_char` under `inhibit-quit = t`
        // (no timer, no post-callback redisplay). While inside, Main owns keyboard C-g
        // (`main_owns_keyboard_quit == true`); a C-g landing during the callback is
        // visible as `quit-flag = t` and claimed by Main upon callback exit.
        let saw_qf = ctx.run_main_lisp_in_read_char(|ctx| {
            assert!(
                control.main_owns_keyboard_quit(),
                "F6: Main running Lisp inside read_char must own keyboard C-g"
            );
            ctx.set_inhibit_quit_value(Value::T);
            ctx.quit_requested.request();
            let val = ctx.eval_str("quit-flag").unwrap();
            ctx.set_inhibit_quit_value(Value::NIL);
            val
        });
        assert_eq!(saw_qf, Value::T);
        assert!(
            !control.main_owns_keyboard_quit(),
            "F6: Main returns to idle read_char after callback"
        );
        assert_eq!(
            ctx.raw_quit_flag_value(),
            Value::T,
            "F6(a)/(b): C-g during filter/timer without redisplay must be claimed into Main quit_flag"
        );
        assert!(!ctx.quit_requested.is_requested());
        ctx.set_quit_flag_value(Value::NIL);

        // F6(c): 2nd C-g lands during callback while a 1st C-g was ALREADY pending
        // before callback entry -> epoch moves, so Main still claims it on exit.
        ctx.quit_requested.request();
        assert!(ctx.quit_requested.is_requested());
        ctx.run_main_lisp_in_read_char(|ctx| {
            assert!(control.main_owns_keyboard_quit());
            ctx.quit_requested.request();
        });
        assert_eq!(
            ctx.raw_quit_flag_value(),
            Value::T,
            "F6(c): epoch move while prior C-g already pending must still be claimed by Main"
        );
        assert!(!ctx.quit_requested.is_requested());
        ctx.set_quit_flag_value(Value::NIL);
        ctx.set_read_char_idle_state(false);
    }

    #[test]
    fn quit_claim_a_new_press_earns_a_fresh_offer() {
        let (_owner, control, worker, _rx) = control_with_worker();
        let request = neovm_value::quit::QuitRequest::new();
        make_runnable(&control, worker);
        request.request();
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::PeerOwns(worker)
        );
        // The peer consumes, as its maybe_quit would.
        assert_eq!(request.take_count(), 1);
        // A later press is a new epoch: the peer is offered again, not Main.
        request.request();
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::PeerOwns(worker)
        );
    }

    /// The window the lead named (#17797): epoch E already offered, the
    /// peer still runnable, and a second press lands between the claim's
    /// observation and its take. Under a plain `take_count` Main would take
    /// both presses without an offer for the new one. The take is tied to the
    /// observed epoch, so it misses and the claim decides again: the new
    /// epoch is offered to the peer.
    #[test]
    fn quit_claim_a_press_between_observe_and_take_is_offered_not_taken() {
        let (_owner, control, worker, _rx) = control_with_worker();
        let request = neovm_value::quit::QuitRequest::new();
        make_runnable(&control, worker);
        request.request();
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::PeerOwns(worker)
        );
        let offered = request.observe().epoch;
        let producer = request.clone();
        let mut fired = false;
        control.set_between_quit_observe_and_take_for_test(Some(Box::new(move || {
            if !fired {
                fired = true;
                producer.request();
            }
        })));
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::PeerOwns(worker)
        );
        control.set_between_quit_observe_and_take_for_test(None);
        let after = request.observe();
        assert_eq!(
            after.pending, 2,
            "nothing was taken under the stale decision"
        );
        assert_eq!(after.epoch, offered.wrapping_add(1));
        assert_eq!(control.state().quit_offered_epoch, Some(after.epoch));
        // With the peer parked, the same presses are Main's.
        park_in_select(&control, worker);
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::MainOwns { presses: 2 }
        );
    }

    /// Phase 4 slice 1b: a parallel owner between tickets runs Lisp and polls
    /// `maybe_quit`, so an idle reader offers it the press as it would a
    /// runnable Baton peer; a parked owner is not a reader.
    #[test]
    fn quit_claim_offers_an_active_parallel_owner_but_not_a_parked_one() {
        let (_owner, control, worker, _rx) = control_with_worker();
        park_in_select(&control, worker);
        let parallel = ThreadKey::Worker(NonZeroU64::new(9).unwrap());
        let (_wake, _hint) = control.register_parallel(parallel);
        assert_eq!(control.wait_of(parallel), Some(Wait::ParallelActive));
        let request = neovm_value::quit::QuitRequest::new();
        request.request();
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::PeerOwns(parallel)
        );
        assert!(request.is_requested(), "the owner's poll takes it");
        // The owner parks on a mutex: Main is the only reader left.
        request.request();
        control.begin_parallel_wait(parallel, Wait::Mutex(MutexId::new(1)));
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::MainOwns { presses: 2 }
        );
        assert!(!request.is_requested());
    }

    /// #18352 item 4 (H3 ii) + N3: an actively running `Wait::ParallelActive`
    /// owner MUST keep its pending `C-g` across arbitrarily many repeated claims
    /// until it explicitly transitions out of `Wait::ParallelActive` (settled
    /// state condition, zero wall-clock sleeps).
    #[test]
    fn quit_claim_never_steals_from_active_parallel_owner_across_repeated_claims() {
        let (_owner, control, worker, _rx) = control_with_worker();
        park_in_select(&control, worker);
        let parallel = ThreadKey::Worker(NonZeroU64::new(10).unwrap());
        let (_wake, _hint) = control.register_parallel(parallel);
        assert_eq!(control.wait_of(parallel), Some(Wait::ParallelActive));
        let request = neovm_value::quit::QuitRequest::new();
        request.request();

        // Repeatedly claim: Main must NEVER exclude or steal from the active
        // parallel owner regardless of how many claim attempts occur.
        for claim_idx in 0..32u32 {
            assert_eq!(
                control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
                QuitClaim::PeerOwns(parallel),
                "claim #{claim_idx} stole C-g from active parallel owner"
            );
            assert!(
                request.is_requested(),
                "pending C-g must stay in QuitRequest for the owning parallel thread"
            );
        }

        // Only after the parallel owner stops being `Wait::ParallelActive`
        // (parks or exits without consuming) may Main claim the remaining press.
        control.begin_parallel_wait(parallel, Wait::Mutex(MutexId::new(2)));
        assert_eq!(
            control.claim_quit_for_idle_reader(ThreadKey::Main, &request),
            QuitClaim::MainOwns { presses: 1 }
        );
        assert!(!request.is_requested());
    }

    /// #18352 item 4 (H3 ii) + N3: full `claim_pending_quit_for_idle_reader` and
    /// `has_pending_quit_char_for_read_char` contract when an active parallel
    /// owner holds `inhibit-quit = t`: Main never steals `QuitRequest`, never
    /// quits, and `read_char` stays parked (`has_pending_quit_char_for_read_char()
    /// == false`) until the parallel owner explicitly consumes `C-g` itself
    /// (settled condition, zero wall-clock sleeps).
    #[test]
    fn quit_claim_parallel_owner_under_inhibit_quit_keeps_cg_and_main_does_not_quit() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        use std::sync::Arc;

        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
        let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        ctx.take_green_seat(ThreadKey::Main, Arc::clone(&control), main_rx, baton);

        let parallel = ThreadKey::Worker(NonZeroU64::new(11).unwrap());
        let (_wake, _hint) = control.register_parallel(parallel);
        assert_eq!(control.wait_of(parallel), Some(Wait::ParallelActive));

        ctx.quit_requested.request();
        let prev_idle = ctx.set_read_char_idle_state(true);
        for attempt in 0..32u32 {
            assert!(
                !ctx.has_pending_quit_char_for_read_char(),
                "attempt #{attempt}: read_char must not cut its wait short while ParallelActive peer owns C-g"
            );
            ctx.claim_pending_quit_for_idle_reader()
                .expect("claim_pending_quit_for_idle_reader");
            assert!(
                ctx.raw_quit_flag_value().is_nil(),
                "attempt #{attempt}: Main must NOT steal C-g into its own quit-flag"
            );
            assert!(
                ctx.quit_requested.is_requested(),
                "attempt #{attempt}: QuitRequest must remain pending for the parallel owner"
            );
        }

        // Parallel owner exits `inhibit-quit` and consumes C-g itself.
        assert_eq!(ctx.quit_requested.take_count(), 1);
        assert!(!ctx.quit_requested.is_requested());
        assert!(!ctx.has_pending_quit_char_for_read_char());
        ctx.claim_pending_quit_for_idle_reader()
            .expect("claim after peer consumed");
        ctx.set_read_char_idle_state(prev_idle);
        assert!(ctx.raw_quit_flag_value().is_nil(), "Main never quit");
    }

    /// #18052 S3: (a) `RestoreGuard::drop` inside `run_main_lisp_in_read_char`
    /// MUST take only presses that landed DURING Main's callback, leaving a
    /// `ParallelActive` peer's preexisting press untouched; (b) raw quit-flag
    /// writes (`set_quit_flag_raw_value`) MUST NOT clear a peer's `QuitRequest`
    /// or `force_quit_count`; (c) Main's `maybe_quit_preserving_quit_request`
    /// (used by `WaitQuitPolicy::CheckQuit` while a `ParallelActive` peer is
    /// live) MUST leave `quit_requested` untouched while still honoring Main's
    /// own `raw_quit_flag`.
    #[test]
    fn s3_main_callback_raw_writes_and_check_quit_wait_never_erase_parallel_peer_press() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        use neovm_value::value::Value;
        use std::sync::Arc;

        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(ctx.start_green_runtime().unwrap());
        let control = ctx.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        ctx.take_green_seat(ThreadKey::Main, Arc::clone(&control), main_rx, baton);

        let parallel = ThreadKey::Worker(NonZeroU64::new(12).unwrap());
        let (_wake, _hint) = control.register_parallel(parallel);
        assert!(ctx.has_parallel_active_peer());

        // (a) Peer already has 1 pending press before Main enters a read_char
        // Lisp callback; inside the callback `maybe_quit()` with
        // `inhibit-quit = nil` must NOT drain the peer's preexisting press
        // (SF2), while 1 NEW press landing during the callback IS claimed by
        // Main (leaving the peer's 1 press intact in QuitRequest).
        ctx.quit_requested.request();
        let prev_idle = ctx.set_read_char_idle_state(true);
        ctx.run_main_lisp_in_read_char(|ctx| {
            ctx.maybe_quit().expect(
                "SF2: maybe_quit during Main callback must not drain preexisting peer press",
            );
            assert_eq!(
                ctx.quit_requested.observe().pending,
                1,
                "SF2: maybe_quit inside Main callback must leave preexisting peer press intact"
            );
            ctx.quit_requested.request();
        });
        ctx.set_read_char_idle_state(prev_idle);
        assert_eq!(ctx.raw_quit_flag_value(), Value::T);
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "S3(a): run_main_lisp_in_read_char must leave ParallelActive peer's preexisting press intact"
        );

        // (b) Raw writes (used by command_loop_1 empty-key fallback and
        // read_key_sequence_with_options rejected menu) must leave the peer's
        // pending press AND force_quit_count untouched.
        let fqc_before = ctx.quit_requested.force_quit_count_for_test();
        assert!(fqc_before >= 1);
        ctx.set_quit_flag_raw_value(Value::NIL);
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "S3(b): set_quit_flag_raw_value(NIL) must not erase peer press"
        );
        assert_eq!(
            ctx.quit_requested.force_quit_count_for_test(),
            fqc_before,
            "S3(b): set_quit_flag_raw_value(NIL) must not reset force_quit_count"
        );
        ctx.set_quit_flag_raw_value(Value::T);
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "S3(b): set_quit_flag_raw_value(T) must not erase peer press"
        );
        ctx.set_quit_flag_raw_value(Value::NIL);

        // (c) Main blocked in CheckQuit wait (`maybe_quit_preserving_quit_request`)
        // while peer is ParallelActive leaves peer's press intact and does NOT quit.
        ctx.set_inhibit_quit_value(Value::NIL);
        ctx.maybe_quit_preserving_quit_request()
            .expect("S3(c): CheckQuit wait must not steal ParallelActive peer's C-g");
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "S3(c): peer's pending C-g must survive Main's CheckQuit wait poll"
        );

        // Yet Main's OWN raw `quit_flag` (e.g. from `thread-signal`) still quits
        // Main without disturbing the peer's pending `quit_requested`.
        ctx.set_quit_flag_raw_value(Value::T);
        assert!(
            ctx.maybe_quit_preserving_quit_request().is_err(),
            "S3(c): Main's own raw quit_flag must still interrupt CheckQuit wait"
        );
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "S3(c): Main signaling its own raw quit_flag must leave peer press intact"
        );

        // Peer drains its own press cleanly.
        assert_eq!(ctx.quit_requested.take_count(), 1);
    }

    #[test]
    fn ended_service_owner_mint_accepts_exact_world_and_preserves_sibling_reservations() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        let sibling = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let slice = continuation_slice(key, requester);
        let sibling_phase = ServicePhase::Continuing(ContinuationEligibility::Reserved);
        for phase in [
            ServicePhase::Continuing(ContinuationEligibility::Reserved),
            ServicePhase::Continuing(ContinuationEligibility::Released),
            ServicePhase::Resuming(ContinuationEligibility::Reserved),
            ServicePhase::Resuming(ContinuationEligibility::Released),
        ] {
            {
                let mut state = control.state();
                Control::set_wait(&mut state, requester, Wait::Exited);
                state.services.insert(
                    key,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase,
                    },
                );
                state.services.insert(
                    sibling,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase: sibling_phase,
                    },
                );
                state.pending_services = VecDeque::from([sibling, key]);
            }
            assert!(baton.held_here());
            let ended = control.ended_service_owner(&slice, &baton).unwrap();
            assert_eq!(ended.key(), key);
            assert_eq!(ended.requester(), requester);
            let state = control.state();
            assert_eq!(state.services.len(), 2);
            assert_eq!(state.services[&key].requester, requester);
            assert_eq!(state.services[&key].phase, phase);
            assert_eq!(state.services[&sibling].requester, requester);
            assert_eq!(state.services[&sibling].phase, sibling_phase);
            assert_eq!(state.pending_services, VecDeque::from([sibling, key]));
            assert_eq!(state.waits[&requester], Wait::Exited);
        }
    }

    #[test]
    fn ended_continuation_authority_survives_indexed_whole_key_retirement() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let other = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let key = host_key();
        let nested = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let sibling = HostRequestKey::for_test(NonZeroU64::new(3).unwrap());
        let original = Wait::Join(other);
        let nested_phase = ServicePhase::Continuing(ContinuationEligibility::Reserved);
        let sibling_phase = ServicePhase::Reserved;
        let slice = continuation_slice(key, requester);
        for (phase, ended_phase) in [
            (
                ServicePhase::Continuing(ContinuationEligibility::Reserved),
                EndedContinuationPhase::Continuing(ContinuationEligibility::Reserved),
            ),
            (
                ServicePhase::Continuing(ContinuationEligibility::Released),
                EndedContinuationPhase::Continuing(ContinuationEligibility::Released),
            ),
            (
                ServicePhase::Resuming(ContinuationEligibility::Reserved),
                EndedContinuationPhase::Resuming(ContinuationEligibility::Reserved),
            ),
            (
                ServicePhase::Resuming(ContinuationEligibility::Released),
                EndedContinuationPhase::Resuming(ContinuationEligibility::Released),
            ),
        ] {
            let receiver = {
                let mut state = control.state();
                Control::set_wait(&mut state, ThreadKey::Main, original);
                Control::set_wait(&mut state, requester, Wait::Exited);
                Control::set_wait(&mut state, other, Wait::HostRequest(sibling));
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                state.services.insert(
                    key,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase,
                    },
                );
                state.services.insert(
                    nested,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase: nested_phase,
                    },
                );
                state.services.insert(
                    sibling,
                    ServiceMetadata {
                        requester: other,
                        kind: ServiceKind::NativeHost,
                        tier: ServiceTier::Baton,
                        phase: sibling_phase,
                    },
                );
                state.pending_services = VecDeque::from([key, sibling]);
                let receiver = control.remove_key(&mut state, requester);
                assert!(!state.waits.contains_key(&requester));
                assert!(!state.participants.contains_key(&requester));
                assert!(!state.physical.contains_key(&requester));
                assert_eq!(state.services[&key].phase, ServicePhase::Ended(ended_phase));
                assert_eq!(
                    state.services[&nested].phase,
                    ServicePhase::Ended(EndedContinuationPhase::Continuing(
                        ContinuationEligibility::Reserved
                    ))
                );
                assert_eq!(state.services[&sibling].phase, sibling_phase);
                assert_eq!(Control::pending_native(&state), NativeWork::Ready);
                assert_eq!(Control::queued_native_work(&state), NativeWork::Ready);
                assert_eq!(Control::pick_service(&mut state), Some(NativeTurn::Pump));
                assert_eq!(state.waits[&ThreadKey::Main], original);
                assert!(state.ready.is_empty());
                receiver
            };
            drop(receiver);
            let ended = control.ended_service_owner(&slice, &baton).unwrap();
            assert_eq!(ended.key(), key);
            assert_eq!(ended.requester(), requester);
            let mut state = control.state();
            // Test the metadata removal without manufacturing a native settlement
            // receipt. Production can remove it only after the actor settles.
            Control::finish_ended_continuation_metadata(&mut state, &slice).unwrap();
            assert!(!state.services.contains_key(&key));
            assert!(state.services.contains_key(&nested));
            assert_eq!(state.services[&sibling].phase, sibling_phase);
            assert_eq!(state.waits[&other], Wait::HostRequest(sibling));
            assert!(!state.waits.contains_key(&requester));
            assert_eq!(state.waits[&ThreadKey::Main], original);
        }
    }

    #[test]
    fn indexed_removal_without_observed_exit_cannot_mint_continuation_authority() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        for phase in [
            ServicePhase::Continuing(ContinuationEligibility::Reserved),
            ServicePhase::Continuing(ContinuationEligibility::Released),
            ServicePhase::Resuming(ContinuationEligibility::Reserved),
            ServicePhase::Resuming(ContinuationEligibility::Released),
        ] {
            let scratch = Control::default();
            let receiver = {
                let mut state = scratch.state();
                state.services.insert(
                    key,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase,
                    },
                );
                let receiver = scratch.remove_key(&mut state, requester);
                assert_eq!(state.services[&key].phase, phase);
                assert_eq!(Control::pending_native(&state), NativeWork::Idle);
                assert_eq!(
                    Control::validate_ended_continuation(
                        &state,
                        &continuation_slice(key, requester)
                    ),
                    Err(ServiceRefusal::WrongServiceState)
                );
                receiver
            };
            drop(receiver);
        }
    }

    #[test]
    fn ended_service_owner_mint_rejects_live_requester_without_consuming_reservation() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        let slice = continuation_slice(key, requester);
        let phase = ServicePhase::Continuing(ContinuationEligibility::Released);
        for wait in [Wait::Runnable, Wait::HostRequest(key)] {
            {
                let mut state = control.state();
                Control::set_wait(&mut state, requester, wait);
                state.services.insert(
                    key,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase,
                    },
                );
                state.pending_services = VecDeque::from([key]);
            }
            assert_eq!(
                control.ended_service_owner(&slice, &baton).unwrap_err(),
                ServiceRefusal::WrongServiceState
            );
            let state = control.state();
            assert_eq!(state.services.len(), 1);
            assert_eq!(state.services[&key].requester, requester);
            assert_eq!(state.services[&key].phase, phase);
            assert_eq!(state.pending_services, VecDeque::from([key]));
            assert_eq!(state.waits[&requester], wait);
        }
    }

    #[test]
    fn ended_service_owner_mint_rejects_foreign_control_with_matching_ended_metadata() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let foreign = Control::default();
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        let slice = continuation_slice(key, requester);
        let phase = ServicePhase::Resuming(ContinuationEligibility::Released);
        for scheduler in [control.as_ref(), &foreign] {
            let mut state = scheduler.state();
            Control::set_wait(&mut state, requester, Wait::Exited);
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
            state.pending_services = VecDeque::from([key]);
        }
        assert!(baton.held_here());
        assert_eq!(
            foreign.ended_service_owner(&slice, &baton).unwrap_err(),
            ServiceRefusal::WrongServiceState
        );
        let ended = control.ended_service_owner(&slice, &baton).unwrap();
        assert_eq!(ended.key(), key);
        assert_eq!(ended.requester(), requester);
        for scheduler in [control.as_ref(), &foreign] {
            let state = scheduler.state();
            assert_eq!(state.services.len(), 1);
            assert_eq!(state.services[&key].requester, requester);
            assert_eq!(state.services[&key].phase, phase);
            assert_eq!(state.pending_services, VecDeque::from([key]));
            assert_eq!(state.waits[&requester], Wait::Exited);
        }
    }

    #[test]
    fn ended_owner_continuation_selects_native_cleanup_driver_without_resuming_main() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        let original = Wait::Join(requester);
        for phase in [
            ServicePhase::Continuing(ContinuationEligibility::Reserved),
            ServicePhase::Continuing(ContinuationEligibility::Released),
            ServicePhase::Resuming(ContinuationEligibility::Reserved),
            ServicePhase::Resuming(ContinuationEligibility::Released),
        ] {
            let mut state = ControlState::default();
            Control::set_wait(&mut state, ThreadKey::Main, original);
            Control::set_wait(&mut state, requester, Wait::Runnable);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
            assert_eq!(Control::pending_native(&state), NativeWork::Idle);
            assert_eq!(
                Control::pick_service(&mut state),
                None,
                "a live continuation must not become runnable native cleanup"
            );
            Control::set_wait(&mut state, requester, Wait::Exited);
            assert_eq!(Control::pending_native(&state), NativeWork::Ready);
            assert_eq!(Control::pick_service(&mut state), Some(NativeTurn::Pump));
            assert_eq!(
                state.services[&key].phase, phase,
                "native cleanup needs the exact ended-phase proof"
            );
            assert_eq!(
                Control::validate_ended_continuation(&state, &continuation_slice(key, requester)),
                Ok(())
            );
            assert_eq!(state.waits[&ThreadKey::Main], original);
            assert_eq!(state.waits[&requester], Wait::Exited);
            assert_eq!(
                state.physical[&ThreadKey::Main],
                OwnerLocation::NativeDriving
            );
            assert!(state.ready.is_empty());
        }
        let mut unknown = ControlState::default();
        unknown.services.insert(
            key,
            ServiceMetadata {
                tier: ServiceTier::Baton,
                requester,
                kind: ServiceKind::NativeHost,
                phase: ServicePhase::Continuing(ContinuationEligibility::Released),
            },
        );
        assert_eq!(
            Control::pending_native(&unknown),
            NativeWork::Idle,
            "an absent owner record is not an explicit exit proof"
        );
    }

    #[test]
    fn ended_owner_queued_resume_keeps_phase_and_other_service_reservation() {
        let ended = ThreadKey::Worker(NonZeroU64::MIN);
        let live = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let key = host_key();
        let sibling = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let phase = ServicePhase::Resuming(ContinuationEligibility::Released);
        let original = Wait::Join(live);
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, original);
        Control::set_wait(&mut state, ended, Wait::Exited);
        Control::set_wait(&mut state, live, Wait::HostRequest(sibling));
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        state.services.insert(
            key,
            ServiceMetadata {
                tier: ServiceTier::Baton,
                requester: ended,
                kind: ServiceKind::NativeHost,
                phase,
            },
        );
        state.services.insert(
            sibling,
            ServiceMetadata {
                requester: live,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::Reserved,
            },
        );
        state.pending_services = VecDeque::from([key, sibling]);
        assert_eq!(
            Control::pick_service(&mut state),
            Some(NativeTurn::Pump),
            "an ended resume must never select a requester ContinuationTurn"
        );
        assert_eq!(state.services[&key].phase, phase);
        assert_eq!(
            Control::validate_ended_continuation(&state, &continuation_slice(key, ended)),
            Ok(())
        );
        assert_eq!(state.services[&sibling].phase, ServicePhase::Reserved);
        assert_eq!(state.pending_services, VecDeque::from([sibling]));
        assert_eq!(state.waits[&ThreadKey::Main], original);
        assert_eq!(state.waits[&live], Wait::HostRequest(sibling));
        assert!(state.ready.is_empty());
        // This private metadata transition is tested independently of the
        // production settlement mint; it cannot acknowledge or retire roots.
        assert_eq!(
            Control::finish_ended_continuation_metadata(
                &mut state,
                &continuation_slice(key, ended)
            ),
            Ok(())
        );
        assert!(!state.services.contains_key(&key));
        assert_eq!(state.services[&sibling].phase, ServicePhase::Reserved);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        assert_eq!(
            Control::pick_service(&mut state),
            Some(NativeTurn::Service {
                key: sibling,
                tier: ServiceTier::Baton
            })
        );
        assert_eq!(state.waits[&ThreadKey::Main], original);
    }

    #[test]
    fn ended_owner_cleanup_precedes_unrelated_real_wait_main_eligibility() {
        let ended = ThreadKey::Worker(NonZeroU64::MIN);
        let other = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let key = host_key();
        let unrelated = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        for phase in [
            ServicePhase::Continuing(ContinuationEligibility::Reserved),
            ServicePhase::Continuing(ContinuationEligibility::Released),
            ServicePhase::Resuming(ContinuationEligibility::Reserved),
            ServicePhase::Resuming(ContinuationEligibility::Released),
        ] {
            let mut state = ControlState::default();
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
            Control::set_wait(&mut state, ended, Wait::Exited);
            Control::set_wait(&mut state, other, Wait::HostRequest(unrelated));
            Control::enqueue_ready(&mut state, ThreadKey::Main);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester: ended,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
            state.services.insert(
                unrelated,
                ServiceMetadata {
                    requester: other,
                    kind: ServiceKind::NativeHost,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::RealWait,
                },
            );
            assert!(matches!(
                Control::choose_native_metadata(&mut state, NativePumpPurpose::Serving),
                NativePumpChoice::Native(NativeTurn::Pump)
            ));
            assert_eq!(state.services[&key].phase, phase);
            assert_eq!(state.services[&unrelated].phase, ServicePhase::RealWait);
            assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
            assert_eq!(
                state.ready.front(),
                Some(&ThreadKey::Main),
                "cleanup cannot consume main's ordinary FIFO eligibility"
            );
            Control::finish_ended_continuation_metadata(
                &mut state,
                &continuation_slice(key, ended),
            )
            .unwrap();
            assert!(
                matches!(
                    Control::choose_native_metadata(&mut state, NativePumpPurpose::Serving),
                    NativePumpChoice::OriginalMain
                ),
                "the unrelated real wait keeps its original eligibility after exact cleanup"
            );
            assert!(state.ready.is_empty());
        }
    }

    #[test]
    fn settled_last_ended_continuation_returns_main_its_existing_ready_turn() {
        let ended = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        for purpose in [NativePumpPurpose::Serving, NativePumpPurpose::Draining] {
            let scratch = Control::default();
            let receiver = {
                let mut state = scratch.state();
                Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
                Control::enqueue_ready(&mut state, ThreadKey::Main);
                Control::set_wait(&mut state, ended, Wait::Exited);
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
                state.services.insert(
                    key,
                    ServiceMetadata {
                        requester: ended,
                        kind: ServiceKind::NativeHost,
                        tier: ServiceTier::Baton,
                        phase: ServicePhase::Continuing(ContinuationEligibility::Reserved),
                    },
                );
                let receiver = scratch.remove_key(&mut state, ended);
                assert!(matches!(
                    Control::choose_native_metadata(&mut state, purpose),
                    NativePumpChoice::Native(NativeTurn::Pump)
                ));
                assert_eq!(state.ready.front(), Some(&ThreadKey::Main));
                // This tests only the scheduler transition, not a manufactured actor
                // receipt. Production removes it through finish_ended_continuation.
                Control::finish_ended_continuation_metadata(
                    &mut state,
                    &continuation_slice(key, ended),
                )
                .unwrap();
                assert!(matches!(
                    Control::choose_native_metadata(&mut state, purpose),
                    NativePumpChoice::OriginalMain
                ));
                assert!(state.services.is_empty());
                assert!(state.ready.is_empty());
                assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
                assert_eq!(state.physical[&ThreadKey::Main], OwnerLocation::Running);
                assert!(!state.waits.contains_key(&ended));
                receiver
            };
            drop(receiver);
        }
    }

    #[test]
    fn ended_owner_continuation_exit_notifies_registered_native_source() {
        let _harness = crate::test_utils::unit_harness();
        use crate::host_effect::wake::{ControlDestination, ControlNudge, ControlWakeOutcome};
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let manager = crate::emacs_core::eval::data::process_state::ProcessManager::new();
        let control = Control::default();
        let _main = control.register_main();
        let _worker = control.register_worker(worker);
        control.install_select(
            crate::emacs_core::eval::process_hooks::select::register_manager(&manager),
        );
        let key = host_key();
        let phase = ServicePhase::Continuing(ContinuationEligibility::Released);
        {
            let mut state = control.state();
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Join(worker));
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester: worker,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
            assert_eq!(Control::pending_native(&state), NativeWork::Idle);
        }
        let source = control.native_pump_source().unwrap();
        let armed = source.arm(ControlDestination::NativeMain).unwrap();
        assert_eq!(armed.poll(), None);
        control.publish_owner_exit(worker);
        assert_eq!(
            armed.poll(),
            Some(ControlWakeOutcome::ControlReady(
                ControlNudge::SchedulerReady
            ))
        );
        let state = control.state();
        assert_eq!(
            Control::pending_native(&state),
            NativeWork::Ready,
            "the exit fact must be durable before native readiness is observed"
        );
        assert_eq!(state.services[&key].phase, phase);
        assert_eq!(state.waits[&worker], Wait::Exited);
        assert_eq!(
            state.physical[&ThreadKey::Main],
            OwnerLocation::NativeReleased,
            "the notification cannot fabricate physical reacquisition"
        );
    }

    #[test]
    fn intermediate_return_retains_parent_and_preserves_main_wait_and_fifo() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let waiting_for = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let queued = ThreadKey::Worker(NonZeroU64::new(3).unwrap());
        let key = host_key();
        let slice = continuation_slice(key, requester);
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Join(waiting_for));
        Control::set_wait(&mut state, requester, Wait::HostRequest(key));
        Control::set_wait(&mut state, queued, Wait::Runnable);
        Control::enqueue_ready(&mut state, queued);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Serving(key));
        state.services.insert(
            key,
            ServiceMetadata {
                tier: ServiceTier::Baton,
                requester,
                kind: ServiceKind::NativeHost,
                phase: ServicePhase::Serving,
            },
        );
        assert_eq!(Control::intermediate_metadata(&mut state, &slice), Ok(()));
        assert_eq!(
            state.services[&key].phase,
            ServicePhase::Continuing(ContinuationEligibility::Reserved)
        );
        assert_eq!(state.waits[&ThreadKey::Main], Wait::Join(waiting_for));
        assert_eq!(state.waits[&requester], Wait::Runnable);
        assert_eq!(state.physical[&requester], OwnerLocation::Running);
        assert_eq!(state.physical[&ThreadKey::Main], OwnerLocation::Receiving);
        assert_eq!(
            state.ready.iter().copied().collect::<Vec<_>>(),
            vec![queued]
        );
        assert!(!Control::service_ready(&state));
        assert_eq!(Control::pending_native(&state), NativeWork::Idle);
    }

    #[test]
    fn continuing_release_marks_nested_ancestry_but_not_another_owner() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let other = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let parent = host_key();
        let child = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let foreign = HostRequestKey::for_test(NonZeroU64::new(3).unwrap());
        let mut state = ControlState::default();
        for (key, owner) in [(parent, requester), (child, requester), (foreign, other)] {
            state.services.insert(
                key,
                ServiceMetadata {
                    requester: owner,
                    kind: ServiceKind::NativeHost,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::Continuing(ContinuationEligibility::Reserved),
                },
            );
        }
        Control::note_continuation_release(&mut state, requester);
        for key in [parent, child] {
            assert_eq!(
                state.services[&key].phase,
                ServicePhase::Continuing(ContinuationEligibility::Released)
            );
        }
        assert_eq!(
            state.services[&foreign].phase,
            ServicePhase::Continuing(ContinuationEligibility::Reserved)
        );
        assert_eq!(Control::pending_native(&state), NativeWork::Idle);
    }

    #[test]
    fn continuation_resume_retains_real_release_across_close_and_queued_native_turn() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        let slice = continuation_slice(key, requester);
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Join(requester));
        Control::set_wait(&mut state, requester, Wait::Runnable);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        state.physical.insert(requester, OwnerLocation::Running);
        state.services.insert(
            key,
            ServiceMetadata {
                tier: ServiceTier::Baton,
                requester,
                kind: ServiceKind::NativeHost,
                phase: ServicePhase::Continuing(ContinuationEligibility::Released),
            },
        );
        state.closing = true;
        assert_eq!(Control::resume_owner_metadata(&mut state, &slice), Ok(()));
        state.pending_services.push_back(key);
        assert_eq!(
            state.services[&key].phase,
            ServicePhase::Resuming(ContinuationEligibility::Released)
        );
        assert_eq!(state.waits[&requester], Wait::HostRequest(key));
        assert!(state.ready.is_empty());
        assert_eq!(
            Control::pick_service(&mut state),
            Some(NativeTurn::Continuation(key))
        );
        assert_eq!(state.services[&key].phase, ServicePhase::ServingAfterWait);
        assert_eq!(state.waits[&ThreadKey::Main], Wait::Join(requester));
    }

    #[test]
    fn prepared_local_transfer_preserves_main_wait_and_ordinary_fifo() {
        let key = host_key();
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        state.main_os_thread = Some(std::thread::current().id());
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        Control::set_wait(&mut state, worker, Wait::Runnable);
        Control::enqueue_ready(&mut state, worker);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Running);
        state.services.insert(
            key,
            ServiceMetadata {
                requester: ThreadKey::Main,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::Reserved,
            },
        );
        assert_eq!(
            Control::transfer_local_metadata(
                &mut state,
                key,
                ThreadKey::Main,
                std::thread::current().id()
            ),
            Ok(())
        );
        assert_eq!(state.services[&key].phase, ServicePhase::Serving);
        assert_eq!(
            state.physical[&ThreadKey::Main],
            OwnerLocation::Serving(key)
        );
        assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
        assert_eq!(
            state.ready.iter().copied().collect::<Vec<_>>(),
            vec![worker]
        );
    }

    #[test]
    fn local_intermediate_round_trip_never_changes_main_wait_or_enqueues_it() {
        let key = host_key();
        let slice = continuation_slice(key, ThreadKey::Main);
        for phase in [ServicePhase::Serving, ServicePhase::ServingAfterWait] {
            let mut state = ControlState::default();
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Serving(key));
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester: ThreadKey::Main,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
            assert_eq!(Control::intermediate_metadata(&mut state, &slice), Ok(()));
            assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
            assert_eq!(state.physical[&ThreadKey::Main], OwnerLocation::Running);
            assert!(state.ready.is_empty());
            assert_eq!(Control::resume_local_metadata(&mut state, &slice), Ok(()));
            assert_eq!(state.services[&key].phase, phase);
            assert_eq!(
                state.physical[&ThreadKey::Main],
                OwnerLocation::Serving(key)
            );
            assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
            assert!(state.ready.is_empty());
        }
    }

    #[test]
    fn pending_local_native_request_cannot_resume_unrelated_main_before_done() {
        let key = host_key();
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        Control::enqueue_ready(&mut state, ThreadKey::Main);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
        state.services.insert(
            key,
            ServiceMetadata {
                requester: ThreadKey::Main,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::RealWait,
            },
        );
        assert!(matches!(
            Control::choose_native_metadata(&mut state, NativePumpPurpose::Serving),
            NativePumpChoice::Native(NativeTurn::Pump)
        ));
        assert_eq!(state.ready.front(), Some(&ThreadKey::Main));
        assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
    }

    #[test]
    fn ended_continuation_cleanup_refuses_live_owner_and_keeps_nested_parent() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let key = host_key();
        let parent = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let slice = continuation_slice(key, requester);
        let mut state = ControlState::default();
        Control::set_wait(&mut state, requester, Wait::Runnable);
        for key in [key, parent] {
            state.services.insert(
                key,
                ServiceMetadata {
                    requester,
                    kind: ServiceKind::NativeHost,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::Continuing(ContinuationEligibility::Released),
                },
            );
        }
        assert_eq!(
            Control::finish_ended_continuation_metadata(&mut state, &slice),
            Err(ServiceRefusal::WrongServiceState)
        );
        assert!(state.services.contains_key(&key));
        Control::set_wait(&mut state, requester, Wait::Exited);
        assert_eq!(
            Control::finish_ended_continuation_metadata(&mut state, &slice),
            Ok(())
        );
        assert!(!state.services.contains_key(&key));
        assert!(state.services.contains_key(&parent));
        assert_eq!(state.waits[&requester], Wait::Exited);
    }

    #[test]
    fn wrong_intermediate_slice_does_not_consume_the_rightful_reservation() {
        let key = host_key();
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let foreign = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let mut state = ControlState::default();
        Control::set_wait(&mut state, foreign, Wait::HostRequest(key));
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Serving(key));
        state.services.insert(
            key,
            ServiceMetadata {
                tier: ServiceTier::Baton,
                requester,
                kind: ServiceKind::NativeHost,
                phase: ServicePhase::Serving,
            },
        );
        let wrong = continuation_slice(key, foreign);
        assert_eq!(
            Control::intermediate_metadata(&mut state, &wrong),
            Err(ServiceRefusal::WrongServiceState)
        );
        assert_eq!(state.services[&key].phase, ServicePhase::Serving);
        assert_eq!(
            state.physical[&ThreadKey::Main],
            OwnerLocation::Serving(key)
        );
        assert_eq!(state.waits[&foreign], Wait::HostRequest(key));
    }

    #[test]
    fn in_flight_resume_is_intercepted_before_worker_restore() {
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let later = ThreadKey::Worker(NonZeroU64::new(2).expect("nonzero"));
        let original_main_wait = Wait::Join(worker);
        let mut state = ControlState::default();
        state.waits.insert(ThreadKey::Main, original_main_wait);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        state.waits.insert(worker, Wait::Runnable);
        state.physical.insert(worker, OwnerLocation::Running);
        state.waits.insert(later, Wait::Runnable);
        state.ready.push_back(later);
        state.services.insert(
            host_key(),
            ServiceMetadata {
                requester: later,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::Reacquiring,
            },
        );
        state
            .pending_acquires
            .push_back(NativeAcquire::Service(host_key()));
        assert_eq!(
            Control::intercept_ready(&mut state, worker),
            Some(NativeTurn::Service {
                key: host_key(),
                tier: ServiceTier::Baton
            })
        );
        assert_eq!(state.physical.get(&worker), Some(&OwnerLocation::Receiving));
        assert_eq!(
            state.ready.iter().copied().collect::<Vec<_>>(),
            vec![worker, later]
        );
        assert_eq!(state.waits.get(&ThreadKey::Main), Some(&original_main_wait));
    }

    #[test]
    fn ordinary_acquire_without_a_service_does_not_enqueue_itself() {
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        state.waits.insert(worker, Wait::Runnable);
        state.physical.insert(worker, OwnerLocation::Receiving);
        assert_eq!(Control::intercept_ready(&mut state, worker), None);
        assert_eq!(state.physical.get(&worker), Some(&OwnerLocation::Running));
        assert!(state.ready.is_empty());
    }

    #[test]
    fn native_completion_acquire_precedes_fifo_without_completing_main_wait() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let unrelated = ThreadKey::Worker(NonZeroU64::new(2).expect("nonzero"));
        let original = Wait::Join(requester);
        let mut state = ControlState::default();
        state.waits.insert(ThreadKey::Main, original);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        state.waits.insert(unrelated, Wait::Runnable);
        state.ready.push_back(unrelated);
        state.services.insert(
            host_key(),
            ServiceMetadata {
                tier: ServiceTier::Baton,
                requester,
                kind: ServiceKind::NativeHost,
                phase: ServicePhase::Reacquiring,
            },
        );
        state
            .pending_acquires
            .push_back(NativeAcquire::Service(host_key()));
        assert!(Control::service_ready(&state));
        assert_eq!(
            Control::pick_service(&mut state),
            Some(NativeTurn::Service {
                key: host_key(),
                tier: ServiceTier::Baton
            })
        );
        assert_eq!(state.waits.get(&ThreadKey::Main), Some(&original));
        assert_eq!(state.ready.front(), Some(&unrelated));
        assert_eq!(
            state
                .services
                .get(&host_key())
                .map(|metadata| metadata.phase),
            Some(ServicePhase::ServingAfterWait)
        );
    }

    #[test]
    fn suspended_native_main_retains_its_exact_fifo_place() {
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let later = ThreadKey::Worker(NonZeroU64::new(2).expect("nonzero"));
        let mut state = ControlState::default();
        for key in [ThreadKey::Main, worker, later] {
            state.waits.insert(key, Wait::Runnable);
            state.ready.push_back(key);
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        assert_eq!(Control::pick(&mut state), Some((worker, None)));
        assert_eq!(
            state.ready.iter().copied().collect::<Vec<_>>(),
            vec![ThreadKey::Main, later]
        );
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        assert_eq!(Control::pick(&mut state), Some((ThreadKey::Main, None)));
    }

    #[test]
    fn native_reacquire_precedes_a_later_reserved_host_request() {
        let key = host_key();
        let later = HostRequestKey::for_test(NonZeroU64::new(2).expect("nonzero"));
        let mut state = ControlState::default();
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        for (key, phase) in [
            (key, ServicePhase::Reacquiring),
            (later, ServicePhase::Reserved),
        ] {
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester: ThreadKey::Worker(NonZeroU64::MIN),
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
        }
        state
            .pending_acquires
            .push_back(NativeAcquire::Service(key));
        state.pending_services.push_back(later);
        assert_eq!(
            Control::pick_service(&mut state),
            Some(NativeTurn::Service {
                key: key,
                tier: ServiceTier::Baton
            })
        );
        assert_eq!(state.pending_services.front(), Some(&later));
        assert_eq!(
            Control::pick_service(&mut state),
            None,
            "one native main service at a time"
        );
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        assert_eq!(
            Control::pick_service(&mut state),
            Some(NativeTurn::Service {
                key: later,
                tier: ServiceTier::Baton
            })
        );
    }

    #[test]
    fn native_pump_serves_b_without_completing_pending_a_or_main_wait() {
        let a = host_key();
        let b = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let owner_a = ThreadKey::Worker(NonZeroU64::MIN);
        let owner_b = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let original_wait = Wait::Join(owner_a);
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, original_wait);
        Control::set_wait(&mut state, owner_a, Wait::HostRequest(a));
        Control::set_wait(&mut state, owner_b, Wait::HostRequest(b));
        for (key, requester, phase) in [
            (a, owner_a, ServicePhase::RealWait),
            (b, owner_b, ServicePhase::Reserved),
        ] {
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
        }
        state.pending_services.push_back(b);
        state.pending_acquires.push_back(NativeAcquire::Pump);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        assert_eq!(Control::pick_service(&mut state), Some(NativeTurn::Pump));
        assert_eq!(state.services[&a].phase, ServicePhase::RealWait);
        assert!(
            matches!(Control::choose_native_metadata(&mut state, NativePumpPurpose::Serving), NativePumpChoice::Native(NativeTurn::Service { key: key, tier: ServiceTier::Baton }) if key == b)
        );
        assert_eq!(state.services[&a].phase, ServicePhase::RealWait);
        assert_eq!(state.services[&b].phase, ServicePhase::Serving);
        assert_eq!(state.waits[&ThreadKey::Main], original_wait);

        let slice_b = ReservedServiceSlice {
            key: b,
            requester: owner_b,
            _confined: PhantomData,
        };
        assert_eq!(Control::defer_native_metadata(&mut state, &slice_b), Ok(()));
        assert_eq!(state.services[&a].phase, ServicePhase::RealWait);
        assert_eq!(state.services[&b].phase, ServicePhase::PendingNative);
        let slice_a = ReservedServiceSlice {
            key: a,
            requester: owner_a,
            _confined: PhantomData,
        };
        assert_eq!(
            Control::enter_native_completion_metadata(&mut state, &slice_a),
            Ok(())
        );
        assert_eq!(state.services[&a].phase, ServicePhase::ServingAfterWait);
        assert_eq!(state.services[&b].phase, ServicePhase::PendingNative);
        assert_eq!(state.waits[&ThreadKey::Main], original_wait);
        assert!(
            state.ready.is_empty(),
            "native hops cannot enqueue a Lisp continuation"
        );
    }

    #[test]
    fn pending_native_record_keeps_no_runnable_scheduler_in_the_driver() {
        let key = host_key();
        let owner = ThreadKey::Worker(NonZeroU64::MIN);
        let original_wait = Wait::Join(owner);
        for phase in [ServicePhase::PendingNative, ServicePhase::RealWait] {
            let mut state = ControlState::default();
            Control::set_wait(&mut state, ThreadKey::Main, original_wait);
            Control::set_wait(&mut state, owner, Wait::HostRequest(key));
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester: owner,
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
            assert_eq!(Control::pick(&mut state), None);
            assert_eq!(Control::queued_native_work(&state), NativeWork::Idle);
            assert!(!Control::service_ready(&state));
            assert_eq!(Control::pick_service(&mut state), Some(NativeTurn::Pump));
            assert_eq!(state.services[&key].phase, phase);
            assert_eq!(
                state.physical[&ThreadKey::Main],
                OwnerLocation::NativeDriving
            );
            assert_eq!(state.waits[&ThreadKey::Main], original_wait);
            assert!(state.ready.is_empty());
        }
    }

    #[test]
    fn stale_native_pump_acquire_does_not_revive_a_drained_record() {
        let owner = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        let original = Wait::Join(owner);
        Control::set_wait(&mut state, ThreadKey::Main, original);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        state.pending_acquires.push_back(NativeAcquire::Pump);
        assert_eq!(Control::queued_native_work(&state), NativeWork::Idle);
        assert!(!Control::service_ready(&state));
        assert_eq!(Control::pick_service(&mut state), None);
        assert!(state.pending_acquires.is_empty());
        assert_eq!(state.waits[&ThreadKey::Main], original);
        assert_eq!(state.physical[&ThreadKey::Main], OwnerLocation::Receiving);
    }

    #[test]
    fn pending_only_driver_cannot_intercept_a_reserved_requester_return() {
        let owner_a = ThreadKey::Worker(NonZeroU64::MIN);
        let returning_b = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Join(owner_a));
        Control::set_wait(&mut state, returning_b, Wait::Runnable);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        state.physical.insert(returning_b, OwnerLocation::Receiving);
        state.services.insert(
            host_key(),
            ServiceMetadata {
                requester: owner_a,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::RealWait,
            },
        );
        assert!(!Control::service_ready(&state));
        assert_eq!(Control::intercept_ready(&mut state, returning_b), None);
        assert_eq!(state.physical[&returning_b], OwnerLocation::Running);
        assert_eq!(state.physical[&ThreadKey::Main], OwnerLocation::Receiving);
        assert_eq!(state.services[&host_key()].phase, ServicePhase::RealWait);
        assert!(state.ready.is_empty());
    }

    #[test]
    fn a_new_pending_native_reservation_cannot_resume_main_on_an_older_release() {
        let a = host_key();
        let b = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
        let mut state = ControlState::default();
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        Control::enqueue_ready(&mut state, ThreadKey::Main);
        for (key, phase) in [
            (a, ServicePhase::RealWait),
            (b, ServicePhase::PendingNative),
        ] {
            state.services.insert(
                key,
                ServiceMetadata {
                    tier: ServiceTier::Baton,
                    requester: ThreadKey::Worker(NonZeroU64::MIN),
                    kind: ServiceKind::NativeHost,
                    phase,
                },
            );
        }
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
        assert!(matches!(
            Control::choose_native_metadata(&mut state, NativePumpPurpose::Serving),
            NativePumpChoice::Native(NativeTurn::Pump)
        ));
        assert_eq!(state.ready.front(), Some(&ThreadKey::Main));
        assert_eq!(state.services[&a].phase, ServicePhase::RealWait);
        assert_eq!(state.services[&b].phase, ServicePhase::PendingNative);
    }

    #[test]
    fn explicit_native_drain_does_not_resume_main_before_settlement() {
        for purpose in [NativePumpPurpose::Serving, NativePumpPurpose::Draining] {
            let key = host_key();
            let mut state = ControlState::default();
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
            Control::enqueue_ready(&mut state, ThreadKey::Main);
            state.services.insert(
                key,
                ServiceMetadata {
                    requester: ThreadKey::Worker(NonZeroU64::MIN),
                    kind: ServiceKind::NativeHost,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::RealWait,
                },
            );
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
            let choice = Control::choose_native_metadata(&mut state, purpose);
            match purpose {
                NativePumpPurpose::Serving => {
                    assert!(matches!(choice, NativePumpChoice::OriginalMain));
                    assert_eq!(state.physical[&ThreadKey::Main], OwnerLocation::Running);
                    assert!(state.ready.is_empty());
                }
                NativePumpPurpose::Draining => {
                    assert!(matches!(choice, NativePumpChoice::Native(NativeTurn::Pump)));
                    assert_eq!(
                        state.physical[&ThreadKey::Main],
                        OwnerLocation::NativeDriving
                    );
                    assert_eq!(state.ready.front(), Some(&ThreadKey::Main));
                }
            }
            assert_eq!(state.waits[&ThreadKey::Main], Wait::Runnable);
            assert_eq!(state.services[&key].phase, ServicePhase::RealWait);
        }
    }

    #[test]
    fn pending_native_completion_refuses_another_owner_without_changing_any_phase() {
        let key = host_key();
        let owner = ThreadKey::Worker(NonZeroU64::MIN);
        let other = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
        let mut state = ControlState::default();
        state.services.insert(
            key,
            ServiceMetadata {
                requester: owner,
                kind: ServiceKind::NativeHost,
                tier: ServiceTier::Baton,
                phase: ServicePhase::RealWait,
            },
        );
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
        let wrong = ReservedServiceSlice {
            key,
            requester: other,
            _confined: PhantomData,
        };
        assert_eq!(
            Control::enter_native_completion_metadata(&mut state, &wrong),
            Err(ServiceRefusal::WrongServiceState)
        );
        assert_eq!(state.services[&key].phase, ServicePhase::RealWait);
        assert_eq!(
            state.physical[&ThreadKey::Main],
            OwnerLocation::NativeDriving
        );
    }

    #[test]
    fn ordinary_wakeup_cannot_complete_a_host_request() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        state.waits.insert(requester, Wait::HostRequest(host_key()));
        Control::wake_locked(&mut state, requester);
        assert_eq!(
            state.waits.get(&requester),
            Some(&Wait::HostRequest(host_key()))
        );
        assert!(state.ready.is_empty());
    }

    #[test]
    fn signal_priority_cannot_turn_a_host_park_into_a_lisp_resume() {
        let control = Control::default();
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        control
            .state()
            .waits
            .insert(requester, Wait::HostRequest(host_key()));
        control.prioritize(requester);
        assert_eq!(
            control.wait_of(requester),
            Some(Wait::HostRequest(host_key()))
        );
        assert!(control.state().ready.is_empty());
    }

    #[test]
    fn host_wait_has_no_clock_or_fifo_readiness() {
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        state.waits.insert(requester, Wait::HostRequest(host_key()));
        // A stale FIFO entry is not a completion certificate.
        state.ready.push_back(requester);
        assert_eq!(Control::pick(&mut state), None);
        assert_eq!(
            state.waits.get(&requester),
            Some(&Wait::HostRequest(host_key()))
        );
    }

    #[test]
    fn pending_native_owner_exit_publishes_readiness_before_native_reacquire() {
        let _harness = crate::test_utils::unit_harness();
        use crate::host_effect::wake::{ControlDestination, ControlNudge, ControlWakeOutcome};
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        for original in [Wait::Runnable, Wait::Join(worker)] {
            let manager = crate::emacs_core::eval::data::process_state::ProcessManager::new();
            let control = Control::default();
            let _main = control.register_main();
            let _worker = control.register_worker(worker);
            control.install_select(
                crate::emacs_core::eval::process_hooks::select::register_manager(&manager),
            );
            {
                let mut state = control.state();
                Control::set_wait(&mut state, ThreadKey::Main, original);
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
            }
            let source = control.native_pump_source().unwrap();
            let armed = source.arm(ControlDestination::NativeMain).unwrap();
            assert_eq!(armed.poll(), None);
            control.publish_owner_exit(worker);
            assert_eq!(control.wait_of(worker), Some(Wait::Exited));
            assert_eq!(control.wait_of(ThreadKey::Main), Some(Wait::Runnable));
            assert_eq!(
                armed.poll(),
                Some(ControlWakeOutcome::ControlReady(
                    ControlNudge::SchedulerReady
                )),
                "worker exit must wake main before waiting for its native acquire"
            );
            assert_eq!(
                control.state().physical.get(&ThreadKey::Main),
                Some(&OwnerLocation::NativeReleased),
                "a wake hint does not fabricate native reacquisition"
            );
        }
    }

    #[test]
    fn native_release_preserves_the_semantic_wait_and_requires_the_running_main() {
        let control = Control::default();
        let _receiver = control.register_main();
        let requester = ThreadKey::Worker(NonZeroU64::MIN);
        let original = Wait::Join(requester);
        control.state().waits.insert(ThreadKey::Main, original);
        assert_eq!(control.main_native_released(), Ok(()));
        assert_eq!(control.wait_of(ThreadKey::Main), Some(original));
        assert_eq!(
            control.main_native_released(),
            Err(ServiceRefusal::WrongServiceState)
        );
        assert!(control.state().ready.is_empty());
    }

    #[test]
    fn native_release_cannot_be_announced_from_a_worker_os_thread() {
        let control = std::sync::Arc::new(Control::default());
        let _receiver = control.register_main();
        let worker_control = std::sync::Arc::clone(&control);
        let refusal = std::thread::spawn(move || worker_control.main_native_released())
            .join()
            .expect("worker finished");
        assert_eq!(refusal, Err(ServiceRefusal::WrongMainThread));
        assert_eq!(
            control.state().physical.get(&ThreadKey::Main),
            Some(&OwnerLocation::Running)
        );
    }

    #[test]
    fn native_main_readiness_retains_one_fifo_turn_until_physical_acquire() {
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        let deadline = Instant::now();
        Control::set_wait(
            &mut state,
            ThreadKey::Main,
            Wait::Select { wait_end: deadline },
        );
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        Control::expire_deadlines(&mut state, deadline);
        assert_eq!(
            Control::pop_ready(&mut state, ReadySelection::NextEligible),
            None
        );
        Control::set_wait(&mut state, worker, Wait::Runnable);
        Control::enqueue_ready(&mut state, worker);
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        Control::enqueue_ready(&mut state, ThreadKey::Main);
        assert_eq!(
            Control::pop_ready(&mut state, ReadySelection::NextEligible),
            Some(ThreadKey::Main)
        );
        assert_eq!(
            Control::pop_ready(&mut state, ReadySelection::NextEligible),
            Some(worker)
        );
        assert_eq!(
            Control::pop_ready(&mut state, ReadySelection::NextEligible),
            None
        );
    }

    #[test]
    fn idle_main_acquire_consumes_its_woken_turn_before_the_next_yield() {
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        Control::set_wait(
            &mut state,
            ThreadKey::Main,
            Wait::Select {
                wait_end: Instant::now() + std::time::Duration::from_secs(30),
            },
        );
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        Control::wake_locked(&mut state, ThreadKey::Main);
        Control::finish_idle_main_acquire(&mut state);
        assert_eq!(Control::intercept_ready(&mut state, ThreadKey::Main), None);

        Control::set_wait(&mut state, worker, Wait::Runnable);
        Control::enqueue_ready(&mut state, worker);
        // The metadata prelude of main's next Runnable transfer.
        Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        Control::enqueue_ready(&mut state, ThreadKey::Main);
        assert_eq!(Control::pick(&mut state), Some((worker, None)));
        assert_eq!(Control::pick(&mut state), Some((ThreadKey::Main, None)));
        assert_eq!(Control::pick(&mut state), None);
    }

    #[test]
    fn idle_main_acquire_does_not_consume_an_earlier_peer_turn() {
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let mut state = ControlState::default();
        Control::set_wait(
            &mut state,
            ThreadKey::Main,
            Wait::Select {
                wait_end: Instant::now() + std::time::Duration::from_secs(30),
            },
        );
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        Control::set_wait(&mut state, worker, Wait::Runnable);
        Control::enqueue_ready(&mut state, worker);
        Control::wake_locked(&mut state, ThreadKey::Main);
        Control::finish_idle_main_acquire(&mut state);
        assert_eq!(Control::intercept_ready(&mut state, ThreadKey::Main), None);
        assert_eq!(
            state.ready.iter().copied().collect::<Vec<_>>(),
            vec![worker]
        );

        Control::set_wait(&mut state, ThreadKey::Main, Wait::Runnable);
        state
            .physical
            .insert(ThreadKey::Main, OwnerLocation::Receiving);
        Control::enqueue_ready(&mut state, ThreadKey::Main);
        assert_eq!(Control::pick(&mut state), Some((worker, None)));
        assert_eq!(Control::pick(&mut state), Some((ThreadKey::Main, None)));
        assert_eq!(Control::pick(&mut state), None);
    }

    #[test]
    fn idle_native_wait_must_use_earlier_peer_select_deadline() {
        let control = Control::default();
        let _main_receiver = control.register_main();
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let _worker_receiver = control.register_worker(worker);
        let now = Instant::now();
        let peer_deadline = now + std::time::Duration::from_secs(1);
        let main_deadline = now + std::time::Duration::from_secs(30);
        {
            let mut state = control.state();
            Control::set_wait(
                &mut state,
                worker,
                Wait::Select {
                    wait_end: peer_deadline,
                },
            );
        }
        assert_eq!(
            control.peers(ThreadKey::Main, now),
            Peers::Sleeping(peer_deadline),
            "the executor must cap its physical wait while retaining main's semantic deadline"
        );
        assert!(peer_deadline < main_deadline);
    }

    #[test]
    fn select_deadline_becomes_ready_at_its_exact_fine_instant() {
        let now = Instant::now();
        let deadline = now + std::time::Duration::from_millis(50);
        let mut state = ControlState::default();
        state
            .waits
            .insert(ThreadKey::Main, Wait::Select { wait_end: deadline });
        Control::expire_deadlines(&mut state, deadline - std::time::Duration::from_nanos(1));
        assert_eq!(
            state.waits.get(&ThreadKey::Main),
            Some(&Wait::Select { wait_end: deadline })
        );
        assert!(state.ready.is_empty());
        Control::expire_deadlines(&mut state, deadline);
        assert_eq!(state.waits.get(&ThreadKey::Main), Some(&Wait::Runnable));
        assert_eq!(state.ready.pop_front(), Some(ThreadKey::Main));
    }

    /// Several deadlines expired by one coarse host wakeup admit in
    /// DEADLINE order, not `ThreadKey` order: `waits` is a BTreeMap and
    /// `Main` orders before every worker, so map order resumed Main's
    /// later `sleep-for` before a peer whose earlier timer had already
    /// passed (macOS arm64, CI run 41283917816: the green release-point
    /// tests lost the redefinition that way). `pick` runs the earliest
    /// deadline while exactly one is expired; expiry must not invert
    /// that order when several expire together.
    #[test]
    fn expired_select_waits_admit_in_deadline_order_not_key_order() {
        let now = Instant::now();
        let early = now + std::time::Duration::from_micros(5);
        let middle = now + std::time::Duration::from_micros(20);
        let late = now + std::time::Duration::from_micros(30);
        // Key order is Main, Worker(2), Worker(5); deadline order is the
        // opposite, so a key-ordered expiry and a deadline-ordered one
        // differ at every position.
        let worker2 = ThreadKey::Worker(NonZeroU64::new(2).expect("nonzero"));
        let worker5 = ThreadKey::Worker(NonZeroU64::new(5).expect("nonzero"));
        let mut state = ControlState::default();
        state
            .waits
            .insert(ThreadKey::Main, Wait::Select { wait_end: late });
        state
            .waits
            .insert(worker2, Wait::Select { wait_end: middle });
        state
            .waits
            .insert(worker5, Wait::Select { wait_end: early });
        Control::expire_deadlines(&mut state, late);
        assert_eq!(
            state.ready.pop_front(),
            Some(worker5),
            "the earliest deadline admits first"
        );
        assert_eq!(
            state.ready.pop_front(),
            Some(worker2),
            "the middle deadline admits second"
        );
        assert_eq!(
            state.ready.pop_front(),
            Some(ThreadKey::Main),
            "the latest deadline admits last, key order notwithstanding"
        );
        assert!(state.ready.is_empty());
    }

    /// The readiness path admits expired timers in deadline order too.
    /// `wake_selects` runs before `pick` both in the next-owner scan and
    /// after a physical wait with activity, so fd/loopback readiness
    /// arriving while several deadlines have already passed must not let
    /// key order (Main first) resume the later deadline first: the
    /// readiness twin of the timer regression above.
    #[test]
    fn readiness_wake_admits_expired_selects_in_deadline_order() {
        // `wake_selects` samples its own `Instant::now()`, so the expired
        // three are PAST offsets — however many microseconds the prologue
        // takes, every sample expires them, and only the order can vary.
        // (Future microsecond offsets made the test racy on slower hosts:
        // a sample between `early` and `middle` expired one deadline and
        // let key order in behind it.)
        let now = Instant::now();
        let early = now - std::time::Duration::from_micros(30);
        let middle = now - std::time::Duration::from_micros(20);
        let late = now - std::time::Duration::from_micros(5);
        let unexpired = now + std::time::Duration::from_secs(3600);
        // Key order is Main, Worker(2), Worker(5), Worker(7); deadline
        // order is the opposite for the expired three, and Worker(7) has
        // not expired at all.
        let worker2 = ThreadKey::Worker(NonZeroU64::new(2).expect("nonzero"));
        let worker5 = ThreadKey::Worker(NonZeroU64::new(5).expect("nonzero"));
        let worker7 = ThreadKey::Worker(NonZeroU64::new(7).expect("nonzero"));
        let mut state = ControlState::default();
        state
            .waits
            .insert(ThreadKey::Main, Wait::Select { wait_end: late });
        state
            .waits
            .insert(worker2, Wait::Select { wait_end: middle });
        state
            .waits
            .insert(worker5, Wait::Select { wait_end: early });
        state.waits.insert(
            worker7,
            Wait::Select {
                wait_end: unexpired,
            },
        );
        Control::wake_selects(&mut state);
        assert_eq!(
            state.ready.pop_front(),
            Some(worker5),
            "the earliest expired deadline admits first"
        );
        assert_eq!(
            state.ready.pop_front(),
            Some(worker2),
            "the middle expired deadline admits second"
        );
        assert_eq!(
            state.ready.pop_front(),
            Some(ThreadKey::Main),
            "the latest expired deadline admits after the earlier ones"
        );
        assert_eq!(
            state.ready.pop_front(),
            Some(worker7),
            "the unexpired selector admits last, key order among the waiting"
        );
        assert!(state.ready.is_empty());
    }

    #[test]
    fn a_retired_worker_is_exited_and_leaves_no_record_or_turn() {
        let control = Control::default();
        let _main_receiver = control.register_main();
        let worker = ThreadKey::Worker(NonZeroU64::MIN);
        let _worker_receiver = control.register_worker(worker);
        let receiver = {
            let mut state = control.state();
            Control::set_wait(&mut state, worker, Wait::Exited);
            control.remove_key(&mut state, worker)
        };
        drop(receiver);
        assert!(control.exited(worker), "absence keeps the ended fact typed");
        assert!(!control.worker_registered_for_test(worker));
        assert_eq!(
            control.registry_sizes_for_test(),
            (1, 1),
            "only main remains charged after retirement"
        );
        assert_eq!(
            Control::pick(&mut control.state()),
            None,
            "the retired worker's stale Runnable turn must not be selected"
        );
        assert!(
            control.state().ready.is_empty(),
            "pop_ready dropped the retired worker's stale turn"
        );
    }

    #[test]
    fn turn_right_era_accepts_matching_heap_and_rejects_foreign_heap() {
        use crate::emacs_core::eval::parallel_entry::keeper_driver::{KeeperMsg, WorldLend};
        use crate::emacs_core::eval::parallel_entry::world_turn::{
            WorldReturned, WorldTurn, WorldTurnIdentity,
        };
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let foreign_heap = {
            let other = Context::new_with_threading(
                ThreadingMode::Green,
                crate::test_utils::unit_runtime(),
            );
            other.tagged_heap.heap_identity()
        };
        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let expected_heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        assert_ne!(expected_heap, foreign_heap);

        let (tx, rx) = mpsc::channel();
        let foreign_turn = WorldTurn::cut_for_test(WorldTurnIdentity {
            heap: foreign_heap,
            epoch: NonZeroU64::MIN,
        });
        let foreign_lend = WorldLend::for_test(tx.clone());
        let (returned_turn, returned_lend, world_handle) =
            TurnRight::from_era(foreign_turn, foreign_lend, world_handle)
                .expect_err("A-3: foreign heap WorldTurn must be refused");
        // Disarm the returned lend cleanly (no GroupAbandon sent).
        returned_lend.give_back(WorldReturned::from_end(returned_turn));
        assert!(matches!(rx.try_recv(), Ok(KeeperMsg::WorldReturn { .. })));

        let matching_turn = WorldTurn::cut_for_test(WorldTurnIdentity {
            heap: expected_heap,
            epoch: NonZeroU64::MIN,
        });
        let matching_lend = WorldLend::for_test(tx);
        let right = TurnRight::from_era(matching_turn, matching_lend, world_handle)
            .expect("matching heap constructs TurnRight::Era");
        assert!(right.is_era());
        assert!(!right.is_solo());
        right.enter();
        assert!(right.held_here());
        assert_eq!(right.parallel_heap_identity(), expected_heap);
        assert!(right.green_runtime().is_some());

        let (turn, lend, _world_handle) = right
            .into_era()
            .expect("TurnRight::Era decomposes into parts")
            .into_parts();
        lend.give_back(WorldReturned::from_end(turn));
        assert!(matches!(rx.try_recv(), Ok(KeeperMsg::WorldReturn { .. })));
    }

    fn test_group_port() -> (
        GroupPort,
        mpsc::Receiver<crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg>,
        mpsc::SyncSender<crate::emacs_core::eval::parallel_entry::keeper_driver::GroupMsg>,
    ) {
        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        (
            GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, waiter),
            inbox_rx,
            world_tx,
        )
    }

    #[test]
    fn qd1_opening_era_while_green_holds_solo_is_refused() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let _main_rx = control.register_main();
        let (port, _inbox_rx, _world_tx) = test_group_port();

        // Main still holds TurnRight::Solo(baton): opening an era must be refused.
        let (world_handle, port, err) = control
            .open_era(world_handle, port)
            .expect_err("QD1: opening an era while Green holds Solo must be refused");
        assert_eq!(err, EraOpenError::SoloBatonHeld);

        // Linearly surrender Solo(baton) out of Green, then opening an era succeeds.
        let escrowed_baton = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo(Baton) before opening era");
        let second_handle = escrowed_baton.era_world_handle().unwrap();
        control
            .open_era(world_handle, port)
            .expect("opening era after surrendering Solo succeeds");

        // Opening a second era while one is open is refused.
        let (second_port, _inbox_rx2, _world_tx2) = test_group_port();
        let (_second_handle, _second_port, err) = control
            .open_era(second_handle, second_port)
            .expect_err("opening a second era must be refused");
        assert_eq!(err, EraOpenError::AlreadyOpen);

        // Closing the era restores Solo(baton) and re-arms the SoloBatonHeld guard.
        let (restored, returned_handle, returned_port) = control
            .close_era(escrowed_baton)
            .expect("closing open era restores Solo(Baton)");
        assert!(restored.is_solo());
        let (_returned_handle, _returned_port, err) = control
            .open_era(returned_handle, returned_port.expect("port returned"))
            .expect_err("QD1: after closing era, Solo is held again so open_era refuses");
        assert_eq!(err, EraOpenError::SoloBatonHeld);
    }

    #[test]
    fn qd1_era_time_wake_carrying_solo_fails_typed_check() {
        use crate::emacs_core::eval::parallel_entry::keeper_driver::WorldLend;
        use crate::emacs_core::eval::parallel_entry::world_turn::{
            WorldReturned, WorldTurn, WorldTurnIdentity,
        };
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let era_turn_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let main_rx = control.register_main();

        let (tx, _rx) = mpsc::channel();
        let make_era_right = |handle| {
            let turn = WorldTurn::cut_for_test(WorldTurnIdentity {
                heap,
                epoch: NonZeroU64::MIN,
            });
            TurnRight::from_era(turn, WorldLend::for_test(tx.clone()), handle).unwrap()
        };

        // Outside an era (SoloActive), an Era wake fails the typed check.
        let era_right = make_era_right(era_turn_handle);
        let (rejected_era_wake, err) = control
            .try_send_wake(ThreadKey::Main, Wake::Resume(era_right))
            .expect_err("Era wake outside an open era must fail typed check");
        assert_eq!(err, WakeAuthorityError::EraWakeOutsideEra);
        assert!(matches!(main_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let Wake::Resume(era_right) = rejected_era_wake else {
            panic!("expected returned Wake::Resume");
        };

        // Surrender Solo and open the era.
        let escrowed_baton = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");
        let (port, _inbox_rx, _world_tx) = test_group_port();
        control.open_era(world_handle, port).expect("open era");

        // QD1: an era-time wake that would produce Solo fails the typed check
        // and does not enqueue anything on the receiver.
        let (rejected_solo_wake, err) = control
            .try_send_wake(
                ThreadKey::Main,
                Wake::Resume(TurnRight::Solo(escrowed_baton)),
            )
            .expect_err("QD1: era-time Solo wake must fail typed check");
        assert_eq!(err, WakeAuthorityError::SoloWakeInOpenEra);
        assert!(matches!(main_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let Wake::Resume(solo_right) = rejected_solo_wake else {
            panic!("expected returned Wake::Resume");
        };
        let escrowed_baton = solo_right.into_solo().expect("returned Solo Baton");

        // An era-time wake carrying TurnRight::Era succeeds and arrives intact.
        control
            .try_send_wake(ThreadKey::Main, Wake::Resume(era_right))
            .expect("era-time Era wake succeeds");
        let Wake::Resume(received) = main_rx.try_recv().expect("Era wake delivered") else {
            panic!("expected delivered Wake::Resume");
        };
        assert!(received.is_era());
        let (turn, lend, _world_handle) = received.into_era().unwrap().into_parts();
        lend.give_back(WorldReturned::from_end(turn));

        let (_restored, _handle, _port) = control.close_era(escrowed_baton).expect("close era");
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "QD1 violation")]
    fn qd1_debug_assert_catches_solo_authority_in_open_era() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let escrowed_baton = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");
        let (port, _inbox_rx, _world_tx) = test_group_port();
        control.open_era(world_handle, port).expect("open era");

        // Presenting TurnRight::Solo while an era is open trips the QD1 debug assert.
        let bogus_solo = TurnRight::Solo(escrowed_baton);
        control.debug_assert_turn_authority(&bogus_solo);
    }

    /// MEDIUM-2: when the last runnable Baton thread parks on a blocking wait
    /// while `ring_waiter()` is raised, `transfer_era` enters Case (i) (`Idle`)
    /// directly without emitting a spurious empty `BatonRequest` round-trip.
    #[test]
    fn l67b_b43_ring_waiter_with_no_eligible_baton_thread_enters_idle_without_spurious_request() {
        use crate::emacs_core::eval::parallel_entry::driver_core::{GroupMsg, IntervalEnd};
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });
        let epoch1 = NonZeroU64::new(1).unwrap();
        let epoch2 = NonZeroU64::new(2).unwrap();
        let id1 = WorldTurnIdentity {
            heap,
            epoch: epoch1,
        };
        let id2 = WorldTurnIdentity {
            heap,
            epoch: epoch2,
        };

        let mx = MutexId::new(77);
        std::thread::scope(|scope| {
            let ctrl = Arc::clone(&control);
            let waiter_t = Arc::clone(&waiter);
            let main_thread = scope.spawn(move || {
                let right = ctrl.acquire_initial_era_turn().expect("initial turn");
                // Raise ring_waiter while holding the WorldTurn, then park on a
                // blocking mutex with ZERO other runnable Baton threads.
                waiter_t.set_for_test(true);
                let wake = ctrl
                    .transfer(ThreadKey::Main, Wait::Mutex(mx), right, &main_rx)
                    .expect("woken after mutex unlock");
                let Wake::Resume(right2) = wake else {
                    panic!("expected Wake::Resume");
                };
                ctrl.release_era_turn_to_idle(right2);
            });

            // 1. Satisfy initial acquire_initial_era_turn.
            assert!(matches!(
                inbox_rx.recv_timeout(Duration::from_secs(5)),
                Ok(KeeperMsg::BatonRequest)
            ));
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(id1),
                    epoch: epoch1,
                })
                .expect("lend initial World");

            // 2. Main calls transfer(Wait::Mutex) while ring_waiter == true:
            // must send WorldReturn { Done } and ZERO spurious BatonRequest!
            assert!(matches!(
                inbox_rx.recv_timeout(Duration::from_secs(5)),
                Ok(KeeperMsg::WorldReturn {
                    end: IntervalEnd::Done,
                    ..
                })
            ));
            // Give wait_while_era_idle a brief window; reply false to any QD2
            // IdleQuery and assert NO BatonRequest arrives before we wake mx.
            let deadline = Instant::now() + Duration::from_millis(25);
            while Instant::now() < deadline {
                match inbox_rx.recv_timeout(Duration::from_millis(5)) {
                    Ok(KeeperMsg::IdleQuery { reply }) => {
                        let _ = reply.try_send(IdleStatus::Busy);
                    }
                    Ok(KeeperMsg::BatonRequest) => {
                        panic!(
                            "MEDIUM-2 regression: spurious BatonRequest emitted when no Baton thread is eligible"
                        );
                    }
                    Ok(_) => panic!("unexpected keeper msg while idle"),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => panic!("inbox closed"),
                }
            }

            // 3. Now wake Main -> ONE coalesced BatonRequest arrives, lend epoch2.
            waiter.set_for_test(false);
            assert_eq!(control.wake_waiting_for(Wait::Mutex(mx)), 1);
            const MAX_TRAILING_IDLE_QUERIES: usize = 4;
            let baton_deadline = Instant::now() + Duration::from_secs(5);
            let mut baton_idle_queries = 0usize;
            loop {
                let remaining = baton_deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "timed out waiting for BatonRequest after wake (answered {baton_idle_queries} IdleQueries)"
                );
                match inbox_rx.recv_timeout(remaining) {
                    Ok(KeeperMsg::IdleQuery { reply }) => {
                        baton_idle_queries += 1;
                        assert!(
                            baton_idle_queries <= MAX_TRAILING_IDLE_QUERIES,
                            "too many trailing IdleQueries ({baton_idle_queries}) waiting for BatonRequest; CheckDeadlock appears stuck"
                        );
                        let _ = reply.try_send(IdleStatus::Busy);
                    }
                    Ok(KeeperMsg::BatonRequest) => break,
                    Ok(_) => panic!("expected BatonRequest after wake"),
                    Err(err) => panic!("inbox error waiting for BatonRequest: {err:?}"),
                }
            }
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(id2),
                    epoch: epoch2,
                })
                .expect("lend second World");
            // Match real Driver::await_world (driver_core.rs:1019): answer any
            // bounded trailing IdleQuery that raced behind BatonRequest before
            // WorldReturn, while bounding both wall-clock deadline and count so
            // a stuck CheckDeadlock loop fails promptly instead of hanging.
            let return_deadline = Instant::now() + Duration::from_secs(5);
            let mut return_idle_queries = 0usize;
            loop {
                let remaining = return_deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "timed out waiting for WorldReturn {{ Done }} (answered {return_idle_queries} IdleQueries)"
                );
                match inbox_rx.recv_timeout(remaining) {
                    Ok(KeeperMsg::IdleQuery { reply }) => {
                        return_idle_queries += 1;
                        assert!(
                            return_idle_queries <= MAX_TRAILING_IDLE_QUERIES,
                            "too many trailing IdleQueries ({return_idle_queries}) waiting for WorldReturn {{ Done }}; CheckDeadlock appears stuck"
                        );
                        let _ = reply.try_send(IdleStatus::Busy);
                    }
                    Ok(KeeperMsg::WorldReturn {
                        end: IntervalEnd::Done,
                        ..
                    }) => break,
                    Ok(_) => panic!("expected WorldReturn {{ Done }}"),
                    Err(err) => panic!("inbox error waiting for WorldReturn: {err:?}"),
                }
            }
            main_thread.join().expect("main thread");
        });

        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_solo, _wh, _port) = control.close_era(escrowed).expect("close era");
    }

    /// A yield window (`IdleWindow::YieldHandBack`): Main's give-back ends the
    /// keeper's stop (`IntervalEnd::YieldedToParked`), Main stays out of the
    /// group while a parallel owner runs, and the window ends as soon as no
    /// owner runs, not at its 30 s deadline. A Case (ii) taken for a raised
    /// ring waiter alone returns `Done` even while an owner is parked, so the
    /// keeper keeps serving the heads queued behind the group within the stop
    /// (ring-waiter N1).
    #[test]
    fn a_yield_window_ends_the_stop_and_lasts_until_no_owner_runs() {
        use crate::emacs_core::eval::parallel_entry::driver_core::{GroupMsg, IntervalEnd};
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");
        let parallel = ThreadKey::Worker(NonZeroU64::new(9).unwrap());
        let (_wake, _hint) = control.register_parallel(parallel);
        control.set_yield_window_quantum_for_test(Duration::from_secs(30));

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });
        let lend = move |epoch: u64| {
            let epoch = NonZeroU64::new(epoch).unwrap();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity { heap, epoch }),
                    epoch,
                })
                .expect("lend World");
        };
        // The next keeper message other than a deadlock query (answered
        // Busy), or None after TIMEOUT.
        let next_within = |timeout: Duration| loop {
            match inbox_rx.recv_timeout(timeout) {
                Ok(KeeperMsg::IdleQuery { reply }) => {
                    let _ = reply.try_send(IdleStatus::Busy);
                }
                Ok(message) => return Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(err) => panic!("keeper inbox: {err:?}"),
            }
        };
        let next = || next_within(Duration::from_secs(5)).expect("keeper message");
        let (step_tx, step_rx) = mpsc::sync_channel::<()>(0);

        std::thread::scope(|scope| {
            // The scope owns the World sender: a failed assertion drops it
            // while unwinding, so Main's wait for a lend ends instead of
            // hanging the row until the nextest timeout.
            let lend = lend;
            let ctrl = Arc::clone(&control);
            let waiter_t = Arc::clone(&waiter);
            let main_thread = scope.spawn(move || {
                let right = ctrl.acquire_initial_era_turn().expect("initial turn");
                // 1. The owner is parked on the stop; Main's explicit yield
                // opens a window for it.
                let parked = waiter_t.park_owner();
                let YieldTarget::ParkedOwner { quantum } = ctrl.yield_target(ThreadKey::Main)
                else {
                    panic!("a parked owner is the yield's target");
                };
                let opened = Instant::now();
                let Wake::Resume(right) = ctrl
                    .transfer_era_idle_window(
                        ThreadKey::Main,
                        right,
                        &main_rx,
                        IdleWindow::YieldHandBack {
                            until: opened + quantum,
                            attention: YieldAttention::capture(
                                &neovm_value::quit::QuitRequest::new(),
                            ),
                        },
                    )
                    .expect("yield window")
                else {
                    panic!("expected Wake::Resume after the window");
                };
                drop(parked);
                // 2. Parked again, no yield: a raised ring waiter alone.
                let parked = waiter_t.park_owner();
                step_rx.recv().expect("step");
                waiter_t.set_for_test(true);
                let Wake::Resume(right) = ctrl
                    .transfer(ThreadKey::Main, Wait::Runnable, right, &main_rx)
                    .expect("ring-waiter transfer")
                else {
                    panic!("expected Wake::Resume after the ring-waiter return");
                };
                drop(parked);
                ctrl.release_era_turn_to_idle(right);
            });

            // The ends are checked after the protocol completes, so a wrong
            // end fails the row instead of leaving Main waiting for a World.
            let end_of = |message: KeeperMsg| match message {
                KeeperMsg::WorldReturn { end, .. } => match end {
                    IntervalEnd::Done => "Done",
                    IntervalEnd::YieldedToParked => "YieldedToParked",
                    IntervalEnd::Collect { .. } => "Collect",
                },
                _ => "not a WorldReturn",
            };
            assert!(matches!(next(), KeeperMsg::BatonRequest));
            lend(1);
            let after_yield = end_of(next());
            // The owner still runs: Main asks for nothing.
            let during_window = next_within(Duration::from_millis(300)).is_none();
            // The owner blocks: the window ends long before its deadline.
            let blocked = Instant::now();
            control.begin_parallel_wait(parallel, Wait::Condition(ConditionId::new(1)));
            assert!(matches!(next(), KeeperMsg::BatonRequest));
            let window_end_latency = blocked.elapsed();
            lend(2);
            step_tx.send(()).expect("step");
            let after_ring_waiter = end_of(next());
            waiter.set_for_test(false);
            assert!(matches!(next(), KeeperMsg::BatonRequest));
            lend(3);
            let after_release = end_of(next());
            main_thread.join().expect("main thread");
            assert!(during_window, "Main re-requested while the owner ran");
            assert!(
                window_end_latency < Duration::from_secs(5),
                "the window outlived the running owner: {window_end_latency:?}"
            );
            assert_eq!(
                (after_yield, after_ring_waiter, after_release),
                ("YieldedToParked", "Done", "Done"),
                "only the yield window ends the stop"
            );
        });

        control.end_parallel_wait(parallel, SelectClaimRelease::AtWaitExit);
        control.unregister_parallel(parallel);
        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_solo, _wh, _port) = control.close_era(escrowed).expect("close era");
    }

    /// A yield window ends on a C-g press made while it is open, even when an
    /// earlier press is still pending (lead #21564 item 3): the window
    /// compares the quit request's raise counter with its value at the yield,
    /// not the attention word, which stays raised while any press is pending.
    /// The first press here is never consumed; the second, 300 ms into a
    /// 30 s window, must end it. Mutations (no attention end, or comparing
    /// the raised word): Main asks for its turn only at the deadline, and the
    /// row fails on its 5 s wait for the keeper message.
    #[test]
    fn a_quit_press_ends_a_yield_window_while_an_earlier_one_is_pending() {
        use crate::emacs_core::eval::parallel_entry::driver_core::{GroupMsg, IntervalEnd};
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let main_rx = control.register_main();
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");
        let parallel = ThreadKey::Worker(NonZeroU64::new(9).unwrap());
        let (_wake, _hint) = control.register_parallel(parallel);
        control.set_yield_window_quantum_for_test(Duration::from_secs(30));

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });
        let lend = move |epoch: u64| {
            let epoch = NonZeroU64::new(epoch).unwrap();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity { heap, epoch }),
                    epoch,
                })
                .expect("lend World");
        };
        let next_within = |timeout: Duration| loop {
            match inbox_rx.recv_timeout(timeout) {
                Ok(KeeperMsg::IdleQuery { reply }) => {
                    let _ = reply.try_send(IdleStatus::Busy);
                }
                Ok(message) => return Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => return None,
                Err(err) => panic!("keeper inbox: {err:?}"),
            }
        };
        let quit = neovm_value::quit::QuitRequest::new();
        // The first press stays pending for the whole row.
        quit.request();

        std::thread::scope(|scope| {
            // The scope owns the World sender: a failed assertion drops it
            // while unwinding, so Main's wait for a lend ends instead of
            // hanging the row until the nextest timeout.
            let lend = lend;
            let ctrl = Arc::clone(&control);
            let waiter_t = Arc::clone(&waiter);
            let quit_t = quit.clone();
            let main_thread = scope.spawn(move || {
                let right = ctrl.acquire_initial_era_turn().expect("initial turn");
                let parked = waiter_t.park_owner();
                let YieldTarget::ParkedOwner { quantum } = ctrl.yield_target(ThreadKey::Main)
                else {
                    panic!("a parked owner is the yield's target");
                };
                let Wake::Resume(right) = ctrl
                    .transfer_era_idle_window(
                        ThreadKey::Main,
                        right,
                        &main_rx,
                        IdleWindow::YieldHandBack {
                            until: Instant::now() + quantum,
                            attention: YieldAttention::capture(&quit_t),
                        },
                    )
                    .expect("yield window")
                else {
                    panic!("expected Wake::Resume after the window");
                };
                drop(parked);
                ctrl.release_era_turn_to_idle(right);
            });

            assert!(matches!(
                next_within(Duration::from_secs(5)),
                Some(KeeperMsg::BatonRequest)
            ));
            lend(1);
            let yielded = matches!(
                next_within(Duration::from_secs(5)),
                Some(KeeperMsg::WorldReturn {
                    end: IntervalEnd::YieldedToParked,
                    ..
                })
            );
            // The owner runs and the earlier press is pending: Main asks for
            // nothing.
            let during_window = next_within(Duration::from_millis(300)).is_none();
            let pressed = Instant::now();
            quit.request();
            let asked = matches!(
                next_within(Duration::from_secs(5)),
                Some(KeeperMsg::BatonRequest)
            );
            let latency = pressed.elapsed();
            if asked {
                lend(2);
                let _ = next_within(Duration::from_secs(5));
            }
            control.unregister_parallel(parallel);
            assert!(yielded, "the window's give-back ends the stop");
            assert!(during_window, "Main re-requested before the second press");
            assert!(
                asked,
                "the second press did not end the window within 5 s ({latency:?})"
            );
            main_thread.join().expect("main thread");
        });

        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_solo, _wh, _port) = control.close_era(escrowed).expect("close era");
    }

    /// E5.4a R3 Commit 2 (Blocker 2 — #16167): if `Control::close()` fires
    /// BEFORE `begin_parallel_wait`, `wait_parallel_parked` must reset
    /// `Control.state.waits[key]` back to `Wait::ParallelActive` before
    /// returning `Woken`, leaving zero phantom waiters in `Control`'s index.
    #[test]
    fn e54a_r3_closing_before_begin_parallel_wait_leaves_no_phantom_waiter() {
        use crate::emacs_core::eval::parallel_entry::keeper_custody::ReturnedSerialTicket;
        use crate::emacs_core::eval::parallel_entry::serial_park::{
            Grant, KeeperPort, PortRefusal,
        };
        use crate::emacs_core::eval::parallel_entry::serial_ticket::{
            ReceiveReason, StoppedSerialTicket,
        };

        struct DummyPort;
        impl KeeperPort for DummyPort {
            type LendGuard = ();
            type CollectReply = ();
            fn give_back(&mut self, _: ReturnedSerialTicket) {}
            fn give_back_to_collect(&mut self, _: ReturnedSerialTicket, _: ()) {}
            fn request_turn_rootless(
                &mut self,
                _: &crate::emacs_core::eval::parallel_entry::serial_park::RootlessTurnWitness,
            ) -> Result<(Grant, ()), PortRefusal> {
                unreachable!()
            }
            fn refuse(&mut self, _: StoppedSerialTicket, _: ReceiveReason) {}
        }

        let control = Control::default();
        let key = ThreadKey::from_id(42);
        let cond = ConditionId::new(77);
        let (wake, _hint) = control.register_parallel(key);
        // Close BEFORE `begin_parallel_wait`!
        control.close();
        control.begin_parallel_wait(key, Wait::Condition(cond));
        let outcome = control.wait_parallel_parked(key, &wake, &DummyPort);
        assert!(matches!(outcome, ParallelWaitOutcome::Woken));
        assert_eq!(
            control.wait_of(key),
            Some(Wait::ParallelActive),
            "Blocker 2: closing before begin_parallel_wait must NOT leave a phantom Wait::Condition in Control"
        );
        assert!(
            !control.wake_one_waiting_for(Wait::Condition(cond)),
            "Blocker 2: condition_waiters index must contain no phantom waiter after closing exit"
        );
    }

    /// Issue #877: all three native-release entry points (`release_main_wait`,
    /// `release_service`, `release_native_pump`) must preserve the earliest
    /// sleeping peer's `Wait::Select` deadline when no peer is immediately
    /// runnable, so a physical native wait never outlives it.
    #[test]
    fn issue_877_all_three_native_release_sites_preserve_earliest_peer_select_deadline() {
        use crate::host_effect::contracts::ReadDeadline;
        use crate::host_effect::wake::native_wait::{
            NativeWaitHandoff, PreparedNativeWait, RealWaitPermit, ReleaseWaitBound,
        };
        use crate::host_effect::wake::{ControlWake, NativePollOwner};
        use std::num::NonZeroU64;

        enum ReleaseSite {
            MainWait { wait_end: Instant },
            Service { slice: ReservedServiceSlice },
            NativePump,
        }

        struct SiteHandoff<'a> {
            control: &'a Control,
            receiver: &'a mpsc::Receiver<Wake>,
            site: ReleaseSite,
            baton: Option<TurnRight>,
            release: Option<NativeRelease>,
            observed_bound: Option<ReleaseWaitBound>,
        }

        impl NativeWaitHandoff for SiteHandoff<'_> {
            fn release(&mut self, permit: RealWaitPermit) -> ReleaseWaitBound {
                let baton = self.baton.take().expect("baton held before release");
                let released = match &self.site {
                    ReleaseSite::MainWait { wait_end } => {
                        self.control.release_main_wait(permit, baton, *wait_end)
                    }
                    ReleaseSite::Service { slice } => self
                        .control
                        .release_service(slice, permit, baton)
                        .expect("release_service succeeds"),
                    ReleaseSite::NativePump => self
                        .control
                        .release_native_pump(permit, baton)
                        .expect("release_native_pump succeeds"),
                };
                self.observed_bound = Some(released.wait_bound);
                self.release = Some(released.release);
                released.wait_bound
            }

            fn reacquire(&mut self) {
                let release = self.release.take().expect("release held before reacquire");
                let baton = match &self.site {
                    ReleaseSite::MainWait { .. } => {
                        match self.control.reacquire_main_wait(release, self.receiver) {
                            Wake::Resume(baton) => baton,
                            other => panic!("unexpected main wake: {other:?}"),
                        }
                    }
                    ReleaseSite::Service { slice } => self
                        .control
                        .reacquire_service(slice, release, self.receiver)
                        .expect("reacquire_service succeeds"),
                    ReleaseSite::NativePump => {
                        match self.control.reacquire_native_pump(release, self.receiver) {
                            Ok(Wake::NativePump { baton }) => baton,
                            other => panic!("unexpected native pump wake: {other:?}"),
                        }
                    }
                };
                self.baton = Some(baton);
            }
        }

        // 1. `release_main_wait`: sleeping worker at +30ms caps main's 5s wait.
        {
            let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
            ctx.set_green_threading_mode_at_construction_for_test();
            let baton: TurnRight = ctx.start_green_runtime().expect("start green").into();
            let control = Control::default();
            let main_rx = control.register_main();
            let sleeper = ThreadKey::Worker(NonZeroU64::new(10).unwrap());
            let _sleeper_rx = control.register_worker(sleeper);
            let start = Instant::now();
            let peer_deadline = start + Duration::from_millis(30);
            let caller_deadline = start + Duration::from_secs(5);
            {
                let mut state = control.state();
                Control::set_wait(
                    &mut state,
                    sleeper,
                    Wait::Select {
                        wait_end: peer_deadline,
                    },
                );
            }
            let (wake, _pub) =
                ControlWake::paired_native(Arc::new(polling::Poller::new().unwrap())).unwrap();
            let mut prepared = PreparedNativeWait::new(
                &wake,
                NativePollOwner::NativeMain,
                ReadDeadline::At(caller_deadline),
            )
            .unwrap();
            let mut handoff = SiteHandoff {
                control: &control,
                receiver: &main_rx,
                site: ReleaseSite::MainWait {
                    wait_end: caller_deadline,
                },
                baton: Some(baton),
                release: None,
                observed_bound: None,
            };
            let _ = prepared.wait_with(&mut handoff).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(
                handoff.observed_bound,
                Some(ReleaseWaitBound::EarlierPeer(peer_deadline)),
                "release_main_wait must return EarlierPeer(peer_deadline)"
            );
            assert!(
                elapsed < Duration::from_secs(1),
                "release_main_wait physical poll must wake at peer_deadline (elapsed={elapsed:?})"
            );
            drop(handoff.baton.take());
        }

        // 2. `release_service`: sleeping worker at +30ms caps service wait.
        {
            let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
            ctx.set_green_threading_mode_at_construction_for_test();
            let baton: TurnRight = ctx.start_green_runtime().expect("start green").into();
            let control = Control::default();
            let main_rx = control.register_main();
            let requester = ThreadKey::Worker(NonZeroU64::new(11).unwrap());
            let _req_rx = control.register_worker(requester);
            let sleeper = ThreadKey::Worker(NonZeroU64::new(12).unwrap());
            let _sleeper_rx = control.register_worker(sleeper);
            let req_key = HostRequestKey::for_test(NonZeroU64::new(1).unwrap());
            let slice = ReservedServiceSlice {
                key: req_key,
                requester,
                _confined: std::marker::PhantomData,
            };
            let start = Instant::now();
            let peer_deadline = start + Duration::from_millis(30);
            let caller_deadline = start + Duration::from_secs(5);
            {
                let mut state = control.state();
                Control::set_wait(&mut state, requester, Wait::HostRequest(req_key));
                Control::set_wait(
                    &mut state,
                    sleeper,
                    Wait::Select {
                        wait_end: peer_deadline,
                    },
                );
                state.services.insert(
                    req_key,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase: ServicePhase::Serving,
                    },
                );
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Serving(req_key));
            }
            let (wake, _pub) =
                ControlWake::paired_native(Arc::new(polling::Poller::new().unwrap())).unwrap();
            let mut prepared = PreparedNativeWait::new(
                &wake,
                NativePollOwner::NativeMain,
                ReadDeadline::At(caller_deadline),
            )
            .unwrap();
            let mut handoff = SiteHandoff {
                control: &control,
                receiver: &main_rx,
                site: ReleaseSite::Service { slice },
                baton: Some(baton),
                release: None,
                observed_bound: None,
            };
            let _ = prepared.wait_with(&mut handoff).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(
                handoff.observed_bound,
                Some(ReleaseWaitBound::EarlierPeer(peer_deadline)),
                "release_service must return EarlierPeer(peer_deadline)"
            );
            assert!(
                elapsed < Duration::from_secs(1),
                "release_service physical poll must wake at peer_deadline (elapsed={elapsed:?})"
            );
            drop(handoff.baton.take());
        }

        // 3. `release_native_pump`: sleeping worker at +30ms caps pump wait.
        {
            let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
            ctx.set_green_threading_mode_at_construction_for_test();
            let baton: TurnRight = ctx.start_green_runtime().expect("start green").into();
            let control = Control::default();
            let main_rx = control.register_main();
            let requester = ThreadKey::Worker(NonZeroU64::new(13).unwrap());
            let _req_rx = control.register_worker(requester);
            let sleeper = ThreadKey::Worker(NonZeroU64::new(14).unwrap());
            let _sleeper_rx = control.register_worker(sleeper);
            let req_key = HostRequestKey::for_test(NonZeroU64::new(2).unwrap());
            let start = Instant::now();
            let peer_deadline = start + Duration::from_millis(30);
            let caller_deadline = start + Duration::from_secs(5);
            {
                let mut state = control.state();
                Control::set_wait(&mut state, requester, Wait::HostRequest(req_key));
                Control::set_wait(
                    &mut state,
                    sleeper,
                    Wait::Select {
                        wait_end: peer_deadline,
                    },
                );
                state.services.insert(
                    req_key,
                    ServiceMetadata {
                        tier: ServiceTier::Baton,
                        requester,
                        kind: ServiceKind::NativeHost,
                        phase: ServicePhase::PendingNative,
                    },
                );
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::NativeDriving);
            }
            let (wake, _pub) =
                ControlWake::paired_native(Arc::new(polling::Poller::new().unwrap())).unwrap();
            let mut prepared = PreparedNativeWait::new(
                &wake,
                NativePollOwner::NativeMain,
                ReadDeadline::At(caller_deadline),
            )
            .unwrap();
            let mut handoff = SiteHandoff {
                control: &control,
                receiver: &main_rx,
                site: ReleaseSite::NativePump,
                baton: Some(baton),
                release: None,
                observed_bound: None,
            };
            let _ = prepared.wait_with(&mut handoff).unwrap();
            let elapsed = start.elapsed();
            assert_eq!(
                handoff.observed_bound,
                Some(ReleaseWaitBound::EarlierPeer(peer_deadline)),
                "release_native_pump must return EarlierPeer(peer_deadline)"
            );
            assert!(
                elapsed < Duration::from_secs(1),
                "release_native_pump physical poll must wake at peer_deadline (elapsed={elapsed:?})"
            );
            drop(handoff.baton.take());
        }
    }

    /// Era P0 (#16857) deterministic regression row:
    /// When `release_main_wait -> finish_native_release` transitions
    /// `GroupTurn::Holding -> GroupTurn::Idle`, a peer thread waking and
    /// calling `coalesce_request_locked` immediately after `Control.state` is
    /// unlocked MUST observe `KeeperMsg::WorldReturn` strictly BEFORE
    /// `KeeperMsg::BatonRequest` in the keeper's MPSC inbox.
    ///
    /// Before the 4-site `release_group_turn_to_idle` fix, `finish_native_release`
    /// stored `GroupTurn::Idle` and dropped `Control.state` before calling
    /// `give_back_era_turn`, so the callback fired at `after_drop()` enqueued
    /// `BatonRequest` BEFORE `WorldReturn`, poisoning the keeper (`Driver::await_world`
    /// `Breach::GroupUnexpected`) and triggering `Err(PortRefusal::Poisoned) => abort()`
    /// in `Control::reacquire_era_wake`.
    #[test]
    fn era_p0_world_return_enqueued_before_idle_baton_request_on_native_release() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};
        use crate::host_effect::contracts::ReadDeadline;
        use crate::host_effect::wake::native_wait::{
            NativeWaitHandoff, PreparedNativeWait, RealWaitPermit, ReleaseWaitBound,
        };
        use crate::host_effect::wake::{ControlWake, NativePollOwner};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let epoch2 = NonZeroU64::new(2).unwrap();
        let observed_order = std::thread::scope(|scope| {
            let ctrl = Arc::clone(&control);
            scope
                .spawn(move || {
                    let main_rx = ctrl.register_main();
                    world_tx
                        .send(GroupMsg::World {
                            turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                                heap,
                                epoch: epoch1,
                            }),
                            epoch: epoch1,
                        })
                        .expect("grant initial WorldTurn");
                    let right = ctrl
                        .acquire_initial_era_turn()
                        .expect("acquire initial era turn");
                    assert!(
                        matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)),
                        "initial acquire enqueues BatonRequest"
                    );
                    assert!(
                        matches!(inbox_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
                        "inbox empty while Holding"
                    );

                    // Simulate a sleeping peer waking up the instant `Control.state` is
                    // unlocked during `finish_native_release`: `after_next_select_park`
                    // fires inside `after_drop()`, right after `drop(state)`.
                    let ctrl_hook = Arc::clone(&ctrl);
                    let coalesced_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let coalesced_in_hook = Arc::clone(&coalesced_flag);
                    *ctrl
                        .after_next_select_park
                        .lock()
                        .expect("select park gate lock") = Some(SelectParkGate::Prepared {
                        owner: ThreadKey::Main,
                        facts: SelectParkFacts::Ordinary,
                        callback: Box::new(move |_parked| {
                            let mut state = ctrl_hook.state();
                            let sent = Control::coalesce_request_locked(&mut state);
                            coalesced_in_hook.store(sent, std::sync::atomic::Ordering::SeqCst);
                        }),
                    });

                    struct EraOrderHandoff<'a> {
                        control: &'a Control,
                        receiver: &'a mpsc::Receiver<Wake>,
                        wait_end: Instant,
                        baton: Option<TurnRight>,
                        release: Option<NativeRelease>,
                        inbox_rx: &'a mpsc::Receiver<KeeperMsg>,
                        world_tx: &'a mpsc::SyncSender<GroupMsg<WorldTurn>>,
                        heap: neovm_value::tagged::gc::HeapIdentity,
                        epoch2: NonZeroU64,
                        observed_order: Vec<&'static str>,
                    }

                    impl NativeWaitHandoff for EraOrderHandoff<'_> {
                        fn release(&mut self, permit: RealWaitPermit) -> ReleaseWaitBound {
                            let baton = self.baton.take().expect("era baton held");
                            let released =
                                self.control.release_main_wait(permit, baton, self.wait_end);
                            assert!(
                                matches!(released.release, NativeRelease::EraIdle),
                                "expected EraIdle release"
                            );
                            self.release = Some(released.release);
                            while let Ok(msg) = self.inbox_rx.try_recv() {
                                let tag = match msg {
                                    KeeperMsg::WorldReturn { .. } => "WorldReturn",
                                    KeeperMsg::BatonRequest => "BatonRequest",
                                    _ => "Other",
                                };
                                self.observed_order.push(tag);
                            }
                            // Feed the next grant so `reacquire_main_wait` completes cleanly.
                            self.world_tx
                                .send(GroupMsg::World {
                                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                                        heap: self.heap,
                                        epoch: self.epoch2,
                                    }),
                                    epoch: self.epoch2,
                                })
                                .expect("grant second WorldTurn");
                            released.wait_bound
                        }

                        fn reacquire(&mut self) {
                            let release = self.release.take().expect("release held");
                            let wake = self.control.reacquire_main_wait(release, self.receiver);
                            let Wake::Resume(baton) = wake else {
                                panic!("expected Wake::Resume, got {wake:?}");
                            };
                            self.baton = Some(baton);
                        }
                    }

                    let wait_end = Instant::now() + Duration::from_millis(5);
                    let (wake, _pub) =
                        ControlWake::paired_native(Arc::new(polling::Poller::new().unwrap()))
                            .unwrap();
                    let mut prepared = PreparedNativeWait::new(
                        &wake,
                        NativePollOwner::NativeMain,
                        ReadDeadline::At(wait_end),
                    )
                    .unwrap();
                    let mut handoff = EraOrderHandoff {
                        control: &ctrl,
                        receiver: &main_rx,
                        wait_end,
                        baton: Some(right),
                        release: None,
                        inbox_rx: &inbox_rx,
                        world_tx: &world_tx,
                        heap,
                        epoch2,
                        observed_order: Vec::new(),
                    };
                    let _ = prepared.wait_with(&mut handoff).unwrap();
                    assert!(
                        coalesced_flag.load(std::sync::atomic::Ordering::SeqCst),
                        "peer hook must have observed GroupTurn::Idle and coalesced BatonRequest"
                    );
                    let right2 = handoff.baton.take().expect("reacquired era baton");
                    ctrl.release_era_turn_to_idle(right2);
                    assert!(
                        matches!(inbox_rx.try_recv(), Ok(KeeperMsg::WorldReturn { .. })),
                        "release_era_turn_to_idle enqueues WorldReturn"
                    );
                    handoff.observed_order
                })
                .join()
                .expect("era main test thread")
        });

        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
        assert_eq!(
            observed_order,
            vec!["WorldReturn", "BatonRequest"],
            "P0 #16857: KeeperMsg::WorldReturn MUST be enqueued strictly before KeeperMsg::BatonRequest (inverted order poisons Driver::await_world)"
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "release_group_turn_to_idle requires EraOpen(GroupTurn::Holding)")]
    fn era_p0_release_group_turn_to_idle_asserts_holding() {
        use crate::emacs_core::eval::parallel_entry::keeper_driver::WorldLend;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let era_turn_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let _escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");
        let (port, _inbox_rx, _world_tx) = test_group_port();
        control.open_era(world_handle, port).expect("open era");

        // Era is `GroupTurn::Idle` (NOT `Holding`); calling
        // `release_group_turn_to_idle` must trip the `debug_assert!`.
        let (tx, _rx) = mpsc::channel();
        let turn = WorldTurn::cut_for_test(WorldTurnIdentity {
            heap,
            epoch: NonZeroU64::MIN,
        });
        let right = TurnRight::from_era(turn, WorldLend::for_test(tx), era_turn_handle).unwrap();
        let mut state = control.state();
        Control::release_group_turn_to_idle(&mut state, right);
    }

    /// A peer that has already chosen `BlockOnChannel` while the turn is
    /// `Holding` must still observe `Holding -> Idle`.
    ///
    /// `release_group_turn_to_idle` publishes Idle under `Control.state`.
    /// The waiter has registered its signal sender before this hook and parks
    /// on that receiver afterwards. The publish must `send` on that sender
    /// while still holding the mutex. This row opens the window with
    /// `block_on_channel_before_recv`: the holder releases only after the
    /// waiter has committed to the park and before `recv`. The keeper inbox
    /// must then show `WorldReturn` followed by the coalesced `BatonRequest`.
    /// Without that signal the park stays blocked; the row panics within 2s
    /// and detaches the stuck waiter so the process can exit.
    #[test]
    fn era_idle_block_on_channel_observes_idle_without_wake() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let epoch2 = NonZeroU64::new(2).unwrap();
        let (holding_tx, holding_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (released_tx, released_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();

        let holder_ctrl = Arc::clone(&control);
        let holder = std::thread::spawn(move || {
            let _main_rx = holder_ctrl.register_main();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch1,
                    }),
                    epoch: epoch1,
                })
                .expect("grant initial WorldTurn");
            let right = holder_ctrl
                .acquire_initial_era_turn()
                .expect("acquire initial era turn");
            assert!(
                matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)),
                "initial acquire enqueues BatonRequest"
            );
            assert!(
                matches!(inbox_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "inbox empty while Holding"
            );
            right.enter();
            holding_tx.send(()).expect("signal Holding");
            entered_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("waiter committed to BlockOnChannel");
            holder_ctrl.release_era_turn_to_idle(right);
            released_tx.send(()).expect("signal Idle published");

            let mut order = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && order != ["WorldReturn", "BatonRequest"] {
                match inbox_rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(KeeperMsg::WorldReturn { .. }) => order.push("WorldReturn"),
                    Ok(KeeperMsg::BatonRequest) => order.push("BatonRequest"),
                    Ok(KeeperMsg::IdleQuery { reply }) => {
                        let _ = reply.try_send(IdleStatus::Busy);
                    }
                    Ok(_) => order.push("Other"),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        panic!("keeper inbox disconnected")
                    }
                }
            }
            assert_eq!(
                order,
                ["WorldReturn", "BatonRequest"],
                "missed wakeup: BlockOnChannel parked across Holding->Idle with no Wake"
            );

            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch2,
                    }),
                    epoch: epoch2,
                })
                .expect("grant second WorldTurn");
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("waiter reacquired and released the era turn");
        });

        holding_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("holder acquired the era turn");
        let worker_rx = control.register_worker(ThreadKey::from_id(42));
        *control
            .block_on_channel_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            entered_tx.send(()).expect("signal BlockOnChannel commit");
            released_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("holder publishes Idle before the channel park");
        }));

        let waiter_ctrl = Arc::clone(&control);
        let waiter_thread = std::thread::spawn(move || {
            match waiter_ctrl.wait_while_era_idle(ThreadKey::from_id(42), &worker_rx) {
                EraIdleWait::Acquired(right) => {
                    right.enter();
                    waiter_ctrl.release_era_turn_to_idle(right);
                    done_tx.send(()).expect("signal era turn released");
                }
                EraIdleWait::WokenByPeer(_) => {
                    panic!("expected AwaitWorld after Idle, got a peer Wake")
                }
                EraIdleWait::Deadlock { .. } => {
                    panic!("expected AwaitWorld after Idle, got deadlock")
                }
            }
        });

        match holder.join() {
            Ok(()) => waiter_thread.join().expect("era idle waiter"),
            Err(payload) => {
                // The waiter is parked in the unbounded recv this row exists
                // to catch. Detach it so the panic can leave the process.
                std::mem::forget(waiter_thread);
                std::panic::resume_unwind(payload);
            }
        }

        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
    }

    /// A `Wake` queued before the waiter locks `Control.state` must still be
    /// observed. `try_send_wake` signals only a thread that has already joined
    /// `era_idle_parked`. The locked slot check after that join is what sees a
    /// `Wake` that landed earlier. Removing that check leaves the park blocked.
    #[test]
    fn era_idle_block_on_channel_observes_wake_sent_before_join() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let (holding_tx, holding_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel::<()>();

        let holder_ctrl = Arc::clone(&control);
        let holder = std::thread::spawn(move || {
            let _main_rx = holder_ctrl.register_main();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch1,
                    }),
                    epoch: epoch1,
                })
                .expect("grant initial WorldTurn");
            let right = holder_ctrl
                .acquire_initial_era_turn()
                .expect("acquire initial era turn");
            assert!(matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)));
            right.enter();
            holding_tx.send(()).expect("signal Holding");
            entered_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("waiter reached the era-idle loop");
            // GroupTurn stays Holding. Only the locked slot check can see this
            // Wake: the target has not joined `era_idle_parked` yet.
            holder_ctrl.send_wake(ThreadKey::from_id(42), Wake::Resume(right));
            sent_tx.send(()).expect("signal Wake sent");
            let _ = finish_rx.recv_timeout(Duration::from_secs(5));
            drop(inbox_rx);
        });

        holding_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("holder acquired the era turn");
        let worker_rx = control.register_worker(ThreadKey::from_id(42));
        *control
            .era_idle_before_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            entered_tx.send(()).expect("signal past the loop start");
            sent_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("holder sent the Wake before the locked check");
        }));

        let waiter_ctrl = Arc::clone(&control);
        let waiter_thread = std::thread::spawn(move || {
            match waiter_ctrl.wait_while_era_idle(ThreadKey::from_id(42), &worker_rx) {
                EraIdleWait::WokenByPeer(Wake::Resume(right)) => {
                    waiter_ctrl.release_era_turn_to_idle(right);
                    done_tx.send(()).expect("signal woken");
                }
                EraIdleWait::WokenByPeer(_) => panic!("unexpected wake kind"),
                EraIdleWait::Acquired(_) => panic!("unexpected Acquired"),
                EraIdleWait::Deadlock { .. } => panic!("unexpected deadlock"),
            }
        });

        let outcome = done_rx.recv_timeout(Duration::from_secs(3));
        let _ = finish_tx.send(());
        holder.join().expect("holder");
        if outcome.is_err() {
            std::mem::forget(waiter_thread);
            panic!("lost Wake: BlockOnChannel parked with a Wake already queued");
        }
        waiter_thread.join().expect("waiter");
        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
    }

    /// A `Wake` sent after the waiter joined the parked set and committed
    /// to `BlockOnChannel` must signal the park. GroupTurn stays `Holding`,
    /// so only `try_send_wake`'s targeted signal can end this `recv`.
    #[test]
    fn era_idle_block_on_channel_observes_wake_sent_after_join() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let (holding_tx, holding_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel::<()>();

        let holder_ctrl = Arc::clone(&control);
        let holder = std::thread::spawn(move || {
            let _main_rx = holder_ctrl.register_main();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch1,
                    }),
                    epoch: epoch1,
                })
                .expect("grant initial WorldTurn");
            let right = holder_ctrl
                .acquire_initial_era_turn()
                .expect("acquire initial era turn");
            assert!(matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)));
            right.enter();
            holding_tx.send(()).expect("signal Holding");
            entered_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("waiter committed to BlockOnChannel");
            holder_ctrl.send_wake(ThreadKey::from_id(42), Wake::Resume(right));
            sent_tx.send(()).expect("signal Wake sent");
            let _ = finish_rx.recv_timeout(Duration::from_secs(5));
            drop(inbox_rx);
        });

        holding_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("holder acquired the era turn");
        let worker_rx = control.register_worker(ThreadKey::from_id(42));
        *control
            .block_on_channel_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            entered_tx.send(()).expect("signal BlockOnChannel commit");
            sent_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("holder sent the Wake before the park");
        }));

        let waiter_ctrl = Arc::clone(&control);
        let waiter_thread = std::thread::spawn(move || {
            match waiter_ctrl.wait_while_era_idle(ThreadKey::from_id(42), &worker_rx) {
                EraIdleWait::WokenByPeer(Wake::Resume(right)) => {
                    waiter_ctrl.release_era_turn_to_idle(right);
                    done_tx.send(()).expect("signal woken");
                }
                EraIdleWait::WokenByPeer(_) => panic!("unexpected wake kind"),
                EraIdleWait::Acquired(_) => panic!("unexpected Acquired"),
                EraIdleWait::Deadlock { .. } => panic!("unexpected deadlock"),
            }
        });

        let outcome = done_rx.recv_timeout(Duration::from_secs(3));
        let _ = finish_tx.send(());
        holder.join().expect("holder");
        if outcome.is_err() {
            std::mem::forget(waiter_thread);
            panic!("lost Wake: parked waiter not signaled by try_send_wake");
        }
        waiter_thread.join().expect("waiter");
        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
    }

    /// A `Wake` whose prepare saw the target unparked, where the target joins
    /// the parked set and commits to `BlockOnChannel` between the unlock and
    /// the queue. The locked slot check already ran, so only the relock signal
    /// ends this park.
    #[test]
    fn era_idle_block_on_channel_observes_wake_queued_in_unparked_gap() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let (holding_tx, holding_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (start_tx, start_rx) = mpsc::channel::<()>();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel::<()>();

        let holder_ctrl = Arc::clone(&control);
        let holder = std::thread::spawn(move || {
            let _main_rx = holder_ctrl.register_main();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch1,
                    }),
                    epoch: epoch1,
                })
                .expect("grant initial WorldTurn");
            let right = holder_ctrl
                .acquire_initial_era_turn()
                .expect("acquire initial era turn");
            assert!(matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)));
            right.enter();
            holding_tx.send(()).expect("signal Holding");
            go_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("hooks installed");
            holder_ctrl.send_wake(ThreadKey::from_id(42), Wake::Resume(right));
            let _ = finish_rx.recv_timeout(Duration::from_secs(5));
            drop(inbox_rx);
        });

        holding_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("holder acquired the era turn");
        let worker_rx = control.register_worker(ThreadKey::from_id(42));
        *control
            .block_on_channel_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            entered_tx.send(()).expect("signal BlockOnChannel commit");
        }));
        *control
            .deliver_after_unlock
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            start_tx.send(()).expect("start the waiter in the gap");
            entered_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("waiter parked in the unparked gap");
        }));

        let waiter_ctrl = Arc::clone(&control);
        let waiter_thread = std::thread::spawn(move || {
            start_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("sender reached the unparked gap");
            match waiter_ctrl.wait_while_era_idle(ThreadKey::from_id(42), &worker_rx) {
                EraIdleWait::WokenByPeer(Wake::Resume(right)) => {
                    waiter_ctrl.release_era_turn_to_idle(right);
                    done_tx.send(()).expect("signal woken");
                }
                EraIdleWait::WokenByPeer(_) => panic!("unexpected wake kind"),
                EraIdleWait::Acquired(_) => panic!("unexpected Acquired"),
                EraIdleWait::Deadlock { .. } => panic!("unexpected deadlock"),
            }
        });
        go_tx.send(()).expect("release the holder");

        let outcome = done_rx.recv_timeout(Duration::from_secs(3));
        let _ = finish_tx.send(());
        holder.join().expect("holder");
        if outcome.is_err() {
            std::mem::forget(waiter_thread);
            panic!("lost Wake: waiter parked in the Unparked gap was not signaled");
        }
        waiter_thread.join().expect("waiter");
        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
    }

    /// MEDIUM-2: a waiter parked in `BlockOnChannel` while the turn is
    /// `Holding` must take the closed-era fallback when another thread closes
    /// the era, then observe `WokenByPeer(Resume(Solo))`. The Wake is sent
    /// only after the waiter is blocked inside that arm, so the loop's
    /// earlier `try_recv` cannot swallow it.
    #[test]
    fn era_idle_block_on_channel_observes_closed_era_fallback() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let (holding_tx, holding_rx) = mpsc::channel();
        let (parked_tx, parked_rx) = mpsc::channel::<()>();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (proceed_tx, proceed_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel::<()>();

        let holder_ctrl = Arc::clone(&control);
        let holder = std::thread::spawn(move || {
            let _main_rx = holder_ctrl.register_main();
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch1,
                    }),
                    epoch: epoch1,
                })
                .expect("grant initial WorldTurn");
            let right = holder_ctrl
                .acquire_initial_era_turn()
                .expect("acquire initial era turn");
            assert!(matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)));
            right.enter();
            holding_tx.send(()).expect("signal Holding");
            let _ = finish_rx.recv_timeout(Duration::from_secs(5));
            drop(right);
            drop(inbox_rx);
        });

        holding_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("holder acquired the era turn");
        let worker_rx = control.register_worker(ThreadKey::from_id(42));
        *control
            .block_on_channel_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            parked_tx.send(()).expect("signal BlockOnChannel commit");
        }));
        *control
            .closed_era_before_recv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
            entered_tx.send(()).expect("signal closed-era fallback");
            proceed_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("Solo wake sent while blocked in the fallback");
        }));

        let waiter_ctrl = Arc::clone(&control);
        let waiter_thread = std::thread::spawn(move || {
            match waiter_ctrl.wait_while_era_idle(ThreadKey::from_id(42), &worker_rx) {
                EraIdleWait::WokenByPeer(Wake::Resume(right)) => {
                    assert!(
                        right.is_solo(),
                        "closed-era fallback resumed with {:?}",
                        right
                    );
                    done_tx.send(()).expect("signal woken");
                    drop(right);
                }
                EraIdleWait::WokenByPeer(_) => panic!("unexpected wake kind"),
                EraIdleWait::Acquired(_) => panic!("unexpected Acquired"),
                EraIdleWait::Deadlock { .. } => panic!("unexpected deadlock"),
            }
        });

        parked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("waiter parked in BlockOnChannel");
        let (solo, _world, _port) = control.close_era(escrowed).expect("close era");
        assert!(solo.is_solo());
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("waiter blocked inside the closed-era fallback");
        control.send_wake(ThreadKey::from_id(42), Wake::Resume(solo));
        proceed_tx.send(()).expect("release the fallback");

        let outcome = done_rx.recv_timeout(Duration::from_secs(3));
        let _ = finish_tx.send(());
        holder.join().expect("holder");
        if outcome.is_err() {
            std::mem::forget(waiter_thread);
            panic!("closed-era fallback did not resume the parked waiter with Solo");
        }
        waiter_thread.join().expect("waiter");
        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
    }

    /// Era P0 (#16918) regression row for `scheduler/completion_exit.rs` (`finish_era`):
    /// Exercises both `finish_era` `EndToIdle` branches (`era_ring_waiter == false`
    /// and `era_ring_waiter == true` with Main in `NativeReleased`) while a
    /// concurrent Main thread polls for `GroupTurn::Idle` and immediately calls
    /// `coalesce_request_locked`, proving `KeeperMsg::WorldReturn` ALWAYS precedes
    /// `KeeperMsg::BatonRequest` in the keeper's MPSC inbox.
    #[test]
    fn era_p0_finish_era_enqueues_world_return_before_idle_baton_request() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let _main_rx = control.register_main();
        let far = Instant::now() + Duration::from_secs(60);
        {
            let mut state = control.state();
            Control::set_wait(&mut state, ThreadKey::Main, Wait::Select { wait_end: far });
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
        }

        // Deterministically exercise BOTH `finish_era` `EndToIdle` branches
        // (`ring_waiter = false` -> old `:104` branch, `ring_waiter = true` ->
        // old `:95` branch) on a clean scoped worker thread (carrier TLS parked
        // for Nit 6). The `#[cfg(test)]` `after_finish_era_step` hook fires
        // synchronously immediately after `finish_era` drops `Control.state`,
        // running `coalesce_request_locked` + `take_era_port_if_requested`
        // (matching `reacquire_main_wait`).
        std::thread::scope(|scope| {
            let ctrl = Arc::clone(&control);
            let waiter_t = Arc::clone(&waiter);
            scope
                .spawn(move || {
                    let mut held_port: Option<GroupPort> = None;
                    for (idx, raised) in [false, true].into_iter().enumerate() {
                        waiter_t.set_for_test(raised);
                        let epoch = NonZeroU64::new((idx as u64) + 1).unwrap();
                        world_tx
                            .send(GroupMsg::World {
                                turn: WorldTurn::cut_for_test(WorldTurnIdentity { heap, epoch }),
                                epoch,
                            })
                            .expect("grant WorldTurn");
                        let right = match held_port.take() {
                            None => {
                                let r = ctrl.acquire_initial_era_turn().expect("initial turn");
                                assert!(matches!(inbox_rx.try_recv(), Ok(KeeperMsg::BatonRequest)));
                                r
                            }
                            Some(port) => ctrl
                                .await_era_world_with_port(port)
                                .expect("await next WorldTurn"),
                        };
                        assert!(matches!(inbox_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

                        let ctrl_hook = Arc::clone(&ctrl);
                        let (port_tx, port_rx) = mpsc::sync_channel(1);
                        *ctrl
                            .after_finish_era_step
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || {
                            let mut state = ctrl_hook.state();
                            let sent = Control::coalesce_request_locked(&mut state);
                            assert!(
                                sent,
                                "hook must observe GroupTurn::Idle and coalesce BatonRequest"
                            );
                            let port = Control::take_era_port_if_requested(&mut state)
                                .expect("hook claims GroupPort");
                            port_tx.send(port).expect("send claimed port");
                        }));

                        ctrl.finish_era(right);
                        held_port = Some(port_rx.recv().expect("hook fired inside finish_era"));

                        let mut order = Vec::new();
                        while let Ok(msg) = inbox_rx.try_recv() {
                            order.push(match msg {
                                KeeperMsg::WorldReturn { .. } => "WorldReturn",
                                KeeperMsg::BatonRequest => "BatonRequest",
                                _ => "Other",
                            });
                        }
                        assert_eq!(
                            order,
                            vec!["WorldReturn", "BatonRequest"],
                            "P0 #16918 (ring_waiter={raised}): finish_era must enqueue WorldReturn strictly before GroupTurn::Idle lets a peer enqueue BatonRequest"
                        );
                    }
                    // Drain final Requested state back to Holding -> Idle cleanly.
                    let final_epoch = NonZeroU64::new(3).unwrap();
                    world_tx
                        .send(GroupMsg::World {
                            turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                                heap,
                                epoch: final_epoch,
                            }),
                            epoch: final_epoch,
                        })
                        .expect("grant final WorldTurn");
                    let right = ctrl
                        .await_era_world_with_port(held_port.take().expect("final port"))
                        .expect("await final WorldTurn");
                    ctrl.release_era_turn_to_idle(right);
                })
                .join()
                .expect("finish_era ordering test thread");
        });

        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
    }

    /// Regression for E8-P.4 #17140 Bug #2a:
    /// A parallel owner can call `publish_parallel_owner_exit` / `unregister_parallel`
    /// concurrently without holding `WorldTurn`, between `green_thread_join`'s
    /// `!control.exited(target)` check and `Control::transfer` locking `Control.state`.
    /// `Control::transfer` MUST NOT park `me` in `Wait::Join(target)` when `target`
    /// has already exited (or been removed), or `me` will never wake and deadlock
    /// detection will raise a spurious `"All threads are blocked"`.
    #[test]
    fn transfer_join_on_already_exited_target_stays_runnable_instead_of_deadlocking() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));
        let (_tx, rx) = mpsc::channel::<Wake>();

        let target = ThreadKey::Worker(NonZeroU64::new(91).unwrap());
        let _ = control.register_parallel(target);
        // Parallel owner exits concurrently before `Control::transfer` locks `Control.state`.
        control.unregister_parallel(target);
        assert!(control.exited(target));

        let result = control.transfer(ThreadKey::Main, Wait::Join(target), baton, &rx);
        let wake = result.expect(
            "Control::transfer with Wait::Join on already-exited target must resume instead of returning NoRunnable",
        );
        assert!(matches!(wake, Wake::Resume(_)));
        assert_eq!(control.wait_of(ThreadKey::Main), Some(Wait::Runnable));
    }

    /// Regression for E8-P.4 #17140 Bug #2b:
    /// Same TOCTOU race for `parallel_thread_join` -> `Control::begin_parallel_wait`:
    /// if `target` already exited before `begin_parallel_wait` locks `Control.state`,
    /// the joiner MUST stay `Wait::ParallelActive` with `wake` armed so
    /// `wait_parallel_parked` returns `Woken` immediately instead of deadlocking.
    #[test]
    fn begin_parallel_wait_join_on_already_exited_target_wakes_immediately() {
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let _baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| Arc::clone(&runtime.control));

        let joiner = ThreadKey::Worker(NonZeroU64::new(92).unwrap());
        let target = ThreadKey::Worker(NonZeroU64::new(93).unwrap());
        let (joiner_wake, _hint) = control.register_parallel(joiner);
        let _ = control.register_parallel(target);

        control.unregister_parallel(target);
        assert!(control.exited(target));

        control.begin_parallel_wait(joiner, Wait::Join(target));
        assert_eq!(
            control.wait_of(joiner),
            Some(Wait::ParallelActive),
            "begin_parallel_wait must not park joiner in Wait::Join of an already-exited target"
        );
        assert!(
            joiner_wake.is_pending(),
            "begin_parallel_wait must arm joiner wake when target already exited"
        );
    }

    /// S3b.3 Row 5a (F2/F3 class fix): when a stack-pinning `NativeHost`
    /// service (`Serving`, `ServingAfterWait`, `ModalRealWait`, `Reacquiring`)
    /// is active, `choose_native_metadata`, `pick_reserved_service`, and
    /// `queued_native_pump_work` all defer a queued `MainJob` without
    /// busy-spinning or nesting; once the stack-pinning `NativeHost` completes,
    /// `choose_native_metadata` immediately selects `NativeTurn::MainJob`.
    #[test]
    fn s3b3_row5a_scheduler_defers_main_job_while_stack_pinning_native_host_is_active() {
        use crate::host_effect::contracts::{HostRequestGeneration, HostRequestId, HostSessionId};
        for (label, native_phase) in [
            ("Serving", ServicePhase::Serving),
            ("ServingAfterWait", ServicePhase::ServingAfterWait),
            ("ModalRealWait", ServicePhase::ModalRealWait),
            ("Reacquiring", ServicePhase::Reacquiring),
        ] {
            for purpose in [NativePumpPurpose::Serving, NativePumpPurpose::Draining] {
                let mut state = ControlState::default();
                let worker_a = ThreadKey::Worker(NonZeroU64::new(1).unwrap());
                let worker_b = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
                let native_key = HostRequestKey::from_owner_identity(
                    HostSessionId::from_owner_id(NonZeroU64::new(1).unwrap()),
                    HostRequestId::from_owner_id(NonZeroU64::new(1).unwrap()),
                    HostRequestGeneration::from_owner_id(NonZeroU64::new(1).unwrap()),
                );
                let job_key = HostRequestKey::from_owner_identity(
                    HostSessionId::from_owner_id(NonZeroU64::new(1).unwrap()),
                    HostRequestId::from_owner_id(NonZeroU64::new(2).unwrap()),
                    HostRequestGeneration::from_owner_id(NonZeroU64::new(1).unwrap()),
                );
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Receiving);
                state.services.insert(
                    native_key,
                    ServiceMetadata {
                        requester: worker_a,
                        kind: ServiceKind::NativeHost,
                        tier: ServiceTier::Baton,
                        phase: native_phase,
                    },
                );
                state.services.insert(
                    job_key,
                    ServiceMetadata {
                        requester: worker_b,
                        kind: ServiceKind::MainJob,
                        tier: ServiceTier::Baton,
                        phase: ServicePhase::Reserved,
                    },
                );
                state.pending_services.push_back(job_key);

                assert_eq!(
                    Control::queued_native_pump_work(&state),
                    NativeWork::Idle,
                    "{label}/{purpose:?}: pump must not busy-spin on a deferred MainJob"
                );
                assert!(
                    Control::pick_reserved_service(&mut state).is_none(),
                    "{label}/{purpose:?}: pick_reserved_service must defer MainJob"
                );
                assert!(matches!(
                    Control::choose_native_metadata(&mut state, purpose),
                    NativePumpChoice::Native(NativeTurn::Pump)
                ));
                assert_eq!(
                    state.services.get(&job_key).map(|m| m.phase),
                    Some(ServicePhase::Reserved),
                    "{label}/{purpose:?}: MainJob must remain Reserved"
                );

                // Once the stack-pinning NativeHost finishes, MainJob is picked immediately.
                state.services.remove(&native_key);
                assert_eq!(Control::queued_native_pump_work(&state), NativeWork::Ready);
                assert!(matches!(
                    Control::choose_native_metadata(&mut state, purpose),
                    NativePumpChoice::Native(NativeTurn::MainJob { key: picked, tier: ServiceTier::Baton }) if picked == job_key
                ));
            }
        }
    }

    /// F2/F3 class regression: non-stack-pinning `NativeHost` phases
    /// (`Continuing`, `PendingNative`) do NOT block a queued `MainJob` — both
    /// `pick_reserved_service` and `choose_native_metadata` dispatch the
    /// `MainJob` immediately (ahead of `OriginalMain` and `Pump`), closing
    /// cross-thread owner-step cycles (F2) and pending-op starvation (F3).
    #[test]
    fn s3b3_f2_f3_non_stack_pinning_native_host_allows_main_job_dispatch() {
        use crate::host_effect::contracts::{HostRequestGeneration, HostRequestId, HostSessionId};
        for (label, native_phase) in [
            (
                "Continuing",
                ServicePhase::Continuing(ContinuationEligibility::Released),
            ),
            ("PendingNative", ServicePhase::PendingNative),
            ("RealWait (pump released)", ServicePhase::RealWait),
        ] {
            let mut state = ControlState::default();
            let worker_a = ThreadKey::Worker(NonZeroU64::new(1).unwrap());
            let worker_b = ThreadKey::Worker(NonZeroU64::new(2).unwrap());
            let native_key = HostRequestKey::from_owner_identity(
                HostSessionId::from_owner_id(NonZeroU64::new(1).unwrap()),
                HostRequestId::from_owner_id(NonZeroU64::new(1).unwrap()),
                HostRequestGeneration::from_owner_id(NonZeroU64::new(1).unwrap()),
            );
            let job_key = HostRequestKey::from_owner_identity(
                HostSessionId::from_owner_id(NonZeroU64::new(1).unwrap()),
                HostRequestId::from_owner_id(NonZeroU64::new(2).unwrap()),
                HostRequestGeneration::from_owner_id(NonZeroU64::new(1).unwrap()),
            );
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Receiving);
            state.waits.insert(ThreadKey::Main, Wait::Runnable);
            state.services.insert(
                native_key,
                ServiceMetadata {
                    requester: worker_a,
                    kind: ServiceKind::NativeHost,
                    tier: ServiceTier::Baton,
                    phase: native_phase,
                },
            );
            state.services.insert(
                job_key,
                ServiceMetadata {
                    requester: worker_b,
                    kind: ServiceKind::MainJob,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::Reserved,
                },
            );
            state.pending_services.push_back(job_key);

            assert_eq!(
                Control::queued_native_pump_work(&state),
                NativeWork::Ready,
                "{label}: MainJob must be Ready while NativeHost is {label}"
            );
            assert!(
                matches!(
                    Control::choose_native_metadata(&mut state, NativePumpPurpose::Serving),
                    NativePumpChoice::Native(NativeTurn::MainJob { key: picked, tier: ServiceTier::Baton }) if picked == job_key
                ),
                "{label}: choose_native_metadata must dispatch MainJob ahead of OriginalMain/Pump"
            );
        }
    }

    /// F4 regression: `others_could_run(Main)` must report true when `Main` is
    /// `OwnerLocation::Running` and an eligible `Reserved` `MainJob` is queued,
    /// so `green_teardown` drains it instead of hanging in `carriers.drain()`.
    #[test]
    fn s3b3_f4_others_could_run_sees_queued_main_job_while_main_is_running() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let _baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let worker = ThreadKey::Worker(NonZeroU64::new(7).unwrap());
        let _receiver = control.register_worker(worker);
        let job_key = host_key();
        {
            let mut state = control.state();
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::Running);
            state.waits.insert(worker, Wait::HostRequest(job_key));
            state.services.insert(
                job_key,
                ServiceMetadata {
                    requester: worker,
                    kind: ServiceKind::MainJob,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::Reserved,
                },
            );
            state.pending_services.push_back(job_key);
        }
        assert!(
            control.others_could_run(ThreadKey::Main),
            "others_could_run(Main) must see eligible Reserved MainJob even while Main is Running"
        );
        assert_eq!(
            control.yield_target(ThreadKey::Main),
            YieldTarget::Peer,
            "yield_target(Main) must return Peer for eligible Reserved MainJob even while Main is Running"
        );
    }

    /// N1 regression: `Control::close()` wakes a worker blocked in
    /// `wait_queued_prepared` (via `metadata_changed.notify_all()`) and returns
    /// `ServiceRefusal::Closing` immediately without deadlock.
    #[test]
    fn s3b3_n1_control_close_wakes_wait_queued_prepared_for_main_job() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = TurnRight::from(owner.start_green_runtime().unwrap());
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let worker = ThreadKey::Worker(NonZeroU64::new(9).unwrap());
        let _receiver = control.register_worker(worker);
        let job_key = host_key();
        {
            let mut state = control.state();
            state
                .physical
                .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
            state.services.insert(
                job_key,
                ServiceMetadata {
                    requester: worker,
                    kind: ServiceKind::MainJob,
                    tier: ServiceTier::Baton,
                    phase: ServicePhase::Reserved,
                },
            );
            state.pending_services.push_back(job_key);
        }
        let slice = continuation_slice(job_key, worker);
        let plan = control
            .prepare_service_transfer(&slice)
            .expect("plan prepared");
        let closer_control = std::sync::Arc::clone(&control);
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            closer_control.close();
        });
        let result = control.wait_queued_prepared(plan, baton);
        closer.join().expect("closer joined");
        match result {
            Err(refusal) => assert_eq!(refusal.reason, ServiceRefusal::Closing),
            Ok(_) => panic!("wait_queued_prepared must refuse with Closing after Control::close()"),
        }
    }

    /// D3 discriminating regression: when `handoff_deferred_service` is called
    /// with a `TurnRight::Era` Baton while no Baton thread is runnable and a
    /// parallel owner is registered, it MUST route through `transfer_era` —
    /// emitting `KeeperMsg::WorldReturn` to release the World turn to the
    /// parallel era and waiting cleanly until the worker is resumed — instead
    /// of taking the solo `pick_next()` arm and returning `Err(NoRunnable)`.
    #[test]
    fn s3b3_d3_handoff_deferred_service_routes_era_baton_through_transfer_era() {
        use crate::emacs_core::eval::parallel_entry::driver_core::GroupMsg;
        use crate::emacs_core::eval::parallel_entry::keeper_driver::KeeperMsg;
        use crate::emacs_core::eval::parallel_entry::world_turn::{WorldTurn, WorldTurnIdentity};
        use crate::emacs_core::eval::{Context, ThreadingMode};

        let mut owner =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let baton = owner.start_green_runtime().unwrap();
        let heap = baton.parallel_heap_identity();
        let world_handle = baton.era_world_handle().unwrap();
        let control = owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
        let escrowed = control
            .surrender_solo_for_era(TurnRight::Solo(baton))
            .expect("surrender Solo");

        let (inbox_tx, inbox_rx) = mpsc::channel();
        let (world_tx, world_rx) = mpsc::sync_channel(1);
        let waiter = Arc::new(RingWaiter::new_for_test());
        let port = GroupPort::from_raw_parts_for_test(inbox_tx, world_rx, Arc::clone(&waiter));
        control.open_era(world_handle, port).expect("open era");

        let prev_holder = owner.with_green_runtime(|runtime| {
            runtime
                .carried_holder
                .replace(crate::emacs_core::eval::green::CarriedHolder::Stowed)
        });

        let epoch1 = NonZeroU64::new(1).unwrap();
        let epoch2 = NonZeroU64::new(2).unwrap();
        let worker = ThreadKey::Worker(NonZeroU64::new(41).unwrap());
        let parallel = ThreadKey::Worker(NonZeroU64::new(42).unwrap());
        let job_key = host_key();

        let _main_rx = control.register_main();
        let worker_rx = control.register_worker(worker);
        let _parallel_reg = control.register_parallel(parallel);

        let ctrl_for_worker = Arc::clone(&control);
        std::thread::scope(|scope| {
            let worker_handle = scope.spawn(move || {
                let right = ctrl_for_worker
                    .acquire_initial_era_turn()
                    .expect("acquire initial era turn");
                // No Baton thread is runnable: Main waits on `worker`, `worker`
                // is parked in `Wait::HostRequest(job_key)` for a deferred
                // MainJob, and `parallel` is active in the parallel era.
                {
                    let mut state = ctrl_for_worker.state();
                    Control::set_wait(&mut state, ThreadKey::Main, Wait::Join(worker));
                    Control::set_wait(&mut state, worker, Wait::HostRequest(job_key));
                }
                let wake = ctrl_for_worker
                    .handoff_deferred_service(worker, right, &worker_rx)
                    .expect(
                        "era handoff must release to idle and await resume, not return NoRunnable",
                    );
                let Wake::Resume(resumed_baton) = wake else {
                    panic!("expected Wake::Resume, got {wake:?}");
                };
                assert!(
                    resumed_baton.is_era(),
                    "resumed baton must stay TurnRight::Era"
                );
                ctrl_for_worker.release_era_turn_to_idle(resumed_baton);
            });

            // Initial acquire enqueues BatonRequest; grant epoch1 so the worker
            // enters `handoff_deferred_service` holding `TurnRight::Era`.
            let init_req = inbox_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("initial acquire enqueues BatonRequest");
            assert!(
                matches!(init_req, KeeperMsg::BatonRequest),
                "expected initial KeeperMsg::BatonRequest"
            );
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch1,
                    }),
                    epoch: epoch1,
                })
                .expect("grant initial WorldTurn");

            // Wait for `handoff_deferred_service` -> `transfer_era` ->
            // `release_group_turn_to_idle` to return the World turn to the
            // keeper so parallel owners can run.
            let msg = inbox_rx.recv_timeout(Duration::from_secs(5)).expect(
                "handoff_deferred_service must emit KeeperMsg::WorldReturn via transfer_era",
            );
            assert!(
                matches!(msg, KeeperMsg::WorldReturn { .. }),
                "expected KeeperMsg::WorldReturn"
            );

            // While the parallel owner is still enrolled in the era, simulate
            // `worker` becoming runnable again (e.g. its deferred MainJob
            // settled), triggering a coalesced BatonRequest for epoch2.
            {
                let mut state = control.state();
                Control::set_wait(&mut state, worker, Wait::Runnable);
                Control::enqueue_ready(&mut state, worker);
                let _ = Control::coalesce_request_locked(&mut state);
            }
            control.metadata_changed.notify_all();
            let req = inbox_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("waking worker must enqueue BatonRequest");
            assert!(
                matches!(req, KeeperMsg::BatonRequest),
                "expected KeeperMsg::BatonRequest"
            );
            world_tx
                .send(GroupMsg::World {
                    turn: WorldTurn::cut_for_test(WorldTurnIdentity {
                        heap,
                        epoch: epoch2,
                    }),
                    epoch: epoch2,
                })
                .expect("grant epoch2 WorldTurn");

            worker_handle.join().expect("worker handoff thread joined");
            let final_ret = inbox_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("final release_era_turn_to_idle emits WorldReturn");
            assert!(
                matches!(final_ret, KeeperMsg::WorldReturn { .. }),
                "expected final WorldReturn"
            );
        });

        control.unregister_parallel(parallel);
        owner.with_green_runtime(|runtime| {
            runtime.carried_holder.set(prev_holder);
        });
        let (_restored, _handle, _port) = control.close_era(escrowed).expect("close era");
    }

    /// N5 / F4 regression: both `return_from_local_service` and
    /// `finish_native_release` MUST re-announce (`metadata_changed.notify_all` /
    /// `notify_select`) when a `Reserved` `MainJob` is queued and dispatch-eligible.
    #[test]
    fn s3b3_f4_return_from_local_service_and_finish_native_release_notify_queued_main_job() {
        use crate::emacs_core::eval::{Context, ThreadingMode};
        use crate::host_effect::contracts::{HostRequestGeneration, HostRequestId, HostSessionId};

        // Part 1: `return_from_local_service` with a queued Reserved MainJob wakes
        // a thread waiting on `control.metadata_changed`.
        {
            let mut owner = Context::new_with_threading(
                ThreadingMode::Green,
                crate::test_utils::unit_runtime(),
            );
            let baton = TurnRight::from(owner.start_green_runtime().unwrap());
            let control =
                owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
            let _main_rx = control.register_main();
            let worker = ThreadKey::Worker(NonZeroU64::new(51).unwrap());
            let _worker_rx = control.register_worker(worker);

            let local_key = HostRequestKey::from_owner_identity(
                HostSessionId::from_owner_id(NonZeroU64::new(1).unwrap()),
                HostRequestId::from_owner_id(NonZeroU64::new(1).unwrap()),
                HostRequestGeneration::from_owner_id(NonZeroU64::new(1).unwrap()),
            );
            let job_key = HostRequestKey::from_owner_identity(
                HostSessionId::from_owner_id(NonZeroU64::new(1).unwrap()),
                HostRequestId::from_owner_id(NonZeroU64::new(2).unwrap()),
                HostRequestGeneration::from_owner_id(NonZeroU64::new(1).unwrap()),
            );
            {
                let mut state = control.state();
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::Serving(local_key));
                state.services.insert(
                    local_key,
                    ServiceMetadata {
                        requester: ThreadKey::Main,
                        kind: ServiceKind::NativeHost,
                        tier: ServiceTier::Baton,
                        phase: ServicePhase::Serving,
                    },
                );
                state.waits.insert(worker, Wait::HostRequest(job_key));
                state.services.insert(
                    job_key,
                    ServiceMetadata {
                        requester: worker,
                        kind: ServiceKind::MainJob,
                        tier: ServiceTier::Baton,
                        phase: ServicePhase::Reserved,
                    },
                );
                state.pending_services.push_back(job_key);
            }

            let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
            let ctrl_wait = Arc::clone(&control);
            let waiter = std::thread::spawn(move || {
                let state = ctrl_wait.state();
                ready_tx.send(()).expect("waiter holds Control.state lock");
                let (_guard, wait_res) = ctrl_wait
                    .metadata_changed
                    .wait_timeout(state.into_raw_synced(), Duration::from_secs(3))
                    .unwrap_or_else(PoisonError::into_inner);
                !wait_res.timed_out()
            });
            ready_rx.recv().expect("waiter armed on metadata_changed");

            let local_slice = continuation_slice(local_key, ThreadKey::Main);
            let ret = control
                .return_from_local_service(local_slice, baton)
                .expect("return_from_local_service succeeds");
            assert!(matches!(ret, ServiceReturn::ResumeMain(_)));
            assert!(
                waiter.join().expect("waiter joined"),
                "return_from_local_service must notify metadata_changed when a MainJob is queued"
            );
        }

        // Part 2: `finish_native_release` with a queued Reserved MainJob wakes
        // a thread waiting on `control.metadata_changed` (via `notify_select`).
        {
            let mut owner = Context::new_with_threading(
                ThreadingMode::Green,
                crate::test_utils::unit_runtime(),
            );
            let baton = TurnRight::from(owner.start_green_runtime().unwrap());
            let control =
                owner.with_green_runtime(|runtime| std::sync::Arc::clone(&runtime.control));
            let _main_rx = control.register_main();
            let worker = ThreadKey::Worker(NonZeroU64::new(52).unwrap());
            let _worker_rx = control.register_worker(worker);

            let job_key = host_key();
            {
                let mut state = control.state();
                state
                    .physical
                    .insert(ThreadKey::Main, OwnerLocation::NativeReleased);
                Control::set_wait(&mut state, ThreadKey::Main, Wait::HostRequest(job_key));
                state.waits.insert(worker, Wait::HostRequest(job_key));
                state.services.insert(
                    job_key,
                    ServiceMetadata {
                        requester: worker,
                        kind: ServiceKind::MainJob,
                        tier: ServiceTier::Baton,
                        phase: ServicePhase::Reserved,
                    },
                );
                state.pending_services.push_back(job_key);
            }

            let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
            let ctrl_wait = Arc::clone(&control);
            let waiter = std::thread::spawn(move || {
                let state = ctrl_wait.state();
                ready_tx.send(()).expect("waiter holds Control.state lock");
                let (_guard, wait_res) = ctrl_wait
                    .metadata_changed
                    .wait_timeout(state.into_raw_synced(), Duration::from_secs(3))
                    .unwrap_or_else(PoisonError::into_inner);
                !wait_res.timed_out()
            });
            ready_rx.recv().expect("waiter armed on metadata_changed");

            let state = control.state();
            let _released = control.finish_native_release(state, baton, || {});
            assert!(
                waiter.join().expect("waiter joined"),
                "finish_native_release must notify_select/metadata_changed when a MainJob is queued"
            );
        }
    }
}
