//! Platform abstraction for [`SchedulerWithholdTable`].
//!
//! On Unix, [`SchedulerWithholdTable`] tracks armed descriptors under a leaf
//! mutex so the idle Green scheduler can withhold level-triggered ready fds
//! that have no eligible waiter without borrowing `World`. On non-Unix targets
//! it compiles to a zero-sized no-op stub.

use std::io;

use neovm_value::heap_types::ProcessId;

std::cfg_select! {
    unix => {
        mod unix;
        use self::unix as platform;
    }
    _ => {
        mod unsupported;
        use self::unsupported as platform;
    }
}

/// Platform-opaque handle identifying a withholdable OS descriptor.
///
/// On Unix this wraps `RawFd`; on non-Unix targets it is zero-sized.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WithholdKey(platform::PlatformWithholdKey);

#[cfg(unix)]
impl WithholdKey {
    #[inline]
    pub(crate) const fn from_raw_fd(raw_fd: std::os::fd::RawFd) -> Self {
        Self(raw_fd)
    }
}

/// Leaf-locked descriptor registry shared between [`super::ProcessManager`] and
/// [`GreenSelectHandle`](super::super::super::green_select::GreenSelectHandle)
/// so the idle Green scheduler can withhold level-triggered ready process fds
/// that have no eligible waiter (preventing busy-spins) and re-arm them once an
/// eligible waiter arrives, WITHOUT borrowing `World` or risking fd-reuse races.
///
/// # Safety & lock-order invariant
/// - Leaf mutex: never locks `Control.state`, never borrows `World`, never runs Lisp.
/// - [`super::PollRegistration::unregister`], [`super::PollRegistration::into_inner`], and
///   [`super::PollRegistration::drop`] remove `(pid, key)` from this table **before**
///   deleting from `poller` or closing the descriptor, so every handle observed
///   while holding this mutex is guaranteed open and owned by its `PollRegistration`.
///
/// # Platform note (Windows follow-up)
/// On non-Unix targets (Windows), `withhold_processes` and `rearm_processes` are
/// currently no-ops; native Windows socket withholding is deferred to a Windows
/// platform follow-up.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct SchedulerWithholdTable {
    inner: platform::PlatformWithhold,
}

impl SchedulerWithholdTable {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn register_key(
        &self,
        pid: ProcessId,
        key: WithholdKey,
        desired_event: polling::Event,
        mode: polling::PollMode,
    ) {
        self.inner.register_key(pid, key.0, desired_event, mode);
    }

    #[inline]
    pub(crate) fn update_key_on_modify(
        &self,
        pid: ProcessId,
        key: WithholdKey,
        poller: &polling::Poller,
        desired_event: polling::Event,
        mode: polling::PollMode,
    ) -> Option<io::Result<()>> {
        self.inner
            .update_key_on_modify(pid, key.0, poller, desired_event, mode)
    }

    #[inline]
    pub(crate) fn unregister_key(&self, pid: ProcessId, key: WithholdKey) {
        self.inner.unregister_key(pid, key.0);
    }

    /// Remove all tracking state (including per-pid monotonic sequence) for a
    /// deactivated/retired process so long-lived sessions never accumulate entries.
    #[inline]
    pub(crate) fn remove_process(&self, pid: ProcessId) {
        self.inner.remove_process(pid);
    }

    /// Withhold level-triggered I/O interest (both read and write, matching GNU
    /// `compute_input_wait_mask` `src/process.c:588-608` and `compute_write_mask`
    /// `src/process.c:659-676`) on `poller` for every process in `pids` whose fd
    /// is currently armed, discarding any stale request whose
    /// `seq <= pid_seq[pid]`.
    #[inline]
    pub(crate) fn withhold_processes(&self, poller: &polling::Poller, pids: &[(ProcessId, u64)]) {
        self.inner.withhold_processes(poller, pids);
    }

    /// Re-arm level-triggered I/O interest on `poller` for every withheld
    /// process in `pids`, discarding any stale request whose `seq <= pid_seq[pid]`.
    #[inline]
    pub(crate) fn rearm_processes(&self, poller: &polling::Poller, pids: &[(ProcessId, u64)]) {
        self.inner.rearm_processes(poller, pids);
    }
}
