use std::os::fd::AsRawFd;
use std::sync::atomic::Ordering;

use neovm_value::heap_types::ProcessId;

use super::super::signal_wake::SIGNAL_KEY;
use super::super::{
    ProcessWaitBackend, ProcessWaitBackendInterest, ProcessWaitEvents, ProcessWaitInterestSource,
    decode_child_status_event_key,
};

/// Zero-timeout nonblocking poll on Linux via a single `epoll_wait(..., 0)`
/// on `poller`'s underlying epoll descriptor with a stack event buffer.
///
/// Avoids `polling::Poller::wait`'s per-call 12 KiB `Events::new()` heap
/// allocation, `timerfd_settime`, `eventfd` drain, and 2x `epoll_ctl`
/// re-arming when no internal `NOTIFY_KEY` event fired. Falls back to
/// `ProcessWaitBackend::poll_events_with_source` (`None`) if an internal
/// `polling` key fired or the stack batch filled so `polling` rearms its
/// internal descriptors cleanly.
pub(in super::super) fn try_poll_zero_timeout(
    backend: &ProcessWaitBackend,
    poller: &polling::Poller,
    source: &ProcessWaitInterestSource<'_>,
    interest: ProcessWaitBackendInterest,
) -> Option<ProcessWaitEvents> {
    const STACK_CAP: usize = 64;
    const READ_FLAGS: u32 =
        (libc::EPOLLIN | libc::EPOLLHUP | libc::EPOLLERR | libc::EPOLLPRI) as u32;
    const WRITE_FLAGS: u32 = (libc::EPOLLOUT | libc::EPOLLHUP | libc::EPOLLERR) as u32;
    const NOTIFY_KEY: u64 = usize::MAX as u64;
    const SIGNAL_KEY_U64: u64 = SIGNAL_KEY as u64;

    let mut raw_events = [libc::epoll_event { events: 0, u64: 0 }; STACK_CAP];
    #[cfg(test)]
    super::super::BACKEND_POLL_COUNT.fetch_add(1, Ordering::Relaxed);
    // Retry `EINTR` like `polling::Poller::wait` (`polling/src/lib.rs:756-758`)
    // so a signal arriving at syscall entry never drops ready process I/O,
    // notifications, or async DNS completions on a zero-timeout poll.
    let count = loop {
        // SAFETY: `poller.as_raw_fd()` is a live epoll fd owned by `poller` for
        // the duration of this call; `raw_events` is valid writable storage of
        // length `STACK_CAP`; timeout `0` never blocks.
        let rc = unsafe {
            libc::epoll_wait(
                poller.as_raw_fd(),
                raw_events.as_mut_ptr(),
                STACK_CAP as libc::c_int,
                0,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        break rc as usize;
    };
    if count >= STACK_CAP || raw_events[..count].iter().any(|ev| ev.u64 == NOTIFY_KEY) {
        return None;
    }

    let mut notification_wakeup = interest.wants_notifications()
        && backend.notification_pending.swap(false, Ordering::AcqRel);
    let mut ready_processes = Vec::new();
    let mut writable_processes = Vec::new();
    let mut child_status_processes = Vec::new();
    for ev in &raw_events[..count] {
        if ev.u64 == SIGNAL_KEY_U64 {
            backend.signal_wake.drain_if_installed();
            notification_wakeup = true;
            continue;
        }
        if interest.wants_processes() {
            if let Some(id) = decode_child_status_event_key(ev.u64 as usize) {
                if (ev.events & READ_FLAGS) != 0 && source.has_observable_child_status(id) {
                    child_status_processes.push(id);
                }
                continue;
            }
            let id = ev.u64 as ProcessId;
            if (ev.events & READ_FLAGS) != 0 && source.is_readable(id) {
                ready_processes.push(id);
            }
            if (ev.events & WRITE_FLAGS) != 0 && source.is_writable(id) {
                writable_processes.push(id);
            }
        }
    }
    if interest.wants_processes() {
        source.extend_ready_async_dns(&mut ready_processes);
    }
    Some(ProcessWaitEvents::from_sources_full(
        notification_wakeup,
        ready_processes,
        writable_processes,
        child_status_processes,
    ))
}
