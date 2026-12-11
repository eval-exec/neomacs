//! Pure Main deadlock-verdict state machine shared between `Control` and
//! `e5-thread-control-loom`.
//!
//! Kept free of `crate::`, `super::super`, `std::sync`, and `std::thread` so
//! `e5-thread-control-loom/build.rs` can copy this file verbatim into `OUT_DIR`
//! and apply anchored one-edge mutations for its Loom negative controls.

/// Classification of `ThreadKey::Main`'s current wait state for deadlock
/// delivery and wake-clear transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainWaitKind {
    /// Main is already `Wait::Runnable`.
    Runnable,
    /// Main is blocked in a wait only another running thread could end:
    /// `Wait::Join(_) | Wait::Mutex(_) | Wait::Condition(_)`.
    Deadlockable,
    /// Any other wait (`Select`, `Native`, `Exited`, `HostRequest`, etc.).
    Other,
}

/// Decision when the last runnable worker finishes (`Control::finish` or
/// `Control::finish_era`) and no runnable thread remains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitNoRunnableAction {
    /// A live, non-excluded Main is parked in a deadlockable wait (`J/M/C`,
    /// where GNU `src/thread.c` hangs forever): record `MainDeadlockSlot` and
    /// wake ONLY Main, leaving `closing == false` and sibling blocked threads
    /// waiting.
    DeliverMainDeadlock,
    /// Runtime shutdown: set `closing = true` and wake all remaining waiters.
    ShutdownAll,
}

/// Decide whether an exiting worker seeing `NoRunnable` delivers a Main-only
/// deadlock verdict or shuts the runtime down.
#[inline]
pub(crate) fn classify_exit_no_runnable(
    closing: bool,
    main_excluded: bool,
    main_wait: Option<MainWaitKind>,
) -> ExitNoRunnableAction {
    if !closing && !main_excluded && main_wait == Some(MainWaitKind::Deadlockable) {
        ExitNoRunnableAction::DeliverMainDeadlock
    } else {
        ExitNoRunnableAction::ShutdownAll
    }
}

/// Pending Main deadlock verdict stored under `Control.state`.
///
/// Generic over the verdict payload `V` (`DeadlockVerdict` in production) so
/// this file stays dependency-free for `e5-thread-control-loom`.
#[derive(Debug)]
pub(crate) struct MainDeadlockSlot<V> {
    pending: Option<V>,
}

impl<V> Default for MainDeadlockSlot<V> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<V> MainDeadlockSlot<V> {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self { pending: None }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Record a verdict after waking Main from a deadlockable wait.
    #[inline]
    pub(crate) fn record(&mut self, verdict: V) {
        self.pending = Some(verdict);
    }

    /// Clear a pending verdict ONLY on a real `J/M/C -> Runnable` wake
    /// transition targeting `ThreadKey::Main` (LOW 5: a no-op wake on an
    /// already-`Runnable` or `Select` Main must not clear a pending verdict).
    #[inline]
    pub(crate) fn clear_on_real_wake(&mut self, prev_wait: MainWaitKind) {
        if prev_wait == MainWaitKind::Deadlockable {
            self.pending = None;
        }
    }

    /// Clear any unclaimed stale verdict when Main starts a fresh park
    /// (`Control::transfer` / `Control::transfer_era_idle_window`).
    #[inline]
    pub(crate) fn clear_on_fresh_park(&mut self) {
        self.pending = None;
    }

    /// Claim and clear a pending verdict when Main resumes via `Wake::Resume`.
    #[inline]
    pub(crate) fn take(&mut self) -> Option<V> {
        self.pending.take()
    }
}
