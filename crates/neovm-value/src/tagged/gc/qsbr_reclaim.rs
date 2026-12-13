//! Always-on QSBR / epoch reclamation (G6, `PVM-ARCHITECTURE.md` r7 §5.5).
//!
//! Unifies backing-block retirement for copy-on-write strings, char-tables,
//! obarray buckets, replaced vector backings, and buffer exports with
//! concurrent-mark tracing leases (§3.5, §5.4 items 3/5/6).
//!
//! The core synchronization state machine lives in [`protocol`], which is also
//! compiled directly under `loom::sync` in `crates/neovm-core/tests/qsbr-reclaim-loom`.

use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::mutator_registration::MutatorEntry;
use crate::quit::{ASYNC_ATTENTION, AsyncSource};
use crate::tagged::value::TaggedValue;

mod sync {
    pub(super) use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};
    pub(super) use std::sync::{Arc, Condvar, Mutex};
}

#[path = "qsbr_reclaim/protocol.rs"]
mod protocol;

pub use protocol::{
    AdvanceSummary, EPOCH_INACTIVE, EpochPollSink, INITIAL_EPOCH, OrphanQueue, ParticipantRole,
    ParticipantSlot, ReclaimCore, TraceDescriptorState, TraceLease,
};

/// Default per-mutator high-water mark for retired backing bytes before
/// backpressure wait engages (`PVM-ARCHITECTURE.md` r7 §5.5 R1e).
pub const DEFAULT_HIGH_WATER_BYTES: usize = 4 * 1024 * 1024;

/// Soft entry-count threshold triggering an outside-locks reclamation pass.
pub const SOFT_RECLAIM_ENTRIES: usize = 64;

/// Soft byte-count threshold triggering an outside-locks reclamation pass.
pub const SOFT_RECLAIM_BYTES: usize = 64 * 1024;

/// Maximum slot count for synchronous inline SATB tracing of a replaced
/// Value-bearing backing while `ConcurrentRunning` is open (R1g). Larger
/// backings push a [`RetireTraceDescriptor`] onto the registry's trace queue.
pub const SYNC_SATB_TRACE_SLOT_LIMIT: usize = 256;

/// Bounded wait slice inside backpressure wait so callers can re-check stop /
/// shutdown / poison conditions even if a peer is descheduled.
const BACKPRESSURE_WAIT_SLICE: Duration = Duration::from_millis(1);

/// Error returned by [`RetireBag::try_reserve`] when capacity cannot be
/// pre-allocated before entering an L2-L6 lock (B5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetireCapacityError {
    pub requested: usize,
}

impl std::fmt::Display for RetireCapacityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "failed to pre-reserve {} RetireBag slot(s) before lock entry",
            self.requested
        )
    }
}

impl std::error::Error for RetireCapacityError {}

/// Error returned by [`ReclaimRegistry::enqueue_trace_descriptor`] when the
/// supplied mark cycle does not match the currently active `ConcurrentRunning`
/// mark cycle (Item 6: rejects stale descriptors in both debug and release).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleTraceCycleError {
    pub requested: u64,
    pub active: u64,
}

impl std::fmt::Display for StaleTraceCycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "stale RetireTraceDescriptor cycle {} (active concurrent mark cycle is {})",
            self.requested, self.active
        )
    }
}

impl std::error::Error for StaleTraceCycleError {}

/// F1 safepoint scope witness proving zero raw pointers derived from
/// QSBR-reclaimable backings are live in caller frames on this thread.
///
/// Required by [`ReclaimParticipant::refresh_epoch_at_safepoint`],
/// [`ReclaimParticipant::try_advance_and_reclaim_at_safepoint`], and
/// [`ReclaimParticipant::backpressure_wait_outside_locks`] so callers cannot
/// silently advance their own pinned epoch while holding a raw backing pointer.
#[derive(Debug)]
pub struct QsbrSafepointScope {
    _private: (),
}

impl QsbrSafepointScope {
    /// Mint a safepoint witness at a clean boundary outside L2-L6 locks where
    /// no raw pointers to QSBR-protected backings remain live on this thread.
    ///
    /// # Safety
    /// Caller must ensure zero raw backing pointers derived under this thread's
    /// QSBR pin are live across the scope's lifetime.
    #[inline(always)]
    pub unsafe fn assume_no_live_backing_ptrs() -> Self {
        Self { _private: () }
    }
}

/// Outcome of publishing a replacement backing `B1` and disposing of `B0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetireOutcome {
    /// Zero other participants were registered and `ConcurrentRunning` was
    /// closed after `fence(SeqCst)`: `B0` was freed inline (R1a).
    FreedInline,
    /// `B0` was enqueued into the caller's pre-reserved [`RetireBag`] to be
    /// freed after both all-reader grace and GC trace discharge (R1d).
    Deferred { retire_epoch: u64 },
}

/// Optional debug-mode double-retire detector embedded in or paired with a
/// retireable backing header (`PVM-ARCHITECTURE.md` r7 §5.5 B5).
///
/// Zero-sized in release builds; asserts `!retired.swap(true, AcqRel)` in
/// debug builds so double-retiring the same backing block fails immediately.
#[derive(Debug, Default)]
pub struct RetiredBlockHeader {
    #[cfg(debug_assertions)]
    retired: AtomicBool,
}

impl RetiredBlockHeader {
    pub const fn new() -> Self {
        Self {
            #[cfg(debug_assertions)]
            retired: AtomicBool::new(false),
        }
    }

    /// Claim one-shot retirement ownership of this backing header.
    ///
    /// Panics in debug builds if the same header is retired more than once.
    #[inline]
    pub fn mark_retired(&self) {
        #[cfg(debug_assertions)]
        {
            assert!(
                !self.retired.swap(true, Ordering::AcqRel),
                "double-retire of backing block detected by RetiredBlockHeader"
            );
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub fn is_retired_for_test(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }
}

/// Type-erased retired backing entry waiting for conjunctive reclamation:
/// `retire_epoch < min_pinned && trace_lease.is_discharged(registry)`.
struct RetiredEntry {
    ptr: *mut u8,
    drop_fn: unsafe fn(*mut u8),
    bytes: usize,
    retire_epoch: u64,
    trace_lease: TraceLease,
}

// SAFETY: `RetiredEntry` transfers exclusive ownership of a detached backing
// allocation whose `drop_fn` frees inert backing memory without touching TLS
// or evaluator state, and runs only after all readers and GC tracing have
// finished with it.
unsafe impl Send for RetiredEntry {}

impl RetiredEntry {
    /// Free the detached backing allocation.
    ///
    /// # Safety
    /// Caller must have proven both `retire_epoch < min_pinned` across all
    /// registered participants and `trace_lease.is_discharged(...)` (or
    /// teardown with zero live readers and no active concurrent mark).
    #[inline]
    unsafe fn free(self) {
        // SAFETY: upheld by caller's conjunctive grace + trace-discharge proof.
        unsafe { (self.drop_fn)(self.ptr) };
    }
}

/// Queued trace obligation for a Value-bearing backing `B0` replaced while
/// `ConcurrentRunning` is open (R1g).
///
/// `B0` remains alive and immutable under its matching [`TraceLease::Descriptor`]
/// until the concurrent marker (or final remark) runs [`Self::trace_and_discharge`].
pub struct RetireTraceDescriptor {
    state: Arc<TraceDescriptorState>,
    ptr: *const u8,
    len: usize,
    trace_fn: unsafe fn(*const u8, usize, &mut dyn FnMut(TaggedValue)),
}

// SAFETY: `ptr` points to an immutable retired backing retained by its
// matching `TraceLease::Descriptor` until `self.state.discharge()` runs (after
// `trace_and_discharge` finishes tracing or in `Drop` on cycle teardown).
unsafe impl Send for RetireTraceDescriptor {}

impl Drop for RetireTraceDescriptor {
    fn drop(&mut self) {
        // Always discharge the paired `TraceLease::Descriptor` once this
        // descriptor can no longer dereference `self.ptr`.
        self.state.discharge();
    }
}

impl RetireTraceDescriptor {
    /// Trace every `TaggedValue` slot in `B0` via `visit` and discharge this
    /// descriptor's GC trace lease.
    pub fn trace_and_discharge(self, mut visit: impl FnMut(TaggedValue)) {
        // SAFETY: `self.ptr` is kept live and immutable by its paired
        // `TraceLease::Descriptor` until `self` drops and discharges `state`.
        unsafe {
            (self.trace_fn)(self.ptr, self.len, &mut visit);
        }
    }

    pub fn cycle(&self) -> u64 {
        self.state.cycle()
    }
}

/// Poll sink for Main: raises `AsyncSource::EpochAdvance` (bit 3) on the
/// process-wide `ASYNC_ATTENTION` word (R1f).
struct MainEpochPollSink;

impl EpochPollSink for MainEpochPollSink {
    #[inline]
    fn request_epoch_advance(&self, _attached_to_context: bool) {
        ASYNC_ATTENTION.raise(AsyncSource::EpochAdvance);
    }
}

/// Poll sink for a parallel owner: ALWAYS raises `MutatorEntry::POLL_EPOCH_ADVANCE`
/// (bit 4, checked in parallel mode `Mutator::poll`), and raises process-wide
/// `AsyncSource::EpochAdvance` ONLY when `attached_to_context == true` (while
/// this owner's participant is lent to a serial `Context`, N3).
struct OwnerEpochPollSink {
    entry: Weak<MutatorEntry>,
}

impl EpochPollSink for OwnerEpochPollSink {
    #[inline]
    fn request_epoch_advance(&self, attached_to_context: bool) {
        if let Some(entry) = self.entry.upgrade() {
            entry.set_epoch_advance();
        }
        if attached_to_context {
            ASYNC_ATTENTION.raise(AsyncSource::EpochAdvance);
        }
    }
}

/// Heap-scoped always-on QSBR/epoch reclamation registry.
///
/// Owned by `TaggedHeap` via `Arc<ReclaimRegistry>` and shared with Main,
/// parallel owners, the concurrent marker thread, and `NativeStopped` export
/// readers.
pub struct ReclaimRegistry {
    core: ReclaimCore,
    high_water_bytes: AtomicUsize,
    trace_queue: Mutex<Vec<RetireTraceDescriptor>>,
    trace_queue_len: AtomicUsize,
    orphans: OrphanQueue<RetiredEntry>,
    /// Diagnostic counters for tests and observability.
    inline_frees: std::sync::atomic::AtomicU64,
    deferred_frees: std::sync::atomic::AtomicU64,
    backpressure_waits: std::sync::atomic::AtomicU64,
    /// Test-only counter incremented when `F6ParkFaultModeForTest` skips a
    /// suspend-for-park transition so negative-control tests can condition-poll
    /// deterministically without fixed sleeps.
    #[cfg(any(test, feature = "test-support"))]
    f6_fault_skip_count: std::sync::atomic::AtomicU64,
    /// Test-only counter incremented when a `ParticipantRole::Owner` refreshes
    /// its pinned epoch via `ReclaimParticipant::refresh_epoch_at_safepoint`.
    #[cfg(any(test, feature = "test-support"))]
    owner_safepoint_refreshes: std::sync::atomic::AtomicU64,
}

impl ReclaimRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            core: ReclaimCore::new(),
            high_water_bytes: AtomicUsize::new(DEFAULT_HIGH_WATER_BYTES),
            trace_queue: Mutex::new(Vec::new()),
            trace_queue_len: AtomicUsize::new(0),
            orphans: OrphanQueue::new(),
            inline_frees: std::sync::atomic::AtomicU64::new(0),
            deferred_frees: std::sync::atomic::AtomicU64::new(0),
            backpressure_waits: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-support"))]
            f6_fault_skip_count: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "test-support"))]
            owner_safepoint_refreshes: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// The arm64 pin-fence litmus row (`arm64_qsbr_pin_litmus`) drives the
    /// core directly; it is the only caller, and it compiles only on aarch64.
    #[cfg(all(test, target_arch = "aarch64"))]
    #[inline(always)]
    pub(crate) fn core(&self) -> &ReclaimCore {
        &self.core
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn f6_fault_skip_count_for_test(&self) -> u64 {
        self.f6_fault_skip_count.load(Ordering::Acquire)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn owner_safepoint_refreshes_for_test(&self) -> u64 {
        self.owner_safepoint_refreshes.load(Ordering::Acquire)
    }

    /// Snapshot `(role, pinned_epoch)` for every currently registered
    /// participant (safe read-only observability; keeps `ReclaimCore` private, N5).
    pub fn participant_epochs_snapshot(&self) -> Vec<(ParticipantRole, u64)> {
        self.core.participant_epochs_snapshot()
    }

    /// Raise `POLL_EPOCH_ADVANCE` / `nudge_requested` on every pinned
    /// participant lagging at or below `lagging_at_or_below` (safe nudge helper, N5).
    pub fn nudge_lagging_participants(&self, lagging_at_or_below: u64) {
        self.core.nudge_lagging_participants(lagging_at_or_below);
    }

    #[inline(always)]
    pub fn global_epoch(&self) -> u64 {
        self.core.global_epoch_acquire()
    }

    #[inline(always)]
    pub fn registered_count(&self) -> usize {
        self.core.registered_count_acquire()
    }

    #[inline(always)]
    pub fn active_mark_cycle(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.core.active_mark_cycle())
    }

    #[inline(always)]
    pub fn concurrent_marking_active(&self) -> bool {
        self.core.concurrent_marking_active()
    }

    #[inline(always)]
    pub fn high_water_bytes(&self) -> usize {
        self.high_water_bytes.load(Ordering::Acquire)
    }

    /// Override `high_water_bytes` (used by tests to trigger deterministic
    /// backpressure without allocating multi-megabyte buffers).
    pub fn set_high_water_bytes_for_test(&self, bytes: usize) {
        self.high_water_bytes.store(bytes.max(1), Ordering::Release);
    }

    /// Register Main's reclamation participant (from G6, before Step 6a).
    pub fn register_main(self: &Arc<Self>) -> ReclaimParticipant {
        let sink: Arc<dyn EpochPollSink> = Arc::new(MainEpochPollSink);
        let slot = self.core.register(ParticipantRole::Main, Some(sink));
        ReclaimParticipant::new(Arc::clone(self), slot)
    }

    /// Register a parallel owner's reclamation participant backed by its
    /// `MutatorEntry::poll_word` (`POLL_EPOCH_ADVANCE`).
    pub fn register_owner(self: &Arc<Self>, entry: &Arc<MutatorEntry>) -> ReclaimParticipant {
        let sink: Arc<dyn EpochPollSink> = Arc::new(OwnerEpochPollSink {
            entry: Arc::downgrade(entry),
        });
        let slot = self.core.register(ParticipantRole::Owner, Some(sink));
        ReclaimParticipant::new(Arc::clone(self), slot)
    }

    /// Register the concurrent GC marker thread as a reclamation participant.
    pub fn register_concurrent_marker(self: &Arc<Self>) -> ReclaimParticipant {
        let slot = self.core.register(ParticipantRole::ConcurrentMarker, None);
        ReclaimParticipant::new(Arc::clone(self), slot)
    }

    /// Register a participant with a custom poll sink (tests / background
    /// readers).
    pub fn register_with_sink(
        self: &Arc<Self>,
        role: ParticipantRole,
        poll_sink: Option<Arc<dyn EpochPollSink>>,
    ) -> ReclaimParticipant {
        let slot = self.core.register(role, poll_sink);
        ReclaimParticipant::new(Arc::clone(self), slot)
    }

    /// Acquire an independent `NativeStopped` immutable-backing export pin
    /// (R1c / §3.5 / §5.1 rule 2).
    ///
    /// Registers an `ExportReader` slot (`registered_count.fetch_add(1, SeqCst)`)
    /// and immediately pins it with the R1b `fence(SeqCst)` handshake BEFORE
    /// returning. Completely independent of `Mutator`'s `Mode::NativeStopped`
    /// transitions and non-GC L0 stops.
    pub fn acquire_export_pin(self: &Arc<Self>) -> ExportEpochPin {
        let slot = self.core.register(ParticipantRole::ExportReader, None);
        let pinned_epoch = self.core.pin_slot(&slot);
        ExportEpochPin {
            registry: Arc::clone(self),
            slot,
            pinned_epoch,
            _not_send_sync: PhantomData,
        }
    }

    /// Record the start of a `ConcurrentRunning` mark cycle.
    pub fn begin_concurrent_mark(&self) -> NonZeroU64 {
        let raw = self.core.begin_concurrent_mark();
        NonZeroU64::new(raw).expect("mark cycle ids are non-zero")
    }

    /// Record final-remark completion of a `ConcurrentRunning` mark cycle.
    ///
    /// Acquires `trace_queue` while clearing `active_mark_cycle` so no
    /// concurrent `enqueue_trace_descriptor` can push a stale descriptor after
    /// final remark, removes any residual descriptors for `cycle` (dropping
    /// them so their paired `TraceLease::Descriptor`s discharge without ever
    /// leaking into a later mark cycle), then attempts to reclaim any newly
    /// eligible orphan entries without overriding active reader or export pins.
    pub fn finish_concurrent_mark(&self, cycle: NonZeroU64) {
        let residual: Vec<RetireTraceDescriptor> = {
            let mut queue = self
                .trace_queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            self.core.finish_concurrent_mark(cycle.get());
            let mut removed = Vec::new();
            let mut i = 0;
            while i < queue.len() {
                if queue[i].state.cycle() == cycle.get() {
                    removed.push(queue.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            if !removed.is_empty() {
                self.trace_queue_len
                    .fetch_sub(removed.len(), Ordering::Release);
            }
            removed
        };
        // Drop residual descriptors outside the queue lock; `Drop` discharges
        // each paired `TraceDescriptorState` without dereferencing `ptr`.
        drop(residual);
        let _ = self.try_advance_and_reclaim_orphans();
    }

    /// Queue a [`RetireTraceDescriptor`] for a Value-bearing backing `B0`
    /// replaced during `ConcurrentRunning` (R1g), returning the paired
    /// [`TraceLease::Descriptor`] that keeps `B0` alive until traced.
    ///
    /// Rejects stale cycles (`cycle != active_mark_cycle`) under the queue lock
    /// in BOTH debug and release builds so a descriptor can never be traced
    /// after its backing was already freed.
    ///
    /// # Safety
    /// `ptr` and `len` must describe an immutable retired backing whose memory
    /// stays valid until the returned [`TraceLease`] is discharged, and
    /// `trace_fn` must only read `TaggedValue` slots within `[ptr, len)`.
    pub unsafe fn enqueue_trace_descriptor(
        &self,
        cycle: NonZeroU64,
        ptr: *const u8,
        len: usize,
        trace_fn: unsafe fn(*const u8, usize, &mut dyn FnMut(TaggedValue)),
    ) -> Result<TraceLease, StaleTraceCycleError> {
        let mut queue = self
            .trace_queue
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let active = self.core.active_mark_cycle();
        if active == 0 || cycle.get() != active {
            return Err(StaleTraceCycleError {
                requested: cycle.get(),
                active,
            });
        }
        let state = Arc::new(TraceDescriptorState::new(cycle.get()));
        let descriptor = RetireTraceDescriptor {
            state: Arc::clone(&state),
            ptr,
            len,
            trace_fn,
        };
        queue.push(descriptor);
        self.trace_queue_len.fetch_add(1, Ordering::Release);
        Ok(TraceLease::Descriptor(state))
    }

    /// Whether any [`RetireTraceDescriptor`] awaits marker or final-remark
    /// consumption.
    #[inline]
    pub fn has_pending_trace_descriptors(&self) -> bool {
        self.trace_queue_len.load(Ordering::Acquire) > 0
    }

    /// Drain all currently queued [`RetireTraceDescriptor`]s, trace each via
    /// `visit`, and discharge each descriptor's trace lease. Returns the count
    /// drained.
    pub fn drain_trace_descriptors(&self, mut visit: impl FnMut(TaggedValue)) -> usize {
        if self.trace_queue_len.load(Ordering::Acquire) == 0 {
            return 0;
        }
        let batch = {
            let mut queue = self
                .trace_queue
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let drained = std::mem::take(&mut *queue);
            self.trace_queue_len
                .fetch_sub(drained.len(), Ordering::Release);
            drained
        };
        let count = batch.len();
        for desc in batch {
            desc.trace_and_discharge(&mut visit);
        }
        if count > 0 {
            self.core.notify_trace_descriptor_discharged();
        }
        count
    }

    /// Non-GC L0 stop / periodic advance hook: snapshots adopted orphans
    /// BEFORE `try_advance()`, advances `global_epoch` if all currently pinned
    /// participants are at `global_epoch`, and frees any pre-snapshotted
    /// orphan entries that are BOTH grace-eligible AND GC-discharged.
    ///
    /// Never discharges active concurrent-mark leases and never overrides a
    /// live marker pin or `NativeStopped` export pin (R1d).
    pub fn try_advance_and_reclaim_orphans(&self) -> (AdvanceSummary, usize) {
        let (mut summary, mut freed) = self.advance_and_reclaim_orphans_once(false);
        if summary.advanced && self.orphans.len_approx() > 0 {
            let (s2, f2) = self.advance_and_reclaim_orphans_once(false);
            summary = s2;
            freed += f2;
        }
        (summary, freed)
    }

    fn advance_and_reclaim_orphans_once(&self, arm_backpressure: bool) -> (AdvanceSummary, usize) {
        let (summary, ready) = self.orphans.advance_and_split(
            &self.core,
            arm_backpressure,
            |entry| entry.retire_epoch,
            |entry| &entry.trace_lease,
        );
        let freed = ready.len();
        for entry in ready {
            // SAFETY: `OrphanQueue::advance_and_split` snapshotted `entry`
            // BEFORE `try_advance()` and verified `entry_reclaimable`.
            unsafe { entry.free() };
        }
        if freed > 0 {
            self.deferred_frees
                .fetch_add(freed as u64, Ordering::Relaxed);
        }
        (summary, freed)
    }

    fn adopt_orphans(&self, entries: Vec<RetiredEntry>) {
        self.orphans.adopt(entries);
    }

    /// Retire a detached `ByteOnly` callback when the caller has no
    /// [`ReclaimParticipant`] handle (e.g., standalone heap teardown/tests).
    ///
    /// Executes `drop_fn` inline when zero participants are registered and no
    /// concurrent mark is active (after `publish_retire_barrier()`), otherwise
    /// adopts into [`Self::orphans`] until all registered participants advance
    /// past `retire_epoch` and any active mark cycle finishes.
    ///
    /// # Safety
    /// Caller transfers exclusive ownership of `(ptr, drop_fn)`, and `drop_fn`
    /// must be `Send`-safe and touch no TLS or evaluator state.
    pub(super) unsafe fn retire_detached_or_inline(
        &self,
        ptr: *mut u8,
        drop_fn: unsafe fn(*mut u8),
        bytes: usize,
    ) -> RetireOutcome {
        self.core.publish_retire_barrier();
        if self.core.registered_count_seq_cst() == 0 && !self.core.concurrent_marking_active() {
            // SAFETY: zero registered participants and no active concurrent mark.
            unsafe { drop_fn(ptr) };
            self.inline_frees.fetch_add(1, Ordering::Relaxed);
            return RetireOutcome::FreedInline;
        }
        let retire_epoch = self.core.capture_retire_epoch_after_barrier();
        let active_cycle = self.core.active_mark_cycle();
        let trace_lease = if active_cycle != 0 {
            TraceLease::Cycle(active_cycle)
        } else {
            TraceLease::None
        };
        self.adopt_orphans(vec![RetiredEntry {
            ptr,
            drop_fn,
            bytes,
            retire_epoch,
            trace_lease,
        }]);
        RetireOutcome::Deferred { retire_epoch }
    }

    /// Whether any currently pinned, Context-attached participant still has an
    /// unserviced per-participant epoch-advance nudge flag (N3).
    pub fn has_pending_context_nudge(&self) -> bool {
        self.core.has_pending_context_nudge()
    }

    pub fn orphan_count(&self) -> usize {
        self.orphans.len_approx()
    }

    pub fn stats_for_test(&self) -> ReclaimStats {
        ReclaimStats {
            global_epoch: self.global_epoch(),
            registered_count: self.registered_count(),
            inline_frees: self.inline_frees.load(Ordering::Relaxed),
            deferred_frees: self.deferred_frees.load(Ordering::Relaxed),
            backpressure_waits: self.backpressure_waits.load(Ordering::Relaxed),
            orphan_count: self.orphan_count(),
            pending_trace_descriptors: self.trace_queue_len.load(Ordering::Acquire),
        }
    }
}

impl Drop for ReclaimRegistry {
    fn drop(&mut self) {
        // Heap teardown: if no participant and no concurrent mark remain, free
        // any residual orphan backings cleanly. Otherwise fail closed (retain)
        // matching `TaggedHeap::drop`'s abandonment rule.
        if self.core.registered_count_seq_cst() == 0 && !self.core.concurrent_marking_active() {
            let orphans = self.orphans.take_snapshot_before_advance();
            for entry in orphans {
                // SAFETY: zero registered participants and no active mark.
                unsafe { entry.free() };
            }
        }
    }
}

/// Snapshot of reclamation counters for tests and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReclaimStats {
    pub global_epoch: u64,
    pub registered_count: usize,
    pub inline_frees: u64,
    pub deferred_frees: u64,
    pub backpressure_waits: u64,
    pub orphan_count: usize,
    pub pending_trace_descriptors: usize,
}

/// Independent `NativeStopped` export pin (`ParticipantRole::ExportReader`,
/// R1c / §3.5 / §5.1 rule 2 / F9).
///
/// Holds its own registered slot so `Mutator` transitions to
/// `Mode::NativeStopped` and non-GC L0 stops never clear this pin. Long
/// restartable scans (e.g. regex over large strings/buffers) call
/// [`Self::repin_at_chunk_boundary`] every 64 KiB / 4096 steps (F9) after
/// dropping all raw pointers into the previous backing.
#[must_use = "ExportEpochPin protects immutable backing reads until dropped"]
pub struct ExportEpochPin {
    registry: Arc<ReclaimRegistry>,
    slot: Arc<ParticipantSlot>,
    pinned_epoch: u64,
    _not_send_sync: PhantomData<std::rc::Rc<()>>,
}

static_assertions::assert_not_impl_any!(ExportEpochPin: Send, Sync, Clone, Copy);

impl ExportEpochPin {
    #[inline]
    pub fn pinned_epoch(&self) -> u64 {
        self.pinned_epoch
    }

    /// Re-pin at a chunk boundary (F9): caller MUST have dropped every raw
    /// pointer derived from the previous backing before calling this, and MUST
    /// reload the live backing with `Acquire` + re-validate revision/bounds
    /// afterward.
    #[inline]
    pub fn repin_at_chunk_boundary(&mut self) -> u64 {
        self.pinned_epoch = self.registry.core.refresh_slot(&self.slot);
        self.pinned_epoch
    }
}

impl Drop for ExportEpochPin {
    fn drop(&mut self) {
        self.registry.core.unregister(&self.slot);
    }
}

/// Zero-sized `!Send`/`!Sync` marker for thread-confined QSBR types.
struct LocalThreadMarker(PhantomData<std::rc::Rc<()>>);

impl LocalThreadMarker {
    const fn new() -> Self {
        Self(PhantomData)
    }
}

/// Per-mutator `!Send`/`!Sync` retired-backing bag with mandatory pre-lock
/// capacity reservation (B5).
pub struct RetireBag {
    entries: Vec<RetiredEntry>,
    retained_bytes: usize,
    _not_send_sync: LocalThreadMarker,
}

static_assertions::assert_not_impl_any!(RetireBag: Send, Sync);

impl RetireBag {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            retained_bytes: 0,
            _not_send_sync: LocalThreadMarker::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    #[inline]
    pub fn needs_soft_reclaim(&self) -> bool {
        self.entries.len() >= SOFT_RECLAIM_ENTRIES || self.retained_bytes >= SOFT_RECLAIM_BYTES
    }

    #[inline]
    pub fn exceeds_high_water(&self, high_water_bytes: usize) -> bool {
        self.retained_bytes > high_water_bytes
    }

    /// Pre-reserve `additional` slots BEFORE entering any L2-L6 lock (B5).
    ///
    /// Private to `ReclaimParticipant::try_reserve_retire` so the Rust type
    /// system statically proves every caller of `finish_publish_retire` is a
    /// registered participant on `registry` (Item 5).
    pub(crate) fn try_reserve<'a>(
        &'a mut self,
        registry: &'a ReclaimRegistry,
        additional: usize,
    ) -> Result<RetireReservation<'a>, RetireCapacityError> {
        self.entries
            .try_reserve(additional)
            .map_err(|_| RetireCapacityError {
                requested: additional,
            })?;
        #[cfg(debug_assertions)]
        let initial_capacity = self.entries.capacity();
        Ok(RetireReservation {
            registry,
            bag: self,
            remaining: additional,
            #[cfg(debug_assertions)]
            initial_capacity,
        })
    }

    /// Highest `retire_epoch` currently sitting in this bag, or `0` if empty.
    fn max_retire_epoch(&self) -> u64 {
        self.entries
            .iter()
            .map(|entry| entry.retire_epoch)
            .max()
            .unwrap_or(0)
    }

    /// Reclaim every entry in this bag that satisfies the conjunctive
    /// predicate (`retire_epoch < min_pinned && trace_lease.is_discharged`).
    fn reclaim_eligible(&mut self, registry: &ReclaimRegistry, min_pinned: u64) -> usize {
        let mut freed = 0usize;
        let mut i = 0usize;
        while i < self.entries.len() {
            if registry.core.entry_reclaimable(
                self.entries[i].retire_epoch,
                min_pinned,
                &self.entries[i].trace_lease,
            ) {
                let entry = self.entries.swap_remove(i);
                self.retained_bytes = self.retained_bytes.saturating_sub(entry.bytes);
                // SAFETY: conjunctive predicate checked above.
                unsafe { entry.free() };
                freed += 1;
            } else {
                i += 1;
            }
        }
        if freed > 0 {
            registry
                .deferred_frees
                .fetch_add(freed as u64, Ordering::Relaxed);
        }
        freed
    }

    /// True if every entry currently in this bag is blocked strictly by an
    /// undischarged GC trace lease (none is waiting on reader epoch alone).
    fn all_blocked_by_trace_lease(&self, core: &ReclaimCore) -> bool {
        !self.entries.is_empty()
            && self
                .entries
                .iter()
                .all(|entry| !entry.trace_lease.is_discharged(core))
    }
}

/// Pre-reserved, non-allocating capability to push up to `remaining` retired
/// entries into a [`ReclaimParticipant`]'s [`RetireBag`] while holding an
/// L2-L6 lock (B5).
///
/// Constructible ONLY via [`ReclaimParticipant::try_reserve_retire`], so the
/// type system enforces that the caller is registered on `self.registry`
/// (preventing an unregistered thread from falsely taking the `registered_count == 1`
/// inline-free fast path).
#[must_use = "RetireReservation reserves pre-lock RetireBag capacity"]
pub struct RetireReservation<'a> {
    registry: &'a ReclaimRegistry,
    bag: &'a mut RetireBag,
    remaining: usize,
    #[cfg(debug_assertions)]
    initial_capacity: usize,
}

/// Whether a retired backing contains traced Lisp `Value` slots (N7).
///
/// Enforced fail-closed by [`RetireReservation::finish_publish_retire`]:
/// retiring a `ValueBearing` backing with `TraceLease::None` while
/// `ConcurrentRunning` is open panics instead of letting an untraced backing
/// escape the concurrent marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackingTraceKind {
    /// Byte-only backing containing no traced Lisp `Value` pointers.
    ByteOnly,
    /// Backing containing traced Lisp `Value` slots that MUST carry a
    /// non-`None` [`TraceLease`] whenever `ConcurrentRunning` is open.
    ValueBearing,
}

impl<'a> RetireReservation<'a> {
    #[inline]
    pub fn remaining(&self) -> usize {
        self.remaining
    }

    #[inline]
    pub fn registry(&self) -> &ReclaimRegistry {
        self.registry
    }

    /// Complete a backing swap under lock after publishing `B1` (`Release`):
    ///
    /// 1. Executes `fence(SeqCst)` (`publish_retire_barrier`, serving BOTH
    ///    F4 arm64 publish-before-epoch and R1a inline-free Dekker handshake).
    /// 2. If `allow_inline_free` and `registered_count.load(SeqCst) == 1 &&
    ///    !concurrent_marking_active()`, frees `old_ptr` inline (R1a). Because
    ///    `RetireReservation` is minted exclusively by a registered
    ///    `ReclaimParticipant`, `registered_count == 1` proves THIS caller is
    ///    the sole registered participant.
    /// 3. Otherwise captures `retire_epoch = global_epoch.load(Acquire)` and
    ///    pushes into the pre-reserved [`RetireBag`] without allocating (B5).
    ///
    /// # Safety
    /// - Caller MUST have already published `B1` (`Release`) so no new reader
    ///   can obtain `old_ptr` after the fence.
    /// - Caller transfers exclusive ownership of `(old_ptr, drop_fn)` and
    ///   guarantees no same-scope borrow of `old_ptr` remains when
    ///   `allow_inline_free` is `true`.
    /// - When `ConcurrentRunning` is open and `old_ptr` contains Lisp `Value`
    ///   slots, caller MUST pass the appropriate [`TraceLease`] (after either
    ///   tracing synchronously into SATB or enqueuing a
    ///   [`RetireTraceDescriptor`]).
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn finish_publish_retire(
        &mut self,
        header: Option<&RetiredBlockHeader>,
        old_ptr: *mut u8,
        drop_fn: unsafe fn(*mut u8),
        bytes: usize,
        trace_kind: BackingTraceKind,
        trace_lease: TraceLease,
        allow_inline_free: bool,
    ) -> RetireOutcome {
        let registry = self.registry;
        if let Some(hdr) = header {
            hdr.mark_retired();
        }
        registry.core.publish_retire_barrier();
        // N7 checked contract: after `publish_retire_barrier()` (SeqCst),
        // `concurrent_marking_active()` is synchronized with
        // `begin_concurrent_mark()` (SeqCst). A value-bearing backing MUST
        // NEVER be retired with `TraceLease::None` while a concurrent mark
        // cycle is open.
        if matches!(trace_kind, BackingTraceKind::ValueBearing)
            && matches!(trace_lease, TraceLease::None)
        {
            assert!(
                !registry.core.concurrent_marking_active(),
                "G6 N7 contract violated: value-bearing backing retired with TraceLease::None while ConcurrentRunning mark cycle is active"
            );
        }
        if allow_inline_free && registry.core.can_free_inline_after_barrier() {
            debug_assert!(
                matches!(trace_lease, TraceLease::None),
                "inline free requires no active GC trace lease"
            );
            // SAFETY: SeqCst handshake proved zero other registered
            // participants and no active concurrent mark; caller holds no
            // same-scope borrow.
            unsafe { (drop_fn)(old_ptr) };
            registry.inline_frees.fetch_add(1, Ordering::Relaxed);
            return RetireOutcome::FreedInline;
        }
        let retire_epoch = registry.core.capture_retire_epoch_after_barrier();
        // SAFETY: caller transferred exclusive ownership of `(old_ptr, drop_fn)`
        // and provided any required `trace_lease`.
        unsafe {
            self.push_reserved(old_ptr, drop_fn, bytes, retire_epoch, trace_lease);
        }
        RetireOutcome::Deferred { retire_epoch }
    }

    /// Push a retired entry into pre-reserved capacity without allocating (B5).
    ///
    /// Panics if `self.remaining == 0` or if pushing would reallocate `entries`.
    ///
    /// # Safety
    /// Caller transfers exclusive ownership of `(ptr, drop_fn)` with a valid
    /// `retire_epoch` captured after `B1` publication + `fence(SeqCst)` and
    /// any required `trace_lease`.
    pub unsafe fn push_reserved(
        &mut self,
        ptr: *mut u8,
        drop_fn: unsafe fn(*mut u8),
        bytes: usize,
        retire_epoch: u64,
        trace_lease: TraceLease,
    ) {
        assert!(
            self.remaining > 0,
            "B5 violation: RetireReservation exhausted inside lock scope"
        );
        assert!(
            self.bag.entries.len() < self.bag.entries.capacity(),
            "B5 violation: RetireBag push_reserved would allocate inside lock scope"
        );
        self.remaining -= 1;
        self.bag.entries.push(RetiredEntry {
            ptr,
            drop_fn,
            bytes,
            retire_epoch,
            trace_lease,
        });
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.bag.entries.capacity(),
            self.initial_capacity,
            "B5 violation: RetireBag reallocated inside lock scope"
        );
        self.bag.retained_bytes = self.bag.retained_bytes.saturating_add(bytes);
    }
}

/// Per-thread `!Send`/`!Sync` reclamation participant handle.
///
/// Main owns one inside `Context` from G6 onward (before Step 6a, decoupled
/// from Step 10); each parallel owner owns one inside `Mutator`; the
/// concurrent marker thread registers one for each mark job.
pub struct ReclaimParticipant {
    registry: Arc<ReclaimRegistry>,
    slot: Arc<ParticipantSlot>,
    pin_depth: u32,
    #[cfg(any(test, feature = "test-support"))]
    f6_park_fault_mode: u8,
    retire_bag: RetireBag,
}

static_assertions::assert_not_impl_any!(ReclaimParticipant: Send, Sync);

impl ReclaimParticipant {
    fn new(registry: Arc<ReclaimRegistry>, slot: Arc<ParticipantSlot>) -> Self {
        Self {
            registry,
            slot,
            pin_depth: 0,
            #[cfg(any(test, feature = "test-support"))]
            f6_park_fault_mode: 0,
            retire_bag: RetireBag::new(),
        }
    }

    /// Test-only F6 negative-control fault mode stored on the participant
    /// (zero TLS bytes, zero production overhead).
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn f6_park_fault_mode_for_test(&self) -> u8 {
        self.f6_park_fault_mode
    }

    /// Set the test-only F6 negative-control fault mode on this participant,
    /// returning the previous value.
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn set_f6_park_fault_mode_for_test(&mut self, mode: u8) -> u8 {
        std::mem::replace(&mut self.f6_park_fault_mode, mode)
    }

    /// Record that an F6 negative-control fault skipped a suspend-for-park
    /// transition so tests can observe park arrival without fixed sleeps.
    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn note_f6_fault_skip_observed_for_test(&self) {
        self.registry
            .f6_fault_skip_count
            .fetch_add(1, Ordering::Release);
    }

    #[inline]
    pub fn registry(&self) -> &Arc<ReclaimRegistry> {
        &self.registry
    }

    #[inline]
    pub fn slot(&self) -> &Arc<ParticipantSlot> {
        &self.slot
    }

    #[inline]
    pub fn role(&self) -> ParticipantRole {
        self.slot.role()
    }

    #[inline]
    pub fn pin_depth(&self) -> u32 {
        self.pin_depth
    }

    /// True iff this participant's `epoch_state == EPOCH_INACTIVE (0)` and it
    /// holds no active pin. Checked centrally by Main's park and
    /// stop-acknowledgement primitives (F6).
    #[inline]
    pub fn is_inactive(&self) -> bool {
        self.pin_depth == 0 && self.slot.is_inactive()
    }

    #[inline]
    pub fn pinned_epoch(&self) -> u64 {
        self.slot.load_epoch_acquire()
    }

    #[inline]
    pub fn retire_bag(&self) -> &RetireBag {
        &self.retire_bag
    }

    #[inline]
    pub fn take_nudge(&self) -> bool {
        self.slot.take_nudge()
    }

    #[inline]
    pub fn has_nudge(&self) -> bool {
        self.slot.has_nudge()
    }

    /// Mark whether this participant is currently attached to a Lisp `Context`
    /// (`true` when a parallel owner lends its participant to a serial
    /// `Context`; `false` when reclaimed back to `Mutator`, N3).
    #[inline]
    pub fn set_attached_to_context(&self, attached: bool) {
        self.slot.set_attached_to_context(attached);
    }

    /// Enter a pinned region (`0 -> 1` runs the R1b `fence(SeqCst)` handshake).
    #[inline]
    pub fn enter_pin(&mut self) {
        if self.pin_depth == 0 {
            self.registry.core.pin_slot(&self.slot);
        }
        self.pin_depth = self.pin_depth.checked_add(1).expect("pin_depth overflow");
    }

    /// Ensure this participant is pinned (`pin_depth >= 1`). Used centrally on
    /// every transition to `Mode::Running` (including `StartingStopped -> Running`).
    #[inline]
    pub fn ensure_pinned(&mut self) {
        if self.pin_depth == 0 {
            self.enter_pin();
        }
    }

    /// Leave a pinned region (`1 -> 0` stores `EPOCH_INACTIVE (0)` and wakes
    /// any backpressure waiters).
    #[inline]
    pub fn exit_pin(&mut self) {
        assert!(
            self.pin_depth > 0,
            "unbalanced ReclaimParticipant::exit_pin"
        );
        self.pin_depth -= 1;
        if self.pin_depth == 0 {
            self.registry.core.unpin_slot(&self.slot);
        }
    }

    /// Scoped RAII pin guard.
    #[inline]
    pub fn pin(&mut self) -> EpochPinGuard<'_> {
        self.enter_pin();
        EpochPinGuard { participant: self }
    }

    /// Transition an active participant (`pin_depth <= 1`, zero raw backing
    /// pointers live) to `EPOCH_INACTIVE (0)` for a blocking park or stop
    /// acknowledgement (F6), returning the previous `pin_depth` so
    /// [`Self::resume_from_park`] restores it accurately.
    ///
    /// Fails closed in BOTH debug and release builds if a nested active pin
    /// (`pin_depth > 1`) is still live (Item 8).
    #[inline]
    pub fn suspend_for_park(&mut self) -> u32 {
        let saved = self.pin_depth;
        assert!(
            saved <= 1,
            "F6 fail-closed: cannot suspend participant with nested active EpochPin (pin_depth={saved})"
        );
        if saved > 0 {
            self.pin_depth = 0;
            self.registry.core.unpin_slot(&self.slot);
        }
        assert!(
            self.is_inactive(),
            "F6 invariant: participant must be EPOCH_INACTIVE after suspend_for_park"
        );
        saved
    }

    /// Re-pin after a blocking park or stop acknowledgement using the saved
    /// depth from [`Self::suspend_for_park`].
    #[inline]
    pub fn resume_from_park(&mut self, saved_depth: u32) {
        assert_eq!(
            self.pin_depth, 0,
            "resume_from_park expects EPOCH_INACTIVE participant"
        );
        if saved_depth > 0 {
            self.registry.core.pin_slot(&self.slot);
            self.pin_depth = saved_depth;
        }
    }

    /// Refresh this participant's pinned epoch at a clean safepoint (proven by
    /// the F1 `&mut QsbrSafepointScope` witness) in response to
    /// `POLL_EPOCH_ADVANCE` (R1f / Item 7).
    #[inline]
    pub fn refresh_epoch_at_safepoint(&mut self, _safepoint: &mut QsbrSafepointScope) {
        if self.pin_depth == 1 {
            self.registry.core.refresh_slot(&self.slot);
            #[cfg(any(test, feature = "test-support"))]
            if self.slot.role() == ParticipantRole::Owner {
                self.registry
                    .owner_safepoint_refreshes
                    .fetch_add(1, Ordering::Release);
            }
        } else {
            let _ = self.slot.take_nudge();
        }
    }

    /// Pre-reserve `k` slots in this participant's `RetireBag` before taking
    /// an L2-L6 lock (B5 / Item 5).
    #[inline]
    pub fn try_reserve_retire(
        &mut self,
        additional: usize,
    ) -> Result<RetireReservation<'_>, RetireCapacityError> {
        self.retire_bag.try_reserve(&self.registry, additional)
    }

    /// Outside-locks reclamation pass WITHOUT refreshing `self.slot` (safe
    /// even when the caller holds raw pointers under its current pin).
    ///
    /// Snapshots adopted orphans BEFORE each `try_advance()` scan (Item 1).
    pub fn try_advance_and_reclaim_pinned(&mut self) -> usize {
        let (summary, mut orphan_freed) = self.registry.advance_and_reclaim_orphans_once(false);
        let mut local_freed = self
            .retire_bag
            .reclaim_eligible(&self.registry, summary.min_pinned);
        if summary.advanced && (!self.retire_bag.is_empty() || self.registry.orphan_count() > 0) {
            let (s2, of2) = self.registry.advance_and_reclaim_orphans_once(false);
            orphan_freed += of2;
            local_freed += self
                .retire_bag
                .reclaim_eligible(&self.registry, s2.min_pinned);
        }
        local_freed + orphan_freed
    }

    /// Outside-locks reclamation pass at a clean F1 safepoint (`&mut
    /// QsbrSafepointScope` proves zero raw backing pointers are live, Item 7):
    ///
    /// Refreshes this participant's own slot (`pin_depth == 1`) before and
    /// after advancing so a solo active writer (e.g. with Main parked in
    /// `EPOCH_INACTIVE`) immediately reclaims its own retired blocks and any
    /// pre-snapshotted orphans in one call.
    pub fn try_advance_and_reclaim_at_safepoint(
        &mut self,
        _safepoint: &mut QsbrSafepointScope,
    ) -> usize {
        if self.pin_depth == 1 {
            let cur = self.registry.core.global_epoch_relaxed();
            if self.slot.load_epoch_relaxed() < cur {
                self.registry.core.refresh_slot(&self.slot);
            }
        }
        let (mut summary, mut orphan_freed) = self.registry.advance_and_reclaim_orphans_once(false);
        let mut local_freed = self
            .retire_bag
            .reclaim_eligible(&self.registry, summary.min_pinned);
        if self.pin_depth == 1 && self.slot.load_epoch_relaxed() < summary.global_epoch {
            self.registry.core.refresh_slot(&self.slot);
            let (s2, of2) = self.registry.advance_and_reclaim_orphans_once(false);
            summary = s2;
            orphan_freed += of2;
            local_freed += self
                .retire_bag
                .reclaim_eligible(&self.registry, summary.min_pinned);
        } else if summary.advanced
            && (!self.retire_bag.is_empty() || self.registry.orphan_count() > 0)
        {
            let (s2, of2) = self.registry.advance_and_reclaim_orphans_once(false);
            orphan_freed += of2;
            local_freed += self
                .retire_bag
                .reclaim_eligible(&self.registry, s2.min_pinned);
        }
        local_freed + orphan_freed
    }

    /// Soft-threshold outside-locks reclamation hook at a clean F1 safepoint.
    #[inline]
    pub fn maybe_reclaim_outside_locks(&mut self, safepoint: &mut QsbrSafepointScope) -> usize {
        if self.retire_bag.needs_soft_reclaim() {
            self.try_advance_and_reclaim_at_safepoint(safepoint)
        } else {
            0
        }
    }

    /// Bounded backpressure wait outside L2-L6 locks when `RetireBag` exceeds
    /// `high_water_bytes` (R1e / R1f). Requires `&mut QsbrSafepointScope`
    /// proving zero raw backing pointers are live before suspending to
    /// `EPOCH_INACTIVE`.
    pub fn backpressure_wait_outside_locks(
        &mut self,
        safepoint: &mut QsbrSafepointScope,
        max_wait: Option<Duration>,
        mut should_abort: impl FnMut() -> bool,
    ) -> bool {
        let high_water = self.registry.high_water_bytes();
        if !self.retire_bag.exceeds_high_water(high_water) {
            return true;
        }
        let target = self.retire_bag.max_retire_epoch();
        self.registry.core.nudge_lagging_participants(target);
        self.try_advance_and_reclaim_at_safepoint(safepoint);
        if !self.retire_bag.exceeds_high_water(high_water) {
            return true;
        }
        if self
            .retire_bag
            .all_blocked_by_trace_lease(&self.registry.core)
        {
            return false;
        }

        // Drop our own pin (`EPOCH_INACTIVE`) while parked in backpressure so
        // we never pin our own retired blocks or stall peers (R1e).
        let saved_pin = self.suspend_for_park();
        let deadline = max_wait.map(|d| Instant::now() + d);
        self.registry
            .backpressure_waits
            .fetch_add(1, Ordering::Relaxed);

        let mut drained = false;
        loop {
            let seq = self.registry.core.begin_backpressure_wait();
            let target = self.retire_bag.max_retire_epoch();
            self.registry.core.nudge_lagging_participants(target);
            let (summary, _) = self.registry.advance_and_reclaim_orphans_once(true);
            self.retire_bag
                .reclaim_eligible(&self.registry, summary.min_pinned);
            if summary.advanced && self.retire_bag.exceeds_high_water(high_water) {
                let (s2, _) = self.registry.advance_and_reclaim_orphans_once(true);
                self.retire_bag
                    .reclaim_eligible(&self.registry, s2.min_pinned);
            }

            if !self.retire_bag.exceeds_high_water(high_water) {
                self.registry.core.end_backpressure_wait();
                drained = true;
                break;
            }
            if should_abort()
                || self
                    .retire_bag
                    .all_blocked_by_trace_lease(&self.registry.core)
            {
                self.registry.core.end_backpressure_wait();
                break;
            }
            let slice = match deadline {
                Some(dl) => {
                    let now = Instant::now();
                    if now >= dl {
                        self.registry.core.end_backpressure_wait();
                        break;
                    }
                    dl.saturating_duration_since(now)
                        .min(BACKPRESSURE_WAIT_SLICE)
                }
                None => BACKPRESSURE_WAIT_SLICE,
            };
            self.registry.core.wait_backpressure_step(seq, Some(slice));
            self.registry.core.end_backpressure_wait();
        }

        self.resume_from_park(saved_pin);
        drained
    }
}

impl Drop for ReclaimParticipant {
    fn drop(&mut self) {
        if self.pin_depth > 0 {
            self.pin_depth = 0;
            self.registry.core.unpin_slot(&self.slot);
        }
        self.registry.core.unregister(&self.slot);
        if !self.retire_bag.is_empty() {
            let s1 = self.registry.core.try_advance();
            self.retire_bag
                .reclaim_eligible(&self.registry, s1.min_pinned);
            if s1.advanced && !self.retire_bag.is_empty() {
                let s2 = self.registry.core.try_advance();
                self.retire_bag
                    .reclaim_eligible(&self.registry, s2.min_pinned);
            }
            if !self.retire_bag.is_empty() {
                let remaining = std::mem::take(&mut self.retire_bag.entries);
                self.retire_bag.retained_bytes = 0;
                self.registry.adopt_orphans(remaining);
            }
        }
    }
}

/// RAII pin guard returned by [`ReclaimParticipant::pin`].
#[must_use = "EpochPinGuard keeps the participant pinned until dropped"]
pub struct EpochPinGuard<'a> {
    participant: &'a mut ReclaimParticipant,
}

impl Drop for EpochPinGuard<'_> {
    fn drop(&mut self) {
        self.participant.exit_pin();
    }
}

impl super::TaggedHeap {
    /// Always-on QSBR/epoch reclamation registry for this heap (G6).
    #[inline]
    pub fn reclaim_registry(&self) -> &std::sync::Arc<ReclaimRegistry> {
        &self.reclaim
    }
}

/// Curated facade re-exported by `tagged::gc` to keep the root module compact.
pub(super) mod facade {
    pub use super::{
        BackingTraceKind, DEFAULT_HIGH_WATER_BYTES, EPOCH_INACTIVE, EpochPinGuard, ExportEpochPin,
        ParticipantRole, QsbrSafepointScope, ReclaimParticipant, ReclaimRegistry, RetireBag,
        RetireCapacityError, RetireOutcome as QsbrRetireOutcome, RetireReservation,
        RetireTraceDescriptor, RetiredBlockHeader, StaleTraceCycleError, TraceLease,
    };
}

#[cfg(test)]
#[path = "tests/qsbr_reclaim_test.rs"]
mod tests;
