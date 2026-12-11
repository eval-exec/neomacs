//! The Green scheduler's owned OS wait handle. It carries no process map,
//! Lisp value, or World borrow: only poll readiness and its control owner.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::data::process_state::ProcessManager;
use crate::host_effect::contracts::ReadDeadline;
use crate::host_effect::wake::native_wait::{NativeWaitPreparationError, PreparedNativeWait};
use crate::host_effect::wake::{
    ControlDestination, ControlNudge, ControlNudgeOutcome, ControlWake, ControlWakeOutcome,
    HostClosure, NativePollOwner, NotificationLatch, WaitRegistration,
};

/// Reserved poller event key for the process-lifetime OS signal wake pipe
/// (matching `ProcessWaitBackend::new` in `data/process_state.rs`).
const SIGNAL_KEY: usize = usize::MAX - 1;

#[derive(Debug)]
#[doc(hidden)]
pub(crate) enum MainNativePreparation {
    Prepared(PreparedNativeWait, GreenSelectHandle),
    Ready,
    Scheduler,
}

/// Typed readiness outcome returned by `GreenSelectHandle::wait_until` /
/// `wait_registered`, preserving exact ready process descriptor ids so
/// `Control::wake_selects_for_activity` wakes strictly each ready fd's
/// `waiting_thread` instead of broadcasting (`PARALLEL-IN-HOSTED-r6` §3.3).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectWakeActivity {
    /// Deadline elapsed or `SchedulerReady` handoff — no I/O readiness.
    None,
    /// Specific OS readiness observed by the poller or async signal/notify path.
    Ready {
        processes: Vec<neovm_value::heap_types::ProcessId>,
        keyboard_or_notify: bool,
        os_signal: bool,
    },
    /// Targeted control-channel wake (e.g. `HostAttached`, `HostServiceReady`,
    /// `MainMailboxReady`) — wakes the scheduler loop to service control work
    /// WITHOUT broadcast-waking unrelated `FdWaitTable` selectors.
    ControlWake,
    /// Cancellation, host closure, or poller error fallback — wakes ALL
    /// registered selectors so no waiter sleeps until its fallback deadline.
    Fallback,
}

impl SelectWakeActivity {
    #[inline]
    pub fn has_activity(&self) -> bool {
        !matches!(self, Self::None)
    }
}

/// An observer of the backend lifetime, not its session-retirement authority.
/// Dropping a temporary capture must not retire the backend's shared source.
#[derive(Debug)]
#[doc(hidden)]
pub struct GreenSelectHandle {
    pub(crate) wake: Arc<ControlWake>,
    pub(crate) notification_pending: Arc<NotificationLatch>,
    pub(crate) poller: Option<Arc<polling::Poller>>,
    pub(crate) withhold_table: Arc<super::data::process_state::SchedulerWithholdTable>,
    #[cfg(unix)]
    pub(crate) signal_fd: Option<std::os::fd::RawFd>,
}

static_assertions::assert_impl_all!(GreenSelectHandle: Send, Sync);

impl GreenSelectHandle {
    /// Withhold level-triggered read interest on the shared OS poller for
    /// processes that fired ready with no eligible waiter (prevents idle
    /// scheduler busy-spins without borrowing `World`).
    pub(crate) fn withhold_unclaimed_processes(
        &self,
        pids: &[(neovm_value::heap_types::ProcessId, u64)],
    ) {
        if let Some(poller) = &self.poller {
            self.withhold_table.withhold_processes(poller, pids);
        }
    }

    /// Re-arm level-triggered read interest on the shared OS poller for
    /// previously withheld processes that now have an eligible waiter.
    pub(crate) fn rearm_withheld_processes(
        &self,
        pids: &[(neovm_value::heap_types::ProcessId, u64)],
    ) {
        if let Some(poller) = &self.poller {
            self.withhold_table.rearm_processes(poller, pids);
        }
    }
    /// Cold native-service capture of this backend's existing readiness owner.
    pub(crate) fn control_source(&self) -> Arc<ControlWake> {
        Arc::clone(&self.wake)
    }

    /// The durable scheduler transition precedes this hint. Native input keeps
    /// its original bit and notify path; control has independent destinations.
    pub fn notify(&self) {
        self.nudge(
            ControlDestination::IdleScheduler,
            ControlNudge::HostServiceReady,
        );
    }

    pub(crate) fn nudge(&self, destination: ControlDestination, reason: ControlNudge) {
        match self.wake.handle().nudge(destination, reason) {
            ControlNudgeOutcome::Notified
            | ControlNudgeOutcome::AlreadyPending
            | ControlNudgeOutcome::RetiredSession => {}
            ControlNudgeOutcome::WakeFailedAfterPublication(error) => {
                // The lower owner closes the registered write side, making
                // the kernel read side ready. Accepted work is never replayed.
                tracing::warn!(%error, "control wake failed after publication");
            }
        }
    }

    /// Canonical signal-source observation and drain point shared by
    /// `IdleScheduler` (`wait_registered`), `MainNative` (`wait_main_native`,
    /// directly via the handle that prepared the wait, `#22630` N1), and
    /// `MainNativePump` (`observe_main_native_signal_events`, `#22630` M2).
    ///
    /// Drains the level-triggered signal wake pipe until `EAGAIN` whenever
    /// `SIGNAL_KEY` fired (pending signal counters and `CHILD_SIGNAL_SEEN`
    /// remain the durable delivery authorities), and returns `true` iff any OS
    /// signal or child-status `pidfd` event was observed.
    pub(crate) fn observe_signal_events(&self, events: &polling::Events) -> bool {
        let mut saw_signal = super::ASYNC_ATTENTION.is_raised(super::AsyncSource::OsSignal)
            || super::ASYNC_ATTENTION.is_raised(super::AsyncSource::TerminationSignal);
        for ev in events.iter() {
            if ev.key == SIGNAL_KEY {
                #[cfg(unix)]
                if let Some(fd) = self.signal_fd {
                    super::input_hooks::drain_signal_wake_pipe(fd);
                }
                saw_signal = true;
            } else if super::data::process_state::decode_child_status_event_key(ev.key).is_some() {
                // Child-status pidfds (GNU `status_notify`, src/process.c:7873)
                // are never masked by per-process thread locks and never
                // withheld; fan out like `SIGCHLD`.
                saw_signal = true;
            }
        }
        saw_signal
    }

    pub(crate) fn prepare_main_wait(self, deadline: Instant) -> MainNativePreparation {
        // Claim/arm first; recheck the ordinary durable input bit afterwards.
        // `SIGNAL_KEY` is registered once in `ProcessWaitBackend::new` with
        // `PollMode::Level`, so no per-wait `epoll_ctl(MOD)` is needed (`#22630` N2).
        let wait = match PreparedNativeWait::new(
            &self.wake,
            NativePollOwner::NativeMain,
            ReadDeadline::At(deadline),
        ) {
            Ok(wait) => wait,
            Err(
                NativeWaitPreparationError::Closed(_) | NativeWaitPreparationError::PollBusy(_),
            ) => {
                return MainNativePreparation::Scheduler;
            }
        };
        if super::ASYNC_ATTENTION.is_raised(super::AsyncSource::OsSignal)
            || self.notification_pending.swap(false, Ordering::AcqRel)
            || wait.poll().is_some()
        {
            MainNativePreparation::Ready
        } else {
            MainNativePreparation::Prepared(wait, self)
        }
    }

    pub fn arm(&self) -> Result<WaitRegistration, HostClosure> {
        self.wake.arm(ControlDestination::IdleScheduler)
    }

    /// Non-blocking immediate readiness poll (`ReadDeadline::Immediate`).
    pub(crate) fn poll_now(&self) -> SelectWakeActivity {
        match self.arm() {
            Ok(registration) => {
                self.wait_registered_deadline(&registration, ReadDeadline::Immediate)
            }
            Err(_) => SelectWakeActivity::Fallback,
        }
    }

    /// Arm before the caller's next authoritative-state check. One native
    /// lease prevents main's future native pump and idle scheduler competing.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn wait_registered(
        &self,
        registration: &WaitRegistration,
        deadline: Instant,
    ) -> SelectWakeActivity {
        let deadline = if deadline <= Instant::now() {
            ReadDeadline::Immediate
        } else {
            ReadDeadline::At(deadline)
        };
        self.wait_registered_deadline(registration, deadline)
    }

    fn wait_registered_deadline(
        &self,
        registration: &WaitRegistration,
        deadline: ReadDeadline,
    ) -> SelectWakeActivity {
        let os_signal = super::ASYNC_ATTENTION.is_raised(super::AsyncSource::OsSignal)
            || super::ASYNC_ATTENTION.is_raised(super::AsyncSource::TerminationSignal);
        let notify = self.notification_pending.swap(false, Ordering::AcqRel);
        if os_signal || notify {
            return SelectWakeActivity::Ready {
                processes: Vec::new(),
                keyboard_or_notify: notify,
                os_signal,
            };
        }
        // `SIGNAL_KEY` is permanently `PollMode::Level` (`ProcessWaitBackend::new`),
        // so no per-wait `epoll_ctl(MOD)` rearm is needed (`#22630` N2).
        let mut events = polling::Events::new();
        let outcome = match self.wake.try_native_poll(NativePollOwner::IdleScheduler) {
            Ok(mut lease) => match lease.wait(registration, &mut events, deadline) {
                Ok(outcome) => outcome,
                // Reacquire and let the owner process policy select its
                // degraded wait. The lower source remembers backend loss.
                Err(_) => return SelectWakeActivity::Fallback,
            },
            Err(_) => registration.wait(deadline),
        };
        match outcome {
            // A scheduling handoff (`SchedulerReady`) only means some owner
            // can be picked. Returning `None` keeps `pick_next` from running
            // `wake_selects`, so a peer's `thread_select` continues until its
            // own deadline (`src/thread.c:974-982`). Native input still
            // reports exact ready descriptors and wakes strictly their waiters.
            ControlWakeOutcome::DeadlineElapsed
            | ControlWakeOutcome::ControlReady(ControlNudge::SchedulerReady) => {
                SelectWakeActivity::None
            }
            // Targeted host-service / mailbox control nudges wake the scheduler
            // loop itself, NOT unrelated `FdWaitTable` process/kbd selectors.
            ControlWakeOutcome::ControlReady(
                ControlNudge::HostAttached
                | ControlNudge::HostServiceReady
                | ControlNudge::MainMailboxReady,
            ) => SelectWakeActivity::ControlWake,
            ControlWakeOutcome::NativeReady => {
                const NOTIFY_KEY: usize = usize::MAX;
                let native_key = self.wake.native_event_key();
                let mut processes = Vec::new();
                let saw_signal = self.observe_signal_events(&events);
                let mut saw_notify = self.notification_pending.swap(false, Ordering::AcqRel);
                for ev in events.iter() {
                    if Some(ev.key) == native_key {
                        continue;
                    }
                    if ev.key == NOTIFY_KEY {
                        saw_notify = true;
                        continue;
                    }
                    if ev.key == SIGNAL_KEY
                        || super::data::process_state::decode_child_status_event_key(ev.key)
                            .is_some()
                    {
                        continue;
                    }
                    let pid = ev.key as neovm_value::heap_types::ProcessId;
                    if !processes.contains(&pid) {
                        processes.push(pid);
                    }
                }
                // An eventless `Poller::notify()` (empty `events`) is ordinary
                // host/keyboard input readiness (`wake.rs:903-922`).
                if processes.is_empty() && !saw_signal {
                    saw_notify = true;
                }
                SelectWakeActivity::Ready {
                    processes,
                    keyboard_or_notify: saw_notify,
                    os_signal: saw_signal,
                }
            }
            ControlWakeOutcome::ControlReady(
                ControlNudge::Cancellation | ControlNudge::HostClosing,
            )
            | ControlWakeOutcome::CancellationRequested
            | ControlWakeOutcome::HostClosed(_) => SelectWakeActivity::Fallback,
        }
    }
}

// The backend is eval-owned; capture the same native readiness owner for
// direct scheduler dispatch and upper-layer callers.
impl ProcessManager {
    pub(crate) fn prepare_green_main_wait(&self, deadline: Instant) -> MainNativePreparation {
        match self.green_select_handle() {
            Some(select) => select.prepare_main_wait(deadline),
            None => MainNativePreparation::Scheduler,
        }
    }

    #[doc(hidden)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn green_select_handle(&self) -> Option<GreenSelectHandle> {
        let latch = &self.wait_backend.notification_pending;
        let wake = latch
            .attach_native(self.wait_backend.poller.as_ref().map(Arc::clone))
            .require_native()
            .ok()?;
        Some(GreenSelectHandle {
            wake: Arc::clone(wake),
            notification_pending: Arc::clone(latch),
            poller: self.wait_backend.poller.as_ref().map(Arc::clone),
            withhold_table: Arc::clone(&self.ids.scheduler_withhold),
            #[cfg(unix)]
            signal_fd: self.wait_backend.signal_fd,
        })
    }
}
