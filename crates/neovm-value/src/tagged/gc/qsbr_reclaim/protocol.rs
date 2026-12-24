//! Always-on QSBR / epoch reclamation core protocol (G6).
//!
//! This single production module is compiled into `neovm-value` with `std::sync`
//! AND included directly into `crates/neovm-core/tests/qsbr-reclaim-loom` with
//! `loom::sync` so Loom verifies the exact production protocol rather than a
//! hand-copied model.
//!
//! Protocol summary:
//! - `global_epoch` is monotonic starting at `1` (`INITIAL_EPOCH`); `0` is
//!   `EPOCH_INACTIVE`.
//! - Every thread/actor that can load a raw pointer to a reclaimable backing
//!   registers a [`ParticipantSlot`] (`registered_count.fetch_add(1, SeqCst)`)
//!   strictly BEFORE its first load.
//! - Entering a pinned state (`Inactive -> Pinned`) loads `global_epoch`, stores
//!   `epoch_state = e`, and executes `fence(SeqCst)` BEFORE the first `Acquire`
//!   backing load.
//! - A writer publishing replacement `B1` (`Release`) executes `fence(SeqCst)`
//!   before either:
//!   - checking inline-free eligibility (`registered_count.load(SeqCst) == 1 &&
//!     !concurrent_marking_active()`), or
//!   - capturing `retire_epoch = global_epoch.load(Acquire)`.
//! - `try_advance()` executes `fence(SeqCst)` before scanning every participant's
//!   `epoch_state.load(Acquire)` to compute `min_pinned` and advancing
//!   `global_epoch` when `min_pinned == current`.
//! - Conjunctive reclamation: an entry is reclaimable iff BOTH
//!   `retire_epoch < min_pinned` AND its [`TraceLease`] is discharged.
//! - Backpressure waiting pairs `backpressure.waiters.fetch_add(1, SeqCst)` +
//!   sequence capture before re-scanning against `epoch_state.store(..., SeqCst)`
//!   + `backpressure.waiters.load(SeqCst) > 0` notification so no wakeup is lost.

// Compiled against both `std::sync::atomic` and `loom::sync::atomic` (which
// does not yet provide `try_update`, so `fetch_update` remains required here).
#![allow(deprecated)]

use super::sync::{Arc, AtomicBool, AtomicU64, AtomicUsize, Condvar, Mutex, Ordering, fence};
use std::time::Duration;

/// Participant is not reading any reclaimable backing pointer.
pub const EPOCH_INACTIVE: u64 = 0;

/// Initial global reclamation epoch (`>= 1`).
pub const INITIAL_EPOCH: u64 = 1;

/// High bit of `ParticipantSlot::epoch_state` armed by a writer entering
/// backpressure wait so `unpin_slot` / `refresh_slot` notifies the backpressure
/// condvar via single-word `AcqRel` modification order (zero shared-cacheline
/// reads on unpin in steady state, and zero lost wakeups under C11 AcqRel /
/// Loom).
const EPOCH_BACKPRESSURE_BIT: u64 = 1u64 << 63;

/// Mask for the 63-bit epoch value stored in `ParticipantSlot::epoch_state`.
const EPOCH_VALUE_MASK: u64 = !EPOCH_BACKPRESSURE_BIT;

/// Role of a registered reclamation participant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticipantRole {
    /// Main thread (registered from G6, before Step 6a).
    Main,
    /// Parallel owner thread (`Mutator`).
    Owner,
    /// Concurrent GC marker thread.
    ConcurrentMarker,
    /// `NativeStopped` or background immutable-backing export reader.
    ExportReader,
}

/// Asynchronous poll sink notified when a lagging participant must refresh its
/// pinned epoch at its next safepoint.
pub trait EpochPollSink: Send + Sync {
    /// Notify the participant's poll mechanism. `attached_to_context` is true
    /// iff this participant is currently attached to a Lisp `Context` (Main,
    /// Baton worker, or a parallel owner currently executing a serial turn).
    fn request_epoch_advance(&self, attached_to_context: bool);
}

/// Cacheline-isolated per-participant reclamation state.
#[repr(align(64))]
pub struct ParticipantSlot {
    id: u64,
    role: ParticipantRole,
    epoch_state: AtomicU64,
    /// Per-participant epoch-advance nudge flag (R1f): set when another thread
    /// nudges this lagging participant and cleared on safepoint refresh,
    /// unpin, and fresh pin so an unpin/nudge race can never strand a stale
    /// nudge on an inactive slot (N3).
    nudge_requested: AtomicBool,
    /// True iff this slot is currently attached to a Lisp `Context` (`Main`
    /// always; `Owner` only while lent to its serial `Context`). Prevents
    /// parallel-mode owner nudges from raising process-wide
    /// `AsyncSource::EpochAdvance` on Main (N3).
    attached_to_context: AtomicBool,
    poll_sink: Option<Arc<dyn EpochPollSink>>,
}

impl ParticipantSlot {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn role(&self) -> ParticipantRole {
        self.role
    }

    #[inline(always)]
    pub fn load_epoch_acquire(&self) -> u64 {
        self.epoch_state.load(Ordering::Acquire) & EPOCH_VALUE_MASK
    }

    #[inline(always)]
    pub fn load_epoch_relaxed(&self) -> u64 {
        self.epoch_state.load(Ordering::Relaxed) & EPOCH_VALUE_MASK
    }

    #[inline(always)]
    pub fn is_inactive(&self) -> bool {
        (self.epoch_state.load(Ordering::Acquire) & EPOCH_VALUE_MASK) == EPOCH_INACTIVE
    }

    #[inline(always)]
    pub fn take_nudge(&self) -> bool {
        self.nudge_requested.swap(false, Ordering::AcqRel)
    }

    #[inline(always)]
    pub fn has_nudge(&self) -> bool {
        self.nudge_requested.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn set_attached_to_context(&self, attached: bool) {
        self.attached_to_context.store(attached, Ordering::Release);
    }

    #[inline(always)]
    pub fn is_attached_to_context(&self) -> bool {
        self.attached_to_context.load(Ordering::Acquire)
    }

    #[inline]
    pub fn request_epoch_advance(&self) {
        self.nudge_requested.store(true, Ordering::Release);
        if let Some(sink) = &self.poll_sink {
            sink.request_epoch_advance(self.is_attached_to_context());
        }
    }
}

impl std::fmt::Debug for ParticipantSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParticipantSlot")
            .field("id", &self.id)
            .field("role", &self.role)
            .field("epoch_state", &self.epoch_state.load(Ordering::Relaxed))
            .finish()
    }
}

/// Shared discharge state for a queued `RetireTraceDescriptor` (R1g / §3.5).
///
/// Survives concurrent-marker chunk unpins AND `finish_concurrent_mark`: a
/// backing protected by `TraceLease::Descriptor` remains live strictly until
/// the descriptor itself discharges this flag (after `trace_fn` returns in
/// `trace_and_discharge`, or in `Drop` when cycle teardown discards residual
/// queued descriptors). It is NEVER discharged merely because
/// `discharged_mark_cycle >= cycle` while a `RetireTraceDescriptor` holding
/// `ptr` still exists in `trace_queue` or an in-flight drain batch.
#[derive(Debug)]
pub struct TraceDescriptorState {
    cycle: u64,
    discharged: AtomicBool,
}

impl TraceDescriptorState {
    pub fn new(cycle: u64) -> Self {
        debug_assert!(cycle >= 1, "mark cycle id must be non-zero");
        Self {
            cycle,
            discharged: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    #[inline]
    pub fn discharge(&self) {
        self.discharged.store(true, Ordering::Release);
    }

    #[inline]
    pub fn is_discharged(&self) -> bool {
        self.discharged.load(Ordering::Acquire)
    }
}

/// GC/SATB tracing obligation attached to a retired backing entry (R1d / §3.5).
#[derive(Clone, Debug)]
pub enum TraceLease {
    /// Byte-only backing (or retired while `ConcurrentRunning` was closed).
    /// Immediately discharged.
    None,
    /// Value-bearing backing traced synchronously or tied to mark cycle `c`:
    /// discharged once final remark finishes mark cycle `c`.
    Cycle(u64),
    /// Value-bearing backing queued as a `RetireTraceDescriptor`: discharged
    /// strictly when the descriptor itself is consumed or dropped on cycle end.
    Descriptor(Arc<TraceDescriptorState>),
}

impl TraceLease {
    #[inline]
    pub fn is_discharged(&self, core: &ReclaimCore) -> bool {
        match self {
            Self::None => true,
            Self::Cycle(cycle) => core.discharged_mark_cycle() >= *cycle,
            Self::Descriptor(desc) => desc.is_discharged(),
        }
    }
}

/// Result of one [`ReclaimCore::try_advance`] scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdvanceSummary {
    /// Observed global epoch after any CAS advance.
    pub global_epoch: u64,
    /// Minimum pinned epoch across all active participants (or `global_epoch`
    /// when every registered participant is currently `EPOCH_INACTIVE`).
    pub min_pinned: u64,
    /// Whether `global_epoch` was incremented by this call.
    pub advanced: bool,
    /// Whether at least one participant was pinned during the scan.
    pub any_pinned: bool,
}

#[repr(align(64))]
struct EpochLine {
    global_epoch: AtomicU64,
}

#[repr(align(64))]
struct CountLine {
    registered_count: AtomicUsize,
}

#[repr(align(64))]
struct TraceCycleLine {
    active_mark_cycle: AtomicU64,
    discharged_mark_cycle: AtomicU64,
    next_mark_cycle: AtomicU64,
}

#[repr(align(64))]
struct BackpressureLine {
    waiters: AtomicUsize,
    state: Mutex<u64>,
    cv: Condvar,
}

struct ParticipantTable {
    slots: Vec<Arc<ParticipantSlot>>,
    next_id: u64,
}

/// Cacheline-isolated QSBR/epoch coordination core shared by all participants
/// attached to one heap/World.
pub struct ReclaimCore {
    epoch: EpochLine,
    count: CountLine,
    trace: TraceCycleLine,
    backpressure: BackpressureLine,
    participants: Mutex<ParticipantTable>,
}

impl ReclaimCore {
    pub fn new() -> Self {
        Self {
            epoch: EpochLine {
                global_epoch: AtomicU64::new(INITIAL_EPOCH),
            },
            count: CountLine {
                registered_count: AtomicUsize::new(0),
            },
            trace: TraceCycleLine {
                active_mark_cycle: AtomicU64::new(0),
                discharged_mark_cycle: AtomicU64::new(0),
                next_mark_cycle: AtomicU64::new(1),
            },
            backpressure: BackpressureLine {
                waiters: AtomicUsize::new(0),
                state: Mutex::new(0),
                cv: Condvar::new(),
            },
            participants: Mutex::new(ParticipantTable {
                slots: Vec::new(),
                next_id: 1,
            }),
        }
    }

    #[inline(always)]
    pub fn global_epoch_relaxed(&self) -> u64 {
        self.epoch.global_epoch.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub fn global_epoch_acquire(&self) -> u64 {
        self.epoch.global_epoch.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn registered_count_seq_cst(&self) -> usize {
        self.count.registered_count.load(Ordering::SeqCst)
    }

    #[inline(always)]
    pub fn registered_count_acquire(&self) -> usize {
        self.count.registered_count.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn active_mark_cycle(&self) -> u64 {
        self.trace.active_mark_cycle.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn concurrent_marking_active(&self) -> bool {
        self.active_mark_cycle() != 0
    }

    #[inline(always)]
    pub fn discharged_mark_cycle(&self) -> u64 {
        self.trace.discharged_mark_cycle.load(Ordering::Acquire)
    }

    /// Register a new participant BEFORE it can load any reclaimable backing
    /// pointer (R1a).
    ///
    /// Inserts the slot into the registry and executes
    /// `registered_count.fetch_add(1, SeqCst)` before returning, closing the
    /// Dekker race against another thread's inline-free check.
    pub fn register(
        &self,
        role: ParticipantRole,
        poll_sink: Option<Arc<dyn EpochPollSink>>,
    ) -> Arc<ParticipantSlot> {
        let slot = {
            let mut table = self
                .participants
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let id = table.next_id;
            table.next_id = table
                .next_id
                .checked_add(1)
                .expect("participant id overflow");
            let slot = Arc::new(ParticipantSlot {
                id,
                role,
                epoch_state: AtomicU64::new(EPOCH_INACTIVE),
                nudge_requested: AtomicBool::new(false),
                attached_to_context: AtomicBool::new(matches!(role, ParticipantRole::Main)),
                poll_sink,
            });
            table.slots.push(Arc::clone(&slot));
            slot
        };
        // SeqCst registration barrier (R1a): pairs with writer's
        // `publish_retire_barrier()` + `registered_count.load(SeqCst)`.
        #[cfg(not(all(qsbr_loom_harness, loom_negative_register_fence)))]
        {
            self.count.registered_count.fetch_add(1, Ordering::SeqCst);
            fence(Ordering::SeqCst);
        }
        #[cfg(all(qsbr_loom_harness, loom_negative_register_fence))]
        self.count.registered_count.fetch_add(1, Ordering::Relaxed);
        slot
    }

    /// Unregister a participant AFTER it has ceased all reads of reclaimable
    /// backings and returned its slot to `EPOCH_INACTIVE`.
    pub fn unregister(&self, slot: &Arc<ParticipantSlot>) {
        let prev = slot.epoch_state.swap(EPOCH_INACTIVE, Ordering::SeqCst);
        {
            let mut table = self
                .participants
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(pos) = table
                .slots
                .iter()
                .position(|entry| Arc::ptr_eq(entry, slot))
            {
                table.slots.swap_remove(pos);
            }
        }
        self.count.registered_count.fetch_sub(1, Ordering::SeqCst);
        if prev & EPOCH_BACKPRESSURE_BIT != 0 {
            self.notify_backpressure();
        }
    }

    /// Transition a participant slot from `EPOCH_INACTIVE` to pinned at
    /// `global_epoch`, executing the R1b `fence(SeqCst)` BEFORE the caller's
    /// first `Acquire` load of any reclaimable backing pointer.
    #[inline]
    pub fn pin_slot(&self, slot: &ParticipantSlot) -> u64 {
        // Clear any stale nudge stranded by an earlier unpin/nudge race
        // BEFORE publishing the newly pinned epoch (N3).
        slot.nudge_requested.store(false, Ordering::Release);
        let e = self.epoch.global_epoch.load(Ordering::Relaxed) & EPOCH_VALUE_MASK;
        debug_assert!(e != EPOCH_INACTIVE);
        slot.epoch_state.store(e, Ordering::Relaxed);
        #[cfg(not(all(qsbr_loom_harness, loom_negative_pin_fence)))]
        fence(Ordering::SeqCst);
        e
    }

    /// Transition a participant slot to `EPOCH_INACTIVE (0)` after all raw
    /// backing pointers have been dropped.
    ///
    /// Uses a single `swap(EPOCH_INACTIVE, AcqRel)` on the thread's own
    /// cacheline-isolated `epoch_state`: zero shared-cacheline reads when no
    /// writer armed `EPOCH_BACKPRESSURE_BIT`, and single-word `AcqRel`
    /// modification order preventing lost wakeups when a writer did.
    #[inline]
    pub fn unpin_slot(&self, slot: &ParticipantSlot) {
        let prev = slot.epoch_state.swap(EPOCH_INACTIVE, Ordering::AcqRel);
        slot.nudge_requested.store(false, Ordering::Release);
        if prev & EPOCH_BACKPRESSURE_BIT != 0 {
            self.notify_backpressure();
        }
    }

    /// Refresh an already-pinned participant slot at a clean safepoint (zero
    /// raw backing pointers live) to the latest `global_epoch`, executing an
    /// explicit `fence(SeqCst)` (R1f / F9) before any subsequent backing load.
    #[inline]
    pub fn refresh_slot(&self, slot: &ParticipantSlot) -> u64 {
        let e = self.epoch.global_epoch.load(Ordering::Relaxed) & EPOCH_VALUE_MASK;
        debug_assert!(e != EPOCH_INACTIVE);
        #[cfg(not(all(qsbr_loom_harness, loom_negative_refresh_fence)))]
        let prev = {
            let p = slot.epoch_state.swap(e, Ordering::AcqRel);
            fence(Ordering::SeqCst);
            p
        };
        #[cfg(all(qsbr_loom_harness, loom_negative_refresh_fence))]
        let prev = slot.epoch_state.swap(e, Ordering::Relaxed);
        slot.nudge_requested.store(false, Ordering::Release);
        if prev & EPOCH_BACKPRESSURE_BIT != 0 {
            self.notify_backpressure();
        }
        e
    }

    /// Single writer `fence(SeqCst)` executed AFTER publishing replacement `B1`
    /// with `Release` and BEFORE reading `registered_count` (R1a inline-free
    /// handshake) or `retire_epoch = global_epoch.load(Acquire)` (F4 arm64
    /// publish-before-epoch handshake).
    #[inline]
    pub fn publish_retire_barrier(&self) {
        #[cfg(not(all(qsbr_loom_harness, loom_negative_publish_fence)))]
        fence(Ordering::SeqCst);
    }

    /// Inline-free eligibility re-check (R1a).
    ///
    /// Caller MUST have already published `B1` (`Release`) and called
    /// [`Self::publish_retire_barrier`] (`fence(SeqCst)`), and must hold no
    /// remaining same-scope borrow of `B0`.
    #[inline]
    pub fn can_free_inline_after_barrier(&self) -> bool {
        self.count.registered_count.load(Ordering::SeqCst) == 1 && !self.concurrent_marking_active()
    }

    /// Capture the retirement epoch for `B0` after [`Self::publish_retire_barrier`].
    #[inline]
    pub fn capture_retire_epoch_after_barrier(&self) -> u64 {
        self.epoch.global_epoch.load(Ordering::Acquire)
    }

    /// Execute the R1b `fence(SeqCst)`, scan every participant's
    /// `epoch_state.load(Acquire)`, compute `min_pinned`, and CAS-advance
    /// `global_epoch` by `+1` when `min_pinned == current`.
    pub fn try_advance(&self) -> AdvanceSummary {
        self.try_advance_inner(false)
    }

    /// Variant of [`Self::try_advance`] used inside the backpressure wait loop:
    /// atomically arms `EPOCH_BACKPRESSURE_BIT` on every pinned slot it
    /// observes so any subsequent `unpin_slot` / `refresh_slot` on that slot
    /// notifies the backpressure condvar via single-word `AcqRel` order.
    pub fn try_advance_arming_backpressure(&self) -> AdvanceSummary {
        self.try_advance_inner(true)
    }

    fn try_advance_inner(&self, arm_backpressure: bool) -> AdvanceSummary {
        // Crossbeam order: load `current` BEFORE `fence(SeqCst)` and ALWAYS
        // return `min_pinned = min(min_active, current)` so no entry retired
        // at or after `current` can ever be judged reclaimable by this scan
        // (even if our CAS fails against a concurrent epoch advance).
        let current = self.epoch.global_epoch.load(Ordering::Acquire);
        #[cfg(not(all(qsbr_loom_harness, loom_negative_advance_fence)))]
        fence(Ordering::SeqCst);
        let (min_active, any_pinned) = {
            let table = self
                .participants
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let mut min_active = u64::MAX;
            let mut any_pinned = false;
            for slot in &table.slots {
                let s = if arm_backpressure {
                    match slot.epoch_state.fetch_update(
                        Ordering::AcqRel,
                        Ordering::Acquire,
                        |cur| {
                            if (cur & EPOCH_VALUE_MASK) != EPOCH_INACTIVE {
                                Some(cur | EPOCH_BACKPRESSURE_BIT)
                            } else {
                                None
                            }
                        },
                    ) {
                        Ok(prev) => prev & EPOCH_VALUE_MASK,
                        Err(_) => EPOCH_INACTIVE,
                    }
                } else {
                    slot.epoch_state.load(Ordering::Acquire) & EPOCH_VALUE_MASK
                };
                if s != EPOCH_INACTIVE {
                    any_pinned = true;
                    if s < min_active {
                        min_active = s;
                    }
                }
            }
            (min_active, any_pinned)
        };

        let min_pinned = if any_pinned {
            min_active.min(current)
        } else {
            current
        };

        if !any_pinned || min_active >= current {
            let next = current
                .checked_add(1)
                .filter(|&n| n < EPOCH_BACKPRESSURE_BIT)
                .expect("global_epoch overflow into EPOCH_BACKPRESSURE_BIT");
            let (global_epoch, advanced) = match self.epoch.global_epoch.compare_exchange(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.notify_backpressure_if_waiters();
                    (next, true)
                }
                Err(observed) => (observed, false),
            };
            return AdvanceSummary {
                global_epoch,
                min_pinned,
                advanced,
                any_pinned,
            };
        }

        AdvanceSummary {
            global_epoch: current,
            min_pinned,
            advanced: false,
            any_pinned: true,
        }
    }

    /// Conjunctive reclamation predicate (R1d / §3.5): a retired entry may be
    /// freed iff BOTH all active readers have moved strictly past its
    /// `retire_epoch` AND its GC/SATB trace lease has been discharged.
    #[inline]
    pub fn entry_reclaimable(
        &self,
        retire_epoch: u64,
        min_pinned: u64,
        trace_lease: &TraceLease,
    ) -> bool {
        retire_epoch < min_pinned && trace_lease.is_discharged(self)
    }

    /// Raise `POLL_EPOCH_ADVANCE` and the per-participant `nudge_requested`
    /// flag on every active participant whose pinned epoch is
    /// `<= lagging_at_or_below` (R1f).
    pub fn nudge_lagging_participants(&self, lagging_at_or_below: u64) {
        let sinks: Vec<(Arc<dyn EpochPollSink>, bool)> = {
            let table = self
                .participants
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            table
                .slots
                .iter()
                .filter_map(|slot| {
                    let s = slot.epoch_state.load(Ordering::Acquire) & EPOCH_VALUE_MASK;
                    if s != EPOCH_INACTIVE && s <= lagging_at_or_below {
                        slot.nudge_requested.store(true, Ordering::Release);
                        let attached = slot.is_attached_to_context();
                        slot.poll_sink
                            .as_ref()
                            .map(|sink| (Arc::clone(sink), attached))
                    } else {
                        None
                    }
                })
                .collect()
        };
        for (sink, attached) in sinks {
            sink.request_epoch_advance(attached);
        }
    }

    /// Whether any currently registered, **pinned** participant whose role
    /// matches `pred` still has an unserviced `nudge_requested` bit (N3).
    pub fn has_pending_nudge_for(&self, pred: impl Fn(ParticipantRole) -> bool) -> bool {
        let table = self
            .participants
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        table
            .slots
            .iter()
            .any(|slot| pred(slot.role) && !slot.is_inactive() && slot.has_nudge())
    }

    /// Whether any currently registered, **pinned**, Context-attached
    /// participant still has an unserviced `nudge_requested` bit (N3).
    pub fn has_pending_context_nudge(&self) -> bool {
        let table = self
            .participants
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        table
            .slots
            .iter()
            .any(|slot| slot.is_attached_to_context() && !slot.is_inactive() && slot.has_nudge())
    }

    /// Mark the start of a `ConcurrentRunning` GC mark cycle.
    ///
    /// Uses `SeqCst` so any writer's `publish_retire_barrier()` +
    /// `can_free_inline_after_barrier()` cannot miss an active concurrent mark.
    pub fn begin_concurrent_mark(&self) -> u64 {
        let cycle = self.trace.next_mark_cycle.fetch_add(1, Ordering::Relaxed);
        debug_assert!(cycle >= 1);
        self.trace.active_mark_cycle.store(cycle, Ordering::SeqCst);
        cycle
    }

    /// Mark the completion of a `ConcurrentRunning` cycle at final remark:
    /// clears `active_mark_cycle` and advances `discharged_mark_cycle` to
    /// `cycle`, discharging GC trace obligations for `<= cycle` WITHOUT
    /// overriding any live reader or `NativeStopped` export pin.
    pub fn finish_concurrent_mark(&self, cycle: u64) {
        let _ = self.trace.active_mark_cycle.compare_exchange(
            cycle,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        let _ = self
            .trace
            .discharged_mark_cycle
            .fetch_max(cycle, Ordering::Release);
        self.notify_backpressure_if_waiters();
    }

    /// Notify waiters after an individual `RetireTraceDescriptor` has been
    /// consumed by the concurrent marker.
    pub fn notify_trace_descriptor_discharged(&self) {
        self.notify_backpressure_if_waiters();
    }

    /// Step 1 of the lost-wakeup-free backpressure wait protocol: increment
    /// `backpressure.waiters` with `SeqCst` and snapshot the notification
    /// sequence number BEFORE re-scanning participant epochs.
    pub fn begin_backpressure_wait(&self) -> u64 {
        self.backpressure.waiters.fetch_add(1, Ordering::SeqCst);
        let guard = self
            .backpressure
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard
    }

    /// Step 2 of the backpressure wait protocol: block until the notification
    /// sequence changes (or `timeout` expires when provided).
    pub fn wait_backpressure_step(&self, observed_seq: u64, timeout: Option<Duration>) {
        let guard = self
            .backpressure
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if *guard != observed_seq {
            return;
        }
        match timeout {
            Some(dur) => {
                drop(self.backpressure.cv.wait_timeout(guard, dur));
            }
            None => {
                drop(self.backpressure.cv.wait(guard));
            }
        }
    }

    /// Step 3 of the backpressure wait protocol: decrement waiter count.
    pub fn end_backpressure_wait(&self) {
        self.backpressure.waiters.fetch_sub(1, Ordering::SeqCst);
    }

    /// Unconditionally bump the backpressure notification sequence and wake all
    /// waiters (called after a slot observes `EPOCH_BACKPRESSURE_BIT`).
    #[inline]
    pub fn notify_backpressure(&self) {
        let mut guard = self
            .backpressure
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = guard.wrapping_add(1);
        self.backpressure.cv.notify_all();
    }

    /// Notify any thread parked in backpressure wait if `waiters > 0`.
    #[inline]
    pub fn notify_backpressure_if_waiters(&self) {
        if self.backpressure.waiters.load(Ordering::SeqCst) > 0 {
            self.notify_backpressure();
        }
    }

    /// Snapshot of currently pinned slots `(role, epoch_state)` for tests and
    /// diagnostics.
    pub fn participant_epochs_snapshot(&self) -> Vec<(ParticipantRole, u64)> {
        let table = self
            .participants
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        table
            .slots
            .iter()
            .map(|slot| (slot.role, slot.load_epoch_acquire()))
            .collect()
    }
}

impl Default for ReclaimCore {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared orphan queue for retired blocks handed off by exiting participants.
///
/// Enforces the snapshot-BEFORE-`try_advance` invariant: any entry adopted
/// AFTER a `try_advance()` scan began is NEVER judged against that earlier
/// scan's `min_pinned`. Compiled identically into `neovm-value` (`std::sync`)
/// and `qsbr-reclaim-loom` (`loom::sync`).
pub struct OrphanQueue<T> {
    entries: Mutex<Vec<T>>,
    count: AtomicUsize,
}

impl<T> OrphanQueue<T> {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            count: AtomicUsize::new(0),
        }
    }

    #[inline(always)]
    pub fn len_approx(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    pub fn adopt(&self, mut batch: Vec<T>) {
        if batch.is_empty() {
            return;
        }
        let added = batch.len();
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.append(&mut batch);
        self.count.fetch_add(added, Ordering::Release);
    }

    /// Take all currently adopted orphans BEFORE running `try_advance()`.
    /// Callers MUST pass any non-reclaimable entries back to
    /// [`Self::return_pending`].
    pub fn take_snapshot_before_advance(&self) -> Vec<T> {
        if self.count.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let taken = std::mem::take(&mut *guard);
        self.count.fetch_sub(taken.len(), Ordering::Release);
        taken
    }

    /// Return entries from an earlier snapshot that were not yet reclaimable.
    pub fn return_pending(&self, mut pending: Vec<T>) {
        if pending.is_empty() {
            return;
        }
        let added = pending.len();
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.append(&mut pending);
        self.count.fetch_add(added, Ordering::Release);
    }

    /// Atomically snapshot orphans BEFORE `try_advance`, run `try_advance`,
    /// return still-pending entries, and return the reclaimable entries to
    /// be dropped outside all locks.
    pub fn advance_and_split(
        &self,
        core: &ReclaimCore,
        arm_backpressure: bool,
        retire_epoch_of: impl Fn(&T) -> u64,
        trace_lease_of: impl Fn(&T) -> &TraceLease,
    ) -> (AdvanceSummary, Vec<T>) {
        let candidates = self.take_snapshot_before_advance();
        let summary = if arm_backpressure {
            core.try_advance_arming_backpressure()
        } else {
            core.try_advance()
        };
        if candidates.is_empty() {
            return (summary, Vec::new());
        }
        let mut reclaimable = Vec::new();
        let mut pending = Vec::new();
        for entry in candidates {
            if core.entry_reclaimable(
                retire_epoch_of(&entry),
                summary.min_pinned,
                trace_lease_of(&entry),
            ) {
                reclaimable.push(entry);
            } else {
                pending.push(entry);
            }
        }
        self.return_pending(pending);
        (summary, reclaimable)
    }
}

impl<T> Default for OrphanQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}
