//! Per-fd select `waiting_thread` table (`PARALLEL-IN-HOSTED-r6` §3.3, S7/S9/C4).
//!
//! Mirrors GNU Emacs's `fd_callback_info[fd]` (`src/process.c:466, 594-608,
//! 682-708, 4837-4838, 5605-5610, 5868-5870, 6190-6192`), which tracks BOTH
//! `.thread` (`owner_lock`) AND `.waiting_thread` (the single thread currently
//! selecting on that fd) across both process descriptors and terminal keyboard
//! descriptors.
//!
//! This module is intentionally dependency-free (using only `std::collections`)
//! so `crates/neovm-core/tests/nmjit-publication-loom/tests/fd_wait_table.rs`
//! can compile and model-check the **exact** production state machine under
//! Loom (`#21549` Condition 3).
//!
//! # Core invariants
//!
//! 1. **Single waiter per fd (GNU mask-computation ownership):** Every `FdKey`
//!    has at most one `waiting_thread` at any instant, assigned ONLY by a
//!    thread's own `claim_for_waiter` on select entry (matching GNU
//!    `compute_input_wait_mask`, `src/process.c:588-657`, attested on GNU
//!    Emacs 31.1). When `notify_fd_ready_with(fd)` fires, strictly that single
//!    `waiting_thread` — plus any explicit `just-this-one` waiter targeting
//!    that exact process (GNU `src/process.c:5605-5610`) — is woken; an
//!    unclaimed fd NEVER hands off to or wakes an already-parked sibling.
//! 2. **Lock exclusion & read gating:** A thread `w` can claim `FdKey::Process(p)`
//!    ONLY if `entry.owner_lock.admits(w)`. Once `w` has claimed `p`, a later
//!    `set-process-thread` does NOT evict `w`'s existing claim (attested GNU
//!    31.1 `set_proc_thread` + read loop, `src/process.c:1450-1484, 5966-5974`).
//!    Every read path checks `process_claimed_by(w, p)` first and
//!    `process_claimed_by_other(w, p)` second so an unlocked process claimed by
//!    waiter `P` is read (and its filter executed) on `P`.
//! 3. **Keyboard priority:** Main (`waiter_id == 0`) or a `read_char` waiter
//!    (`is_read_char == true`) always takes priority over a non-Main `sit-for`
//!    waiter on `FdKey::Keyboard(term)`, so a background worker looping on
//!    `sit-for` never hides or delays Main's keyboard input.
//! 4. **Claim-before-poll lost-wakeup prevention + scheduler withholding:**
//!    Readiness arriving while no eligible parked holder owns `fd` latches
//!    `ready_pending = true` AND marks `scheduler_withheld = true` so the idle
//!    scheduler withholds that level-triggered fd from the OS poller (zero
//!    busy-spin) until an eligible waiter enters a new wait and claims it,
//!    observes `ClaimOutcome::already_ready == true`, and re-arms the fd.
//! 5. **Zero entry leaks:** `notify_fd_ready_with(FdKey::Process(pid))` never
//!    creates entries for unknown or deactivated processes, and
//!    `remove_process(pid)` (called from every GNU `deactivate_process`-equivalent
//!    teardown path) removes all table state for `pid`.
//! 6. **Lock updates & thread death (attested GNU 31.1):** `set_process_lock`
//!    (`set_proc_thread`, `src/process.c:1450-1484`) updates only `owner_lock`
//!    without evicting an existing `waiting_thread` or waking any parked waiter.
//!    `release_dying_thread` (`update_processes_for_thread_death`,
//!    `src/process.c:969-989`) clears the dying thread's claims and unlocks its
//!    processes without handing off to or waking any already-parked sibling.

use std::collections::BTreeMap;

/// Typed descriptor identity in the per-fd select wait table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FdKey {
    /// A process descriptor keyed by its `ProcessId` (`u64`).
    Process(u64),
    /// A terminal keyboard input source keyed by its `terminal_id` (`u64`).
    Keyboard(u64),
}

/// Read-lock ownership mirrored per fd (matches `ProcessReadLock`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FdOwnerLock {
    /// Any thread may select on and read this descriptor.
    #[default]
    Unlocked,
    /// Only the thread with this native thread id (`0` for Main) may select on
    /// and read this descriptor.
    Thread(u64),
}

impl FdOwnerLock {
    /// Whether `waiter_id` is admitted by this lock.
    #[inline]
    pub const fn admits(self, waiter_id: u64) -> bool {
        match self {
            Self::Unlocked => true,
            Self::Thread(owner) => owner == waiter_id,
        }
    }
}

/// Which process descriptors a selecting thread wants to monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessSelectInterest {
    /// Pure timer/sleep wait (`sleep-for`): does not claim or wake on process fds.
    None,
    /// Monitors any lock-admitted process fd (`accept-process-output nil`, `sit-for`, `read_char`).
    Any,
    /// Monitors a target process (`accept-process-output PROC`), optionally excluding others.
    Target { target: u64, just_this_one: bool },
}

impl ProcessSelectInterest {
    /// Whether this interest accepts readiness on `process_id`.
    #[inline]
    pub const fn matches(self, process_id: u64) -> bool {
        match self {
            Self::None => false,
            Self::Any => true,
            Self::Target {
                target,
                just_this_one,
            } => !just_this_one || target == process_id,
        }
    }

    /// Whether this interest explicitly targets `process_id`.
    #[inline]
    pub const fn prefers(self, process_id: u64) -> bool {
        matches!(self, Self::Target { target, .. } if target == process_id)
    }

    /// Target process id if this interest explicitly names one.
    #[inline]
    pub const fn target_pid(self) -> Option<u64> {
        match self {
            Self::Target { target, .. } => Some(target),
            Self::None | Self::Any => None,
        }
    }

    /// Target process id iff this is a `just-this-one` wait (`src/process.c:5605-5610`).
    #[inline]
    pub const fn just_this_one_target(self) -> Option<u64> {
        match self {
            Self::Target {
                target,
                just_this_one: true,
            } => Some(target),
            _ => None,
        }
    }
}

/// Complete descriptor interest declared by a thread entering `select`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaiterInterest {
    pub processes: ProcessSelectInterest,
    /// Terminal id whose keyboard input this wait monitors, if any.
    /// `read_char` and `sit-for` supply `Some(term_id)`; `accept-process-output`
    /// and `sleep-for` supply `None`.
    pub keyboard: Option<u64>,
    /// True for `read_char` (`read_kbd < 0`).
    pub is_read_char: bool,
}

impl WaiterInterest {
    /// Pure sleep (`sleep-for`): claims neither process nor keyboard fds.
    pub const fn sleep_only() -> Self {
        Self {
            processes: ProcessSelectInterest::None,
            keyboard: None,
            is_read_char: false,
        }
    }

    /// Whether this wait's active interest accepts readiness on `key`
    /// (`N3`: GNU `src/process.c:5605-5610` only places `wait_proc->infd` in a
    /// `just-this-one` nested wait's select mask, so other fds held by the same
    /// thread must not wake it while the nested wait is active).
    pub fn accepts(&self, key: FdKey) -> bool {
        match key {
            FdKey::Process(pid) => {
                self.processes.matches(pid)
                    && self
                        .processes
                        .just_this_one_target()
                        .is_none_or(|t| t == pid)
            }
            FdKey::Keyboard(term_id) => self.keyboard == Some(term_id),
        }
    }
}

/// One entry in [`FdWaitTable`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FdWaitEntry {
    pub owner_lock: FdOwnerLock,
    /// Native id of the single thread currently selecting on this fd (`0` for Main).
    pub waiting_thread: Option<u64>,
    /// Edge-latched readiness observed when no eligible waiter was parked on this fd.
    /// Cleared as soon as an admitted waiter claims the fd or is woken for it.
    pub ready_pending: bool,
    /// True while the idle scheduler (or claim sieve) has withheld this
    /// level-triggered process fd from the OS poller because no eligible waiter
    /// could consume it yet. Cleared and returned in `rearm_pids` once an
    /// eligible waiter claims or reads the fd.
    pub scheduler_withheld: bool,
}

/// Summary returned to a caller of [`FdWaitTable::claim_for_waiter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimOutcome {
    /// At least one claimed (or `just-this-one`) fd already had latched
    /// `ready_pending == true`, so the caller must wake immediately without blocking.
    pub already_ready: bool,
    /// True iff this waiter now owns `FdKey::Keyboard(term)` (`kbd_is_ours`).
    pub kbd_is_ours: bool,
    /// Number of descriptors claimed by this waiter.
    pub claimed_count: usize,
}

/// Full result of [`FdWaitTable::claim_for_waiter`], including any withheld
/// process fds that must now be re-armed on the OS poller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimResult {
    pub outcome: ClaimOutcome,
    pub rearm_pids: Vec<(u64, u64)>,
}

/// Result of [`FdWaitTable::notify_fd_ready_with`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotifyReadyResult {
    /// Deduplicated waiter id(s) to wake: strictly at most one existing
    /// `waiting_thread` plus any explicit `just-this-one` waiters targeting
    /// this process.
    pub waiters_to_wake: Vec<u64>,
    /// `Some(withhold_seq)` iff this is a live process fd that had NO eligible
    /// parked holder (and no `just-this-one` waiter), so its read interest
    /// should be withheld on the level-triggered OS poller using `withhold_seq`
    /// to order against concurrent re-arms outside `Control.state`.
    pub withhold_seq: Option<u64>,
}

#[inline]
fn kbd_priority(waiter_id: u64, is_read_char: bool) -> bool {
    waiter_id == 0 || is_read_char
}

#[inline]
fn push_unique(vec: &mut Vec<u64>, id: u64) {
    if !vec.contains(&id) {
        vec.push(id);
    }
}

#[inline]
fn push_unique_rearm(vec: &mut Vec<(u64, u64)>, pid: u64, seq: u64) {
    if let Some(slot) = vec.iter_mut().find(|(p, _)| *p == pid) {
        if seq > slot.1 {
            slot.1 = seq;
        }
    } else {
        vec.push((pid, seq));
    }
}

/// Per-fd lock + single-waiter table protecting `Wait::Select` and
/// `Wait::ParallelSelect` from broadcast wake storms, busy-spins, entry leaks,
/// and lost wakeups.
///
/// GNU Emacs parity (`src/process.c:466, 594-692, 5265-5268, 5372`):
/// - `waiting_thread` is a single per-fd thread id (no per-wait frame stack).
/// - Entering a nested `wait_reading_process_output` (`claim_for_waiter`)
///   keeps existing lock-admitted claims while the nested wait is active.
/// - Exiting ANY `wait_reading_process_output` (`release_waiter`), including a
///   nested wait, ONLY clears `waiting_thread = None` and drops `waiter_id`'s
///   registration (exactly as `wait_reading_process_output_unwind` ->
///   `clear_waiting_thread_info` does, `src/process.c:682-692`): it never hands
///   off to or wakes another waiter, while preserving `ready_pending` and
///   `scheduler_withheld` so the next wait that claims the fd consumes the
///   latch and re-arms it on the OS poller.
#[derive(Debug, Default)]
pub struct FdWaitTable {
    entries: BTreeMap<FdKey, FdWaitEntry>,
    registered_waiters: BTreeMap<u64, WaiterInterest>,
    /// Flat per-waiter list of fds currently claimed (`waiting_thread == Some(waiter_id)`).
    waiter_claims: BTreeMap<u64, Vec<FdKey>>,
    /// Waiters registered with `just-this-one = true` per target `ProcessId`.
    /// GNU `src/process.c:5605-5610` `FD_SET`s `wait_proc->infd` regardless of
    /// `waiting_thread`, so these waiters bypass single-holder exclusion without
    /// evicting an existing `waiting_thread`.
    just_this_one_waiters: BTreeMap<u64, Vec<u64>>,
    /// All waiters explicitly targeting a `ProcessId` (`just_this_one` true or
    /// false), woken when another thread advances `nbytes_read` on that process
    /// (GNU `src/process.c:5868-5870, 6190-6192`).
    target_waiters: BTreeMap<u64, Vec<u64>>,
    /// Per-iteration process select mask (`waiter_id -> Vec<ProcessId>`),
    /// mirroring GNU `compute_input_wait_mask`'s `fd_set Available`
    /// (`src/process.c:594-605, 5966-5974`).
    ///
    /// Distinct from wait-lifetime `waiter_claims`:
    /// - During an in-flight select (R1B2), `set-process-thread` changes
    ///   `owner_lock` without mutating `active_select_mask`, so the in-flight
    ///   wait still wakes and reads the process without re-checking `owner_lock`.
    /// - On the next iteration's `claim_for_waiter` (B2 `#22524`),
    ///   `active_select_mask` is recomputed checking `owner_lock` first, dropping
    ///   lock-excluded processes from the new iteration's mask while keeping
    ///   `waiting_thread` set in `waiter_claims` until `release_waiter` so other
    ///   threads stay excluded until this wait exits.
    active_select_mask: BTreeMap<u64, Vec<u64>>,
    /// Monotonic sequence stamped on every `scheduler_withheld` transition
    /// (withhold or re-arm) while holding `Control.state`, so the leaf-locked
    /// `SchedulerWithholdTable` discards any out-of-order stale withhold/rearm
    /// applied after `Control.state` is unlocked.
    withhold_seq: u64,
    /// Negative-control fault injection (test/Loom only): disables latching
    /// `ready_pending` in `notify_fd_ready` so Loom models can prove directly on
    /// the production table that the latch is load-bearing.
    #[cfg(test)]
    disable_ready_latch: bool,
    /// Negative-control fault injection (test/Loom only): re-enables the r9 R1
    /// unclaimed-fd handoff inside `notify_fd_ready_with` so Loom Model 11's
    /// ordering-dependent negative control proves directly on the production
    /// table that readiness arriving in the window between W1's clear and W1's
    /// outer re-claim falsely wakes already-parked sibling W2.
    #[cfg(test)]
    enable_unclaimed_notify_handoff: bool,
    /// Negative-control fault injection (test/Loom only): re-enables the r10 B2
    /// bug where `waiter_active_select_accepts` and `read_admission` consult
    /// wait-lifetime `waiter_claims` instead of per-iteration `active_select_mask`,
    /// so Loom Model 12's negative control proves directly on the production
    /// table that a stale wait-lifetime claim admits and wakes W1 in iteration 2
    /// after `set-process-thread` moved the lock (`#22572` N-c).
    #[cfg(test)]
    use_waiter_claims_for_select_mask: bool,
}

impl FdWaitTable {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn next_withhold_seq(&mut self) -> u64 {
        debug_assert!(
            self.withhold_seq < u64::MAX,
            "FdWaitTable::withhold_seq saturated u64::MAX"
        );
        self.withhold_seq = self.withhold_seq.saturating_add(1);
        self.withhold_seq
    }

    /// Test/Loom-only negative-control switch mutating the production table to
    /// disable `ready_pending` latching.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_disable_ready_latch_for_negative_control(&mut self, disable: bool) {
        self.disable_ready_latch = disable;
    }

    /// Test/Loom-only negative-control switch mutating the production table to
    /// re-enable the r9 R1 unclaimed-fd handoff inside `notify_fd_ready_with`.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_enable_unclaimed_notify_handoff_for_negative_control(&mut self, enable: bool) {
        self.enable_unclaimed_notify_handoff = enable;
    }

    /// Test/Loom-only negative-control switch mutating the production table to
    /// re-enable the r10 B2 bug (consulting wait-lifetime `waiter_claims`
    /// instead of per-iteration `active_select_mask`).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_use_waiter_claims_for_select_mask_for_negative_control(&mut self, enable: bool) {
        self.use_waiter_claims_for_select_mask = enable;
    }

    /// Inspect the raw entry for `key` (diagnostics and tests).
    #[allow(dead_code)]
    pub fn entry(&self, key: FdKey) -> Option<FdWaitEntry> {
        self.entries.get(&key).copied()
    }

    /// Number of live process entries currently tracked in the table.
    #[allow(dead_code)]
    pub fn process_entry_count(&self) -> usize {
        self.entries
            .keys()
            .filter(|k| matches!(k, FdKey::Process(_)))
            .count()
    }

    /// Whether `waiter_id` is currently registered as an active select waiter.
    pub fn is_waiter_registered(&self, waiter_id: u64) -> bool {
        self.registered_waiters.contains_key(&waiter_id)
    }

    /// All currently registered select waiter ids (used by `SelectWakeActivity::Fallback`
    /// degraded/closure recovery so no registered waiter sleeps until its
    /// ~365-day fallback deadline).
    pub fn registered_waiter_ids(&self) -> Vec<u64> {
        self.registered_waiters.keys().copied().collect()
    }

    /// The thread currently holding `FdKey::Keyboard(terminal_id)`, if any.
    pub fn keyboard_waiting_thread(&self, terminal_id: u64) -> Option<u64> {
        self.entries
            .get(&FdKey::Keyboard(terminal_id))
            .and_then(|entry| entry.waiting_thread)
    }

    /// GNU `kbd_is_ours()` (`src/process.c:697-708`): true iff `waiter_id`
    /// currently holds `FdKey::Keyboard(terminal_id)`.
    pub fn kbd_is_owned_by(&self, waiter_id: u64, terminal_id: u64) -> bool {
        self.keyboard_waiting_thread(terminal_id) == Some(waiter_id)
    }

    /// True iff ANOTHER thread currently holds `FdKey::Keyboard(terminal_id)`.
    #[allow(dead_code)]
    pub fn kbd_is_held_by_other(&self, waiter_id: u64, terminal_id: u64) -> bool {
        matches!(
            self.keyboard_waiting_thread(terminal_id),
            Some(holder) if holder != waiter_id
        )
    }

    /// Whether `waiter_id`'s current in-flight select mask includes `key`.
    /// For process fds, checks per-iteration `active_select_mask` (GNU
    /// `Available`, `src/process.c:594-605, 5966-5974`). For keyboard fds,
    /// checks `registered_waiters`.
    fn waiter_active_select_accepts(&self, waiter_id: u64, key: FdKey) -> bool {
        match key {
            FdKey::Process(pid) => {
                #[cfg(test)]
                if self.use_waiter_claims_for_select_mask {
                    return self
                        .waiter_claims
                        .get(&waiter_id)
                        .is_some_and(|keys| keys.contains(&FdKey::Process(pid)));
                }
                self.active_select_mask
                    .get(&waiter_id)
                    .is_some_and(|pids| pids.contains(&pid))
            }
            FdKey::Keyboard(_) => self
                .registered_waiters
                .get(&waiter_id)
                .is_some_and(|interest| interest.accepts(key)),
        }
    }

    /// Single-lock read-admission check combining GNU `compute_input_wait_mask`
    /// (`src/process.c:594-605`), in-flight select mask bypass (R1B2 + B2,
    /// `src/process.c:5966-5974`), and `just-this-one` (`src/process.c:5605-5610`).
    ///
    /// Admits `process_id` ahead of `lock_excluding_owner` ONLY when `process_id`
    /// is in `reader`'s active in-flight select mask (`active_select_mask`), NOT
    /// merely in wait-lifetime `waiter_claims` after a subsequent loop iteration
    /// dropped it due to `set-process-thread` (B2 `#22524`).
    pub fn read_admission(
        &self,
        reader: u64,
        process_id: u64,
        just_this_one_target: Option<u64>,
        lock_excluding_owner: Option<u64>,
    ) -> Result<(), u64> {
        #[cfg(test)]
        if self.use_waiter_claims_for_select_mask
            && self
                .waiter_claims
                .get(&reader)
                .is_some_and(|keys| keys.contains(&FdKey::Process(process_id)))
        {
            return Ok(());
        }
        if self
            .active_select_mask
            .get(&reader)
            .is_some_and(|pids| pids.contains(&process_id))
        {
            return Ok(());
        }
        if let Some(lock_owner) = lock_excluding_owner {
            return Err(lock_owner);
        }
        if just_this_one_target == Some(process_id) {
            return Ok(());
        }
        if let Some(claim_holder) = self.process_claimed_by_other(reader, process_id) {
            return Err(claim_holder);
        }
        Ok(())
    }

    /// Return `Some(holder)` iff `holder` currently owns `FdKey::Process(process_id)`,
    /// is parked in select (`is_parked_in_select(holder)`), AND `process_id` is in
    /// `holder`'s active in-flight select mask. Used by `sieve_admitted_readiness`
    /// so sieving never wakes a thread that did not include `process_id` in its
    /// current select mask (R1A/R1B1/R1C/B2).
    pub fn parked_claim_holder_for_process(
        &self,
        process_id: u64,
        mut is_parked_in_select: impl FnMut(u64) -> bool,
    ) -> Option<u64> {
        let key = FdKey::Process(process_id);
        let holder = self.entries.get(&key).and_then(|e| e.waiting_thread)?;
        (is_parked_in_select(holder) && self.waiter_active_select_accepts(holder, key))
            .then_some(holder)
    }

    /// Return all parked waiters explicitly targeting any process (`target_waiters`),
    /// used when `SIGCHLD` / child-status activity arrives so a worker blocked in
    /// `(accept-process-output p timeout)` wakes immediately on stop/continue/exit
    /// (GNU `child_signal_read_fd` is in every thread's mask, `src/process.c:5629-5636`).
    pub fn parked_target_waiter_ids(
        &self,
        mut is_parked_in_select: impl FnMut(u64) -> bool,
    ) -> Vec<u64> {
        let mut waiters = Vec::new();
        for list in self.target_waiters.values() {
            for &w in list {
                if is_parked_in_select(w) {
                    push_unique(&mut waiters, w);
                }
            }
        }
        waiters
    }

    /// GNU `compute_input_wait_mask` (`src/process.c:599-605`): returns
    /// `Some(holder)` iff ANOTHER thread (`holder != reader`) currently holds
    /// `waiting_thread` on `FdKey::Process(process_id)`.
    pub fn process_claimed_by_other(&self, reader: u64, process_id: u64) -> Option<u64> {
        self.entries
            .get(&FdKey::Process(process_id))
            .and_then(|entry| entry.waiting_thread)
            .filter(|&holder| holder != reader)
    }

    /// Synchronize a live process's read lock into the table without evicting
    /// an existing `waiting_thread` claim or waking anyone (attested GNU 31.1
    /// `set_proc_thread`, `src/process.c:1450-1484`).
    pub fn sync_process_lock(&mut self, process_id: u64, lock: FdOwnerLock) {
        let key = FdKey::Process(process_id);
        let entry = self.entries.entry(key).or_default();
        entry.owner_lock = lock;
    }

    /// Clear latched `ready_pending` after a thread directly drained `key`.
    pub fn clear_ready_pending(&mut self, key: FdKey) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.ready_pending = false;
        }
    }

    /// Clear latched `ready_pending` for a batch of process ids under one lock.
    pub fn clear_ready_pending_batch(&mut self, process_ids: &[u64]) {
        for &pid in process_ids {
            if let Some(entry) = self.entries.get_mut(&FdKey::Process(pid)) {
                entry.ready_pending = false;
            }
        }
    }

    /// Mark `process_id` as withheld on the OS poller (e.g. when a non-claiming
    /// wait sieves out readiness for another waiter's claim). Returns
    /// `Some(withhold_seq)` for ordered poller application outside `Control.state`.
    ///
    /// Note (N2): latching `ready_pending = true` here ensures that if the
    /// current holder exits its wait without draining `process_id`,
    /// `release_waiter` clears `waiting_thread = None` while preserving the
    /// latch so the next wait that claims `process_id` observes `already_ready`
    /// and re-arms the fd immediately. If the holder already drained
    /// `process_id` before this mark landed, the next claim observes at most
    /// one bounded `already_ready` empty non-blocking poll pass and re-parks
    /// cleanly (harmless, zero spin, zero lost wakeup).
    pub fn mark_process_withheld(&mut self, process_id: u64) -> Option<u64> {
        let has = self.entries.contains_key(&FdKey::Process(process_id));
        if !has {
            return None;
        }
        let seq = self.next_withhold_seq();
        if let Some(entry) = self.entries.get_mut(&FdKey::Process(process_id)) {
            entry.scheduler_withheld = true;
            entry.ready_pending = true;
        }
        Some(seq)
    }

    /// Collect and clear `scheduler_withheld` for every process admitted by
    /// `reader` and not claimed by another thread (called before `reader` runs
    /// its own poll / resumed select decode).
    pub fn take_scheduler_withheld_for_reader(&mut self, reader: u64) -> Vec<(u64, u64)> {
        let mut pids = Vec::new();
        for (&key, entry) in &mut self.entries {
            let FdKey::Process(pid) = key else {
                continue;
            };
            if !entry.scheduler_withheld {
                continue;
            }
            let claimed_by_other = matches!(entry.waiting_thread, Some(h) if h != reader);
            let is_jto = self
                .just_this_one_waiters
                .get(&pid)
                .is_some_and(|w| w.contains(&reader));
            if entry.owner_lock.admits(reader) && (!claimed_by_other || is_jto) {
                entry.scheduler_withheld = false;
                pids.push(pid);
            }
        }
        let mut rearm = Vec::with_capacity(pids.len());
        for pid in pids {
            let seq = self.next_withhold_seq();
            rearm.push((pid, seq));
        }
        rearm
    }

    /// Collect the process ids in `reader`'s active in-flight select mask and
    /// clear `scheduler_withheld` ONLY for those masked fds (called right after
    /// a Green `SelectTurn::Switched` resume, before zero-time event decoding,
    /// matching attested GNU Emacs 31.1 R1B1 / R1B2 / R1C / B2,
    /// `src/process.c:5605-5625, 5964-6005`):
    /// - `jto_target == Some(pid)` -> mask is ONLY `[pid]` (GNU `just_this_one`).
    /// - `jto_target == None` -> mask is ONLY the process fds admitted into
    ///   `reader`'s current iteration (`active_select_mask`).
    pub fn take_scheduler_withheld_for_select_mask(
        &mut self,
        reader: u64,
        jto_target: Option<u64>,
    ) -> (Vec<u64>, Vec<(u64, u64)>) {
        let mask_pids: Vec<u64> = if let Some(pid) = jto_target {
            vec![pid]
        } else {
            self.active_select_mask
                .get(&reader)
                .into_iter()
                .flat_map(|pids| pids.iter().copied())
                .filter(|&pid| self.entries.contains_key(&FdKey::Process(pid)))
                .collect()
        };
        let mut rearm = Vec::new();
        for &pid in &mask_pids {
            let key = FdKey::Process(pid);
            if let Some(entry) = self.entries.get_mut(&key)
                && entry.scheduler_withheld
            {
                entry.scheduler_withheld = false;
                let seq = self.next_withhold_seq();
                rearm.push((pid, seq));
            }
        }
        (mask_pids, rearm)
    }

    /// Remove a deactivated/deleted/reaped process from the table (GNU
    /// `deactivate_process`, `src/process.c:4837-4838`).
    pub fn remove_process(&mut self, process_id: u64) {
        let key = FdKey::Process(process_id);
        if let Some(entry) = self.entries.remove(&key)
            && let Some(waiter) = entry.waiting_thread
        {
            self.remove_claim_from_waiter(waiter, key);
        }
        for mask in self.active_select_mask.values_mut() {
            mask.retain(|&pid| pid != process_id);
        }
        self.just_this_one_waiters.remove(&process_id);
        self.target_waiters.remove(&process_id);
    }

    fn unregister_interest_indexes(&mut self, waiter_id: u64, interest: WaiterInterest) {
        if let Some(target_pid) = interest.processes.target_pid()
            && let Some(list) = self.target_waiters.get_mut(&target_pid)
        {
            list.retain(|&w| w != waiter_id);
            if list.is_empty() {
                self.target_waiters.remove(&target_pid);
            }
        }
        if let Some(target_pid) = interest.processes.just_this_one_target()
            && let Some(list) = self.just_this_one_waiters.get_mut(&target_pid)
        {
            list.retain(|&w| w != waiter_id);
            if list.is_empty() {
                self.just_this_one_waiters.remove(&target_pid);
            }
        }
    }

    fn register_interest_indexes(&mut self, waiter_id: u64, interest: WaiterInterest) {
        self.registered_waiters.insert(waiter_id, interest);
        if let Some(target_pid) = interest.processes.target_pid() {
            let waiters = self.target_waiters.entry(target_pid).or_default();
            push_unique(waiters, waiter_id);
        }
        if let Some(target_pid) = interest.processes.just_this_one_target() {
            let jto = self.just_this_one_waiters.entry(target_pid).or_default();
            push_unique(jto, waiter_id);
        }
    }

    fn waiter_holds_claim(&self, waiter_id: u64, key: FdKey) -> bool {
        self.waiter_claims
            .get(&waiter_id)
            .is_some_and(|keys| keys.contains(&key))
    }

    fn waiter_total_claims(&self, waiter_id: u64) -> usize {
        self.waiter_claims.get(&waiter_id).map_or(0, Vec::len)
    }

    /// Claim all currently eligible, unclaimed fds matching `interest` for
    /// `waiter_id` (claim-before-poll step 1, matching GNU
    /// `compute_input_wait_mask`, `src/process.c:588-657`).
    ///
    /// Replaces `waiter_id`'s active target/JTO interest registrations while
    /// keeping every existing `waiting_thread` claim held by `waiter_id` across
    /// nested waits regardless of the new `interest` (GNU never clears
    /// `waiting_thread` on nested entry; all claims clear on wait exit via
    /// `clear_waiting_thread_info`, `src/process.c:682-692`). Never transfers
    /// `waiting_thread` to or wakes any third-party waiter.
    pub fn claim_for_waiter(
        &mut self,
        waiter_id: u64,
        interest: WaiterInterest,
        live_processes: &[(u64, FdOwnerLock)],
    ) -> ClaimResult {
        let mut rearm_pids = Vec::new();
        if let Some(prev_interest) = self.registered_waiters.remove(&waiter_id) {
            self.unregister_interest_indexes(waiter_id, prev_interest);
        }

        // Sync any caller-supplied live process locks before evaluating claims.
        for &(pid, lock) in live_processes {
            self.sync_process_lock(pid, lock);
        }

        self.register_interest_indexes(waiter_id, interest);

        // Prune any stale entries from `waiter_claims` (e.g. removed processes
        // or a keyboard fd preempted by Main/`read_char`), keeping every
        // `waiting_thread == Some(waiter_id)` claim intact across nested waits.
        if let Some(keys) = self.waiter_claims.get_mut(&waiter_id) {
            keys.retain(|&key| {
                self.entries
                    .get(&key)
                    .is_some_and(|entry| entry.waiting_thread == Some(waiter_id))
            });
            if keys.is_empty() {
                self.waiter_claims.remove(&waiter_id);
            }
        }
        let mut already_ready = false;
        let mut kbd_is_ours = false;

        // 1. Keyboard fd arbitration (`FdKey::Keyboard(term_id)`).
        //    Main (`waiter_id == 0`) or a `read_char` waiter always preempts a
        //    non-Main `sit-for` holder so background `sit-for` loops never hide
        //    or delay Main's keyboard input.
        if let Some(term_id) = interest.keyboard {
            let key = FdKey::Keyboard(term_id);
            let current_holder = self.entries.get(&key).and_then(|e| e.waiting_thread);
            let preempt_holder = match current_holder {
                None => None,
                Some(h) if h == waiter_id => None,
                Some(h) => {
                    let incoming_prio = kbd_priority(waiter_id, interest.is_read_char);
                    let holder_prio = self
                        .registered_waiters
                        .get(&h)
                        .is_some_and(|hi| kbd_priority(h, hi.is_read_char));
                    if incoming_prio && !holder_prio {
                        Some(h)
                    } else {
                        None
                    }
                }
            };
            if let Some(old_holder) = preempt_holder {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.waiting_thread = None;
                }
                self.remove_claim_from_waiter(old_holder, key);
            }
            let mut newly_claimed_kbd = false;
            {
                let entry = self.entries.entry(key).or_default();
                entry.owner_lock = FdOwnerLock::Unlocked;
                if entry.waiting_thread.is_none() || entry.waiting_thread == Some(waiter_id) {
                    entry.waiting_thread = Some(waiter_id);
                    newly_claimed_kbd = true;
                    kbd_is_ours = true;
                    if entry.ready_pending {
                        entry.ready_pending = false;
                        already_ready = true;
                    }
                }
            }
            if newly_claimed_kbd {
                self.add_claim_to_waiter(waiter_id, key);
            }
        }

        // 2. Process fd claims (`FdKey::Process(pid)`) and per-iteration
        //    `active_select_mask` (GNU `compute_input_wait_mask`,
        //    `src/process.c:588-608, 5605-5610`).
        let mut active_mask = Vec::new();
        match interest.processes {
            ProcessSelectInterest::None => {}
            ProcessSelectInterest::Target {
                target,
                just_this_one: true,
            } => {
                // GNU `src/process.c:5605-5610`: `just_wait_proc` `FD_SET`s
                // `wait_proc->infd` regardless of `waiting_thread` and without
                // disturbing another thread's `waiting_thread` claim.
                if let Some(entry) = self.entries.get_mut(&FdKey::Process(target)) {
                    if entry.owner_lock.admits(waiter_id) {
                        active_mask.push(target);
                        if entry.ready_pending {
                            entry.ready_pending = false;
                            already_ready = true;
                        }
                        if entry.scheduler_withheld {
                            entry.scheduler_withheld = false;
                            let seq = self.next_withhold_seq();
                            push_unique_rearm(&mut rearm_pids, target, seq);
                        }
                    }
                }
            }
            ProcessSelectInterest::Any
            | ProcessSelectInterest::Target {
                just_this_one: false,
                ..
            } => {
                let mut newly_claimed = Vec::new();
                for (&key, entry) in &mut self.entries {
                    let FdKey::Process(pid) = key else {
                        continue;
                    };
                    if !interest.processes.matches(pid) {
                        continue;
                    }
                    // GNU `src/process.c:594-598`: check `p->thread` BEFORE
                    // `waiting_thread`. A process previously claimed by
                    // `waiter_id` whose lock moved away drops out of this
                    // iteration's `active_select_mask` while keeping
                    // `waiting_thread == Some(waiter_id)` until `release_waiter`.
                    if !entry.owner_lock.admits(waiter_id) {
                        continue;
                    }
                    if entry.waiting_thread.is_none() || entry.waiting_thread == Some(waiter_id) {
                        entry.waiting_thread = Some(waiter_id);
                        newly_claimed.push(key);
                        active_mask.push(pid);
                        if entry.ready_pending {
                            entry.ready_pending = false;
                            already_ready = true;
                        }
                        if entry.scheduler_withheld {
                            entry.scheduler_withheld = false;
                            let seq = self.withhold_seq.saturating_add(1);
                            debug_assert!(
                                self.withhold_seq < u64::MAX,
                                "FdWaitTable::withhold_seq saturated u64::MAX"
                            );
                            self.withhold_seq = seq;
                            push_unique_rearm(&mut rearm_pids, pid, seq);
                        }
                    }
                }
                for key in newly_claimed {
                    self.add_claim_to_waiter(waiter_id, key);
                }
            }
        }
        if active_mask.is_empty() {
            self.active_select_mask.remove(&waiter_id);
        } else {
            self.active_select_mask.insert(waiter_id, active_mask);
        }

        let claimed_count = self.waiter_total_claims(waiter_id);

        ClaimResult {
            outcome: ClaimOutcome {
                already_ready,
                kbd_is_ours,
                claimed_count,
            },
            rearm_pids,
        }
    }

    /// Consume any latched `ready_pending` on an fd in `waiter_id`'s active
    /// in-flight select mask (plus keyboard claims accepted by `interest`),
    /// called under the same `Control.state` lock that installs `Wait::Select`
    /// in `Control::transfer` (`#22272` LOW-A).
    pub fn consume_latched_ready_for_waiter(&mut self, waiter_id: u64) -> (bool, Vec<(u64, u64)>) {
        let Some(interest) = self.registered_waiters.get(&waiter_id).copied() else {
            return (false, Vec::new());
        };
        let mut keys: Vec<FdKey> = self
            .active_select_mask
            .get(&waiter_id)
            .into_iter()
            .flat_map(|pids| pids.iter().copied().map(FdKey::Process))
            .collect();
        if let Some(claims) = self.waiter_claims.get(&waiter_id) {
            for &key in claims {
                if matches!(key, FdKey::Keyboard(_)) && interest.accepts(key) {
                    keys.push(key);
                }
            }
        }
        let mut already_ready = false;
        let mut rearm_pids = Vec::new();
        for key in keys {
            let (is_ready, was_withheld) = match self.entries.get_mut(&key) {
                Some(entry) => {
                    let r = entry.ready_pending;
                    let w = entry.scheduler_withheld;
                    if r {
                        entry.ready_pending = false;
                    }
                    if r && w {
                        entry.scheduler_withheld = false;
                    }
                    (r, r && w)
                }
                None => (false, false),
            };
            if is_ready {
                already_ready = true;
            }
            if was_withheld && let FdKey::Process(pid) = key {
                let seq = self.next_withhold_seq();
                push_unique_rearm(&mut rearm_pids, pid, seq);
            }
        }
        (already_ready, rearm_pids)
    }

    /// Record readiness on `key` assuming every registered waiter is currently
    /// parked in a select wait (test-only convenience wrapper around
    /// [`Self::notify_fd_ready_with`], `#22272` NIT-B).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn notify_fd_ready(&mut self, key: FdKey) -> NotifyReadyResult {
        self.notify_fd_ready_with(key, |_| true)
    }

    /// Record readiness on `key` using the single GNU wake rule (`N3`,
    /// `LOW-1`, `LOW-2`, `R1` `#22418`, attested on GNU Emacs 31.1):
    ///
    /// - Never creates an entry for an unknown/deactivated `FdKey::Process(pid)`.
    /// - Wakes `waiting_thread` (plus any parked explicit `just-this-one`
    ///   waiter targeting that exact process) ONLY when `waiting_thread` is
    ///   already set by that thread's own `claim_for_waiter`,
    ///   `is_parked_in_select(holder)` is `true`, AND `holder`'s registered
    ///   interest accepts `key`. Does NOT evict an already-claimed `holder` if
    ///   `owner_lock` changed after `holder` entered select (attested R1B2).
    /// - When `waiting_thread` is `None` (unclaimed), NEVER hands off `key` to
    ///   or wakes an already-parked sibling (attested R1A: that sibling's GNU
    ///   `pselect` mask excluded `key`); instead latches `ready_pending = true`
    ///   and (for process fds) withholds `key` on the OS poller until the next
    ///   wait claims it.
    pub fn notify_fd_ready_with(
        &mut self,
        key: FdKey,
        mut is_parked_in_select: impl FnMut(u64) -> bool,
    ) -> NotifyReadyResult {
        // Ruling 1 & 7: never resurrect or leak entries for unknown/removed processes.
        if matches!(key, FdKey::Process(_)) && !self.entries.contains_key(&key) {
            return NotifyReadyResult::default();
        }

        let mut waiters_to_wake = Vec::new();
        let holder = self.entries.entry(key).or_default().waiting_thread;
        if let Some(holder) = holder {
            if is_parked_in_select(holder) && self.waiter_active_select_accepts(holder, key) {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.ready_pending = false;
                }
                waiters_to_wake.push(holder);
            }
            // Otherwise (N3 + LOW-1 + LOW-2 + B2): `holder` still owns this fd
            // from an enclosing wait or earlier iteration while either its
            // active select mask excludes `key` (nested JTO or lock change on a
            // later iteration) or it is not parked in select. Keep `holder`'s
            // claim intact, do NOT wake `holder` or any sibling, and fall
            // through to latch + withhold.
        } else {
            // R1 (`#22418`, attested GNU 31.1): an unclaimed fd NEVER hands off
            // to or wakes an already-parked sibling. Under `#[cfg(test)]` ONLY,
            // Loom Model 11's negative control may re-enable the r9 R1 bug to
            // prove interleaving-sensitive detection directly on the production
            // table.
            #[cfg(test)]
            if self.enable_unclaimed_notify_handoff {
                let lock = self
                    .entries
                    .get(&key)
                    .map(|entry| entry.owner_lock)
                    .unwrap_or(FdOwnerLock::Unlocked);
                if let Some(eligible) = self.pick_single_eligible_waiter_filtered(
                    key,
                    lock,
                    None,
                    &mut is_parked_in_select,
                ) {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.waiting_thread = Some(eligible);
                        entry.ready_pending = false;
                    }
                    self.add_claim_to_waiter(eligible, key);
                    waiters_to_wake.push(eligible);
                }
            }
        }

        // Ruling 3: also wake any parked explicit `just-this-one` waiters
        // targeting this process (GNU `src/process.c:5605-5610`).
        if let FdKey::Process(pid) = key {
            let lock = self
                .entries
                .get(&key)
                .map(|e| e.owner_lock)
                .unwrap_or(FdOwnerLock::Unlocked);
            if let Some(jto_list) = self.just_this_one_waiters.get(&pid) {
                for &w in jto_list {
                    if lock.admits(w) && is_parked_in_select(w) {
                        push_unique(&mut waiters_to_wake, w);
                    }
                }
            }
            if !waiters_to_wake.is_empty()
                && let Some(entry) = self.entries.get_mut(&key)
            {
                entry.ready_pending = false;
            }
        }

        if !waiters_to_wake.is_empty() {
            return NotifyReadyResult {
                waiters_to_wake,
                withhold_seq: None,
            };
        }

        // No eligible parked holder: latch `ready_pending` (unless disabled by
        // the Loom negative-control fault injector) and tell the idle scheduler
        // to withhold this level-triggered process fd from the OS poller until
        // an eligible waiter enters a new wait and claims or reads it.
        let latch_enabled = {
            #[cfg(test)]
            {
                !self.disable_ready_latch
            }
            #[cfg(not(test))]
            {
                true
            }
        };
        let mut withhold_seq = None;
        if let Some(entry) = self.entries.get_mut(&key) {
            if latch_enabled {
                entry.ready_pending = true;
            }
            if matches!(key, FdKey::Process(_)) {
                entry.scheduler_withheld = true;
                let seq = self.withhold_seq.saturating_add(1);
                self.withhold_seq = seq;
                withhold_seq = Some(seq);
            }
        }
        NotifyReadyResult {
            waiters_to_wake,
            withhold_seq,
        }
    }

    /// Wake any waiter explicitly targeting `process_id` when another thread
    /// (`reader`) read bytes from `process_id` (GNU `src/process.c:5868-5870,
    /// 6190-6192`: `wait_proc->nbytes_read != prev_wait_proc_nbytes_read`).
    pub fn notify_target_bytes_read(&mut self, process_id: u64, reader: u64) -> Vec<u64> {
        let Some(waiters) = self.target_waiters.get(&process_id) else {
            return Vec::new();
        };
        waiters.iter().copied().filter(|&w| w != reader).collect()
    }

    /// Notify keyboard readiness across all terminals that have a keyboard
    /// entry, waking ONLY the existing `waiting_thread` holder (never handing
    /// off an unclaimed keyboard fd to a parked sibling, R1). Returns
    /// `(to_wake, absorbed_by_keyboard_entry)` so callers do not spuriously
    /// fall back to waking unrelated process waiters when a keyboard holder or
    /// keyboard waiter is registered on that terminal (`NIT-5`).
    pub fn notify_keyboard_ready_with(
        &mut self,
        mut is_parked_in_select: impl FnMut(u64) -> bool,
    ) -> (Vec<u64>, bool) {
        let kbd_keys: Vec<FdKey> = self
            .entries
            .keys()
            .copied()
            .filter(|k| matches!(k, FdKey::Keyboard(_)))
            .collect();
        let mut to_wake = Vec::new();
        let mut absorbed = false;
        for key in kbd_keys {
            let FdKey::Keyboard(term_id) = key else {
                continue;
            };
            let had_holder_or_kbd_waiter = self
                .entries
                .get(&key)
                .is_some_and(|e| e.waiting_thread.is_some())
                || self
                    .registered_waiters
                    .values()
                    .any(|interest| interest.keyboard == Some(term_id));
            let res = self.notify_fd_ready_with(key, &mut is_parked_in_select);
            if had_holder_or_kbd_waiter || !res.waiters_to_wake.is_empty() {
                absorbed = true;
            }
            for w in res.waiters_to_wake {
                push_unique(&mut to_wake, w);
            }
        }
        (to_wake, absorbed)
    }

    /// Notify a generic non-keyboard host notification (e.g. async DNS or
    /// status wakeup) when no keyboard waiter is registered: wakes strictly
    /// ONE eligible parked process waiter, never waking `sleep-for`-only waiters.
    pub fn notify_single_process_waiter_with(
        &self,
        mut is_parked_in_select: impl FnMut(u64) -> bool,
    ) -> Option<u64> {
        self.registered_waiters
            .iter()
            .find_map(|(&waiter_id, interest)| {
                (interest.processes != ProcessSelectInterest::None
                    && is_parked_in_select(waiter_id))
                .then_some(waiter_id)
            })
    }

    /// Update `process_id`'s read lock (`set-process-thread`), matching
    /// attested GNU Emacs 31.1 `set_proc_thread` (`src/process.c:1450-1484`,
    /// R1B1 + R1B2):
    ///
    /// - Never creates an entry for an unknown/deleted process (`R1` no-leak).
    /// - Writes ONLY `entry.owner_lock = new_lock`.
    /// - Does NOT evict an existing `waiting_thread` holder (attested R1B2).
    /// - Does NOT hand off to or wake any already-parked waiter (attested R1B1).
    /// - Preserves `ready_pending` and `scheduler_withheld` untouched so the
    ///   next wait that enters select and claims `process_id` consumes the
    ///   latch and re-arms the fd cleanly.
    pub fn set_process_lock(&mut self, process_id: u64, new_lock: FdOwnerLock) {
        if let Some(entry) = self.entries.get_mut(&FdKey::Process(process_id)) {
            entry.owner_lock = new_lock;
        }
    }

    /// Release ALL descriptor claims and interest registrations held by
    /// `waiter_id`, matching GNU Emacs's `wait_reading_process_output_unwind`
    /// -> `clear_waiting_thread_info()` (`src/process.c:5265-5268, 5372,
    /// 682-692`, attested on GNU Emacs 31.1 `a360712c9d272d950d8d8255ef74570f7e90b7d9`).
    ///
    /// Called on the exit (normal return or unwind) of EVERY
    /// `wait_reading_process_output`-equivalent wait — including nested waits
    /// inside a process filter. Only clears `waiting_thread = None` and drops
    /// `waiter_id`'s registration; never hands off to or wakes any other waiter,
    /// and preserves `ready_pending` + `scheduler_withheld` untouched so the
    /// next wait that claims an unclaimed admitted fd (such as an enclosing
    /// outer wait's next loop iteration) consumes the latch and re-arms it on
    /// the OS poller without busy-spin.
    pub fn release_waiter(&mut self, waiter_id: u64) {
        if let Some(interest) = self.registered_waiters.remove(&waiter_id) {
            self.unregister_interest_indexes(waiter_id, interest);
        }
        self.active_select_mask.remove(&waiter_id);
        let claimed = self.waiter_claims.remove(&waiter_id).unwrap_or_default();

        for key in claimed {
            if let Some(entry) = self.entries.get_mut(&key)
                && entry.waiting_thread == Some(waiter_id)
            {
                entry.waiting_thread = None;
            }
        }
    }

    /// Release all descriptor claims AND ownership locks held by a dying thread,
    /// matching attested GNU Emacs 31.1 `update_processes_for_thread_death`
    /// (`src/process.c:969-989`, R1C):
    ///
    /// - Clears `dying_id`'s `waiting_thread` claims and registration.
    /// - Unlocks every live process owned by `dying_id` (plus any live entry
    ///   listed in `unlocked_processes`) to `FdOwnerLock::Unlocked`.
    /// - Does NOT hand off to or wake any already-parked sibling, preserving
    ///   `ready_pending` and `scheduler_withheld` untouched until the next wait
    ///   claims the unlocked process.
    pub fn release_dying_thread(&mut self, dying_id: u64, unlocked_processes: &[u64]) {
        self.release_waiter(dying_id);

        for (&key, entry) in &mut self.entries {
            if matches!(key, FdKey::Process(_)) && entry.owner_lock == FdOwnerLock::Thread(dying_id)
            {
                entry.owner_lock = FdOwnerLock::Unlocked;
            }
        }
        for &pid in unlocked_processes {
            self.set_process_lock(pid, FdOwnerLock::Unlocked);
        }
    }

    #[cfg(test)]
    fn pick_single_eligible_waiter_filtered(
        &self,
        key: FdKey,
        lock: FdOwnerLock,
        exclude: Option<u64>,
        mut is_eligible: impl FnMut(u64) -> bool,
    ) -> Option<u64> {
        match key {
            FdKey::Process(pid) => match lock {
                FdOwnerLock::Thread(owner) => {
                    if exclude == Some(owner) || !is_eligible(owner) {
                        return None;
                    }
                    let interest = self.registered_waiters.get(&owner)?;
                    // `just-this-one` waiters are tracked in `just_this_one_waiters`
                    // rather than taking single-holder `waiting_thread`.
                    (interest.processes.just_this_one_target().is_none()
                        && interest.processes.matches(pid))
                    .then_some(owner)
                }
                FdOwnerLock::Unlocked => {
                    let mut fallback: Option<u64> = None;
                    for (&waiter_id, interest) in &self.registered_waiters {
                        if exclude == Some(waiter_id)
                            || interest.processes.just_this_one_target().is_some()
                            || !interest.processes.matches(pid)
                            || !is_eligible(waiter_id)
                        {
                            continue;
                        }
                        if interest.processes.prefers(pid) {
                            return Some(waiter_id);
                        }
                        if fallback.is_none() {
                            fallback = Some(waiter_id);
                        }
                    }
                    fallback
                }
            },
            FdKey::Keyboard(term_id) => {
                let mut fallback: Option<u64> = None;
                for (&waiter_id, interest) in &self.registered_waiters {
                    if exclude == Some(waiter_id)
                        || interest.keyboard != Some(term_id)
                        || !is_eligible(waiter_id)
                    {
                        continue;
                    }
                    if kbd_priority(waiter_id, interest.is_read_char) {
                        return Some(waiter_id);
                    }
                    if fallback.is_none() {
                        fallback = Some(waiter_id);
                    }
                }
                fallback
            }
        }
    }

    fn add_claim_to_waiter(&mut self, waiter_id: u64, key: FdKey) {
        if self.waiter_holds_claim(waiter_id, key) {
            return;
        }
        self.waiter_claims.entry(waiter_id).or_default().push(key);
    }

    fn remove_claim_from_waiter(&mut self, waiter_id: u64, key: FdKey) {
        if let Some(keys) = self.waiter_claims.get_mut(&waiter_id) {
            keys.retain(|&k| k != key);
            if keys.is_empty() {
                self.waiter_claims.remove(&waiter_id);
            }
        }
    }
}
