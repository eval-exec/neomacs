//! Platform-neutral types at the file-notification boundary.
//!
//! A backend chooses its own request and event types through associated types.
//! That keeps platform-specific flag vocabularies out of the common state
//! machine and makes cross-platform request mismatches a compile-time error.

use crate::emacs_core::eval::data::process_state::WaitNotifier;
use neovm_value::error::Flow;
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::system_vocab::errno::Errno;
use neovm_value::value::Value;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The detail slot of a `file-notify-error`, and the error vocabulary every
/// native file-notify worker returns.
///
/// GNU has exactly one producer for this slot: `report_file_notify_error`
/// (`src/fileio.c:307`) reads the global `errno` at the point of the failing
/// system call and renders `emacs_strerror (errno)`.  Every detail GNU emits
/// is therefore *derived from an errno*; none is authored as text.
///
/// This slot used to be an `Option<String>`, which accepted anything.  The
/// inotify worker filled it with Rust's `Display` for a failed system call --
/// `"No such file or directory (os error 2)"`, a string GNU never emits -- and
/// since stringifying a Rust error destroys the errno, no downstream code
/// could recover GNU's text.  There is deliberately no `String` variant and no
/// `From<String>` here, so that mistake is a compile error rather than a
/// parity-test failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ErrorDetail {
    /// A failed system call, carried as the errno rather than its text: the
    /// errno is known only where the call failed, and GNU renders it with
    /// `strerror` (see [`Errno`]).
    Os(Errno),
    /// A message this crate authored (worker lifecycle, descriptor shape).
    /// `&'static str`, so no `format!` or `Display` of a foreign error can be
    /// routed through it by accident.
    Message(&'static str),
    /// An authored message about a failed system call, rendered
    /// `"<message>: <strerror>"`.
    #[cfg(target_os = "linux")]
    Context {
        /// The authored half.
        message: &'static str,
        /// The OS half, known where the call failed.
        errno: Errno,
    },
    /// Several failures reported as one, one per line.
    Lines(Vec<ErrorDetail>),
    /// A Windows adapter's error text.
    ///
    /// The Win32 error space is not errno's: `io::Error::raw_os_error` there
    /// is a `GetLastError` code, which `strerror` would misrender, and GNU's
    /// own Windows build reaches these messages by a different route.  So
    /// this is the one place authored text is carried, and it exists only on
    /// Windows -- no unix error path can reach it.
    #[cfg(windows)]
    Windows(String),
}

impl ErrorDetail {
    /// Adopt an OS error while its errno is still live.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn os(error: &std::io::Error) -> Self {
        Self::Os(Errno::from_io(error))
    }

    /// Adopt a rustix failure, which reports its errno as a raw code.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn rustix(error: rustix::io::Errno) -> Self {
        Self::Os(Errno::new(error.raw_os_error()))
    }

    /// Adopt a Windows adapter's error text.
    #[cfg(windows)]
    #[doc(hidden)]
    pub fn windows(message: String) -> Self {
        Self::Windows(message)
    }
}

impl ErrorDetail {
    /// The text of the detail.  The part that comes from an errno is what the
    /// system gave, in the coding system of the locale.
    pub(super) fn message(&self) -> ForeignBytes {
        match self {
            Self::Os(errno) => errno.message(),
            Self::Message(message) => (*message).into(),
            #[cfg(windows)]
            Self::Windows(message) => message.as_str().into(),
            #[cfg(target_os = "linux")]
            Self::Context { message, errno } => {
                ForeignBytes::from([message.as_bytes(), b": ", errno.message().as_bytes()].concat())
            }
            Self::Lines(details) => {
                let lines: Vec<Vec<u8>> = details
                    .iter()
                    .map(|detail| detail.message().into_bytes())
                    .collect();
                ForeignBytes::from(lines.join(&b'\n'))
            }
        }
    }
}

/// Evaluator-owned Lisp state for one native watch.
///
/// Every platform registers the exact public filename object for its low-level
/// API (the original inotify argument, or the normalized kqueue/w32 name).
/// Keeping this required avoids a representable "backend needs a filename but
/// none was rooted" state and keeps all Lisp values off native worker threads.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct WatchRegistration {
    callback: Value,
    registered_file_name: Value,
}

impl WatchRegistration {
    #[doc(hidden)]
    pub fn new(callback: Value, registered_file_name: Value) -> Self {
        Self {
            callback,
            registered_file_name,
        }
    }

    #[doc(hidden)]
    pub fn callback(self) -> Value {
        self.callback
    }

    #[doc(hidden)]
    pub fn registered_file_name(self) -> Value {
        self.registered_file_name
    }

    #[doc(hidden)]
    pub fn collect_gc_roots(self, roots: &mut Vec<Value>) {
        roots.extend([self.callback, self.registered_file_name]);
    }
}

/// Stable identity for one native watch registration.
///
/// The generation is part of the identity even on backends whose current Lisp
/// representation omits it.  This prevents a future descriptor reuse policy
/// from accidentally delivering a stale event to a newer registration.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct WatchId {
    slot: i64,
    generation: i64,
}

impl WatchId {
    #[doc(hidden)]
    pub fn new(slot: i64, generation: i64) -> Self {
        debug_assert!(slot >= 0);
        debug_assert!(generation >= 0);
        Self { slot, generation }
    }

    #[cfg(any(target_os = "linux", test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn to_inotify_lisp(&self) -> Value {
        Value::cons(Value::fixnum(self.slot()), Value::fixnum(self.generation()))
    }

    #[doc(hidden)]
    pub fn slot(&self) -> i64 {
        self.slot
    }

    #[cfg(any(target_os = "linux", test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn generation(&self) -> i64 {
        self.generation
    }
}

/// Monotonic logical identity source shared by every native backend.
///
/// Native descriptors may be reused; logical slots are never reused within an
/// evaluator lifetime, so stale events cannot alias a later registration.
/// Slots start at `1` to match Linux `inotify_add_watch(2)` watch descriptors
/// (`wd >= 1`, GNU `src/inotify.c`).
pub(super) struct WatchIdAllocator {
    next_slot: i64,
}

impl Default for WatchIdAllocator {
    fn default() -> Self {
        Self { next_slot: 1 }
    }
}

impl WatchIdAllocator {
    #[doc(hidden)]
    pub fn allocate(&mut self) -> WatchId {
        let slot = self.next_slot;
        self.next_slot = self
            .next_slot
            .checked_add(1)
            .expect("file notification descriptor space exhausted");
        WatchId::new(slot, 0)
    }
}

/// Shared monotonic native-watch lifecycle.
///
/// A worker flips this token while publishing a lossless terminal control
/// record, so `valid-p` changes immediately. Registry retirement is driven by
/// consuming that control record rather than by polling this atomic alone.
#[derive(Clone, Debug)]
pub(super) struct WatchActivity(Arc<AtomicBool>);

impl WatchActivity {
    #[doc(hidden)]
    pub fn active() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    #[doc(hidden)]
    pub fn terminate(&self) {
        self.0.store(false, Ordering::Release);
    }

    #[doc(hidden)]
    pub fn is_active(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    pub fn same_registration(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Debug)]
pub(super) struct FileWatch<Request> {
    pub(super) id: WatchId,
    pub(super) request: Request,
}

/// Native-watch state needed by the shared drain lifecycle.
pub(super) trait TrackedWatch {
    fn watch_id(&self) -> &WatchId;
}

/// Run overflow recovery while every affected registration is still present,
/// then retire watches acknowledged by lossless control records.
///
/// Keeping this ordering in one cross-platform operation prevents a terminal
/// event burst from losing callbacks during conservative recovery. Atomic
/// activity is intentionally not consulted here: only a consumed control
/// record is a safe cross-thread retirement acknowledgment.
pub(super) fn finish_watch_drain<Watch: TrackedWatch>(
    watches: &mut Vec<Watch>,
    terminated: &[WatchId],
    before_retire: impl FnOnce(&mut [Watch]),
) {
    before_retire(watches);
    let terminated = terminated.iter().collect::<hashbrown::HashSet<_>>();
    watches.retain(|watch| !terminated.contains(watch.watch_id()));
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) trait BackendEvent {
    fn watch_id(&self) -> &WatchId;
    fn into_lisp(
        self,
        ctx: &mut crate::emacs_core::eval::Context,
        registration: WatchRegistration,
    ) -> Result<Value, Flow>;
}

/// One atomic handoff from a native backend to the evaluator.
///
/// Watch termination is control-plane state, not an attribute of a
/// Lisp-visible event.  Keeping it separate ensures callback roots are
/// released even when a terminal native notification produces no event for
/// the watch's requested action set.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct DrainBatch<Event> {
    pub(super) events: Vec<Event>,
    pub(super) terminated: Vec<WatchId>,
    /// An asynchronous backend failure observed in the same drain.
    /// Lifecycle reconciliation and already-published events still happen
    /// before this error is returned to the evaluator.
    pub(super) failure: Option<Flow>,
}

/// Result of removing one logical watch.
///
/// Some native APIs can fail after the public descriptor has already been
/// retired (GNU inotify deliberately has this behavior). Keeping that state in
/// the type forces Lisp adapters to release roots before propagating the error.
pub(super) enum RemoveWatchOutcome {
    NotFound,
    Removed,
    RemovedWithError(Flow),
}

pub(super) trait Backend {
    type Request;
    type Event: BackendEvent;

    fn add_watch(
        &mut self,
        path: &Path,
        request: Self::Request,
        notifier: Option<WaitNotifier>,
    ) -> Result<WatchId, Flow>;
    fn remove_watch(&mut self, watch_id: &WatchId) -> RemoveWatchOutcome;
    fn valid_p(&self, watch_id: &WatchId) -> bool;
    fn drain_events(&mut self) -> Result<DrainBatch<Self::Event>, Flow>;
    fn has_watches(&self) -> bool;
}

#[cfg(test)]
#[path = "tests/model_test.rs"]
mod tests;
