use std::io;
use std::os::fd::{BorrowedFd, RawFd};

use neovm_value::heap_types::ProcessId;
use rustc_hash::FxHashMap;

#[cfg(test)]
use super::{SchedulerWithholdTable, WithholdKey};

pub(super) type PlatformWithholdKey = RawFd;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SchedulerWithholdState {
    Armed,
    Deleted,
}

#[derive(Clone, Copy, Debug)]
struct SchedulerWithholdEntry {
    raw_fd: RawFd,
    desired_event: polling::Event,
    mode: polling::PollMode,
    state: SchedulerWithholdState,
}

#[derive(Debug, Default)]
struct SchedulerWithholdInner {
    entries: FxHashMap<ProcessId, Vec<SchedulerWithholdEntry>>,
    /// Highest withhold/re-arm sequence applied per live process. Kept across
    /// `unregister_fd` / `register_fd` (e.g. TLS upgrade or socket replacement)
    /// so a stale withhold arriving after a newer re-arm and re-registration is
    /// discarded, and cleared only on [`SchedulerWithholdTable::remove_process`].
    pid_seq: FxHashMap<ProcessId, u64>,
}

#[derive(Debug, Default)]
pub(super) struct PlatformWithhold {
    inner: std::sync::Mutex<SchedulerWithholdInner>,
}

impl PlatformWithhold {
    pub(super) fn register_key(
        &self,
        pid: ProcessId,
        raw_fd: RawFd,
        desired_event: polling::Event,
        mode: polling::PollMode,
    ) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.pid_seq.entry(pid).or_insert(0);
        let list = inner.entries.entry(pid).or_default();
        if let Some(existing) = list.iter_mut().find(|e| e.raw_fd == raw_fd) {
            existing.desired_event = desired_event;
            existing.mode = mode;
            existing.state = SchedulerWithholdState::Armed;
        } else {
            list.push(SchedulerWithholdEntry {
                raw_fd,
                desired_event,
                mode,
                state: SchedulerWithholdState::Armed,
            });
        }
    }

    pub(super) fn update_key_on_modify(
        &self,
        pid: ProcessId,
        raw_fd: RawFd,
        poller: &polling::Poller,
        desired_event: polling::Event,
        mode: polling::PollMode,
    ) -> Option<io::Result<()>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = inner
            .entries
            .get_mut(&pid)?
            .iter_mut()
            .find(|e| e.raw_fd == raw_fd)?;
        let was_deleted = entry.state == SchedulerWithholdState::Deleted;
        entry.desired_event = desired_event;
        entry.mode = mode;
        entry.state = SchedulerWithholdState::Armed;
        if was_deleted {
            // SAFETY: leaf lock is held and `PollRegistration::drop`/`unregister`
            // must remove `(pid, raw_fd)` under this lock before closing `raw_fd`.
            let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
            let res = unsafe { poller.add_with_mode(&borrowed, desired_event, mode) };
            let res = match res {
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    poller.modify_with_mode(borrowed, desired_event, mode)
                }
                other => other,
            };
            Some(res)
        } else {
            None
        }
    }

    pub(super) fn unregister_key(&self, pid: ProcessId, raw_fd: RawFd) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = inner.entries.get_mut(&pid) {
            list.retain(|e| e.raw_fd != raw_fd);
            if list.is_empty() {
                inner.entries.remove(&pid);
            }
        }
        // Intentionally preserve `inner.pid_seq[pid]` until `remove_process(pid)`
        // so an in-flight stale withhold cannot outlive a descriptor replacement.
    }

    pub(super) fn remove_process(&self, pid: ProcessId) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.remove(&pid);
        inner.pid_seq.remove(&pid);
    }

    pub(super) fn withhold_processes(&self, poller: &polling::Poller, pids: &[(ProcessId, u64)]) {
        if pids.is_empty() {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &(pid, seq) in pids {
            let Some(current_seq) = inner.pid_seq.get_mut(&pid) else {
                // Process was already removed (`remove_process`) or never
                // registered; do not resurrect a dead `pid_seq` slot (N1).
                continue;
            };
            if seq <= *current_seq {
                continue;
            }
            *current_seq = seq;
            let Some(list) = inner.entries.get_mut(&pid) else {
                continue;
            };
            for entry in list.iter_mut() {
                if entry.state != SchedulerWithholdState::Armed {
                    continue;
                }
                // SAFETY: leaf lock prevents `PollRegistration::drop` from
                // closing `entry.raw_fd` while we operate on it.
                let borrowed = unsafe { BorrowedFd::borrow_raw(entry.raw_fd) };
                // Delete completely so neither `EPOLLIN`/`EPOLLOUT` (e.g. a
                // locked `:nowait` connect socket) nor `EPOLLHUP`/`EPOLLERR`
                // on a closed write end can spin `epoll_wait`.
                let _ = poller.delete(borrowed);
                entry.state = SchedulerWithholdState::Deleted;
            }
        }
    }

    pub(super) fn rearm_processes(&self, poller: &polling::Poller, pids: &[(ProcessId, u64)]) {
        if pids.is_empty() {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &(pid, seq) in pids {
            let Some(current_seq) = inner.pid_seq.get_mut(&pid) else {
                // Process was already removed (`remove_process`) or never
                // registered; do not resurrect a dead `pid_seq` slot (N1).
                continue;
            };
            if seq <= *current_seq {
                continue;
            }
            *current_seq = seq;
            let Some(list) = inner.entries.get_mut(&pid) else {
                continue;
            };
            for entry in list.iter_mut() {
                if entry.state != SchedulerWithholdState::Deleted {
                    continue;
                }
                // SAFETY: leaf lock guarantees `entry.raw_fd` is live.
                let borrowed = unsafe { BorrowedFd::borrow_raw(entry.raw_fd) };
                let res =
                    unsafe { poller.add_with_mode(&borrowed, entry.desired_event, entry.mode) };
                if let Err(err) = res
                    && err.kind() == io::ErrorKind::AlreadyExists
                {
                    let _ = poller.modify_with_mode(borrowed, entry.desired_event, entry.mode);
                }
                entry.state = SchedulerWithholdState::Armed;
            }
        }
    }
}

#[cfg(test)]
impl SchedulerWithholdTable {
    pub(crate) fn register_fd(
        &self,
        pid: ProcessId,
        raw_fd: RawFd,
        desired_event: polling::Event,
        mode: polling::PollMode,
    ) {
        self.register_key(pid, WithholdKey::from_raw_fd(raw_fd), desired_event, mode);
    }

    pub(crate) fn unregister_fd(&self, pid: ProcessId, raw_fd: RawFd) {
        self.unregister_key(pid, WithholdKey::from_raw_fd(raw_fd));
    }

    pub(crate) fn is_fd_withheld_for_test(&self, pid: ProcessId, raw_fd: RawFd) -> bool {
        let inner = self
            .inner
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(&pid).is_some_and(|list| {
            list.iter()
                .any(|e| e.raw_fd == raw_fd && e.state == SchedulerWithholdState::Deleted)
        })
    }

    pub(crate) fn pid_seq_for_test(&self, pid: ProcessId) -> Option<u64> {
        let inner = self
            .inner
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.pid_seq.get(&pid).copied()
    }
}
