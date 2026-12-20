//! Process state vocabulary owned by the evaluator layer (stage-4 W2/E6c A3).
//!
//! Peer ruling 16:2xZ: the ProcessManager state unit moves into eval data.
//! This module holds the type definitions (fields widened to plain pub so
//! the system-side behaviour impls can keep operating on them in place); the
//! I/O methods live in system as SystemProcessExt, the Context-bound process
//! service methods as ProcessContextExt.  Sibling state types that are still
//! in the process module are imported until their own move lands; the
//! delivery of A3 re-points them here.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::io::Read;
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use neovm_value::heap_types::{LispString, ProcessId};
use neovm_value::value::buffer_vocab::BufferId;
use neovm_value::value::{Value, ValueKind, equal_value, list_to_vec};
use num_enum::IntoPrimitive;
#[cfg(windows)]
use polling::os::iocp::PollerIocpExt;
use rustc_hash::FxHashMap;
use socket2::Socket;
use strum::{EnumString, IntoStaticStr};

use crate::emacs_core::eval::data::process_spawn::SpawnedChild;
use crate::emacs_core::eval::data::process_tls::TlsStream;
use crate::host_effect::wake::{
    ControlDestination, ControlNudge, ControlNudgeOutcome, NotificationLatch,
};
use neovm_value::error::{EvalResult, Flow, LispCondition, signal};
use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::{SymId, intern, resolve_sym};

/// Whether a live process participates in the exit confirmation query.
///
/// GNU stores this as the inverse `kill_without_query` bit.  Naming the two
/// policies directly keeps that inversion out of process creation and, more
/// importantly, makes the accepted-client default explicit: `make_process`
/// creates a querying client even when its listening server is `:noquery t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitQueryPolicy {
    Query,
    NoQuery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessReadConfig {
    pub readmax: usize,
    pub adaptive_read_buffering: u8,
}

/// Process family used by compatibility helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum ProcessKind {
    Real,
    Network,
    Pipe,
    Serial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
pub enum ProcessKeyword {
    Name,
    Type,
    Buffer,
    Command,
    Coding,
    Noquery,
    Stop,
    ConnectionType,
    Filter,
    Sentinel,
    Stderr,
    FileHandler,
    Host,
    Service,
    Family,
    Local,
    Remote,
    Server,
    Nowait,
    Log,
    TlsParameters,
    UseExternalSocket,
    Plist,
    Bindtodevice,
    Broadcast,
    Dontroute,
    Keepalive,
    Linger,
    Oobinline,
    Priority,
    Reuseaddr,
    Nodelay,
    Port,
    Speed,
    Process,
    Bytesize,
    Stopbits,
    Parity,
    Flowcontrol,
    Summary,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TlsPolling {
    #[default]
    Enabled,
    Suspended,
}

/// Which runtime loop owns driving a `GnutlsInitStage::HandshakeTried` TLS
/// handshake on a process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TlsHandshakeOwner {
    /// No active handshake loop owns the TLS stream (no TLS, TLS is ready, or
    /// an initial non-blocking `gnutls-boot` returned an error without closing
    /// the process).
    #[default]
    None,
    /// Synchronous on-stack `finish_process_tls_handshake` loop (blocking
    /// `gnutls-boot`, `neomacs-open-tls-stream`, or `:tls-parameters`).
    BlockingOnStack,
    /// Event-loop-driven handshake (`wait_reading_process_output` /
    /// `accept-process-output` / `send_process`) installed by non-blocking
    /// `gnutls-boot` (`:nowait t`, `:complete-negotiation nil`).
    NonBlockingAsync,
}

/// Contract for an owned OS handle that can be registered with and removed
/// from a `polling::Poller` via [`PollRegistration`].
///
/// # Safety
/// Implementors must guarantee that:
/// - [`Self::capture_registration_token`] returns a token identifying only
///   descriptor(s) exclusively owned by `self` that remain open (never closed
///   or transferred out) until after [`Self::unregister_from_poller`] runs or
///   `self` is dropped.
/// - [`Self::add_to_poller`], [`Self::modify_on_poller`], and
///   [`Self::unregister_from_poller`] address only the descriptor(s) fixed by
///   `self` and the `token` captured once by [`Self::capture_registration_token`]
///   (so any subsequent drift in a dynamic accessor cannot change which
///   descriptor is modified or unregistered).
/// - [`Self::unregister_from_poller`] deletes every descriptor that
///   [`Self::add_to_poller`] may have registered on `poller` for that `token`,
///   and is safe (a no-op) to call even when a prior `add_to_poller` failed or
///   the descriptor was already deleted.
pub unsafe trait PollableResource {
    /// Opaque handle snapshotted once when [`PollRegistration::register`]
    /// binds a resource and passed back to `add_to_poller`, `modify_on_poller`,
    /// and `unregister_from_poller`. Types whose descriptor is structurally
    /// fixed use `()`; dynamic trait objects such as `MasterPty` capture their
    /// `RawFd` in an opaque private-field newtype with no `Default` or public
    /// constructor so later operations never observe a drifting accessor and
    /// safe code can never forge a token.
    #[doc(hidden)]
    type RegistrationToken: Copy + Send + Sync + 'static;

    /// `PollRegistration` internal plumbing: snapshot the registration token
    /// once when binding `self` to a `Poller`.
    #[doc(hidden)]
    fn capture_registration_token(&self) -> Self::RegistrationToken;

    /// Register the owned descriptor(s) of `self` with `poller`.
    ///
    /// # Safety
    /// - `token` must have been returned by [`Self::capture_registration_token`]
    ///   on this exact `self` instance while `self` is still live.
    /// - The caller must invoke [`Self::unregister_from_poller`] on the same
    ///   `poller` with the same `token` before `self` is dropped or its
    ///   descriptor is closed.
    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()>;

    /// `PollRegistration` internal plumbing: modify poll interest on `poller`
    /// for a previously registered source. Callers should go through
    /// [`PollRegistration::modify`] rather than calling this directly.
    ///
    /// # Safety
    /// `token` must have been returned by [`Self::capture_registration_token`]
    /// on this exact `self` instance while `self` is still live and owns its
    /// descriptor(s).
    #[doc(hidden)]
    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()>;

    /// `PollRegistration` internal plumbing: delete every descriptor of `self`
    /// from `poller` (ignoring `NotFound`). Callers should go through
    /// [`PollRegistration::unregister`] rather than calling this directly, to
    /// avoid detaching a live registration out-of-band.
    ///
    /// # Safety
    /// `token` must have been returned by [`Self::capture_registration_token`]
    /// on this exact `self` instance while `self` is still live and owns its
    /// descriptor(s).
    #[doc(hidden)]
    unsafe fn unregister_from_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
    );

    /// `PollRegistration` internal plumbing: return the raw Unix descriptor
    /// bound by `token` so [`SchedulerWithholdTable`] can temporarily withhold
    /// and re-arm level-triggered read interest without borrowing `World`.
    #[cfg(unix)]
    #[doc(hidden)]
    fn scheduler_withhold_raw_fd(
        &self,
        _token: Self::RegistrationToken,
    ) -> Option<std::os::fd::RawFd> {
        None
    }
}

/// High-bit tag distinguishing child-status descriptors (e.g. Linux `pidfd`)
/// from process I/O descriptors in the shared OS poller.
///
/// Child-status descriptors report process exit/stop notifications
/// (GNU `status_notify`, `src/process.c:7873`), which are NOT subject to
/// per-process thread locks and must NEVER be withheld when a locked process's
/// stdout/socket is withheld. Disjoint from `ProcessId` values (`< 2^62`) and
/// from `NOTIFY_KEY` (`usize::MAX`) / `SIGNAL_KEY` (`usize::MAX - 1`), which
/// both set the top bit `1 << (usize::BITS - 1)`.
pub const CHILD_STATUS_EVENT_KEY_TAG: usize = 1usize << (usize::BITS - 2);

/// Encode a `ProcessId` into its child-status poller event key.
#[inline]
pub fn child_status_event_key(id: ProcessId) -> usize {
    CHILD_STATUS_EVENT_KEY_TAG | (id as usize)
}

/// Decode a child-status poller event key back into its `ProcessId`, returning
/// `None` for regular process I/O keys and reserved internal poller keys.
#[inline]
pub fn decode_child_status_event_key(key: usize) -> Option<ProcessId> {
    const RESERVED_HIGH_BIT: usize = 1usize << (usize::BITS - 1);
    if (key & RESERVED_HIGH_BIT) == 0 && (key & CHILD_STATUS_EVENT_KEY_TAG) != 0 {
        Some((key & !CHILD_STATUS_EVENT_KEY_TAG) as ProcessId)
    } else {
        None
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SchedulerWithholdState {
    Armed,
    Deleted,
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
struct SchedulerWithholdEntry {
    raw_fd: std::os::fd::RawFd,
    desired_event: polling::Event,
    mode: polling::PollMode,
    state: SchedulerWithholdState,
}

#[cfg(unix)]
#[derive(Debug, Default)]
struct SchedulerWithholdInner {
    entries: FxHashMap<ProcessId, Vec<SchedulerWithholdEntry>>,
    /// Highest withhold/re-arm sequence applied per live process. Kept across
    /// `unregister_fd` / `register_fd` (e.g. TLS upgrade or socket replacement)
    /// so a stale withhold arriving after a newer re-arm and re-registration is
    /// discarded, and cleared only on [`SchedulerWithholdTable::remove_process`].
    pid_seq: FxHashMap<ProcessId, u64>,
}

/// Leaf-locked descriptor registry shared between [`ProcessManager`] and
/// [`GreenSelectHandle`](super::super::green_select::GreenSelectHandle) so the
/// idle Green scheduler can withhold level-triggered ready process fds that
/// have no eligible waiter (preventing busy-spins) and re-arm them once an
/// eligible waiter arrives, WITHOUT borrowing `World` or risking fd-reuse races.
///
/// # Safety & lock-order invariant
/// - Leaf mutex: never locks `Control.state`, never borrows `World`, never runs Lisp.
/// - [`PollRegistration::unregister`], [`PollRegistration::into_inner`], and
///   [`PollRegistration::drop`] remove `(pid, raw_fd)` from this table **before**
///   deleting from `poller` or closing the descriptor, so every `raw_fd` observed
///   while holding this mutex is guaranteed open and owned by its `PollRegistration`.
///
/// # Platform note (Windows follow-up)
/// On non-Unix targets (Windows), `withhold_processes` and `rearm_processes` are
/// currently no-ops; native Windows socket withholding is deferred to a Windows
/// platform follow-up.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct SchedulerWithholdTable {
    #[cfg(unix)]
    inner: std::sync::Mutex<SchedulerWithholdInner>,
}

impl SchedulerWithholdTable {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(unix)]
    pub(crate) fn register_fd(
        &self,
        pid: ProcessId,
        raw_fd: std::os::fd::RawFd,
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

    #[cfg(unix)]
    pub(crate) fn update_fd_on_modify(
        &self,
        pid: ProcessId,
        raw_fd: std::os::fd::RawFd,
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
            let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw_fd) };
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

    #[cfg(unix)]
    pub(crate) fn unregister_fd(&self, pid: ProcessId, raw_fd: std::os::fd::RawFd) {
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

    /// Remove all tracking state (including per-pid monotonic sequence) for a
    /// deactivated/retired process so long-lived sessions never accumulate entries.
    pub(crate) fn remove_process(&self, pid: ProcessId) {
        #[cfg(unix)]
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.entries.remove(&pid);
            inner.pid_seq.remove(&pid);
        }
        #[cfg(not(unix))]
        let _ = pid;
    }

    /// Withhold level-triggered I/O interest (both read and write, matching GNU
    /// `compute_input_wait_mask` `src/process.c:588-608` and `compute_write_mask`
    /// `src/process.c:659-676`) on `poller` for every process in `pids` whose fd
    /// is currently armed, discarding any stale request whose
    /// `seq <= pid_seq[pid]`.
    pub(crate) fn withhold_processes(&self, poller: &polling::Poller, pids: &[(ProcessId, u64)]) {
        #[cfg(unix)]
        {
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
                    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(entry.raw_fd) };
                    // Delete completely so neither `EPOLLIN`/`EPOLLOUT` (e.g. a
                    // locked `:nowait` connect socket) nor `EPOLLHUP`/`EPOLLERR`
                    // on a closed write end can spin `epoll_wait`.
                    let _ = poller.delete(borrowed);
                    entry.state = SchedulerWithholdState::Deleted;
                }
            }
        }
        #[cfg(not(unix))]
        let _ = (poller, pids);
    }

    /// Re-arm level-triggered I/O interest on `poller` for every withheld
    /// process in `pids`, discarding any stale request whose `seq <= pid_seq[pid]`.
    pub(crate) fn rearm_processes(&self, poller: &polling::Poller, pids: &[(ProcessId, u64)]) {
        #[cfg(unix)]
        {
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
                    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(entry.raw_fd) };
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
        #[cfg(not(unix))]
        let _ = (poller, pids);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn is_fd_withheld_for_test(
        &self,
        pid: ProcessId,
        raw_fd: std::os::fd::RawFd,
    ) -> bool {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(&pid).is_some_and(|list| {
            list.iter()
                .any(|e| e.raw_fd == raw_fd && e.state == SchedulerWithholdState::Deleted)
        })
    }

    #[cfg(all(test, unix))]
    pub(crate) fn pid_seq_for_test(&self, pid: ProcessId) -> Option<u64> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.pid_seq.get(&pid).copied()
    }
}

/// Opaque, unforgeable registration token for
/// `Box<dyn portable_pty::MasterPty + Send>`.
///
/// Its inner field is private to this module and it intentionally implements
/// neither `Default` nor any public constructor; the only constructor is
/// [`PollableResource::capture_registration_token`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct MasterPtyRegistrationToken(
    #[cfg(unix)] Option<std::os::fd::RawFd>,
    #[cfg(not(unix))] (),
);

/// RAII owner coupling a pollable OS resource `T` with the `Arc<Poller>` it is
/// registered on (soundness B5).
///
/// `PollRegistration` enforces `polling::Poller`'s delete-before-drop contract
/// by construction:
/// - `register` stores `(Arc::clone(poller), token)` in a `OnceLock` **before**
///   calling `add_to_poller`, and rejects registration on any second distinct
///   `Poller`. Capturing `token` once ensures `add_to_poller`,
///   `modify_on_poller`, and `unregister_from_poller` always target the same
///   descriptor even if an unsealed trait object's accessor could drift.
/// - `inner` is private and intentionally does **not** implement `DerefMut`, so
///   safe code cannot `std::mem::replace` or swap out a registered descriptor
///   without passing through [`Drop`] or [`Self::into_inner`].
/// - Both [`Drop::drop`] and [`Self::into_inner`] call
///   [`PollableResource::unregister_from_poller`] **before** `inner` is dropped
///   or moved out.
///
/// ## Failed `add_to_poller` behavior
///
/// If [`PollableResource::add_to_poller`] returns `Err` (for example `EEXIST`
/// on a re-registration, `EPERM`, `ENOMEM`, or a Windows read-ahead failure),
/// the `(Arc<Poller>, token)` binding stored in `OnceLock` is intentionally
/// **not** rolled back: a subsequent [`Drop`], [`Self::unregister`], or
/// [`Self::into_inner`] will still invoke `unregister_from_poller` on that
/// poller. This is safe because `self` exclusively owns the open descriptor
/// until after unregistration (so no unrelated actor can hold a registration
/// for that fd number), and all `polling` backends (epoll `ENOENT`, kqueue
/// missing filter, IOCP unknown waitable) treat deleting an unregistered
/// descriptor as a harmless no-op.
pub struct PollRegistration<T: PollableResource> {
    poller: std::sync::OnceLock<(Arc<polling::Poller>, T::RegistrationToken)>,
    withhold: std::sync::OnceLock<(Arc<SchedulerWithholdTable>, ProcessId)>,
    inner: std::mem::ManuallyDrop<T>,
}

impl<T: PollableResource> PollRegistration<T> {
    /// Wrap an unregistered pollable OS resource. See [`PollableResource`] for
    /// the descriptor ownership and lifetime invariants upheld by `T`.
    pub fn new(inner: T) -> Self {
        Self {
            poller: std::sync::OnceLock::new(),
            withhold: std::sync::OnceLock::new(),
            inner: std::mem::ManuallyDrop::new(inner),
        }
    }

    /// Register `self` on `poller`, binding `Arc::clone(poller)` (and a
    /// one-time descriptor token snapshot) for automatic cleanup on drop or
    /// [`Self::into_inner`].
    pub fn register(
        &self,
        poller: &Arc<polling::Poller>,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        let (recorded, token) = self
            .poller
            .get_or_init(|| (Arc::clone(poller), self.inner.capture_registration_token()));
        if !Arc::ptr_eq(recorded, poller) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "poll resource is already bound to a different Poller",
            ));
        }
        // SAFETY: `recorded` retains `Arc::clone(poller)` and `*token` was
        // returned by `self.inner.capture_registration_token()` on this exact
        // live `self.inner`; `inner` cannot be replaced via `&mut T` (no
        // `DerefMut`), and both `Drop` and `into_inner` call
        // `unregister_from_poller` with the same `*token` before `inner` can be
        // dropped or moved out.
        unsafe { self.inner.add_to_poller(poller, *token, event, mode) }
    }

    /// Register `self` on `poller` AND record its Unix descriptor in `withhold`
    /// under `pid` so the idle Green scheduler can withhold and re-arm
    /// level-triggered read interest without borrowing `World`.
    pub fn register_with_withhold(
        &self,
        poller: &Arc<polling::Poller>,
        withhold: &Arc<SchedulerWithholdTable>,
        pid: ProcessId,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        let res = self.register(poller, event, mode);
        if res.is_ok() {
            let _ = self.withhold.set((Arc::clone(withhold), pid));
            #[cfg(unix)]
            if let Some((_, token)) = self.poller.get()
                && let Some(raw_fd) = self.inner.scheduler_withhold_raw_fd(*token)
            {
                withhold.register_fd(pid, raw_fd, event, mode);
            }
        }
        res
    }

    /// Modify poll interest on `poller` if `self` is bound to `poller`.
    pub fn modify(
        &self,
        poller: &Arc<polling::Poller>,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        match self.poller.get() {
            Some((recorded, token)) if Arc::ptr_eq(recorded, poller) => {
                #[cfg(unix)]
                if let Some((withhold, pid)) = self.withhold.get()
                    && let Some(raw_fd) = self.inner.scheduler_withhold_raw_fd(*token)
                    && let Some(res) =
                        withhold.update_fd_on_modify(*pid, raw_fd, poller, event, mode)
                {
                    return res;
                }
                // SAFETY: `*token` was captured from this exact live
                // `self.inner` in `register`, and `self.inner` cannot be
                // replaced or dropped while borrowed here.
                unsafe { self.inner.modify_on_poller(poller, *token, event, mode) }
            }
            Some(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "poll resource is bound to a different Poller",
            )),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "poll resource has not been registered",
            )),
        }
    }

    /// Delete `self` from its recorded `Poller` (if any), keeping the poller
    /// binding so a later `register` on the same `Poller` can re-arm interest.
    pub fn unregister(&self) {
        if let Some((poller, token)) = self.poller.get() {
            #[cfg(unix)]
            if let Some((withhold, pid)) = self.withhold.get()
                && let Some(raw_fd) = self.inner.scheduler_withhold_raw_fd(*token)
            {
                withhold.unregister_fd(*pid, raw_fd);
            }
            // SAFETY: `*token` was captured from this exact live `self.inner`
            // in `register`, and `self.inner` has not been dropped or moved.
            unsafe { self.inner.unregister_from_poller(poller, *token) };
        }
    }

    /// Delete `self` from its recorded `Poller` (if any) and return the
    /// unwrapped inner resource.
    pub fn into_inner(mut self) -> T {
        if let Some((poller, token)) = self.poller.take() {
            #[cfg(unix)]
            if let Some((withhold, pid)) = self.withhold.take()
                && let Some(raw_fd) = self.inner.scheduler_withhold_raw_fd(token)
            {
                withhold.unregister_fd(pid, raw_fd);
            }
            // SAFETY: `token` was captured from this exact live `self.inner`
            // in `register`, and `self.inner` is moved only after this call.
            unsafe { self.inner.unregister_from_poller(&poller, token) };
        }
        // SAFETY: `self.poller` was already taken and dropped above, and
        // `mem::forget(self)` suppresses `Drop::drop` so `inner` is moved once.
        let inner = unsafe { std::mem::ManuallyDrop::take(&mut self.inner) };
        std::mem::forget(self);
        inner
    }
}

impl<T: PollableResource> Drop for PollRegistration<T> {
    fn drop(&mut self) {
        if let Some((poller, token)) = self.poller.get() {
            #[cfg(unix)]
            if let Some((withhold, pid)) = self.withhold.get()
                && let Some(raw_fd) = self.inner.scheduler_withhold_raw_fd(*token)
            {
                withhold.unregister_fd(*pid, raw_fd);
            }
            // SAFETY: `*token` was captured from this exact live `self.inner`
            // in `register`, and `self.inner` is dropped only after this call.
            unsafe { self.inner.unregister_from_poller(poller, *token) };
        }
        // SAFETY: `Drop::drop` runs once and `inner` is never accessed again.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.inner) };
    }
}

impl<T: PollableResource> std::ops::Deref for PollRegistration<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<T: PollableResource + Read> Read for PollRegistration<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<T: PollableResource + io::Write> io::Write for PollRegistration<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(unix)]
impl<T: PollableResource + AsRawFd> AsRawFd for PollRegistration<T> {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.inner.as_raw_fd()
    }
}

#[cfg(unix)]
impl<T: PollableResource + std::os::fd::AsFd> std::os::fd::AsFd for PollRegistration<T> {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.inner.as_fd()
    }
}

impl<T: PollableResource + std::fmt::Debug> std::fmt::Debug for PollRegistration<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollRegistration")
            .field("registered", &self.poller.get().is_some())
            .field("inner", &*self.inner)
            .finish()
    }
}

impl PollRegistration<TlsStream> {
    /// Mutably borrow the rustls `ClientConnection` and peer certificate list
    /// alongside a shared `&TcpStream` reference, so callers can drive TLS
    /// handshakes and I/O without being able to replace or drop the registered
    /// socket.
    pub fn with_rustls_mut<R>(
        &mut self,
        f: impl FnOnce(&mut rustls::ClientConnection, &TcpStream, &mut Vec<String>) -> R,
    ) -> R {
        match &mut *self.inner {
            TlsStream::Rustls(stream) => f(
                &mut stream.inner.conn,
                &stream.inner.sock,
                &mut stream.peer_certificates_pem,
            ),
        }
    }
}

// SAFETY: `ChildStatusSource` registers and deletes its owned `pidfd` on Linux
// and is uninhabited on non-Linux targets.
unsafe impl PollableResource for ChildStatusSource {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
            unsafe { poller.add_with_mode(&self.0.pidfd, event, mode) }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (poller, event, mode);
            match self.0 {}
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            poller.modify_with_mode(&self.0.pidfd, event, mode)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (poller, event, mode);
            match self.0 {}
        }
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        #[cfg(target_os = "linux")]
        {
            let _ = poller.delete(&self.0.pidfd);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = poller;
            match self.0 {}
        }
    }

    #[cfg(unix)]
    fn scheduler_withhold_raw_fd(&self, _token: ()) -> Option<std::os::fd::RawFd> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            Some(self.0.pidfd.as_raw_fd())
        }
        #[cfg(not(target_os = "linux"))]
        {
            match self.0 {}
        }
    }
}

// SAFETY: `ChildOutputReader` registers and deletes its own `AsFd` descriptor
// on Unix; on non-Unix targets pipes are not registered on the socket poller.
unsafe impl PollableResource for ChildOutputReader {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            use polling::AsSource;
            use std::os::fd::AsFd;
            // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
            unsafe { poller.add_with_mode(&self.as_fd().source(), event, mode) }
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, event, mode);
            Ok(())
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            poller.modify_with_mode(self.as_fd(), event, mode)
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, event, mode);
            Ok(())
        }
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            let _ = poller.delete(self.as_fd());
        }
        #[cfg(not(unix))]
        {
            let _ = poller;
        }
    }

    #[cfg(unix)]
    fn scheduler_withhold_raw_fd(&self, _token: ()) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        Some(self.as_raw_fd())
    }
}

// SAFETY: `std::fs::File` registers and deletes its own `AsFd` descriptor on
// Unix; on non-Unix targets child stdin pipes are not registered on `Poller`.
unsafe impl PollableResource for std::fs::File {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            use polling::AsSource;
            use std::os::fd::AsFd;
            // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
            unsafe { poller.add_with_mode(&self.as_fd().source(), event, mode) }
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, event, mode);
            Ok(())
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            poller.modify_with_mode(self.as_fd(), event, mode)
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, event, mode);
            Ok(())
        }
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            let _ = poller.delete(self.as_fd());
        }
        #[cfg(not(unix))]
        {
            let _ = poller;
        }
    }
}

// SAFETY: `portable_pty::MasterPty` owns its master fd on Unix
// (`UnixMasterPty` holds one fixed `FileDescriptor` for its entire lifetime).
// `capture_registration_token` snapshots `as_raw_fd()` once into the
// unforgeable private-field `MasterPtyRegistrationToken`, and `add_to_poller`,
// `modify_on_poller`, and `unregister_from_poller` are all `unsafe fn`s that
// require `token` to come from this exact live `self`, so safe code can neither
// forge a descriptor nor replay a token across objects or after drop.
unsafe impl PollableResource for Box<dyn portable_pty::MasterPty + Send> {
    type RegistrationToken = MasterPtyRegistrationToken;

    fn capture_registration_token(&self) -> Self::RegistrationToken {
        #[cfg(unix)]
        {
            MasterPtyRegistrationToken(self.as_raw_fd())
        }
        #[cfg(not(unix))]
        {
            MasterPtyRegistrationToken(())
        }
    }

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            let Some(raw_fd) = token.0 else {
                return Ok(());
            };
            // SAFETY: caller guarantees `token` came from this exact live
            // `self`'s `capture_registration_token`, `self` owns this open PTY
            // master descriptor until unregistration, and caller upholds
            // `PollableResource::add_to_poller`.
            unsafe {
                use polling::AsSource;
                let borrowed = std::os::fd::BorrowedFd::borrow_raw(raw_fd);
                poller.add_with_mode(&borrowed.source(), event, mode)
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, token, event, mode);
            Ok(())
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            let Some(raw_fd) = token.0 else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "PTY master has no raw fd",
                ));
            };
            // SAFETY: caller guarantees `token` came from this exact live
            // `self`'s `capture_registration_token` while `self` owns `raw_fd`.
            let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw_fd) };
            poller.modify_with_mode(borrowed, event, mode)
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, token, event, mode);
            Ok(())
        }
    }

    unsafe fn unregister_from_poller(
        &self,
        poller: &polling::Poller,
        token: Self::RegistrationToken,
    ) {
        #[cfg(unix)]
        {
            if let Some(raw_fd) = token.0 {
                // SAFETY: caller guarantees `token` came from this exact live
                // `self`'s `capture_registration_token` while `self` owns
                // `raw_fd`.
                let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw_fd) };
                let _ = poller.delete(borrowed);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (poller, token);
        }
    }

    #[cfg(unix)]
    fn scheduler_withhold_raw_fd(
        &self,
        token: Self::RegistrationToken,
    ) -> Option<std::os::fd::RawFd> {
        token.0
    }
}

// SAFETY: every `NetworkSocket` variant registers and deletes its single owned
// socket descriptor.
unsafe impl PollableResource for NetworkSocket {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
        unsafe {
            match self {
                Self::TcpStream(stream) => poller.add_with_mode(stream, event, mode),
                Self::TcpListener(listener) => poller.add_with_mode(listener, event, mode),
                Self::UdpSocket(socket) => poller.add_with_mode(socket, event, mode),
                #[cfg(unix)]
                Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => {
                    poller.add_with_mode(socket, event, mode)
                }
                #[cfg(unix)]
                Self::UnixStream(stream) => poller.add_with_mode(stream, event, mode),
                #[cfg(unix)]
                Self::UnixListener(listener) => poller.add_with_mode(listener, event, mode),
                #[cfg(unix)]
                Self::UnixDatagram(socket) => poller.add_with_mode(socket, event, mode),
            }
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        match self {
            Self::TcpStream(stream) => poller.modify_with_mode(stream, event, mode),
            Self::TcpListener(listener) => poller.modify_with_mode(listener, event, mode),
            Self::UdpSocket(socket) => poller.modify_with_mode(socket, event, mode),
            #[cfg(unix)]
            Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => {
                poller.modify_with_mode(socket, event, mode)
            }
            #[cfg(unix)]
            Self::UnixStream(stream) => poller.modify_with_mode(stream, event, mode),
            #[cfg(unix)]
            Self::UnixListener(listener) => poller.modify_with_mode(listener, event, mode),
            #[cfg(unix)]
            Self::UnixDatagram(socket) => poller.modify_with_mode(socket, event, mode),
        }
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        match self {
            Self::TcpStream(stream) => {
                let _ = poller.delete(stream);
            }
            Self::TcpListener(listener) => {
                let _ = poller.delete(listener);
            }
            Self::UdpSocket(socket) => {
                let _ = poller.delete(socket);
            }
            #[cfg(unix)]
            Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => {
                let _ = poller.delete(socket);
            }
            #[cfg(unix)]
            Self::UnixStream(stream) => {
                let _ = poller.delete(stream);
            }
            #[cfg(unix)]
            Self::UnixListener(listener) => {
                let _ = poller.delete(listener);
            }
            #[cfg(unix)]
            Self::UnixDatagram(socket) => {
                let _ = poller.delete(socket);
            }
        }
    }

    #[cfg(unix)]
    fn scheduler_withhold_raw_fd(&self, _token: ()) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        Some(match self {
            Self::TcpStream(stream) => stream.as_raw_fd(),
            Self::TcpListener(listener) => listener.as_raw_fd(),
            Self::UdpSocket(socket) => socket.as_raw_fd(),
            Self::SeqpacketStream(socket) | Self::SeqpacketListener(socket) => socket.as_raw_fd(),
            Self::UnixStream(stream) => stream.as_raw_fd(),
            Self::UnixListener(listener) => listener.as_raw_fd(),
            Self::UnixDatagram(socket) => socket.as_raw_fd(),
        })
    }
}

// SAFETY: `TlsStream` registers and deletes its single owned `TcpStream`.
unsafe impl PollableResource for TlsStream {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
        unsafe { poller.add_with_mode(self.tcp_stream(), event, mode) }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        poller.modify_with_mode(self.tcp_stream(), event, mode)
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        let _ = poller.delete(self.tcp_stream());
    }

    #[cfg(unix)]
    fn scheduler_withhold_raw_fd(&self, _token: ()) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        Some(self.tcp_stream().as_raw_fd())
    }
}

// SAFETY: `SerialPort` registers and deletes its owned serial fd (Unix) or
// read-ahead waitable event after cancelling overlapped I/O (Windows).
unsafe impl PollableResource for SerialPort {
    type RegistrationToken = ();

    fn capture_registration_token(&self) {}

    unsafe fn add_to_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            // SAFETY: caller upholds `PollableResource::add_to_poller` contract.
            unsafe { poller.add_with_mode(&self.0.fd, event, mode) }
        }
        #[cfg(windows)]
        {
            if !self.0.post_serial_read_ahead() {
                return Err(io::Error::other("Failed to arm serial read-ahead"));
            }
            let handle = self.0.serial_read_event_raw();
            // SAFETY: `handle` is owned by `self.0` and caller upholds
            // `PollableResource::add_to_poller` contract.
            unsafe { poller.add_waitable(handle, event, mode) }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (poller, event, mode);
            match self.0 {}
        }
    }

    unsafe fn modify_on_poller(
        &self,
        poller: &polling::Poller,
        _token: (),
        event: polling::Event,
        mode: polling::PollMode,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            poller.modify_with_mode(&self.0.fd, event, mode)
        }
        #[cfg(windows)]
        {
            self.0.with_serial_read_event(|read_event| {
                poller.modify_waitable(read_event, event, mode)
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (poller, event, mode);
            match self.0 {}
        }
    }

    unsafe fn unregister_from_poller(&self, poller: &polling::Poller, _token: ()) {
        #[cfg(unix)]
        {
            let _ = poller.delete(&self.0.fd);
        }
        #[cfg(windows)]
        {
            self.0.cancel_serial_read_ahead();
            let _ = self
                .0
                .with_serial_read_event(|read_event| poller.remove_waitable(read_event));
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = poller;
            match self.0 {}
        }
    }

    #[cfg(unix)]
    fn scheduler_withhold_raw_fd(&self, _token: ()) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        Some(self.0.fd.as_raw_fd())
    }
}

/// Operating-system resources owned by a live process connection.
///
/// GNU keeps Lisp process identity/status alive after `remove_process`, but
/// `deactivate_process` closes every descriptor immediately.  Keeping all
/// native handles in one Rust owner gives Neomacs the same lifetime split:
/// `Process` is durable Lisp-visible state, while replacing this bundle with
/// `Default::default()` drops every live handle as one operation.
///
/// Every poll-registrable descriptor is wrapped in [`PollRegistration`], which
/// holds `Arc<Poller>` and unregisters the descriptor on `Drop` or
/// `into_inner` before closing it (soundness B5).
#[derive(Default)]
pub struct LiveProcessIo {
    /// Pollable child-status wakeup source, where the platform exposes one.
    child_status_source: Option<PollRegistration<ChildStatusSource>>,
    /// The OS child this process owns, and GNU's `p->alive` for it.
    ///
    /// One slot for both spawn shapes -- the native pipe child handle and the
    /// `portable_pty` handle -- because they are the same obligation: each
    /// owns a `waitpid`, and GNU allows exactly one owner
    /// (src/process.c:1080-1088).  See `process/reap.rs`.
    child: ChildOwnership,
    /// OS-level output pipe for non-blocking reads (pipe mode).  With no
    /// explicit `:stderr`, this is one shared pipe carrying both stdout and
    /// stderr in the child's write order, as in GNU Emacs.
    child_stdout: Option<PollRegistration<ChildOutputReader>>,
    /// True once `child_stdout`'s fd has been placed in `O_NONBLOCK` mode, so
    /// subsequent reads skip redundant `fcntl(F_GETFL/F_SETFL)` syscalls.
    child_stdout_nonblocking: bool,
    /// Writable endpoint owned by a `make-pipe-process` connection.
    module_pipe_writer: Option<os_pipe::PipeWriter>,
    /// Real process that received this pipe's writer as its `:stderr`.
    ///
    /// GNU obtains this ordering relation from process-alist insertion order.
    /// Keeping the actual transfer owner here avoids confusing it with later
    /// processes that merely retain the same Lisp `:stderr` reference after
    /// the one writable endpoint has already been consumed.
    stderr_pipe_owner: Option<ProcessId>,
    /// PTY master handle for resize and I/O (PTY mode).
    pty_master: Option<PollRegistration<Box<dyn portable_pty::MasterPty + Send>>>,
    /// PTY reader for non-blocking reads from the master side.
    pty_reader: Option<PtyOutputReader>,
    /// PTY writer for sending input to the master side.
    pty_writer: Option<Box<dyn std::io::Write + Send>>,
    network_socket: Option<PollRegistration<NetworkSocket>>,
    /// Filesystem identity captured when binding a Unix listener. Exit cleanup
    /// must not unlink a different endpoint installed by an exit hook.
    #[cfg(unix)]
    unix_listener_path: Option<(PathBuf, u64, u64)>,
    pending_network_connect: Option<PendingNetworkConnect>,
    /// TLS-wrapped stream for encrypted network connections.
    tls_stream: Option<PollRegistration<TlsStream>>,
    tls_polling: TlsPolling,
    tls_handshake_owner: TlsHandshakeOwner,
    /// The open device behind a serial process.  GNU keeps one descriptor for
    /// both directions (`p->infd = fd; p->outfd = fd`, src/process.c:3216-3217),
    /// so this single slot is the read source AND the write source.
    ///
    /// It is `Option` only because `LiveProcessIo` is one struct for every
    /// process kind and `deactivate_process_io` empties it; a serial process
    /// cannot be BORN without one -- see [`ProcessManager::create_serial_process`].
    serial_port: Option<PollRegistration<SerialPort>>,
}

pub enum ChildOutputReader {
    Stdout(std::fs::File),
    Shared(os_pipe::PipeReader),
    #[cfg(all(any(test, feature = "test-support"), unix))]
    Injected(pipe_exit_test_support::PipeReader),
}

impl ChildOutputReader {
    /// Raw OS file descriptor when backed directly by an OS pipe/file rather
    /// than a test-injected `Read` wrapper.
    #[cfg(unix)]
    pub fn raw_os_fd(&self) -> Option<std::os::unix::io::RawFd> {
        use std::os::unix::io::AsRawFd;
        match self {
            Self::Stdout(file) => Some(file.as_raw_fd()),
            Self::Shared(pipe) => Some(pipe.as_raw_fd()),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(_) => None,
        }
    }
}

/// Test-only injected reader used by the re-homed system pipe tests.
///
/// The evaluator owns [`ChildOutputReader`], so the injection type must live
/// here: upper test crates construct it, and a lower crate cannot name an
/// upper crate's test module.  Compiled for the evaluator's own tests and for
/// upper test builds under `test-support`.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod pipe_exit_test_support {
    use super::ChildOutputReader;
    use std::collections::VecDeque;
    use std::io::{self, Read};
    use std::os::fd::{AsFd, AsRawFd, RawFd};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    /// Test-only read seam around a real owned pipe. The fixture's sole
    /// mutator injects interruptions; no global hooks, sleeps, signals or
    /// borrowed PIDs.
    pub struct PipeReader {
        reader: Box<ChildOutputReader>,
        steps: VecDeque<ReadStep>,
        calls: Arc<AtomicUsize>,
    }

    impl PipeReader {
        pub fn new(
            reader: Box<ChildOutputReader>,
            steps: VecDeque<ReadStep>,
            calls: Arc<AtomicUsize>,
        ) -> Self {
            Self {
                reader,
                steps,
                calls,
            }
        }
    }

    impl std::fmt::Debug for PipeReader {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("PipeReader")
                .field("fd", &self.reader.as_raw_fd())
                .field("steps", &self.steps)
                .field("calls", &self.calls)
                .finish()
        }
    }

    #[derive(Debug)]
    pub enum ReadStep {
        Prefix(usize),
        Interrupted,
    }

    impl Read for PipeReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            match self.steps.pop_front() {
                Some(ReadStep::Interrupted) => Err(io::ErrorKind::Interrupted.into()),
                Some(ReadStep::Prefix(limit)) => {
                    let len = buffer.len().min(limit);
                    self.reader.read(&mut buffer[..len])
                }
                None => self.reader.read(buffer),
            }
        }
    }

    impl AsRawFd for PipeReader {
        fn as_raw_fd(&self) -> RawFd {
            self.reader.as_raw_fd()
        }
    }

    impl AsFd for PipeReader {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.reader.as_fd()
        }
    }
}

/// A tracked process record.
pub struct Process {
    pub id: ProcessId,
    pub name: Value,
    pub command: Value,
    pub executable: Option<LispString>,
    pub kind: ProcessKind,
    pub proc_type: Value,
    pub status: Value,
    /// A child-status transition has been recorded, but GNU-style status
    /// notification (sentinel/default buffer message and optional reaping)
    /// still needs to run.
    pub status_notify_pending: bool,
    /// GNU's `p->tick` / `p->update_tick` (src/process.h:144-147), which is
    /// `status_notify`'s membership test (:7892) and NOT the same bit as
    /// `status_notify_pending` (GNU's `raw_status_new`).
    pub status_ticks: StatusChangeTicks,
    /// Kernel child-status transition delivered by the wait backend but not
    /// yet published to the process sentinel.  This includes stop/continue as
    /// well as exit/signal, mirroring GNU's `raw_status_new`.
    pub pending_status: Value,
    pub buffer: Value,
    pub childp: Value,
    /// Queued input entries `(STRING . (OFFSET . LENGTH))`, matching GNU's `write_queue`.
    pub write_queue: Value,
    /// Maximum bytes read by one `read_process_output` pass.
    pub readmax: usize,
    /// GNU's tri-state adaptive read buffering flag: 0=nil, 1=t, 2=other non-nil.
    pub adaptive_read_buffering: u8,
    /// Current adaptive read delay.
    pub read_output_delay: Duration,
    /// Whether the next non-targeted service pass should skip this process once.
    pub read_output_skip: bool,
    /// Whether this process participates in the exit confirmation query.
    pub exit_query_policy: ExitQueryPolicy,
    /// Process filter callback (or default marker symbol).
    pub filter: Value,
    /// Process sentinel callback (or default marker symbol).
    pub sentinel: Value,
    /// Server process log callback.
    pub log: Value,
    /// Process plist state.
    pub plist: Value,
    /// Pipe process attached to standard error.
    pub stderrproc: Value,
    /// Current decoding coding-system.
    pub coding_decode: Value,
    /// GNU's per-process `struct coding_system`, reduced to the fields that
    /// outlive a single read: the decoder's carryover and its
    /// `CODING_MODE_LAST_BLOCK` latch.  See [`ProcessCodingState`].
    pub coding_state: ProcessCodingState,
    /// Current encoding coding-system.
    pub coding_encode: Value,
    /// The coding and encoder continuation currently installed on the output fd.
    pub encoding_state: ProcessEncodingState,
    /// True once Lisp explicitly changes this process's coding system.
    pub coding_explicitly_set: bool,
    /// True after explicit process coding has deferred one terminal status
    /// notification so Lisp can observe decoded output before the sentinel.
    pub explicit_coding_status_deferred_once: bool,
    /// Inherit-coding-system flag.
    pub inherit_coding_system_flag: bool,
    /// Attached thread object.
    pub thread: Value,
    /// Which Lisp thread may read this process's output.  This is GNU's
    /// per-descriptor `fd_callback_info[fd].thread` (src/process.c:
    /// `set_proc_thread`), not the Lisp-visible `thread` slot above: GNU sets
    /// the two independently, and a network connection names its creator in
    /// `process-thread` while its descriptor stays unlocked.
    pub read_lock: ProcessReadLock,
    /// Last process-window-size columns value.
    pub window_cols: Option<i64>,
    /// Last process-window-size rows value.
    pub window_rows: Option<i64>,
    /// Terminal name reported by `process-tty-name`, when this process uses a tty.
    pub tty_name: Value,
    /// Whether stdin is tty-backed for this process.
    pub tty_stdin: bool,
    /// Whether stdout is tty-backed for this process.
    pub tty_stdout: bool,
    /// Whether stderr is tty-backed for this process.
    pub tty_stderr: bool,
    /// The child's real OS process id, captured at spawn time.  GNU's
    /// `Fprocess_id` returns this pid (`XPROCESS (process)->pid`); it is `None`
    /// for network/serial/pipe connections that have no OS child, and stays
    /// independent of the internal `ProcessId` used to key the manager.
    pub os_pid: Option<u32>,
    /// GNU's three write-side states, kept separate from bidirectional native
    /// resource ownership. See [`ProcessInputDisposition`].
    pub input_disposition: ProcessInputDisposition,
    /// True after Lisp explicitly called `process-send-eof' on this process.
    /// GNU can publish the ensuing pipe status in the same wait that reads
    /// output from that explicit EOF, while naturally exiting pipe children can
    /// remain `run' until a later wait.  PTY subprocesses have their own
    /// same-wait status rule.
    pub eof_sent_to_process: bool,
    /// Native resources exist only while this process has active I/O.
    /// Kept private so safe code cannot overwrite or drop registered poll
    /// sources via `std::mem::take` (soundness B5).
    live_io: LiveProcessIo,
    /// Current peer address for datagram network processes, as Lisp.
    pub datagram_address: Value,
    /// Current peer address for datagram network processes, as a Rust socket address.
    pub datagram_socket_addr: Option<SocketAddr>,
    /// Current peer address for Unix datagram network processes.
    #[cfg(unix)]
    pub datagram_unix_path: Option<PathBuf>,
    /// GNU-compatible GnuTLS initialization stage for this process.
    pub gnutls_initstage: GnutlsInitStage,
    /// Deferred parameters set by `gnutls-asynchronous-parameters`.
    pub gnutls_boot_parameters: Value,
    /// End-of-output marker, matching GNU's `p->mark`.
    pub mark: Value,
    /// Working directory for the subprocess, derived from
    /// `default-directory` at the time the process was created.
    /// If `None`, the child inherits the Rust process's cwd.
    pub default_directory: Option<PathBuf>,
    /// Total output bytes read from this process (`GNU p->nbytes_read`,
    /// `src/process.c:5869, 6190`). Persists on the `Process` record even after
    /// retirement so a thread waiting on `accept-process-output PROC` observes
    /// bytes read by another thread.
    pub nbytes_read: u64,
}

/// Manages the set of live processes.
///
/// Uses `polling::Poller` for efficient I/O multiplexing (epoll on Linux,
/// kqueue on macOS, wepoll on Windows) instead of sleep-based polling.
pub struct ProcessManager {
    /// Kept private so safe code outside `neovm-eval` cannot remove, clear, or
    /// overwrite a `Process` record while its `LiveProcessIo` descriptors are
    /// still registered in `wait_backend`'s poller (soundness B5).
    ///
    /// Uses `FxHashMap` rather than SipHash: `ProcessId` is an internal `u64`
    /// key looked up dozens of times per wait pass. `_reserved_hash_abi_pad`
    /// keeps `ProcessManager`'s inline `WorldSlot` footprint identical to the
    /// two `RandomState` hashers it replaced so `Context` offsets and JIT ABI
    /// do not shift.
    processes: FxHashMap<ProcessId, Process>,
    deleted_processes: FxHashMap<ProcessId, Process>,
    _reserved_hash_abi_pad: [u64; 4],
    // WorldSlot reserves ProcessManager's original size in Context. Keep the
    // new read cursor behind the word formerly occupied by next_id so adding
    // scheduling state does not shift Context's pinned offsets/JIT ABI.
    pub ids: Box<ProcessIdState>,
    /// GNU's file-scope `process_tick` (src/process.c:232-233), *"Number of
    /// events of change of status of a process"*.  Its `update_tick`
    /// counterpart (:234-235) lives in boxed [`ProcessIdState::update_tick`]
    /// so `status_notify` skips scanning `processes` when no status changed
    /// without growing `ProcessManager`.
    pub process_tick: u64,
    pub default_read_config: ProcessReadConfig,
    /// Environment variable overrides (for `setenv`/`getenv`).
    pub env_overrides: HashMap<LispString, Option<LispString>>,
    pub wait_backend: ProcessWaitBackend,
}

// Compile-time layout guards for `_reserved_hash_abi_pad`: `Context` embeds
// `WorldSlot<ProcessManager>` inline ahead of the JIT-pinned fields.
// `context_layout_test::every_context_offset_is_mains` pins the full table and
// `output_fairness::round_robin_cursor_preserves_process_manager_footprint`
// checks every host; these const assertions fail compilation immediately if a
// field change shifts `ProcessManager` or the JIT `Context` ABI on x86_64 Linux.
#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(any(test, feature = "test-support"))
))]
const _: () = {
    assert!(core::mem::size_of::<ProcessManager>() == 200);
};
#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    any(test, feature = "test-support")
))]
const _: () = {
    assert!(core::mem::size_of::<ProcessManager>() == 264);
};
// Release-profile pin matching `context_layout_test::every_context_offset_is_mains`
// (the source of truth for `Context` layout pins, including the -4144 shift from
// moving `visual_config` into World `GlobalState` in S3b.1 class 7, the -16
// shift from moving `input_rx` to the World host_input slot in the lift batch,
// the -184 shift from retiring superseded `tier_i: TierI` in ITU-2, the -16
// shift from deleting the dead `hash_table_test_registry` slot, and the -32
// shift from moving `require_stack`/`loads_in_progress` to World
// `GlobalState` slots in r7 B9, and the +64 shift from GNU's single-kboard
// state inside the inline `command_loop` slot: `KeyboardRuntime`'s input lock
// and kboard stack, +32, and each `KBoard`'s locked-out input queue, +32;
// and the -24 shift from dropping `KBoard`'s copies of the
// `defining-kbd-macro` and `last-kbd-macro` slots).
#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(debug_assertions),
    not(any(test, feature = "test-support"))
))]
const _: () = {
    assert!(core::mem::offset_of!(super::super::Context, processes) == 4800);
    assert!(core::mem::offset_of!(super::super::Context, jit_root_stack_ptr) == 6496);
};

/// Process allocation and round-robin discovery share one manager lifetime.
pub struct ProcessIdState {
    pub next_id: ProcessId,
    /// Resume live reads after this source, like GNU's last_read_channel.
    pub last_read_process: ProcessId,
    /// GNU's file-scope `update_tick` (src/process.c:234-235), *"Last value of
    /// process_tick for which status_notify has been run"*.
    pub update_tick: u64,
    /// #776: ids in `deleted_processes` whose fields are armed as ephemerons
    /// for the in-flight collection. They stay in `deleted_processes` so Lisp
    /// running during a concurrent mark can still resolve the process; the
    /// root trace skips them and the ephemeron fixpoint decides their fields.
    /// Boxed with the rest of this state, so ProcessManager's pinned size and
    /// the Context/JIT layout are unchanged.
    pub armed_retired_processes: std::collections::HashSet<ProcessId>,
    /// #776: records retired since the last major that the automatic driver
    /// still owes their deciding major. A non-empty set forces at most ONE
    /// major per retirement batch; the driver clears each id when that major
    /// is armed, and later automatic cycles may be minors that trace the
    /// record as an ordinary root again. Written by retirement (insert) and
    /// by the major arming in take_retired_processes_for_gc.
    pub must_force_major: std::collections::HashSet<ProcessId>,
    /// Heap collection count when the current automatic batch was armed.
    /// Finish compares it: a cycle that completed settles the taken records,
    /// while an abandoned cycle puts their forced-major debt back.
    pub armed_retired_generation: Option<usize>,
    /// Reusable read buffer for `read_*_output_result` so each async read
    /// avoids allocating and zero-filling a fresh `read-process-output-max`
    /// buffer (64 KiB by default, up to 1 MiB+). Kept inside boxed
    /// `ProcessIdState` so `ProcessManager`'s pinned size in `Context` is
    /// unchanged.
    pub(crate) read_scratch: ProcessReadScratch,
    /// Processes whose read interest is withheld from the shared poller
    /// because a wait of a thread their [`ProcessReadLock`] excludes saw them
    /// ready.  GNU leaves such a descriptor out of that thread's select mask
    /// (src/process.c:585-676); with one level-triggered poller shared by
    /// every waiting owner, the descriptor leaves the poller until a wait the
    /// lock admits begins, so a ready locked process neither wakes nor spins
    /// a thread that may not read it.
    pub(crate) lock_withheld_reads: Vec<ProcessId>,
    /// Weak link to the started Green `Control` so every GNU
    /// `deactivate_process`-equivalent teardown path removes the process from
    /// `FdWaitTable` (zero entry leaks) and new/updated processes sync
    /// incrementally without per-wait full-table snapshots.
    pub(crate) green_fd_wait_control: Option<std::sync::Weak<super::super::green::Control>>,
    /// Leaf-locked descriptor table shared with `GreenSelectHandle` so the idle
    /// scheduler can withhold ready level-triggered fds locked to an out-of-select
    /// thread without borrowing `World`.
    pub(crate) scheduler_withhold: Arc<SchedulerWithholdTable>,
}

/// GNU `fd_callback_info[fd].thread`: the one Lisp thread whose waits may
/// read a process's output, or none.  GNU sets it in exactly three places:
/// `create_process` (a subprocess, to its creator, src/process.c:2272),
/// `set-process-thread` (:1482), and `server_accept_connection` (an accepted
/// client, to the server's thread, :5137-5151).  `update_processes_for_thread_death`
/// (:969-989) clears it.  Status changes are not locked: `status_notify`
/// runs sentinels and drains a dead process's output in whichever thread
/// waits (:7873-7940).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessReadLock {
    #[default]
    Unlocked,
    /// Native key of the locking thread in the World's `ThreadManager`
    /// (0 for main).
    Thread(u64),
}

impl ProcessReadLock {
    /// Whether a wait of the thread with native key READER may read.
    #[inline]
    pub fn admits(self, reader: u64) -> bool {
        match self {
            Self::Unlocked => true,
            Self::Thread(owner) => owner == reader,
        }
    }

    /// Convert to `FdWaitTable`'s lock representation.
    #[inline]
    pub const fn to_fd_owner_lock(self) -> super::super::green::FdOwnerLock {
        match self {
            Self::Unlocked => super::super::green::FdOwnerLock::Unlocked,
            Self::Thread(owner) => super::super::green::FdOwnerLock::Thread(owner),
        }
    }

    /// The excluded owner when READER may not read.
    #[inline]
    pub fn excluding_owner(self, reader: u64) -> Option<u64> {
        match self {
            Self::Thread(owner) if owner != reader => Some(owner),
            Self::Unlocked | Self::Thread(_) => None,
        }
    }
}

/// Opaque, thread-safe handle a cross-thread producer uses to wake the blocked
/// evaluator after publishing work, via cross-platform `Poller::notify()`.
///
/// This is the platform-agnostic replacement for the Unix-only wakeup pipe: it
/// works identically on Linux/macOS/Windows (the `polling` crate maps `notify`
/// onto eventfd/pipe/IOCP as appropriate) and is one-shot + remembered if no
/// waiter is currently blocked, so `send`-then-`notify` never loses a wakeup.
#[derive(Clone)]
pub struct WaitNotifier {
    pub poller: Arc<polling::Poller>,
    pub notification_pending: Arc<NotificationLatch>,
}

/// Test-only native-connect observation types (moved down from the system
/// crate: eval cannot name system, and the wait backend owns the slot).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct NativeConnectWritable {
    pub process: ProcessId,
    pub owner: std::thread::ThreadId,
}

#[cfg(any(test, feature = "test-support"))]
impl NativeConnectWritable {
    pub fn process(&self) -> ProcessId {
        self.process
    }
    pub fn owner(&self) -> std::thread::ThreadId {
        self.owner
    }
}

#[cfg(any(test, feature = "test-support"))]
pub struct NativeConnectObserver {
    pub process: ProcessId,
    pub owner: std::thread::ThreadId,
    pub callback: Box<dyn FnOnce(NativeConnectWritable) + Send>,
}

#[cfg(any(test, feature = "test-support"))]
impl std::fmt::Debug for NativeConnectObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeConnectObserver")
            .field("process", &self.process)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(NativeConnectObserver: Send, std::fmt::Debug);
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_not_impl_any!(NativeConnectObserver: Clone, Copy);
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(NativeConnectWritable: Send, std::fmt::Debug);
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_not_impl_any!(NativeConnectWritable: Clone, Copy);

/// Test-only storage for a consumed native-connect observation.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default, Debug)]
#[repr(transparent)]
pub struct NativeConnectObservationSlot(pub std::sync::Mutex<Option<NativeConnectObserver>>);

#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(NativeConnectObservationSlot: Send, Sync, std::fmt::Debug);
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_not_impl_any!(NativeConnectObservationSlot: Clone, Copy);
#[cfg(all(
    any(test, feature = "test-support"),
    target_arch = "x86_64",
    target_os = "linux"
))]
static_assertions::const_assert_eq!(std::mem::size_of::<NativeConnectObservationSlot>(), 40);

/// Refusal to observe this fixture's actual pending TCP owner state.
///
/// Moved down from the system process vocabulary (peer 02:5xZ pattern: the
/// pending-connect observation types live with the evaluator state they
/// describe; the system copies had no users).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, thiserror::Error)]
pub(crate) enum PendingConnectObservationError {
    #[error("pending connect process missing")]
    MissingProcess,
    #[error("Main reached Select after connect was already decoded")]
    AlreadyDecoded,
    #[error("expected pending TCP connect")]
    NotPendingTcp,
    #[error("pending connect socket missing")]
    MissingSocket,
    #[error("expected TCP stream")]
    NotTcpStream,
    #[error("pending connect poller missing")]
    MissingBackend,
}
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(PendingConnectObservationError: std::error::Error, Send, Sync);

/// Native-only proof for the one pending TCP connect in a Green test.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(crate) struct MainConnectPending {
    process: ProcessId,
}
#[cfg(any(test, feature = "test-support"))]
impl MainConnectPending {
    pub(crate) fn process(&self) -> ProcessId {
        self.process
    }
}
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_impl_all!(MainConnectPending: Send, std::fmt::Debug);
#[cfg(any(test, feature = "test-support"))]
static_assertions::assert_not_impl_any!(MainConnectPending: Clone, Copy);

pub struct ProcessWaitBackend {
    /// A per-backend, one-shot scheduling gate for input-wakeup regressions.
    /// Installation and consumption are synchronized; callbacks own no Lisp state.
    #[cfg(any(test, feature = "test-support"))]
    pub before_next_wait: std::sync::Mutex<Option<Box<dyn FnOnce(BackendWaitEntry) + Send>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub native_connect_observer: NativeConnectObservationSlot,
    #[cfg(unix)]
    pub(crate) signal_fd: Option<std::os::fd::RawFd>,
    /// I/O multiplexer for process descriptors and cross-thread notifications.
    ///
    /// Shared (`Arc`) so any cross-thread producer can wake a blocked
    /// `poller.wait()` via the cross-platform `Poller::notify()` — the basis for
    /// the unified single-poll wait loop (no per-OS wakeup pipe needed).
    pub poller: Option<Arc<polling::Poller>>,
    /// Semantic cause paired with the poller's eventless notify wakeup.
    ///
    /// A bool is sufficient because notifications are coalescing readiness,
    /// not a count: one wake tells the evaluator to service published work.
    pub notification_pending: Arc<NotificationLatch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessWaitBackendInterest {
    ProcessesOnly,
    NotificationsOnly,
    NotificationsAndProcesses,
}

/// Pure-Rust per-process OS readiness interest flags (zero Lisp `Value`s).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessWaitInterestFlags {
    pub readable: bool,
    pub writable: bool,
    pub child_status: bool,
}

/// Pure-Rust, zero-Lisp-`Value` snapshot of per-process OS wait interests
/// captured while QSBR-pinned so [`ProcessWaitBackend::wait_for_events_snapshot`]
/// can block unpinned without borrowing `&ProcessManager`, `&Process`, or any
/// Lisp `Value` (G6 / B.5).
#[derive(Debug, Default)]
pub struct ProcessWaitInterestSnapshot {
    flags: FxHashMap<ProcessId, ProcessWaitInterestFlags>,
    async_dns_ready: Vec<(ProcessId, Arc<AtomicBool>)>,
}

enum ProcessWaitInterestSource<'a> {
    Live(&'a FxHashMap<ProcessId, Process>),
    Snapshot(&'a ProcessWaitInterestSnapshot),
}

impl ProcessWaitInterestSource<'_> {
    #[inline]
    fn is_readable(&self, id: ProcessId) -> bool {
        match self {
            Self::Live(processes) => processes.get(&id).is_some_and(|process| {
                process_has_readable_process_io(process)
                    || process_has_pending_tls_handshake_io(process)
                    || process_has_observable_child_status(process)
            }),
            Self::Snapshot(snapshot) => snapshot.flags.get(&id).is_some_and(|f| f.readable),
        }
    }

    #[inline]
    fn is_writable(&self, id: ProcessId) -> bool {
        match self {
            Self::Live(processes) => processes.get(&id).is_some_and(|process| {
                process.live_io.pending_network_connect.is_some()
                    || process_has_pending_tls_handshake_io(process)
                    || !process.write_queue.is_nil()
            }),
            Self::Snapshot(snapshot) => snapshot.flags.get(&id).is_some_and(|f| f.writable),
        }
    }

    #[inline]
    fn has_observable_child_status(&self, id: ProcessId) -> bool {
        match self {
            Self::Live(processes) => processes
                .get(&id)
                .is_some_and(process_has_observable_child_status),
            Self::Snapshot(snapshot) => snapshot.flags.get(&id).is_some_and(|f| f.child_status),
        }
    }

    fn extend_ready_async_dns(&self, out: &mut Vec<ProcessId>) {
        match self {
            Self::Live(processes) => {
                out.extend(processes.iter().filter_map(|(id, process)| {
                    process_has_ready_async_dns(process).then_some(*id)
                }));
            }
            Self::Snapshot(snapshot) => {
                out.extend(
                    snapshot
                        .async_dns_ready
                        .iter()
                        .filter_map(|(id, ready)| ready.load(Ordering::Acquire).then_some(*id)),
                );
            }
        }
    }
}

impl ProcessManager {
    /// Capture a pure-Rust, zero-Lisp-`Value` snapshot of every process's
    /// OS readiness interest and async-DNS readiness atomic handle WHILE
    /// QSBR-pinned (G6 / B.5).
    pub fn snapshot_wait_interests(&self) -> ProcessWaitInterestSnapshot {
        let mut flags =
            FxHashMap::with_capacity_and_hasher(self.processes.len(), Default::default());
        let mut async_dns_ready = Vec::new();
        for (&id, process) in &self.processes {
            let child_status = process_has_observable_child_status(process);
            let readable = process_has_readable_process_io(process)
                || process_has_pending_tls_handshake_io(process)
                || child_status;
            let writable = process.live_io.pending_network_connect.is_some()
                || process_has_pending_tls_handshake_io(process)
                || !process.write_queue.is_nil();
            flags.insert(
                id,
                ProcessWaitInterestFlags {
                    readable,
                    writable,
                    child_status,
                },
            );
            if let Some(PendingNetworkConnect::Dns(request)) =
                process.live_io.pending_network_connect.as_ref()
            {
                async_dns_ready.push((id, Arc::clone(&request.ready)));
            }
        }
        ProcessWaitInterestSnapshot {
            flags,
            async_dns_ready,
        }
    }
}

/// A native pre-Poller observation, after pending signal/notification checks.
/// This reports entry to the wait boundary, not proof of a kernel-blocked task.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendWaitEntry {
    pub requested_timeout: Duration,
    pub interest: ProcessWaitBackendInterest,
}

/// GNU `coding->mode & CODING_MODE_LAST_BLOCK` for a process's decoder.
///
/// A latch and not a boolean argument, because `read_process_output` READS and
/// RAISES it in the same three lines and behaves differently on each side of
/// the transition (src/process.c:6315-6321):
///
/// ```c
///   if (nbytes <= 0)
///     {
///       if (nbytes < 0 || coding->mode & CODING_MODE_LAST_BLOCK)
///         { SAFE_FREE_UNBIND_TO (count, Qnil); return nbytes; }
///       coding->mode |= CODING_MODE_LAST_BLOCK;
///     }
/// ```
///
/// It is never lowered, and it lives on the process rather than on the read
/// because GNU's `coding` here IS the process's own `struct coding_system`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LastBlock {
    /// No read has returned zero bytes yet.
    #[default]
    NotReached,
    /// A read returned zero bytes and raised the flag.  Every later zero-byte
    /// read returns immediately.
    Reached,
}

/// GNU keeps ONE `struct coding_system` per process for the process's whole
/// life -- `proc_decode_coding_system[channel]`, set up by
/// `setup_process_coding_systems` (src/process.c:8395-8407) and read back by
/// every `read_process_output` (:6238) -- and some of its fields are facts
/// about the PROCESS rather than about a single read:
///
/// * `coding->carryover` / `carryover_bytes`, the trailing bytes the decoder
///   could not consume.  Written AFTER the decode (:6448-6457) and prepended
///   to the next read (:6252-6254).
/// * `coding->mode & CODING_MODE_LAST_BLOCK`, raised exactly once by the first
///   read that returns nothing (:6313-6321) and never lowered.
///
/// This port had the first as a bare `Vec<u8>` on the process and the second
/// nowhere at all: every call site worked out a `flush` boolean for itself, and
/// "flush" happened to mean "there is carryover left" -- which is why the EOF
/// read of a process with no carryover decoded nothing where GNU decodes zero
/// bytes and runs the coding system's `:post-read-conversion` for it.  One
/// struct is what GNU has, and it is what makes the two impossible to update
/// independently.
#[derive(Clone, Debug, Default)]
pub struct ProcessCodingState {
    pub carryover: Vec<u8>,
    pub(crate) last_block: LastBlock,
    pub decoder: neovm_text::encoding::CodingDecoderState,
}

/// Whether GNU's installed output descriptor invokes an encoding engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProcessEncodingEligibility {
    Required,
    Bypass,
}

/// A descriptor groups its coding identity, setup flags, and continuation.
/// Fields stay private so changing identity cannot retain another codec's state.
#[derive(Clone, Debug)]
pub struct ProcessEncodingDescriptor {
    pub coding: neovm_text::encoding::RuntimeCodingSystem,
    pub(crate) raw_coding: neovm_text::encoding::RuntimeCodingSystem,
    pub(crate) eligibility: ProcessEncodingEligibility,
    pub encoder: neovm_text::encoding::CodingEncoderState,
}

#[derive(Clone, Debug, Default)]
pub enum ProcessEncodingState {
    /// Manager-only records have no Context with which to perform GNU setup.
    #[default]
    Uninitialized,
    Active(ProcessEncodingDescriptor),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkSocketOption {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Bindtodevice,
    Broadcast,
    Dontroute,
    Keepalive,
    Linger,
    Oobinline,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Priority,
    Reuseaddr,
    Nodelay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkSocketType {
    Stream,
    // Kept on Windows for the internal UDP backend; public availability is
    // guarded by NETWORK_PROCESS_CAPABILITIES before Lisp reaches dispatch,
    // as in GNU process.c and Windows BROKEN_DATAGRAM_SOCKETS.
    Datagram,
    #[cfg(unix)]
    Seqpacket,
}

/// The GNU-visible network capabilities backed by this build.
///
/// Keep advertisement and argument acceptance tied to this vocabulary. OS
/// support alone is not sufficient: native GNU Windows deliberately disables
/// datagrams through BROKEN_DATAGRAM_SOCKETS (nt/inc/ms-w32.h:94).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkProcessCapability {
    SocketOption(NetworkSocketOption),
    Server,
    Service,
    Ipv6,
    Ipv4,
    Local,
    SocketType(NetworkSocketType),
    Nowait,
}

/// Finished GNU subfeature order: src/process.c:9065-9097 conses both its
/// ADD_SUBFEATURE calls and socket_options[] entries, reversing source order.
pub const NETWORK_PROCESS_CAPABILITIES: &[NetworkProcessCapability] = &[
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Nodelay),
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Reuseaddr),
    #[cfg(any(target_os = "linux", target_os = "android"))]
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Priority),
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Oobinline),
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Linger),
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Keepalive),
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Dontroute),
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Broadcast),
    #[cfg(any(target_os = "linux", target_os = "android"))]
    NetworkProcessCapability::SocketOption(NetworkSocketOption::Bindtodevice),
    NetworkProcessCapability::Server,
    NetworkProcessCapability::Service,
    NetworkProcessCapability::Ipv6,
    NetworkProcessCapability::Ipv4,
    #[cfg(unix)]
    NetworkProcessCapability::Local,
    #[cfg(unix)]
    NetworkProcessCapability::SocketType(NetworkSocketType::Seqpacket),
    #[cfg(unix)]
    NetworkProcessCapability::SocketType(NetworkSocketType::Datagram),
    NetworkProcessCapability::Nowait,
];

impl NetworkProcessCapability {
    pub fn is_supported(self) -> bool {
        NETWORK_PROCESS_CAPABILITIES.contains(&self)
    }

    fn value(self) -> Value {
        match self {
            Self::SocketOption(option) => option.keyword().value(),
            Self::Server => Value::list(vec![Value::keyword("server"), Value::T]),
            Self::Service => Value::list(vec![Value::keyword("service"), Value::T]),
            Self::Ipv6 => Value::list(vec![Value::keyword("family"), Value::symbol("ipv6")]),
            Self::Ipv4 => Value::list(vec![Value::keyword("family"), Value::symbol("ipv4")]),
            Self::Local => Value::list(vec![Value::keyword("family"), Value::symbol("local")]),
            Self::SocketType(socket_type) => {
                let value = match socket_type {
                    NetworkSocketType::Stream => Value::NIL,
                    NetworkSocketType::Datagram => Value::symbol("datagram"),
                    #[cfg(unix)]
                    NetworkSocketType::Seqpacket => Value::symbol("seqpacket"),
                };
                Value::list(vec![Value::keyword("type"), value])
            }
            Self::Nowait => Value::list(vec![Value::keyword("nowait"), Value::T]),
        }
    }
}

impl NetworkSocketType {
    pub fn from_value(value: &Value) -> Option<Self> {
        if value.is_nil() {
            return Some(Self::Stream);
        }
        let socket_type = match value.as_bare_symbol_name()? {
            "datagram" => Self::Datagram,
            #[cfg(unix)]
            "seqpacket" => Self::Seqpacket,
            _ => return None,
        };
        NetworkProcessCapability::SocketType(socket_type)
            .is_supported()
            .then_some(socket_type)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NetworkSocketOptionSpec {
    pub keyword: ProcessKeyword,
    pub option: NetworkSocketOption,
    pub value: Value,
}

#[derive(Debug)]
pub enum PendingNetworkConnect {
    Tcp {
        remaining_addrs: Vec<SocketAddr>,
        socket_options: Vec<NetworkSocketOptionSpec>,
    },
    Dns(PendingDnsRequest),
    #[cfg(unix)]
    Local,
}

#[derive(Debug)]
pub struct PendingDnsRequest {
    pub host: String,
    pub receiver: mpsc::Receiver<Result<Vec<SocketAddr>, String>>,
    pub ready: Arc<AtomicBool>,
    pub socket_options: Vec<NetworkSocketOptionSpec>,
}

// Sibling process-state definitions (A3 part 3b).

/// GNU-compatible GnuTLS process initialization stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive)]
#[repr(i64)]
pub enum GnutlsInitStage {
    Empty = 0,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    CredAlloc = 1,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Files = 2,
    Callbacks = 3,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Init = 4,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Priority = 5,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    CredSet = 6,
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    TransportPointersSet = 7,
    HandshakeTried = 8,
    Ready = 9,
}

/// What a Lisp send should do with bytes after the process's write side has
/// changed state.
///
/// GNU represents this with `p->outfd`: a live descriptor accepts bytes,
/// `process-send-eof` replaces it with `/dev/null`, and EPIPE sets it to -1.
/// Neomacs keeps bidirectional sockets, TLS streams, and serial ports in one
/// Rust owner, so dropping the owner to express a closed write side would also
/// discard still-readable output. Naming the three states preserves GNU's
/// half-connection semantics independently of resource ownership.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessInputDisposition {
    #[default]
    Connected,
    Discard,
    Disconnected,
}

/// OS socket owned by a network process.
///
/// GNU Emacs keeps the concrete socket type in the process record
/// (`socktype`, `is_server`, and fd slots).  Keep the Rust side explicit as
/// well, so listener-only operations and stream I/O cannot be confused.
#[derive(Debug)]
pub enum NetworkSocket {
    TcpStream(TcpStream),
    TcpListener(TcpListener),
    UdpSocket(UdpSocket),
    #[cfg(unix)]
    SeqpacketStream(Socket),
    #[cfg(unix)]
    SeqpacketListener(Socket),
    #[cfg(unix)]
    UnixStream(UnixStream),
    #[cfg(unix)]
    UnixListener(UnixListener),
    #[cfg(unix)]
    UnixDatagram(UnixDatagram),
}

impl NetworkSocket {
    /// GNU's process `:type` name for this socket.
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::TcpStream(_) => "tcp-stream",
            Self::TcpListener(_) => "tcp-listener",
            Self::UdpSocket(_) => "udp-socket",
            #[cfg(unix)]
            Self::SeqpacketStream(_) => "seqpacket-stream",
            #[cfg(unix)]
            Self::SeqpacketListener(_) => "seqpacket-listener",
            #[cfg(unix)]
            Self::UnixStream(_) => "unix-stream",
            #[cfg(unix)]
            Self::UnixListener(_) => "unix-listener",
            #[cfg(unix)]
            Self::UnixDatagram(_) => "unix-datagram",
        }
    }
}

/// GNU's `p->alive`, with the pid attached to the arm that may use it.
///
/// [`Default`] is [`Self::NotAChild`], which is what ledger 165's finding
/// needs: a pipe, network or serial connection has no pid at all, so
/// `get_child_status`'s `eassert (child > 0)` (src/sysdep.c:462) is a state
/// this enum cannot enter rather than a check inside a loop.
#[derive(Default)]
pub enum ChildOwnership {
    /// No child was ever spawned: `make-pipe-process`,
    /// `make-network-process`, `make-serial-process`, and the harness-only
    /// records with no OS backing.
    #[default]
    NotAChild,
    /// GNU's `p->alive == 1`.
    Unreaped(ReapableChild),
    /// GNU's `p->alive == 0`: the pid has gone back to the OS.
    ///
    /// It carries nothing, and that is the point -- there is no pid here for
    /// `kill(2)` or `waitpid(2)` to be given.  The terminal STATUS is not kept
    /// here either, because `Process::pending_status`/`Process::status` is
    /// where this port records it, exactly as GNU records it in
    /// `p->raw_status` rather than in `p->alive`.
    Reaped,
    /// The sole unreaped handle belongs to the deferred registry. This process
    /// cannot signal or wait for it again; native completion performs the reap.
    Deferred,
}

impl ChildOwnership {
    /// Whether a child was ever spawned -- live or already reaped.
    ///
    /// This is *not* `p->alive`: a reaped child is still a child, and the
    /// `Real`-process predicates that ask "does this record have OS backing?"
    /// mean this question rather than the liveness one.
    pub fn has_child(&self) -> bool {
        !matches!(self, Self::NotAChild)
    }
}

/// Which kind of child handle a spawn left behind.
///
/// Both own a reap of their own -- `std::process::Child::try_wait` and
/// `portable_pty::Child::try_wait` are each a `waitpid` -- which is exactly
/// why neither may be reachable from anywhere else.
pub enum ChildHandle {
    /// `SpawnedChild` (`posix_spawn` or `std::process::Command`): every live
    /// pipe and Unix PTY spawn (plain PTY and `:stderr`-split PTY alike).
    Pipe(Box<SpawnedChild>),
    /// `portable_pty`'s trait-object child handle (retained for deferred-reap
    /// mock-child unit tests).
    Pty(Box<dyn portable_pty::Child + Send + Sync>),
}

/// A child this port spawned and has **not** reaped: GNU's `p->alive == 1`,
/// carrying the pid that authorises `waitpid` and `kill` on it.
///
/// Production code constructs this exclusively via
/// `ChildOwnership::of_pipe_child`, so the handles whose `try_wait` is a reap
/// are not reachable from outside this module.
pub struct ReapableChild {
    /// GNU's `p->pid` as a CAPABILITY.
    ///
    /// `Process::os_pid` keeps the same number for `Fprocess_id`, which GNU
    /// also keeps after the reap; this copy is the one that authorises a
    /// syscall, and it disappears with the reap.
    pub pid: u32,
    pub handle: ChildHandle,
}

#[derive(Clone, Copy, Debug)]
pub enum PtyReadInterest {
    Monitored,
    DrainOnly,
}

/// Owned by one process manager, with the same Send contract as its reader.
/// No shared or thread-local state is involved: the owning mutator alone
/// changes interest, and both states retain the descriptor for status_notify.
pub struct PtyOutputReader {
    pub reader: Box<dyn Read + Send>,
    pub interest: PtyReadInterest,
}

/// GNU's `p->tick` / `p->update_tick` pair (src/process.h:144-147):
///
/// ```c
///     /* Event-count of last event in which this process changed status.  */
///     EMACS_INT tick;
///     /* Event-count of last such event reported.  */
///     EMACS_INT update_tick;
/// ```
///
/// It is one value rather than two fields because the only assignment GNU ever
/// makes to `update_tick` is `p->update_tick = p->tick;` -- at :7894 and again
/// at :7935 -- so [`Self::notified`] takes no argument and *"notified a tick
/// this process never reached"* is not a state that can be written.
///
/// This is deliberately NOT the same bit as `status_notify_pending`, which is
/// GNU's `raw_status_new`: GNU keeps them apart and sets them independently
/// (`Fdelete_process` at :1123-1128 and `process_send_signal` at :7176-7178
/// both CLEAR `raw_status_new` and MOVE the tick in the same breath).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusChangeTicks {
    /// GNU `p->tick`.
    pub changed: u64,
    /// GNU `p->update_tick`.
    pub notified: u64,
}

// Platform process-state leaves (A3 part 3c): the per-backend Source/Device
// definitions are cfg-congruent with the backend module selection in
// sys/mod.rs (linux vs fallback) and sys/serial.rs (unix vs unsupported).

#[cfg(target_os = "linux")]
pub struct Source {
    pub pidfd: OwnedFd,
}

#[cfg(not(target_os = "linux"))]
pub enum Source {}

#[cfg(unix)]
pub struct Device {
    pub fd: OwnedFd,
}

/// The Win32 serial device: GNU's `fd_info[fd]` + `child_process` pair for a
/// `FILE_SERIAL` fd, folded into one owned value (src/w32.c:11098-11136).
///
/// GNU keeps a CRT fd, a `child_process` slot with a reader THREAD that blocks
/// in one-char overlapped reads, and `char_avail`/`char_consumed` events that
/// thread and `sys_select` hand the fd over with (src/w32proc.c:1688-1726).
/// There is no CRT fd here, and the thread is unnecessary: the read-ahead's
/// manual-reset completion event IS `char_avail`, and the poller can wait on a
/// waitable handle directly (`polling`'s IOCP backend), so the main thread can
/// both arm and consume the read-ahead and the handshake events collapse into
/// one.
#[cfg(windows)]
pub struct Device {
    /// The COM-port handle, opened with `FILE_FLAG_OVERLAPPED` (w32.c:11100).
    handle: OwnedHandle,
    /// GNU `fd_info[fd].cp->ovl_read` + `cp->chr`: the one-char read-ahead.
    /// Boxed so the `OVERLAPPED` -- which the kernel writes into while the
    /// read is posted -- never moves, whatever moves the enclosing `Process`.
    /// `Mutex` because the poll registration methods take `&self` while
    /// `io::Read` takes `&mut`; both run on the main thread, so the lock is
    /// uncontended.
    read: std::sync::Mutex<Box<SerialReadAhead>>,
    /// GNU `cp->ovl_write.hEvent` (w32.c:11131-11133).
    write_event: OwnedHandle,
}

/// The posted one-char overlapped read that gives the port its readable edge,
/// the equivalent of GNU's `_sys_read_ahead` state (src/w32.c:8969-9005).
#[cfg(windows)]
struct SerialReadAhead {
    /// Completion event: `ovl_read.hEvent`, manual reset. Signalled when the
    /// byte arrives; reset when it is consumed. This is the handle registered
    /// with the wait poller.
    event: OwnedHandle,
    /// The kernel writes into this while the read is posted.
    overlapped: windows_sys::Win32::System::IO::OVERLAPPED,
    /// GNU `cp->chr`: the byte the read-ahead buffers.
    byte: u8,
    /// Whether an overlapped read is currently posted in `overlapped`.
    posted: bool,
}

/// Platforms with no serial backend at all (the `_` arm of `sys/serial.rs`'s
/// module selection): uninhabited, exactly as before the w32 backend existed.
#[cfg(not(any(unix, windows)))]
pub enum Device {}

/// A posted overlapped read must be cancelled before its OVERLAPPED block and
/// event are closed -- GNU does the same teardown in `delete_child`
/// (src/w32proc.c:1910-1935) before closing the fd's handles.
#[cfg(windows)]
impl Drop for Device {
    fn drop(&mut self) {
        // Best effort: `cancel_serial_read_ahead` takes &self, and drop has
        // exclusive access, so the lock cannot be held elsewhere.
        self.cancel_serial_read_ahead();
    }
}

pub struct SerialPort(pub Device);

/// The Win32 serial I/O and readiness machinery, the port of GNU's
/// `fd_info`/`child_process` dance for a `FILE_SERIAL` fd.
///
/// The three functions below correspond one-to-one to GNU's split:
///
/// * [`Device::post_read_ahead`] is `_sys_read_ahead`'s FILE_SERIAL arm
///   (src/w32.c:8969-9005): flip the timeouts to a blocking one-byte read and
///   post it overlapped. GNU runs it on a reader thread because its
///   `sys_select` can only wait on events; here the completion event IS the
///   poller source, so the main thread posts it.
/// * [`Device::read_serial`] is `sys_read`'s FILE_SERIAL arm (src/w32.c:9126,
///   :9171-9234): consume the read-ahead byte if the event says it is ready,
///   then flip the timeouts to immediate-return and drain the rest of the
///   driver buffer with one more overlapped read, then re-arm the read-ahead
///   (which GNU does at the NEXT `sys_select`, w32proc.c:3175-3187, after the
///   consumed status round-trips through the reader thread -- the event makes
///   the same handshake local).
/// * [`Device::write_serial`] is `sys_write`'s FILE_SERIAL arm
///   (src/w32.c:9399-9460): post the write overlapped and wait for its event.
///   GNU also watches its SIGINT-emulation event there and aborts the write
///   with `PurgeComm`/`CancelIo` on C-g; no interrupt handle crosses this
///   layer, so a C-g during a blocked write is delivered after the write
///   completes instead. (Noted limitation, not a silent divergence.)
#[cfg(windows)]
impl Device {
    /// Assemble the device from the pieces the platform backend opens: the
    /// COM handle and the two manual-reset completion events GNU's
    /// `serial_open` creates (src/w32.c:11120-11133). The read-ahead starts
    /// unposted; the backend arms it when it registers the port readable.
    pub fn new_serial(
        handle: OwnedHandle,
        read_event: OwnedHandle,
        write_event: OwnedHandle,
    ) -> Self {
        Self {
            handle,
            read: std::sync::Mutex::new(Box::new(SerialReadAhead {
                event: read_event,
                overlapped: unsafe { std::mem::zeroed() },
                byte: 0,
                posted: false,
            })),
            write_event,
        }
    }

    /// The COM handle, for the platform backend's `GetCommState`-family calls
    /// (src/w32.c:11138-11290). Those calls borrow the port's line state, not
    /// its I/O machinery, so the raw handle is all they need.
    pub fn serial_handle_raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.handle.as_raw_handle()
    }

    /// The readable-edge handle to register with a poller: the read-ahead's
    /// manual-reset completion event, GNU's `char_avail`.
    pub fn serial_read_event_raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.lock_read_ahead().event.as_raw_handle()
    }

    /// Borrow the read-ahead's completion event while holding its lock, for
    /// poller calls that need the owned-handle wrapper (`modify_waitable` /
    /// `remove_waitable` take `AsWaitable`, unlike `add_waitable`'s raw
    /// handle). The closure shape keeps the borrow and the lock one scope.
    pub fn with_serial_read_event<R>(&self, borrow: impl FnOnce(&OwnedHandle) -> R) -> R {
        borrow(&self.lock_read_ahead().event)
    }

    /// Arm the one-char read-ahead if none is posted. Returns whether the port
    /// ended up armed.
    pub fn post_serial_read_ahead(&self) -> bool {
        let handle = self.handle.as_raw_handle();
        let mut state = self.lock_read_ahead();
        if state.posted {
            return true;
        }
        // GNU `_sys_read_ahead`: blocking-read timeouts before the post
        // (src/w32.c:8975-8995).
        if !flip_read_timeouts(handle, ReadTimeouts::BlockingOneByte) {
            return false;
        }
        reset_event(state.event.as_raw_handle());
        let mut read = 0u32;
        // SAFETY: `overlapped` is stable in its Box and owned by `state` for
        // the duration of the posted read; `byte` is a valid 1-byte target.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                handle,
                &raw mut state.byte,
                1,
                &raw mut read,
                &raw mut state.overlapped,
            )
        };
        if ok == 0 && last_error() != windows_sys::Win32::Foundation::ERROR_IO_PENDING {
            return false;
        }
        state.posted = true;
        true
    }

    /// Cancel a posted read-ahead, e.g. before unregistering the port from a
    /// poller (GNU `delete_child`'s teardown, src/w32proc.c:1910-1935).
    pub fn cancel_serial_read_ahead(&self) {
        let mut state = self.lock_read_ahead();
        if !state.posted {
            return;
        }
        let handle = self.handle.as_raw_handle();
        // The raw pointer does not borrow `state`, so `posted` can be cleared
        // by `finish_cancelled_serial_read` after the wait returns.
        let overlapped = &raw const state.overlapped;
        // SAFETY: `overlapped` is the exact block the pending read used, and
        // the Box target stays put through this call. `CancelIoEx` returns
        // before the kernel has finished with that block. `GetOverlappedResult`
        // with bWait TRUE collects the completion, including
        // `ERROR_OPERATION_ABORTED`, before `posted` is cleared and before
        // Drop frees the block. GNU collects a serial overlapped read the same
        // way (`src/w32.c` `_sys_read_ahead`, `GetOverlappedResult(..., TRUE)`).
        finish_cancelled_serial_read(&mut state.posted, |_still_posted| unsafe {
            windows_sys::Win32::System::IO::CancelIoEx(handle, overlapped);
            let mut transferred = 0u32;
            let _completed = windows_sys::Win32::System::IO::GetOverlappedResult(
                handle,
                overlapped,
                &raw mut transferred,
                1,
            );
        });
    }

    /// `sys_read`'s FILE_SERIAL arm, src/w32.c:9126-9234.
    fn read_serial(&self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let handle = self.handle.as_raw_handle();
        let mut state = self.lock_read_ahead();
        let mut nchars = 0usize;

        // Consume the read-ahead byte when its event is signalled
        // (`STATUS_READ_SUCCEEDED` -> take `cp->chr`, reset `char_avail`,
        // src/w32.c:9171-9184).
        if state.posted {
            match wait_signalled(state.event.as_raw_handle()) {
                Some(true) => {
                    let mut read = 0u32;
                    // SAFETY: the event says the overlapped read completed;
                    // `overlapped` is the same stable Box target.
                    let ok = unsafe {
                        windows_sys::Win32::System::IO::GetOverlappedResult(
                            handle,
                            &raw const state.overlapped,
                            &raw mut read,
                            0,
                        )
                    };
                    reset_event(state.event.as_raw_handle());
                    state.posted = false;
                    if ok == 0 {
                        // GNU reports the read-ahead's failure as EOF
                        // (`STATUS_READ_FAILED` -> 0, src/w32proc.c:1977-1980).
                        return Ok(0);
                    }
                    buffer[0] = state.byte;
                    nchars = 1;
                }
                // Read still in progress: `errno = EWOULDBLOCK`
                // (src/w32.c:9166-9170). The read-ahead stays posted.
                Some(false) => return Err(io::ErrorKind::WouldBlock.into()),
                // Event wait failed; treat like the error paths around it.
                None => return Err(io::Error::from_raw_os_error(EIO)),
            }
        }

        // Immediate-return timeouts, then one overlapped read of the whole
        // buffer (src/w32.c:9205-9234). The read-ahead is consumed, so its
        // OVERLAPPED block is free for this read, exactly as GNU reuses
        // `cp->ovl_read` here.
        if !flip_read_timeouts(handle, ReadTimeouts::Immediate) {
            return Err(io::Error::from_raw_os_error(EIO));
        }
        reset_event(state.event.as_raw_handle());
        let mut direct = 0u32;
        // SAFETY: `overlapped` is free (no read posted) and stable in its Box;
        // the buffer is a valid slice for the call.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                handle,
                buffer[nchars..].as_mut_ptr(),
                (buffer.len() - nchars) as u32,
                &raw mut direct,
                &raw mut state.overlapped,
            )
        };
        if ok == 0 {
            if last_error() != windows_sys::Win32::Foundation::ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(EIO));
            }
            let mut completed = 0u32;
            // SAFETY: the pending overlapped read belongs to this call's
            // (still stable) block; TRUE waits for completion, as GNU does
            // even under immediate-return timeouts (src/w32.c:9226-9233).
            let ok = unsafe {
                windows_sys::Win32::System::IO::GetOverlappedResult(
                    handle,
                    &raw const state.overlapped,
                    &raw mut completed,
                    1,
                )
            };
            if ok == 0 {
                return Err(io::Error::from_raw_os_error(EIO));
            }
            direct = completed;
        }
        reset_event(state.event.as_raw_handle());
        nchars += direct as usize;

        // Re-arm the read-ahead for the next readable edge (the handshake
        // GNU's sys_select + reader thread do between rounds,
        // src/w32proc.c:3175-3187).
        if !flip_read_timeouts(handle, ReadTimeouts::BlockingOneByte) {
            return Err(io::Error::from_raw_os_error(EIO));
        }
        reset_event(state.event.as_raw_handle());
        let mut read = 0u32;
        // SAFETY: as in `post_serial_read_ahead`; `posted` is false here.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                handle,
                &raw mut state.byte,
                1,
                &raw mut read,
                &raw mut state.overlapped,
            )
        };
        if ok == 0 && last_error() != windows_sys::Win32::Foundation::ERROR_IO_PENDING {
            return Err(io::Error::from_raw_os_error(EIO));
        }
        state.posted = true;

        if nchars == 0 {
            // Nothing was available after all: a spurious edge. GNU cannot
            // see this (its select only fires on a completed read-ahead), so
            // report the same EWOULDBLOCK its in-progress arm would.
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(nchars)
    }

    /// `sys_write`'s FILE_SERIAL arm, src/w32.c:9399-9460.
    fn write_serial(&self, buffer: &[u8]) -> io::Result<usize> {
        let handle = self.handle.as_raw_handle();
        // Stack OVERLAPPED is fine: the frame outlives the wait that follows,
        // and the kernel only touches the block while the write is pending.
        let mut overlapped: windows_sys::Win32::System::IO::OVERLAPPED =
            unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.write_event.as_raw_handle();
        reset_event(self.write_event.as_raw_handle());
        let mut written = 0u32;
        // SAFETY: `buffer` is valid for `buffer.len()` bytes; `overlapped` is
        // initialized and lives past the wait below.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::WriteFile(
                handle,
                buffer.as_ptr(),
                buffer.len() as u32,
                &raw mut written,
                &raw mut overlapped,
            )
        };
        if ok == 0 {
            if last_error() != windows_sys::Win32::Foundation::ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(EIO));
            }
            // Wait for the write's own event (GNU waits on this and its
            // SIGINT event together, src/w32.c:9425-9432; see the note above
            // on C-g).
            // SAFETY: the event is owned by this Device.
            if unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    self.write_event.as_raw_handle(),
                    windows_sys::Win32::System::Threading::INFINITE,
                )
            } != windows_sys::Win32::Foundation::WAIT_OBJECT_0
            {
                return Err(io::Error::from_raw_os_error(EIO));
            }
            let mut completed = 0u32;
            // SAFETY: the event says the write completed; `overlapped` is
            // still this frame's block.
            let ok = unsafe {
                windows_sys::Win32::System::IO::GetOverlappedResult(
                    handle,
                    &raw const overlapped,
                    &raw mut completed,
                    0,
                )
            };
            if ok == 0 {
                return Err(io::Error::from_raw_os_error(EIO));
            }
            written = completed;
        }
        Ok(written as usize)
    }

    /// Borrow the read-ahead state. Also the seam the w32 backend's
    /// poll-registration methods use to reach the event as an owned-handle
    /// wrapper (the `AsWaitable` the poller's modify/remove calls take).
    fn lock_read_ahead(&self) -> std::sync::MutexGuard<'_, Box<SerialReadAhead>> {
        self.read.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// GNU's two COMMTIMEOUTS postures for reads. `BlockingOneByte` is
/// `_sys_read_ahead`'s (all zeros, src/w32.c:8975-8994): a one-byte read that
/// waits for the byte. `Immediate` is `sys_read`'s (ReadIntervalTimeout =
/// MAXDWORD, src/w32.c:9205-9219): return whatever is buffered, now.
#[cfg(windows)]
enum ReadTimeouts {
    BlockingOneByte,
    Immediate,
}

#[cfg(windows)]
fn flip_read_timeouts(
    handle: windows_sys::Win32::Foundation::HANDLE,
    timeouts: ReadTimeouts,
) -> bool {
    let mut ct: windows_sys::Win32::Devices::Communication::COMMTIMEOUTS =
        unsafe { std::mem::zeroed() };
    // SAFETY: `ct` is a valid out-param of the right type.
    if unsafe { windows_sys::Win32::Devices::Communication::GetCommTimeouts(handle, &raw mut ct) }
        == 0
    {
        return false;
    }
    match timeouts {
        ReadTimeouts::BlockingOneByte => {
            ct.ReadIntervalTimeout = 0;
            ct.ReadTotalTimeoutMultiplier = 0;
            ct.ReadTotalTimeoutConstant = 0;
        }
        ReadTimeouts::Immediate => {
            ct.ReadIntervalTimeout = u32::MAX;
            ct.ReadTotalTimeoutMultiplier = 0;
            ct.ReadTotalTimeoutConstant = 0;
        }
    }
    // SAFETY: `ct` is fully initialized.
    unsafe {
        windows_sys::Win32::Devices::Communication::SetCommTimeouts(handle, &raw const ct) != 0
    }
}

#[cfg(windows)]
fn reset_event(event: windows_sys::Win32::Foundation::HANDLE) {
    // SAFETY: the event handle is owned by the caller's Device.
    unsafe {
        windows_sys::Win32::System::Threading::ResetEvent(event);
    }
}

/// Probe a manual-reset event without waiting: `Some(true)` signalled,
/// `Some(false)` not, `None` the wait call failed.
#[cfg(windows)]
fn wait_signalled(event: windows_sys::Win32::Foundation::HANDLE) -> Option<bool> {
    // SAFETY: the event handle is owned by the caller's Device.
    match unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(event, 0) } {
        windows_sys::Win32::Foundation::WAIT_OBJECT_0 => Some(true),
        windows_sys::Win32::Foundation::WAIT_TIMEOUT => Some(false),
        _ => None,
    }
}

#[cfg(windows)]
fn last_error() -> u32 {
    // SAFETY: GetLastError reads thread-local state.
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

/// GNU maps every serial device failure on this path to `EIO` (src/w32.c:9211,
/// :9421, :9437); mirror the constant so the io::Error construction reads the
/// same way both here and in the backend.
#[cfg(windows)]
const EIO: i32 = 5;

// The std-trait impls stay beside the owned types (stage-4 W5/E13): `Device`
// and `SerialPort` live in the evaluator, so their `AsRawFd`/`io::Read`/
// `io::Write` implementations cannot stay in the system layer. The bodies are
// GNU's `emacs_read`/`emacs_write` shape: retry on `EINTR`, one syscall.
#[cfg(unix)]
impl AsRawFd for Device {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }
}

#[cfg(unix)]
impl std::io::Read for SerialPort {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            // SAFETY: `read` writes at most `buffer.len()` bytes through the
            // pointer, and the descriptor is owned by `self`.
            let count = unsafe {
                libc::read(
                    self.0.fd.as_raw_fd(),
                    buffer.as_mut_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            match usize::try_from(count) {
                Ok(count) => return Ok(count),
                Err(_) => {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
impl std::io::Write for SerialPort {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        loop {
            // SAFETY: `write` reads at most `buffer.len()` bytes through the
            // pointer, and the descriptor is owned by `self`.
            let count = unsafe {
                libc::write(
                    self.0.fd.as_raw_fd(),
                    buffer.as_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            match usize::try_from(count) {
                Ok(count) => return Ok(count),
                Err(_) => {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::Interrupted {
                        return Err(err);
                    }
                }
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// The w32 arms port GNU's `sys_read`/`sys_write` FILE_SERIAL branches
// (src/w32.c:9126-9234 / :9399-9460) from the CRT-fd shape to this Device.
// Every device-call failure there maps to EIO, so these do too.
#[cfg(windows)]
impl std::io::Read for SerialPort {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.read_serial(buffer)
    }
}

#[cfg(windows)]
impl std::io::Write for SerialPort {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.write_serial(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Platforms with no serial backend: `Device` is uninhabited
// (`unsupported_backend::open` never returns `Ok`). The call sites still name
// `Read`/`Write`; these bodies are the same `match *device {}` the backend
// uses, so such a target type-checks without a fd.
#[cfg(not(any(unix, windows)))]
impl std::io::Read for SerialPort {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        let device = &self.0;
        match *device {}
    }
}

#[cfg(not(any(unix, windows)))]
impl std::io::Write for SerialPort {
    fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
        let device = &self.0;
        match *device {}
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let device = &self.0;
        match *device {}
    }
}

pub struct ChildStatusSource(pub Source);

// Self-contained state impls (A3b-1).

/// Whether this compilation of the evaluator carries the test-support fields
/// that change the layout of the wait backend and any host record embedding it.
///
/// Upper crates pin process layouts and cannot evaluate this crate's
/// `cfg(feature = "test-support")` directly.  Exposing the predicate as a
/// `const` keeps their pins exact even when Cargo unifies dev-dependency
/// features across `--all-targets` targets (where the upper crate's own
/// `cfg(test)` is off while the lower crate's test fields are on).
#[doc(hidden)]
pub const TEST_SUPPORT_LAYOUT: bool = cfg!(any(test, feature = "test-support"));

pub const DEFAULT_READ_PROCESS_OUTPUT_MAX: usize = 65_536;

pub const READ_PROCESS_OUTPUT_MAX_CEILING: usize = i32::MAX as usize;

pub const READ_OUTPUT_DELAY_INCREMENT_MS: u64 = 10;

pub(crate) const READ_OUTPUT_DELAY_MAX_MS: u64 = READ_OUTPUT_DELAY_INCREMENT_MS * 5;

pub const READ_OUTPUT_DELAY_MAX_MAX_MS: u64 = READ_OUTPUT_DELAY_INCREMENT_MS * 7;

impl ExitQueryPolicy {
    pub(crate) const GNU_MAKE_PROCESS: Self = Self::Query;

    pub fn from_lisp_query_flag(flag: Value) -> Self {
        if flag.is_truthy() {
            Self::Query
        } else {
            Self::NoQuery
        }
    }

    pub fn queries_on_exit(self) -> bool {
        self == Self::Query
    }
}

impl Default for ProcessReadConfig {
    fn default() -> Self {
        Self {
            readmax: DEFAULT_READ_PROCESS_OUTPUT_MAX,
            adaptive_read_buffering: 0,
        }
    }
}

impl ProcessKind {
    pub fn name(self) -> &'static str {
        self.into()
    }
}

impl ProcessKeyword {
    pub fn keyword(self) -> &'static str {
        self.into()
    }

    pub fn value(self) -> Value {
        Value::keyword(self.keyword())
    }

    pub fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        Self::from_keyword(keyword_name(value)?)
    }
}

impl std::io::Read for ChildOutputReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        // GNU emacs_read never exposes EINTR (sysdep.c:2758-2789). Finish
        // that interrupted operation before the caller can classify a failed
        // read and retire the pipe, or status_notify can publish exit while
        // unread bytes still belong to this descriptor.
        loop {
            let result = match self {
                Self::Stdout(stdout) => stdout.read(buffer),
                Self::Shared(pipe) => pipe.read(buffer),
                #[cfg(all(any(test, feature = "test-support"), unix))]
                Self::Injected(pipe) => pipe.read(buffer),
            };
            match result {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

#[cfg(unix)]
impl std::os::fd::AsRawFd for ChildOutputReader {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::Stdout(stdout) => stdout.as_raw_fd(),
            Self::Shared(pipe) => pipe.as_raw_fd(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(pipe) => pipe.as_raw_fd(),
        }
    }
}

#[cfg(unix)]
impl std::os::fd::AsFd for ChildOutputReader {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        match self {
            Self::Stdout(stdout) => stdout.as_fd(),
            Self::Shared(pipe) => pipe.as_fd(),
            #[cfg(any(test, feature = "test-support"))]
            Self::Injected(pipe) => pipe.as_fd(),
        }
    }
}

#[cfg(windows)]
impl std::os::windows::io::AsRawHandle for ChildOutputReader {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        match self {
            Self::Stdout(stdout) => stdout.as_raw_handle(),
            Self::Shared(pipe) => pipe.as_raw_handle(),
        }
    }
}

impl Process {
    /// Borrow the process's live OS resource bundle for read-only inspection.
    pub fn live_io(&self) -> &LiveProcessIo {
        &self.live_io
    }

    /// Borrow the process's live OS resource bundle mutably.
    ///
    /// Every poll-registrable descriptor inside [`LiveProcessIo`] is wrapped in
    /// [`PollRegistration`], which unregisters itself from its `Arc<Poller>`
    /// before closing on drop or `into_inner`.
    pub fn live_io_mut(&mut self) -> &mut LiveProcessIo {
        &mut self.live_io
    }

    /// Drop every live OS resource owned by this process.
    ///
    /// Every [`PollRegistration`] inside `self.live_io` unregisters from its
    /// `Arc<Poller>` in `Drop` before closing its descriptor.
    pub fn clear_live_io(&mut self) {
        drop(std::mem::take(&mut self.live_io));
    }

    // --- Safe delegators for non-polled `LiveProcessIo` fields ---

    pub fn set_module_pipe_writer(&mut self, writer: Option<os_pipe::PipeWriter>) {
        self.live_io.set_module_pipe_writer(writer);
    }

    pub fn take_module_pipe_writer(&mut self) -> Option<os_pipe::PipeWriter> {
        self.live_io.take_module_pipe_writer()
    }

    pub fn set_stderr_pipe_owner(&mut self, owner: Option<ProcessId>) {
        self.live_io.set_stderr_pipe_owner(owner);
    }

    pub fn pty_reader_mut(&mut self) -> Option<&mut PtyOutputReader> {
        self.live_io.pty_reader_mut()
    }

    pub fn set_pty_reader(&mut self, reader: Option<PtyOutputReader>) {
        self.live_io.set_pty_reader(reader);
    }

    pub fn take_pty_reader(&mut self) -> Option<PtyOutputReader> {
        self.live_io.take_pty_reader()
    }

    pub fn pty_writer_mut(&mut self) -> Option<&mut Box<dyn std::io::Write + Send>> {
        self.live_io.pty_writer_mut()
    }

    pub fn set_pty_writer(&mut self, writer: Option<Box<dyn std::io::Write + Send>>) {
        self.live_io.set_pty_writer(writer);
    }

    #[cfg(unix)]
    pub fn set_unix_listener_path(&mut self, path: Option<(PathBuf, u64, u64)>) {
        self.live_io.set_unix_listener_path(path);
    }

    #[cfg(unix)]
    pub fn take_unix_listener_path(&mut self) -> Option<(PathBuf, u64, u64)> {
        self.live_io.take_unix_listener_path()
    }

    pub fn pending_network_connect_mut(&mut self) -> Option<&mut PendingNetworkConnect> {
        self.live_io.pending_network_connect_mut()
    }

    pub fn set_pending_network_connect(&mut self, pending: Option<PendingNetworkConnect>) {
        self.live_io.set_pending_network_connect(pending);
    }

    pub fn take_pending_network_connect(&mut self) -> Option<PendingNetworkConnect> {
        self.live_io.take_pending_network_connect()
    }

    pub fn set_tls_polling(&mut self, polling: TlsPolling) {
        self.live_io.set_tls_polling(polling);
    }

    pub fn tls_handshake_owner(&self) -> TlsHandshakeOwner {
        self.live_io.tls_handshake_owner()
    }

    pub fn set_tls_handshake_owner(&mut self, owner: TlsHandshakeOwner) {
        self.live_io.set_tls_handshake_owner(owner);
    }
}

impl LiveProcessIo {
    // --- Read-only getters ---

    pub fn child_status_source(&self) -> Option<&PollRegistration<ChildStatusSource>> {
        self.child_status_source.as_ref()
    }

    pub fn child(&self) -> &ChildOwnership {
        &self.child
    }

    pub fn child_stdout(&self) -> Option<&PollRegistration<ChildOutputReader>> {
        self.child_stdout.as_ref()
    }

    pub fn module_pipe_writer(&self) -> Option<&os_pipe::PipeWriter> {
        self.module_pipe_writer.as_ref()
    }

    pub fn stderr_pipe_owner(&self) -> Option<ProcessId> {
        self.stderr_pipe_owner
    }

    pub fn pty_master(&self) -> Option<&PollRegistration<Box<dyn portable_pty::MasterPty + Send>>> {
        self.pty_master.as_ref()
    }

    pub fn pty_reader(&self) -> Option<&PtyOutputReader> {
        self.pty_reader.as_ref()
    }

    pub fn pty_writer(&self) -> Option<&(dyn std::io::Write + Send)> {
        self.pty_writer.as_deref()
    }

    pub fn network_socket(&self) -> Option<&PollRegistration<NetworkSocket>> {
        self.network_socket.as_ref()
    }

    #[cfg(unix)]
    pub fn unix_listener_path(&self) -> Option<&(PathBuf, u64, u64)> {
        self.unix_listener_path.as_ref()
    }

    pub fn pending_network_connect(&self) -> Option<&PendingNetworkConnect> {
        self.pending_network_connect.as_ref()
    }

    pub fn tls_stream(&self) -> Option<&PollRegistration<TlsStream>> {
        self.tls_stream.as_ref()
    }

    pub fn tls_polling(&self) -> TlsPolling {
        self.tls_polling
    }

    pub fn tls_handshake_owner(&self) -> TlsHandshakeOwner {
        self.tls_handshake_owner
    }

    pub fn serial_port(&self) -> Option<&PollRegistration<SerialPort>> {
        self.serial_port.as_ref()
    }

    // --- Safe mutators for non-polled fields ---

    pub fn set_module_pipe_writer(&mut self, writer: Option<os_pipe::PipeWriter>) {
        self.module_pipe_writer = writer;
    }

    pub fn take_module_pipe_writer(&mut self) -> Option<os_pipe::PipeWriter> {
        self.module_pipe_writer.take()
    }

    pub fn set_stderr_pipe_owner(&mut self, owner: Option<ProcessId>) {
        self.stderr_pipe_owner = owner;
    }

    pub fn pty_reader_mut(&mut self) -> Option<&mut PtyOutputReader> {
        self.pty_reader.as_mut()
    }

    pub fn set_pty_reader(&mut self, reader: Option<PtyOutputReader>) {
        self.pty_reader = reader;
    }

    pub fn take_pty_reader(&mut self) -> Option<PtyOutputReader> {
        self.pty_reader.take()
    }

    pub fn pty_writer_mut(&mut self) -> Option<&mut Box<dyn std::io::Write + Send>> {
        self.pty_writer.as_mut()
    }

    pub fn set_pty_writer(&mut self, writer: Option<Box<dyn std::io::Write + Send>>) {
        self.pty_writer = writer;
    }

    #[cfg(unix)]
    pub fn set_unix_listener_path(&mut self, path: Option<(PathBuf, u64, u64)>) {
        self.unix_listener_path = path;
    }

    #[cfg(unix)]
    pub fn take_unix_listener_path(&mut self) -> Option<(PathBuf, u64, u64)> {
        self.unix_listener_path.take()
    }

    pub fn pending_network_connect_mut(&mut self) -> Option<&mut PendingNetworkConnect> {
        self.pending_network_connect.as_mut()
    }

    pub fn set_pending_network_connect(&mut self, pending: Option<PendingNetworkConnect>) {
        self.pending_network_connect = pending;
    }

    pub fn take_pending_network_connect(&mut self) -> Option<PendingNetworkConnect> {
        self.pending_network_connect.take()
    }

    pub fn set_tls_polling(&mut self, polling: TlsPolling) {
        self.tls_polling = polling;
    }

    pub fn set_tls_handshake_owner(&mut self, owner: TlsHandshakeOwner) {
        self.tls_handshake_owner = owner;
    }

    // --- Safe RAII mutators for poll-registrable descriptor fields ---

    /// Replace `child_status_source`, automatically unregistering any
    /// previously registered source on drop.
    pub fn set_child_status_source(&mut self, source: Option<ChildStatusSource>) {
        self.child_status_source = source.map(PollRegistration::new);
    }

    /// Take `child_status_source`, unregistering it from its poller before
    /// returning the inner handle.
    pub fn take_child_status_source(&mut self) -> Option<ChildStatusSource> {
        self.child_status_source
            .take()
            .map(PollRegistration::into_inner)
    }

    /// Borrow `child` mutably (`SpawnedChild::stdin` is itself RAII-guarded).
    pub fn child_mut(&mut self) -> &mut ChildOwnership {
        &mut self.child
    }

    /// Replace `child`, automatically unregistering any previously registered
    /// child stdin on drop.
    pub fn set_child(&mut self, child: ChildOwnership) {
        self.child = child;
    }

    /// Borrow `child_stdout` mutably for `Read` without exposing `&mut ChildOutputReader`.
    pub fn child_stdout_mut(&mut self) -> Option<&mut PollRegistration<ChildOutputReader>> {
        self.child_stdout.as_mut()
    }

    pub fn is_child_stdout_nonblocking(&self) -> bool {
        self.child_stdout_nonblocking
    }

    pub fn mark_child_stdout_nonblocking(&mut self) {
        self.child_stdout_nonblocking = true;
    }

    /// Replace `child_stdout`, automatically unregistering any previously
    /// registered reader on drop.
    pub fn set_child_stdout(&mut self, stdout: Option<ChildOutputReader>) {
        self.child_stdout = stdout.map(PollRegistration::new);
        self.child_stdout_nonblocking = false;
    }

    /// Take `child_stdout`, unregistering it from its poller before returning
    /// the inner reader.
    pub fn take_child_stdout(&mut self) -> Option<ChildOutputReader> {
        self.child_stdout_nonblocking = false;
        self.child_stdout.take().map(PollRegistration::into_inner)
    }

    /// Replace `pty_master`, automatically unregistering any previously
    /// registered PTY master on drop.
    pub fn set_pty_master(&mut self, master: Option<Box<dyn portable_pty::MasterPty + Send>>) {
        self.pty_master = master.map(PollRegistration::new);
    }

    /// Replace `network_socket`, automatically unregistering any previously
    /// registered socket on drop.
    pub fn set_network_socket(&mut self, socket: Option<NetworkSocket>) {
        self.network_socket = socket.map(PollRegistration::new);
    }

    /// Take `network_socket`, unregistering it from its poller before returning
    /// the inner socket.
    pub fn take_network_socket(&mut self) -> Option<NetworkSocket> {
        self.network_socket.take().map(PollRegistration::into_inner)
    }

    /// Borrow `tls_stream` mutably for TLS I/O without exposing `&mut TcpStream`.
    pub fn tls_stream_mut(&mut self) -> Option<&mut PollRegistration<TlsStream>> {
        self.tls_stream.as_mut()
    }

    /// Replace `tls_stream`, automatically unregistering any previously
    /// registered TLS socket on drop and resetting handshake ownership/polling
    /// metadata so a new or cleared stream never inherits stale state.
    pub fn set_tls_stream(&mut self, stream: Option<TlsStream>) {
        self.tls_stream = stream.map(PollRegistration::new);
        self.tls_handshake_owner = TlsHandshakeOwner::None;
        self.tls_polling = TlsPolling::Enabled;
    }

    /// Take `tls_stream`, unregistering its underlying TCP socket from its
    /// poller before returning the inner stream and resetting handshake
    /// ownership/polling metadata.
    pub fn take_tls_stream(&mut self) -> Option<TlsStream> {
        self.tls_handshake_owner = TlsHandshakeOwner::None;
        self.tls_polling = TlsPolling::Enabled;
        self.tls_stream.take().map(PollRegistration::into_inner)
    }

    /// Borrow `serial_port` mutably for `Read`/`Write` without exposing `&mut SerialPort`.
    pub fn serial_port_mut(&mut self) -> Option<&mut PollRegistration<SerialPort>> {
        self.serial_port.as_mut()
    }

    /// Replace `serial_port`, automatically unregistering any previously
    /// registered serial port on drop.
    pub fn set_serial_port(&mut self, port: Option<SerialPort>) {
        self.serial_port = port.map(PollRegistration::new);
    }

    /// GNU's `record_kill_process` (src/callproc.c:196-211), reached from
    /// `Fdelete_process` as `if (p->alive) record_kill_process (p, Qnil);`
    /// (src/process.c:1135).
    ///
    /// The `p->alive` gate lives in [`ChildOwnership`] now.  It used to be
    /// spelled here as `!matches!(child.try_wait(), Ok(Some(_)))`, which is a
    /// second `waitpid` on a child `sys::poll_child_status` had already reaped
    /// and reads its `ECHILD` -- *nobody has that child* -- as "still
    /// running", so `kill(-pid, SIGKILL)` went to a pid the kernel had handed
    /// back.  See `process/reap.rs`.
    pub(crate) fn terminate_and_defer_children(&mut self) {
        // GNU process.c:1135: `if (p->alive) record_kill_process (p, Qnil);`.
        // The `Unreaped` arm is this port's `p->alive`; the hook's own
        // implementation starts with the same state gate, so taking it here is
        // behaviour-identical and avoids an evaluator hook dispatch when this
        // port no longer owns a live child (a lower-crate unit test can reach
        // the drop path without any installed evaluator hook set).
        if !matches!(self.child, ChildOwnership::Unreaped(_)) {
            return;
        }
        crate::emacs_core::eval::process_hooks::terminate_and_defer_reaping(
            &mut self.child,
            signal_kill_number(),
        );
    }
}

impl Drop for LiveProcessIo {
    fn drop(&mut self) {
        self.terminate_and_defer_children();
    }
}

impl WaitNotifier {
    pub fn new(poller: Arc<polling::Poller>, notification_pending: Arc<NotificationLatch>) -> Self {
        Self {
            poller,
            notification_pending,
        }
    }

    /// Metadata-only notification. The caller publishes its durable request
    /// before this hint; failed wakeup never returns an accepted obligation.
    pub fn nudge_control(
        &self,
        destination: ControlDestination,
        reason: ControlNudge,
    ) -> ControlNudgeOutcome {
        self.notification_pending.nudge(destination, reason)
    }

    /// Wake the current (or next) `poller.wait()` so the evaluator services
    /// work already published by the caller (input, diagnostics, async DNS).
    #[must_use = "a failed notification can leave the evaluator blocked"]
    pub fn notify(&self) -> std::io::Result<()> {
        // `Poller::wait` represents both notify and timeout as an empty event
        // batch.  Preserve the semantic cause separately so the wait adapter
        // never invents a notification on a timeout.  Release pairs with the backend's
        // AcqRel swap; Poller supplies the actual cross-thread wakeup.
        self.notification_pending.store(true, Ordering::Release);
        self.poller.notify()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl BackendWaitEntry {
    pub fn requested_timeout(self) -> Duration {
        self.requested_timeout
    }

    pub fn interest(self) -> ProcessWaitBackendInterest {
        self.interest
    }
}

impl ProcessWaitBackendInterest {
    pub(crate) fn wants_notifications(self) -> bool {
        matches!(
            self,
            Self::NotificationsOnly | Self::NotificationsAndProcesses
        )
    }

    pub fn wants_processes(self) -> bool {
        matches!(self, Self::ProcessesOnly | Self::NotificationsAndProcesses)
    }
}

impl Drop for ProcessWaitBackend {
    fn drop(&mut self) {
        if let Some(wake) = self.notification_pending.control() {
            wake.retire();
        }
    }
}

/// How long a wait pauses before it returns a batch whose readiness mapped to
/// no process, so the caller does not re-poll a descriptor that stays ready.
const STALE_READINESS_PAUSE: Duration = Duration::from_millis(15);

/// Test-only: how many times any wait backend in this process entered
/// `Poller::wait`.  The cost witness for a wait that must block, not spin.
/// Process-global: sound under nextest, which runs each test in its own
/// process, and not under a threaded `cargo test` run.
#[cfg(test)]
static BACKEND_POLL_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl ProcessWaitBackend {
    /// Construct an empty wait backend without opening any OS poller or signal
    /// descriptors. Used by `load_unactivated_runtime_image` before a zygote
    /// `fork()` so forked children never share kernel epoll/timerfd/kqueue/pipe
    /// state; each child initializes its own backend via
    /// [`ProcessManager::ensure_wait_backend`] during post-image activation.
    pub(crate) fn new_deferred() -> Self {
        Self {
            poller: None,
            #[cfg(any(test, feature = "test-support"))]
            before_next_wait: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            native_connect_observer: NativeConnectObservationSlot::default(),
            #[cfg(unix)]
            signal_fd: None,
            notification_pending: Arc::new(NotificationLatch::new()),
        }
    }

    pub fn new() -> Self {
        // Miri implements no `timerfd_create`, which `polling::Poller::new`
        // uses on Linux. The backend already tolerates a missing poller (its
        // wait loop falls back to sleep-polling), and interpreted tests do not
        // spawn children, so interpreted runs start without one.
        #[cfg(not(miri))]
        let poller = polling::Poller::new().ok().map(Arc::new);
        #[cfg(miri)]
        let poller: Option<Arc<polling::Poller>> = None;
        #[cfg(unix)]
        let signal_fd = poller.as_ref().and_then(|poller| {
            let fd = super::super::input_hooks::signal_wake_pipe_read_fd()?;
            // Register level-triggered so raw `epoll_wait` on the zero-timeout
            // fast path can never disarm `SIGNAL_KEY` (`EPOLLONESHOT`) before
            // falling back to `poll_events`, and blocking waits need no
            // per-call `epoll_ctl(MOD)` rearm.
            // SAFETY: the install report owns the descriptor for the process
            // lifetime, longer than every registration. The reserved event key
            // cannot collide with a real process identifier.
            unsafe {
                poller.add_with_mode(
                    fd,
                    polling::Event::readable(usize::MAX - 1),
                    polling::PollMode::Level,
                )
            }
            .expect("cannot register evaluator signal wake pipe");
            Some(fd)
        });
        Self {
            poller,
            #[cfg(any(test, feature = "test-support"))]
            before_next_wait: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            native_connect_observer: NativeConnectObservationSlot::default(),
            #[cfg(unix)]
            signal_fd,
            notification_pending: Arc::new(NotificationLatch::new()),
        }
    }

    pub fn poller(&self) -> Option<&polling::Poller> {
        self.poller.as_deref()
    }

    pub fn poller_arc(&self) -> Option<Arc<polling::Poller>> {
        self.poller.clone()
    }

    /// A shared handle producers use to wake a blocked wait (cross-platform).
    pub fn notify_handle(&self) -> Option<WaitNotifier> {
        self.poller
            .clone()
            .map(|poller| WaitNotifier::new(poller, Arc::clone(&self.notification_pending)))
    }

    pub fn has_notifications(&self) -> bool {
        // Cross-platform: any live poller can be woken via `Poller::notify()`,
        // so the unified notification+process wait path is available on every OS.
        self.poller.is_some()
    }

    pub fn wait_for_events(
        &self,
        processes: &FxHashMap<ProcessId, Process>,
        timeout: std::time::Duration,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        self.wait_for_events_with_source(
            ProcessWaitInterestSource::Live(processes),
            timeout,
            interest,
        )
    }

    /// Blocking OS poller wait using ONLY a pure-Rust, zero-Lisp-`Value`
    /// [`ProcessWaitInterestSnapshot`] captured before QSBR unpinning (G6 / B.5).
    pub fn wait_for_events_snapshot(
        &self,
        snapshot: &ProcessWaitInterestSnapshot,
        timeout: std::time::Duration,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        self.wait_for_events_with_source(
            ProcessWaitInterestSource::Snapshot(snapshot),
            timeout,
            interest,
        )
    }

    fn wait_for_events_with_source(
        &self,
        source: ProcessWaitInterestSource<'_>,
        timeout: std::time::Duration,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        if let Some(ref poller) = self.poller {
            if super::super::input_hooks::os_signal_pending() {
                return Some(ProcessWaitEvents::notification_wakeup());
            }
            if interest.wants_notifications()
                && self.notification_pending.swap(false, Ordering::AcqRel)
            {
                return Some(ProcessWaitEvents::notification_wakeup());
            }

            // Serialize every direct `epoll_wait` / `Poller::wait` on the
            // shared OS poller against `ControlWake`'s `NativePollLease`
            // (`IdleScheduler` / `NativeMain`) strictly without blocking on
            // the lease (`NativeMain` reacquires `WorldTurn` while still
            // holding `NativePollLease`, so blocking here would AB-BA deadlock).
            // A concurrent poll on Linux steals `EPOLLONESHOT` `timer_fd` /
            // `ControlWake` reader events and disarms `timer_fd` via
            // `timerfd_settime(0)`, stranding the leased `epoll_wait(..., -1)`.
            let _backend_poll_guard = if let Some(wake) = self.notification_pending.control() {
                match wake.try_acquire_backend_poll() {
                    Some(guard) => Some(guard),
                    None => {
                        // `IdleScheduler` or `NativeMain` currently owns the
                        // shared poller. Never touch `poller` concurrently and
                        // never block on the lease: for finite/blocking waits
                        // (e.g. `switch_refusal` / `gc_inhibit_depth > 0`),
                        // sleep a bounded slice before returning `None` so the
                        // caller polls live processes nonblockingly without
                        // spinning or deadlocking.
                        if !timeout.is_zero() {
                            std::thread::sleep(timeout.min(STALE_READINESS_PAUSE));
                        }
                        return None;
                    }
                }
            } else {
                None
            };

            #[cfg(target_os = "linux")]
            if timeout.is_zero()
                && let Some(events) =
                    self.poll_zero_timeout_linux_with_source(poller, &source, interest)
            {
                return Some(events);
            }

            #[cfg(any(test, feature = "test-support"))]
            if !timeout.is_zero() {
                // Nonblocking service polls are not reader wait-entry witnesses.
                let before_wait = self.before_next_wait.lock().expect("wait gate lock").take();
                if let Some(before_wait) = before_wait {
                    before_wait(BackendWaitEntry {
                        requested_timeout: timeout,
                        interest,
                    });
                }
            }

            return self.poll_events_with_source(
                poller,
                &source,
                ProcessWaitDeadline::from(timeout),
                interest,
            );
        }

        None
    }

    #[cfg(all(test, target_os = "linux"))]
    fn poll_zero_timeout_linux(
        &self,
        poller: &polling::Poller,
        processes: &FxHashMap<ProcessId, Process>,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        self.poll_zero_timeout_linux_with_source(
            poller,
            &ProcessWaitInterestSource::Live(processes),
            interest,
        )
    }

    #[cfg(test)]
    fn poll_events(
        &self,
        poller: &polling::Poller,
        processes: &FxHashMap<ProcessId, Process>,
        deadline: ProcessWaitDeadline,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        self.poll_events_with_source(
            poller,
            &ProcessWaitInterestSource::Live(processes),
            deadline,
            interest,
        )
    }

    /// Zero-timeout nonblocking poll on Linux via a single `epoll_wait(..., 0)`
    /// on `poller`'s underlying epoll descriptor with a stack event buffer.
    ///
    /// Avoids `polling::Poller::wait`'s per-call 12 KiB `Events::new()` heap
    /// allocation, `timerfd_settime`, `eventfd` drain, and 2x `epoll_ctl`
    /// re-arming when no internal `NOTIFY_KEY` event fired. Falls back to
    /// [`Self::poll_events_with_source`] (`None`) if an internal `polling` key
    /// fired or the stack batch filled so `polling` rearms its internal
    /// descriptors cleanly.
    #[cfg(target_os = "linux")]
    fn poll_zero_timeout_linux_with_source(
        &self,
        poller: &polling::Poller,
        source: &ProcessWaitInterestSource<'_>,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        use std::os::fd::AsRawFd;

        const STACK_CAP: usize = 64;
        const READ_FLAGS: u32 =
            (libc::EPOLLIN | libc::EPOLLHUP | libc::EPOLLERR | libc::EPOLLPRI) as u32;
        const WRITE_FLAGS: u32 = (libc::EPOLLOUT | libc::EPOLLHUP | libc::EPOLLERR) as u32;
        const NOTIFY_KEY: u64 = usize::MAX as u64;
        const SIGNAL_KEY: u64 = (usize::MAX - 1) as u64;

        let mut raw_events = [libc::epoll_event { events: 0, u64: 0 }; STACK_CAP];
        #[cfg(test)]
        BACKEND_POLL_COUNT.fetch_add(1, Ordering::Relaxed);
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
            && self.notification_pending.swap(false, Ordering::AcqRel);
        let mut ready_processes = Vec::new();
        let mut writable_processes = Vec::new();
        let mut child_status_processes = Vec::new();
        for ev in &raw_events[..count] {
            if ev.u64 == SIGNAL_KEY {
                if let Some(fd) = self.signal_fd {
                    super::super::input_hooks::drain_signal_wake_pipe(fd);
                }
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

    /// Poll `poller` until a batch carries a result for `interest`, or
    /// `deadline` expires.
    fn poll_events_with_source(
        &self,
        poller: &polling::Poller,
        source: &ProcessWaitInterestSource<'_>,
        deadline: ProcessWaitDeadline,
        interest: ProcessWaitBackendInterest,
    ) -> Option<ProcessWaitEvents> {
        // Keep the full default capacity (1024) on blocking waits and overflow
        // fallbacks from `poll_zero_timeout_linux` (`STACK_CAP = 64`) so 65+
        // ready descriptors drain in a single syscall.
        let mut events = polling::Events::new();
        loop {
            let now = Instant::now();
            let wait_time = deadline.remaining(now);
            events.clear();
            #[cfg(test)]
            BACKEND_POLL_COUNT.fetch_add(1, Ordering::Relaxed);
            match poller.wait(&mut events, wait_time) {
                Ok(_) => {
                    let mut notification_wakeup = interest.wants_notifications()
                        && self.notification_pending.swap(false, Ordering::AcqRel);
                    let mut ready_processes = Vec::new();
                    let mut writable_processes = Vec::new();
                    let mut child_status_processes = Vec::new();
                    for event in events.iter() {
                        #[cfg(unix)]
                        if event.key == usize::MAX - 1 {
                            if let Some(fd) = self.signal_fd {
                                super::super::input_hooks::drain_signal_wake_pipe(fd);
                            }
                            notification_wakeup = true;
                            continue;
                        }
                        if interest.wants_processes() {
                            if let Some(id) = decode_child_status_event_key(event.key) {
                                if event.readable && source.has_observable_child_status(id) {
                                    child_status_processes.push(id);
                                }
                                continue;
                            }
                            let id = event.key as ProcessId;
                            if event.readable && source.is_readable(id) {
                                ready_processes.push(id);
                            }
                            if event.writable && source.is_writable(id) {
                                writable_processes.push(id);
                            }
                        }
                    }
                    // A cross-platform `Poller::notify()` wake carries no
                    // poll event.  The shared pending bit above distinguishes
                    // that semantic wake from an equally eventless timeout.
                    if interest.wants_processes() {
                        source.extend_ready_async_dns(&mut ready_processes);
                    }
                    let backend = ProcessWaitEvents::from_sources_full(
                        notification_wakeup,
                        ready_processes,
                        writable_processes,
                        child_status_processes,
                    );
                    if backend.has_notification_wakeup()
                        || backend.has_ready_processes()
                        || backend.has_writable_processes()
                        || backend.has_child_status_processes()
                        || deadline.is_expired(Instant::now())
                    {
                        return Some(backend);
                    }
                    if !events.is_empty() {
                        // Every event mapped to no process with a result for
                        // `interest`.  A level-triggered descriptor whose
                        // record is gone, or does not read, stays ready, so
                        // polling again here returns at once until the
                        // deadline.  GNU returns a batch with nothing to read
                        // to the top of `wait_reading_process_output`
                        // (src/process.c:5964-5965), which runs timers and
                        // re-checks the time limit before it selects again.
                        // Hand the batch back the same way, after a pause so
                        // a descriptor that stays ready costs one poll per
                        // pause rather than a core.  The key is not
                        // deregistered here: the poller needs the descriptor,
                        // which only the owning record holds (a key with no
                        // record has none left to name), and read interest
                        // belongs to that owner, as `stop-process` shows.
                        std::thread::sleep(
                            deadline
                                .remaining(Instant::now())
                                .map_or(STALE_READINESS_PAUSE, |remaining| {
                                    remaining.min(STALE_READINESS_PAUSE)
                                }),
                        );
                        return Some(backend);
                    }
                    std::thread::yield_now();
                }
                // GNU's own wait spells the answer in one line -- `if
                // (xerrno == EINTR) no_avail = 1;`
                // (src/process.c:5891-5892) -- i.e. treat an interrupted
                // poll as an empty batch and let the loop re-check its
                // deadline, NOT as a broken poller.
                //
                // **This arm is not reached today, and ledger 200 measured
                // that rather than reasoning about it.**  A previous
                // version of this comment claimed it "became reachable the
                // moment ledger 184 installed the first `sigaction`",
                // because `epoll_wait` is one of the calls signal(7) lists
                // as never restarted regardless of `SA_RESTART`.  That is
                // true of the syscall and false of this call site:
                // `polling::Poller::wait` catches `ErrorKind::Interrupted`
                // from the sys poller and re-enters the wait itself
                // (polling-3.11.0/src/lib.rs:751-764), so a delivery
                // cannot surface here.  Measured: a confirmed SIGCHLD
                // delivered during a 3s block left it running the full
                // 3.000038747s.  The arm stays because `io::ErrorKind` is
                // non-exhaustive and a future backend may surface it; what
                // it must NOT be is a mechanism something else relies on.
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                    if deadline.is_expired(Instant::now()) {
                        return Some(ProcessWaitEvents::from_sources_with_writable(
                            false,
                            Vec::new(),
                            Vec::new(),
                        ));
                    }
                }
                Err(_) => {
                    return None;
                }
            }
        }
    }
}

impl PendingDnsRequest {
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

impl NetworkSocketOption {
    pub fn keyword(self) -> ProcessKeyword {
        match self {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::Bindtodevice => ProcessKeyword::Bindtodevice,
            Self::Broadcast => ProcessKeyword::Broadcast,
            Self::Dontroute => ProcessKeyword::Dontroute,
            Self::Keepalive => ProcessKeyword::Keepalive,
            Self::Linger => ProcessKeyword::Linger,
            Self::Oobinline => ProcessKeyword::Oobinline,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::Priority => ProcessKeyword::Priority,
            Self::Reuseaddr => ProcessKeyword::Reuseaddr,
            Self::Nodelay => ProcessKeyword::Nodelay,
        }
    }

    pub fn from_keyword(keyword: ProcessKeyword) -> Option<Self> {
        NETWORK_PROCESS_CAPABILITIES
            .iter()
            .find_map(|capability| match capability {
                NetworkProcessCapability::SocketOption(option) if option.keyword() == keyword => {
                    Some(*option)
                }
                _ => None,
            })
    }
}

// State helper fns and wait types (A3b-2).

pub fn process_has_ready_async_dns(proc: &Process) -> bool {
    proc.live_io
        .pending_network_connect
        .as_ref()
        .is_some_and(pending_network_connect_has_ready_async_dns)
}

pub(crate) fn process_has_observable_child_status(proc: &Process) -> bool {
    matches!(
        ProcessStatusSymbol::from_status_value(proc.status),
        Some(ProcessStatusSymbol::Run | ProcessStatusSymbol::Stop)
    ) && (proc.os_pid.is_some() || proc.live_io.child.has_child())
}

pub fn process_has_readable_process_io(proc: &Process) -> bool {
    !process_stopped_for_io(proc)
        && proc
            .live_io
            .pty_reader
            .as_ref()
            .is_none_or(PtyOutputReader::is_monitored)
        && process_filter_accepts_output(proc)
        && process_status_has_readable_process_io(&proc.status)
}

pub(crate) fn process_has_pending_tls_handshake_io(process: &Process) -> bool {
    process.gnutls_initstage == GnutlsInitStage::HandshakeTried
        && process.live_io.tls_stream.is_some()
        && process.live_io.tls_handshake_owner != TlsHandshakeOwner::None
        && process.live_io.tls_polling == TlsPolling::Enabled
}

impl ProcessWaitDeadline {
    #[inline]
    pub fn remaining(self, now: Instant) -> Option<Duration> {
        match self {
            Self::Poll => Some(Duration::ZERO),
            Self::Until(deadline) => Some(deadline.saturating_duration_since(now)),
            Self::Forever => None,
        }
    }

    #[inline]
    pub fn is_expired(self, now: Instant) -> bool {
        match self {
            Self::Poll => true,
            Self::Until(deadline) => now >= deadline,
            Self::Forever => false,
        }
    }
}

/// A validated monotonic deadline. An overflowing duration denotes an
/// indefinite wait, which still wakes for process or evaluator notifications.
/// This immutable clock value contains no mutator-owned state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessWaitDeadline {
    Poll,
    Until(Instant),
    Forever,
}

impl ProcessWaitEvents {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn from_sources(notification_wakeup: bool, ready_processes: Vec<ProcessId>) -> Self {
        Self::from_sources_with_writable(notification_wakeup, ready_processes, Vec::new())
    }

    pub(crate) fn from_sources_with_writable(
        notification_wakeup: bool,
        ready_processes: Vec<ProcessId>,
        writable_processes: Vec<ProcessId>,
    ) -> Self {
        Self::from_sources_full(
            notification_wakeup,
            ready_processes,
            writable_processes,
            Vec::new(),
        )
    }

    pub(crate) fn from_sources_full(
        notification_wakeup: bool,
        ready_processes: Vec<ProcessId>,
        writable_processes: Vec<ProcessId>,
        child_status_processes: Vec<ProcessId>,
    ) -> Self {
        Self {
            notification_wakeup,
            ready_processes,
            writable_processes,
            child_status_processes,
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub fn notification_wakeup() -> Self {
        Self::from_sources(true, Vec::new())
    }

    pub fn ready_processes(processes: Vec<ProcessId>) -> Self {
        Self {
            notification_wakeup: false,
            ready_processes: processes,
            writable_processes: Vec::new(),
            child_status_processes: Vec::new(),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub fn writable_processes(processes: Vec<ProcessId>) -> Self {
        Self::from_sources_with_writable(false, Vec::new(), processes)
    }

    pub fn has_notification_wakeup(&self) -> bool {
        self.notification_wakeup
    }

    pub fn has_ready_processes(&self) -> bool {
        !self.ready_processes.is_empty()
    }

    pub fn has_writable_processes(&self) -> bool {
        !self.writable_processes.is_empty()
    }

    pub fn has_child_status_processes(&self) -> bool {
        !self.child_status_processes.is_empty()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn has_ready_process(&self, process: ProcessId) -> bool {
        self.ready_processes.contains(&process)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub fn is_empty(&self) -> bool {
        !self.notification_wakeup
            && self.ready_processes.is_empty()
            && self.writable_processes.is_empty()
            && self.child_status_processes.is_empty()
    }

    pub fn ready_processes_ref(&self) -> &[ProcessId] {
        &self.ready_processes
    }

    pub fn writable_processes_ref(&self) -> &[ProcessId] {
        &self.writable_processes
    }

    pub fn child_status_processes_ref(&self) -> &[ProcessId] {
        &self.child_status_processes
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessWaitEvents {
    pub notification_wakeup: bool,
    pub ready_processes: Vec<ProcessId>,
    pub writable_processes: Vec<ProcessId>,
    pub child_status_processes: Vec<ProcessId>,
}

pub fn signal_kill_number() -> i32 {
    cfg_select! {
        unix => { libc::SIGKILL }
        _ => { 9 }
    }
}

pub(crate) fn keyword_name(value: &Value) -> Option<&str> {
    match value.kind() {
        ValueKind::Symbol(k) => Some(resolve_sym(k)),
        _ => None,
    }
}

// Status helpers (A3b-3).

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum ProcessStatusSymbol {
    Run,
    Stop,
    Exit,
    Signal,
    Open,
    Listen,
    Closed,
    Connect,
    Failed,
}

pub(crate) fn process_status_has_readable_process_io(status: &Value) -> bool {
    matches!(
        ProcessStatusSymbol::from_status_value(*status),
        Some(
            ProcessStatusSymbol::Run
                | ProcessStatusSymbol::Open
                | ProcessStatusSymbol::Listen
                | ProcessStatusSymbol::Connect
        )
    )
}

pub fn process_stopped_for_io(proc: &Process) -> bool {
    proc.command == Value::T
}

/// GNU `update_status` view of a process: a pending-but-unnotified child
/// status (`raw_status_new` in GNU, `status_notify_pending` +
/// `pending_status` here) is DECODED at observation points --
/// `Fprocess_status` and `Fprocess_exit_status` both run `update_status`
/// before reading -- while the sentinel notification stays pending for the
/// wait loop's `status_notify` pass.
pub fn process_effective_status(process: &Process) -> Value {
    if process.status_notify_pending && !process.pending_status.is_nil() {
        process.pending_status
    } else {
        process.status
    }
}

/// GNU `Fprocess_status`'s connection remapping (src/process.c:1193-1201):
///
/// ```c
///   if (NETCONN1_P (p) || SERIALCONN1_P (p) || PIPECONN1_P (p))
///     {
///       if (EQ (status, Qexit))          status = Qclosed;   /* :1195-1196 */
///       else if (EQ (p->command, Qt))    status = Qstop;     /* :1197-1198 */
///       else if (EQ (status, Qrun))      status = Qopen;     /* :1199-1200 */
///     }
/// ```
///
/// The chain is an `else if`, so `exit -> closed` WINS over the
/// `command == t` stop: a connection that has finished reports `closed`
/// however many times `stop-process` was called on it.  This port answered
/// `command == t` first, which reported `stop` for a `:stderr` pipe that had
/// already closed -- the last divergent row of ledger 169's three-kind
/// neighbour sweep, and reachable only once `stop-process` started setting
/// `p->command' on a retired connection the way GNU does.
pub fn process_public_status_symbol(process: &Process) -> Value {
    if process_stopped_for_io(process)
        && !matches!(
            ProcessStatusSymbol::from_status_value(process_effective_status(process)),
            Some(
                ProcessStatusSymbol::Exit
                    | ProcessStatusSymbol::Signal
                    | ProcessStatusSymbol::Closed
            )
        )
    {
        return ProcessStatusSymbol::Stop.value();
    }
    match ProcessStatusSymbol::from_status_value(process_effective_status(process)) {
        Some(ProcessStatusSymbol::Run) => match process.kind {
            ProcessKind::Network => {
                if process_contact_server_p(process) {
                    Value::symbol("listen")
                } else {
                    Value::symbol("open")
                }
            }
            ProcessKind::Pipe => Value::symbol("open"),
            _ => Value::symbol("run"),
        },
        Some(ProcessStatusSymbol::Stop) => ProcessStatusSymbol::Stop.value(),
        Some(ProcessStatusSymbol::Exit) => match process.kind {
            ProcessKind::Real => ProcessStatusSymbol::Exit.value(),
            _ => ProcessStatusSymbol::Closed.value(),
        },
        Some(ProcessStatusSymbol::Signal) => match process.kind {
            ProcessKind::Real => Value::symbol("signal"),
            _ => ProcessStatusSymbol::Closed.value(),
        },
        Some(ProcessStatusSymbol::Open) => ProcessStatusSymbol::Open.value(),
        Some(ProcessStatusSymbol::Listen) => ProcessStatusSymbol::Listen.value(),
        Some(ProcessStatusSymbol::Closed) => ProcessStatusSymbol::Closed.value(),
        Some(ProcessStatusSymbol::Connect) => ProcessStatusSymbol::Connect.value(),
        Some(ProcessStatusSymbol::Failed) => ProcessStatusSymbol::Failed.value(),
        _ => Value::NIL,
    }
}

/// Whether a network process's contact plist names a server, which
/// `Fprocess_status` projects to `listen` rather than `open`.
pub fn process_contact_server_p(proc: &Process) -> bool {
    neovm_value::symbol::plist_core::plist_get(proc.childp, &ProcessKeyword::Server.value())
        .unwrap_or(Value::NIL)
        .is_truthy()
}

pub fn process_filter_accepts_output(proc: &Process) -> bool {
    ProcessFilterDispatch::from_lisp(proc.filter).accepts_output()
}

/// GNU `read_output_skip` with a positive delay: this channel is left out of
/// the current wait (src/process.c:5696-5703). `adaptive_read_buffering == 0`
/// is the nil default and never defers.
pub fn process_defers_adaptive_read(proc: &Process) -> bool {
    proc.adaptive_read_buffering != 0 && proc.read_output_skip && !proc.read_output_delay.is_zero()
}

pub(crate) fn pending_network_connect_has_ready_async_dns(pending: &PendingNetworkConnect) -> bool {
    matches!(pending, PendingNetworkConnect::Dns(request) if request.is_ready())
}

// Filter dispatch (A3b-4).

/// The three behaviors GNU assigns to a process filter Lisp value.
///
/// Keep the original [`Value`] on [`Process`] so `process-filter` can return
/// it exactly.  Classify it at the I/O boundary so Lisp `t` changes read
/// interest instead of ever being treated as a callable value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessFilterDispatch {
    Default,
    Suspended,
    Callback(Value),
}

// Filter dispatch impl (A3b-5).

impl ProcessFilterDispatch {
    pub fn from_lisp(filter: Value) -> Self {
        if filter.is_nil() || filter.is_bare_symbol_named(DEFAULT_PROCESS_FILTER_SYMBOL) {
            Self::Default
        } else if filter.is_t() {
            Self::Suspended
        } else {
            Self::Callback(filter)
        }
    }

    pub fn accepts_output(self) -> bool {
        !matches!(self, Self::Suspended)
    }
}

// Default filter symbol (A3b-6).

pub const DEFAULT_PROCESS_FILTER_SYMBOL: &str = "internal-default-process-filter";

// ProcessManager state impl (A3b-2).

/// Host-session and green-readiness accessors (stage-4 A3b/E13).
///
/// Their entire state is this module's `wait_backend`, and every caller is
/// evaluator code, so they live here now rather than on core's
/// system-side `SystemProcessExt` trait.
impl ProcessManager {
    #[doc(hidden)]
    pub fn attach_host_control_session(&self) -> crate::host_effect::wake::HostSessionControl {
        self.wait_backend
            .notification_pending
            .attach_native(self.wait_backend.poller.as_ref().map(Arc::clone))
            .control()
            .attach_host_session()
    }

    #[doc(hidden)]
    pub fn revoke_host_control_session(&self) {
        if let Some(wake) = self.wait_backend.notification_pending.control() {
            wake.revoke_host_session();
        }
    }

    #[doc(hidden)]
    pub fn observe_green_admission_refusal(
        &self,
        observe: impl FnOnce(crate::host_effect::wake::NativeReadinessCause),
    ) {
        self.wait_backend
            .notification_pending
            .attach_native(self.wait_backend.poller.as_ref().map(Arc::clone))
            .observe_admission_refusal(observe);
    }

    #[doc(hidden)]
    pub fn green_native_readiness(
        &self,
    ) -> Result<(), crate::host_effect::wake::NativeReadinessCause> {
        self.wait_backend
            .notification_pending
            .attach_native(self.wait_backend.poller.as_ref().map(Arc::clone))
            .require_native()
            .map(|_| ())
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn refuse_green_native_readiness_for_test(
        &mut self,
        cause: crate::host_effect::wake::NativeReadinessCause,
    ) {
        if matches!(
            cause,
            crate::host_effect::wake::NativeReadinessCause::AbsentPoller
        ) {
            self.wait_backend.poller = None;
            #[cfg(unix)]
            {
                self.wait_backend.signal_fd = None;
            }
        }
        self.wait_backend
            .notification_pending
            .refuse_native_for_test(cause);
    }
}

impl ProcessManager {
    pub fn new() -> Self {
        Self::with_wait_backend(ProcessWaitBackend::new())
    }

    /// Construct a `ProcessManager` whose OS wait backend (`polling::Poller` +
    /// signal wake pipe registration) is deferred until [`Self::ensure_wait_backend`].
    pub(crate) fn new_deferred() -> Self {
        Self::with_wait_backend(ProcessWaitBackend::new_deferred())
    }

    fn with_wait_backend(wait_backend: ProcessWaitBackend) -> Self {
        Self {
            processes: FxHashMap::default(),
            deleted_processes: FxHashMap::default(),
            _reserved_hash_abi_pad: [0; 4],
            ids: Box::new(ProcessIdState {
                next_id: 1,
                last_read_process: 0,
                update_tick: 0,
                armed_retired_processes: std::collections::HashSet::new(),
                must_force_major: std::collections::HashSet::new(),
                armed_retired_generation: None,
                read_scratch: ProcessReadScratch::new(),
                lock_withheld_reads: Vec::new(),
                green_fd_wait_control: None,
                scheduler_withhold: Arc::new(SchedulerWithholdTable::new()),
            }),
            process_tick: 0,
            default_read_config: ProcessReadConfig::default(),
            env_overrides: HashMap::new(),
            wait_backend,
        }
    }

    /// True when the OS wait backend (`polling::Poller` + signal wake pipe) has
    /// been materialized. A pre-fork zygote parent must keep this `false` so
    /// forked children never share one epoll/kqueue FD.
    pub(crate) fn has_wait_backend(&self) -> bool {
        self.wait_backend.poller.is_some()
    }

    /// Materialize the OS wait backend if it was deferred before a zygote `fork()`.
    pub(crate) fn ensure_wait_backend(&mut self) {
        if self.wait_backend.poller.is_none() {
            self.wait_backend = ProcessWaitBackend::new();
        }
    }

    /// GNU's `update_tick != process_tick` guard (src/process.c:5524, :5845).
    #[inline]
    pub fn has_unnotified_status_change(&self) -> bool {
        self.ids.update_tick != self.process_tick
    }

    /// GNU's `update_tick = process_tick;` at the top of `status_notify`
    /// (src/process.c:7885).
    #[inline]
    pub fn mark_status_notify_walked(&mut self) {
        self.ids.update_tick = self.process_tick;
    }

    /// Record that `id` just retired and still owes its deciding major.
    /// Called by the system crate's reaping path.
    #[doc(hidden)]
    pub fn note_retired_process(&mut self, id: ProcessId) {
        self.ids.must_force_major.insert(id);
    }

    /// True when a retired record still owes its deciding major.
    pub(crate) fn has_pending_forced_retired_process(&self) -> bool {
        self.deleted_processes
            .keys()
            .any(|id| self.ids.must_force_major.contains(id))
    }

    /// Arm retired records for the next collection and return their fields
    /// and ids. The records stay in `deleted_processes`, so Lisp accessors
    /// resolve through the manager during a concurrent mark; only the armed
    /// ids are skipped by the root walk.
    ///
    /// `arm_all` is true when this cycle is a major (forced or naturally
    /// due): every record is armed and every taken id stops owing a major.
    /// A minor cycle arms nothing: decided records stay in the root walk as
    /// before #776, and the arm-time ephemeron is created again only when
    /// the next major is due.
    pub(crate) fn take_retired_processes_for_gc(
        &mut self,
        arm_all: bool,
    ) -> (Vec<(ProcessId, Vec<Value>)>, Vec<ProcessId>) {
        let ids: Vec<ProcessId> = if arm_all {
            self.deleted_processes.keys().copied().collect()
        } else {
            self.deleted_processes
                .keys()
                .copied()
                .filter(|id| self.ids.must_force_major.contains(id))
                .collect()
        };
        let ephemerons = ids
            .iter()
            .filter_map(|id| {
                self.deleted_processes
                    .get(id)
                    .map(|process| (*id, process.gc_fields().to_vec()))
            })
            .collect();
        self.ids.armed_retired_processes.extend(ids.iter().copied());
        if arm_all {
            for id in &ids {
                self.ids.must_force_major.remove(id);
            }
        }
        (ephemerons, ids)
    }

    /// Restore records whose process object was reached by the collection.
    pub(crate) fn restore_reached_retired_processes(
        &mut self,
        _retired: Vec<ProcessId>,
        reclaimed: Vec<ProcessId>,
    ) {
        for id in &reclaimed {
            self.deleted_processes.remove(id);
        }
        self.ids.armed_retired_processes.clear();
        self.ids
            .must_force_major
            .retain(|id| self.deleted_processes.contains_key(id));
        debug_assert!(
            self.ids.armed_retired_processes.is_empty(),
            "finish must disarm every retired id"
        );
    }

    /// Record the heap generation at which this automatic batch was armed.
    pub(crate) fn note_armed_retired_generation(&mut self, generation: usize) {
        self.ids.armed_retired_generation = Some(generation);
    }

    /// The generation recorded when the current automatic batch was armed.
    pub(crate) fn armed_retired_generation(&self) -> Option<usize> {
        self.ids.armed_retired_generation
    }

    /// Finish consumed the generation; a later batch records its own.
    pub(crate) fn clear_armed_retired_generation(&mut self) {
        self.ids.armed_retired_generation = None;
    }

    /// Disarm without reclaiming: an abandoned cycle restores every record
    /// and puts its forced-major debt back, so the next automatic cycle must
    /// force the deciding major again.
    pub(crate) fn abandon_armed_retired_processes(&mut self, retired: &[ProcessId]) {
        self.ids.armed_retired_processes.clear();
        for id in retired {
            if self.deleted_processes.contains_key(id) {
                self.ids.must_force_major.insert(*id);
            }
        }
        debug_assert!(
            self.ids.armed_retired_processes.is_empty(),
            "abandon must disarm every retired id"
        );
    }

    /// The current GC-visible fields of one retired record, for the stopped
    /// termination's re-snapshot.
    pub(crate) fn retired_process_fields(&self, id: ProcessId) -> Option<Vec<Value>> {
        self.deleted_processes
            .get(&id)
            .map(|process| process.gc_fields().to_vec())
    }

    pub fn set_default_read_config(&mut self, config: ProcessReadConfig) {
        self.default_read_config = config;
    }

    /// Minimum `read_output_delay` among processes GNU would drop from this
    /// select, capped at `READ_OUTPUT_DELAY_MAX`.
    ///
    /// GNU applies that minimum only to channels with `read_output_skip` set
    /// (src/process.c:5694-5708). A process that still has a delay from an
    /// earlier short read, but is not skipping, stays in the select and does
    /// not shorten it.
    pub fn adaptive_read_timeout(&self) -> Option<Duration> {
        self.processes
            .values()
            .filter(|process| process_defers_adaptive_read(process))
            .map(|process| process.read_output_delay)
            .min()
            .map(|delay| delay.min(Duration::from_millis(READ_OUTPUT_DELAY_MAX_MS)))
    }

    /// Processes whose read fds GNU would `FD_CLR` for this wait
    /// (src/process.c:5696-5703).
    pub fn skipping_adaptive_read_ids(&self) -> Vec<ProcessId> {
        let mut ids: Vec<_> = self
            .processes
            .iter()
            .filter(|(_, process)| process_defers_adaptive_read(process))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Clear `read_output_skip` on `ids`. GNU clears the flag while removing
    /// the channel from the select set, so it is already clear when `pselect`
    /// returns (src/process.c:5702-5709).
    pub fn clear_adaptive_read_skips(&mut self, ids: &[ProcessId]) {
        for id in ids {
            if let Some(proc) = self.processes.get_mut(id) {
                proc.read_output_skip = false;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_process_record(
        &mut self,
        name: LispString,
        buffer: Value,
        command: LispString,
        args: Vec<LispString>,
        kind: ProcessKind,
        executable: Option<LispString>,
        coding: ProcessCodingSystems,
    ) -> ProcessId {
        // GNU `make_process` owns process-name allocation for every process
        // kind.  Probe the live process registry and append the smallest free
        // `<N>` suffix before the new record becomes visible.
        let name = self.allocate_process_name(name);
        let id = self.ids.next_id;
        self.ids.next_id += 1;
        let (tty_name, tty_stdin, tty_stdout, tty_stderr) = match kind {
            ProcessKind::Real => {
                let tty_name = Value::string(default_process_tty_name());
                (tty_name, true, true, true)
            }
            ProcessKind::Network | ProcessKind::Pipe | ProcessKind::Serial => {
                (Value::NIL, false, false, false)
            }
        };
        let proc_type = process_type_value(&kind);
        let childp = if kind == ProcessKind::Real {
            Value::T
        } else {
            Value::NIL
        };
        let read_config = self.default_read_config;
        let proc = Process {
            id,
            name: process_name_lisp_value(&name),
            command: make_process_command_lisp_value(&kind, &command, &args),
            executable,
            kind,
            proc_type,
            status: process_status_run_value(),
            status_notify_pending: false,
            status_ticks: StatusChangeTicks::default(),
            pending_status: Value::NIL,
            buffer,
            childp,
            write_queue: Value::NIL,
            readmax: read_config.readmax,
            adaptive_read_buffering: read_config.adaptive_read_buffering,
            read_output_delay: Duration::ZERO,
            read_output_skip: false,
            exit_query_policy: ExitQueryPolicy::GNU_MAKE_PROCESS,
            filter: Value::symbol(DEFAULT_PROCESS_FILTER_SYMBOL),
            sentinel: Value::symbol(DEFAULT_PROCESS_SENTINEL_SYMBOL),
            log: Value::NIL,
            plist: Value::NIL,
            stderrproc: Value::NIL,
            // There is no initialiser to write here any more.  GNU's
            // `make_process` leaves both slots nil and lets the creating
            // primitive's own resolver fill them in; each of the five
            // primitives now supplies its resolver's answer as an argument, so
            // the pair arrives already attributed.  The `utf-8-unix` literal
            // that used to sit here was not a neutral placeholder -- it was the
            // answer `default-process-coding-system` happens to hold under a
            // UTF-8 locale, which is why nothing noticed that
            // `make-pipe-process` and `make-serial-process` never resolved
            // anything.  See DIVERGENCES.md entries 131 and 137.
            coding_decode: coding.decode,
            coding_state: ProcessCodingState::default(),
            coding_encode: coding.encode,
            encoding_state: ProcessEncodingState::default(),
            coding_explicitly_set: false,
            explicit_coding_status_deferred_once: false,
            inherit_coding_system_flag: false,
            thread: Value::NIL,
            read_lock: ProcessReadLock::Unlocked,
            window_cols: None,
            window_rows: None,
            tty_name,
            tty_stdin,
            tty_stdout,
            tty_stderr,
            os_pid: None,
            input_disposition: ProcessInputDisposition::Connected,
            eof_sent_to_process: false,
            live_io: LiveProcessIo::default(),
            datagram_address: Value::NIL,
            datagram_socket_addr: None,
            #[cfg(unix)]
            datagram_unix_path: None,
            gnutls_initstage: GnutlsInitStage::Empty,
            gnutls_boot_parameters: Value::NIL,
            mark: neovm_edit::emacs_core::marker::make_marker_value(None, None, false),
            default_directory: None,
            nbytes_read: 0,
        };
        register_process_print_name(id, &process_name_runtime(proc.name));
        let initial_lock = proc.read_lock;
        self.processes.insert(id, proc);
        self.sync_fd_wait_process(id, initial_lock);
        id
    }

    pub(crate) fn allocate_process_name(&self, requested: LispString) -> LispString {
        if !self.process_name_is_in_use(&requested) {
            return requested;
        }

        for suffix in 1_u64.. {
            let suffix = LispString::from_unibyte(format!("<{suffix}>").into_bytes());
            let candidate = requested.concat(&suffix);
            if !self.process_name_is_in_use(&candidate) {
                return candidate;
            }
        }

        unreachable!("the process-name suffix space cannot be exhausted")
    }

    pub(crate) fn process_name_is_in_use(&self, candidate: &LispString) -> bool {
        self.processes.values().any(|process| {
            process.name.as_lisp_string().is_some_and(|existing| {
                // `Fget_process` searches `Vprocess_alist` with `assoc`, whose
                // string equality compares character count, byte count, and
                // contents while ignoring text properties and the
                // unibyte/multibyte flag itself.
                existing.schars() == candidate.schars()
                    && existing.sbytes() == candidate.sbytes()
                    && existing.as_bytes() == candidate.as_bytes()
            })
        })
    }

    pub fn sync_process_mark(
        &mut self,
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        id: ProcessId,
    ) -> EvalResult {
        let proc = self
            .get_mut(id)
            .ok_or_else(|| signal("error", vec![Value::string("Process not found")]))?;
        update_process_mark(buffers, proc)
    }

    pub fn set_child_status_pending(&mut self, id: ProcessId, status: Value) {
        if let Some(proc) = self.processes.get_mut(&id) {
            proc.pending_status = status;
            proc.status_notify_pending = true;
        } else {
            return;
        }
        // GNU stamps the tick and `raw_status_new` together in
        // `handle_child_signal` (src/process.c:7746-7747).  Recording the tick
        // here rather than at the callers is what keeps the invariant this
        // module rests on: every `status_notify_pending` this port sets has an
        // unnotified tick behind it, so `status_notify`'s visit set can be read
        // off the tick pair alone.
        self.record_status_change(StatusChangeSite::HandleChildSignal, id);
    }

    pub fn stderr_pipe_owner(&self, stderr_id: ProcessId) -> Option<ProcessId> {
        self.processes
            .get(&stderr_id)
            .and_then(|stderr| stderr.live_io.stderr_pipe_owner)
    }

    pub fn clear_status_notify_pending(&mut self, id: ProcessId) {
        if let Some(proc) = self.processes.get_mut(&id) {
            proc.status_notify_pending = false;
            proc.pending_status = Value::NIL;
            #[cfg(windows)]
            {}
        }
    }

    /// Return live process ids associated with `buffer_id`, ordered newest-first
    /// (descending `ProcessId`) to match GNU's `Vprocess_alist` walk order.
    pub fn process_ids_for_buffer(&self, buffer_id: BufferId) -> Vec<ProcessId> {
        let buffer = Value::make_buffer(buffer_id);
        let mut ids: Vec<ProcessId> = self
            .processes
            .iter()
            .filter_map(|(id, proc)| (proc.buffer == buffer).then_some(*id))
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids
    }

    /// Get process status.
    pub fn process_status(&self, id: ProcessId) -> Option<&Value> {
        self.processes.get(&id).map(|p| &p.status)
    }

    /// Get process status for both live and stale process handles.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn process_status_any(&self, id: ProcessId) -> Option<&Value> {
        self.processes
            .get(&id)
            .map(|p| &p.status)
            .or_else(|| self.deleted_processes.get(&id).map(|p| &p.status))
    }

    /// Project only the live owner's actual pending TCP state. This neither
    /// changes nor claims to inspect the native poller's registration. The
    /// fixture separately requires the real canonical writable backend event.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn main_connect_pending_for_test(
        &self,
        id: ProcessId,
    ) -> Result<MainConnectPending, PendingConnectObservationError> {
        let process = self
            .get(id)
            .ok_or(PendingConnectObservationError::MissingProcess)?;
        if ProcessStatusSymbol::from_status_value(process.status)
            != Some(ProcessStatusSymbol::Connect)
        {
            return Err(PendingConnectObservationError::AlreadyDecoded);
        }
        match process.live_io.pending_network_connect.as_ref() {
            Some(PendingNetworkConnect::Tcp { .. }) => {}
            Some(PendingNetworkConnect::Dns(_)) | None => {
                return Err(PendingConnectObservationError::NotPendingTcp);
            }
            #[cfg(unix)]
            Some(PendingNetworkConnect::Local) => {
                return Err(PendingConnectObservationError::NotPendingTcp);
            }
        }
        let socket = process
            .live_io
            .network_socket
            .as_ref()
            .ok_or(PendingConnectObservationError::MissingSocket)?;
        match &**socket {
            NetworkSocket::TcpStream(_) => {}
            NetworkSocket::TcpListener(_) | NetworkSocket::UdpSocket(_) => {
                return Err(PendingConnectObservationError::NotTcpStream);
            }
            #[cfg(unix)]
            NetworkSocket::SeqpacketStream(_)
            | NetworkSocket::SeqpacketListener(_)
            | NetworkSocket::UnixStream(_)
            | NetworkSocket::UnixListener(_)
            | NetworkSocket::UnixDatagram(_) => {
                return Err(PendingConnectObservationError::NotTcpStream);
            }
        }
        self.wait_backend
            .poller()
            .ok_or(PendingConnectObservationError::MissingBackend)?;
        Ok(MainConnectPending { process: id })
    }

    /// Get a process by id.
    /// Read-only view of the live process table.
    pub fn process_map(&self) -> &FxHashMap<ProcessId, Process> {
        &self.processes
    }

    /// Read-only view of the retired process table.
    pub fn deleted_process_map(&self) -> &FxHashMap<ProcessId, Process> {
        &self.deleted_processes
    }

    /// Remove a process record from the live table and remove its per-fd
    /// `FdWaitTable` entry (GNU `deactivate_process`, `src/process.c:4837-4838`).
    ///
    /// Every poll-registrable descriptor inside `Process::live_io` is wrapped
    /// in [`PollRegistration`] and unregisters itself on drop.
    pub fn remove_live_process_record(&mut self, id: ProcessId) -> Option<Process> {
        let removed = self.processes.remove(&id);
        self.deactivate_process_fd_wait(id);
        removed
    }

    /// Attach or detach the Green `Control` link used to keep `FdWaitTable`
    /// incrementally synchronized on process create/lock/deactivate/read.
    pub(crate) fn set_green_fd_wait_control(
        &mut self,
        control: Option<&Arc<super::super::green::Control>>,
    ) {
        self.ids.green_fd_wait_control = control.map(Arc::downgrade);
        if let Some(control) = control {
            let live = self.fd_wait_lock_snapshot();
            control.sync_live_processes_to_fd_wait(&live);
        }
    }

    /// Shared leaf-locked table for scheduler-side withholding of ready
    /// level-triggered process fds.
    pub fn scheduler_withhold_table(&self) -> &Arc<SchedulerWithholdTable> {
        &self.ids.scheduler_withhold
    }

    /// Incrementally sync a live process's lock into `FdWaitTable`.
    pub fn sync_fd_wait_process(&self, id: ProcessId, lock: ProcessReadLock) {
        if let Some(control) = self
            .ids
            .green_fd_wait_control
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            control.fd_wait_sync_process_lock(id, lock.to_fd_owner_lock());
        }
    }

    /// Single GNU `deactivate_process`-equivalent `FdWaitTable` removal seam
    /// (`src/process.c:4837-4838`), called from every path that closes a
    /// process's descriptors or retires the process.
    pub fn deactivate_process_fd_wait(&self, id: ProcessId) {
        self.ids.scheduler_withhold.remove_process(id);
        if let Some(control) = self
            .ids
            .green_fd_wait_control
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            control.fd_wait_remove_process(id);
        }
    }

    /// GNU `p->nbytes_read` (`src/process.c:5869, 6190`): total output bytes
    /// read from `id` across both live and retired records.
    pub fn nbytes_read(&self, id: ProcessId) -> u64 {
        self.get_any(id).map_or(0, |proc| proc.nbytes_read)
    }

    /// Advance `p->nbytes_read` after a successful read on `reader` and wake
    /// any other thread waiting on `accept-process-output PROC` for `id`.
    pub fn record_process_bytes_read(&mut self, id: ProcessId, bytes: u64, reader: u64) {
        if bytes == 0 {
            return;
        }
        if let Some(proc) = self.processes.get_mut(&id) {
            proc.nbytes_read = proc.nbytes_read.saturating_add(bytes);
        } else if let Some(proc) = self.deleted_processes.get_mut(&id) {
            proc.nbytes_read = proc.nbytes_read.saturating_add(bytes);
        }
        if let Some(control) = self
            .ids
            .green_fd_wait_control
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            control.fd_wait_notify_target_bytes_read(id, reader);
        }
    }

    /// Insert a retired process record into the deleted table.
    pub fn insert_deleted_process_record(&mut self, id: ProcessId, proc: Process) {
        self.deleted_processes.insert(id, proc);
    }

    pub fn get(&self, id: ProcessId) -> Option<&Process> {
        self.processes.get(&id)
    }

    /// Get a process by id from either live or stale process tables.
    pub fn get_any(&self, id: ProcessId) -> Option<&Process> {
        self.processes
            .get(&id)
            .or_else(|| self.deleted_processes.get(&id))
    }

    /// Get a mutable process by id.
    pub fn get_mut(&mut self, id: ProcessId) -> Option<&mut Process> {
        self.processes.get_mut(&id)
    }

    /// Disjointly borrow a process record and the manager's reusable read
    /// scratch buffer so async reads avoid per-read `readmax` allocations.
    pub fn process_and_read_scratch_mut(
        &mut self,
        id: ProcessId,
    ) -> Option<(&mut Process, &mut ProcessReadScratch)> {
        Some((self.processes.get_mut(&id)?, &mut self.ids.read_scratch))
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn read_scratch_capacity_for_test(&self) -> usize {
        self.ids.read_scratch.capacity()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn read_scratch_peak_capacity_for_test(&self) -> usize {
        self.ids.read_scratch.peak_capacity_for_test()
    }
}

/// Maximum capacity retained by `ProcessIdState::read_scratch` after a read
/// finishes. Covers default 64 KiB and common 1 MiB LSP `read-process-output-max`
/// settings without reallocation churn while preventing a temporary large
/// `read-process-output-max` (up to `i32::MAX`) from permanently pinning
/// tens of megabytes for the rest of the session.
pub const READ_SCRATCH_RETAIN_CAP: usize = 1024 * 1024;

/// Reusable process-output read scratch owned by [`ProcessIdState`].
///
/// Tracks high-water peak capacity under `test` / `test-support` so regression
/// tests can verify transient allocations stayed bounded even though
/// [`ReadScratchGuard`] / [`UninitReadScratchGuard`] shrink oversized buffers
/// back to [`READ_SCRATCH_RETAIN_CAP`] on drop.
#[derive(Default)]
pub struct ProcessReadScratch {
    buf: Vec<u8>,
    #[cfg(any(test, feature = "test-support"))]
    peak_capacity: usize,
}

impl ProcessReadScratch {
    #[inline]
    pub const fn new() -> Self {
        Self {
            buf: Vec::new(),
            #[cfg(any(test, feature = "test-support"))]
            peak_capacity: 0,
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[inline]
    pub fn peak_capacity_for_test(&self) -> usize {
        self.peak_capacity
    }

    #[inline]
    fn record_peak_capacity(&mut self) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.peak_capacity = self.peak_capacity.max(self.buf.capacity());
        }
    }
}

/// Scoped lease over `ProcessIdState::read_scratch` of exact length `read_len`.
///
/// Reuses the underlying `Vec<u8>` without reallocating for normal reads
/// (`<= READ_SCRATCH_RETAIN_CAP`), and on drop trims any oversized capacity
/// back to `READ_SCRATCH_RETAIN_CAP` so one-off huge `read-process-output-max`
/// spikes cannot remain pinned across early returns or idle periods.
pub struct ReadScratchGuard<'a> {
    scratch: &'a mut ProcessReadScratch,
    read_len: usize,
}

impl<'a> ReadScratchGuard<'a> {
    #[inline]
    pub fn acquire(scratch: &'a mut ProcessReadScratch, read_len: usize) -> Self {
        if scratch.buf.len() < read_len {
            scratch.buf.resize(read_len, 0);
        }
        scratch.record_peak_capacity();
        Self { scratch, read_len }
    }
}

impl std::ops::Deref for ReadScratchGuard<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.scratch.buf[..self.read_len]
    }
}

impl std::ops::DerefMut for ReadScratchGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.scratch.buf[..self.read_len]
    }
}

impl Drop for ReadScratchGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.scratch.buf.capacity() > READ_SCRATCH_RETAIN_CAP {
            self.scratch.buf.truncate(READ_SCRATCH_RETAIN_CAP);
            self.scratch.buf.shrink_to(READ_SCRATCH_RETAIN_CAP);
        }
    }
}

/// Scoped uninitialized lease over `ProcessIdState::read_scratch` for raw OS
/// reads (`read(2)`).
///
/// Reserves `capacity_len` bytes without zero-filling them, exposes the
/// writable buffer as `&mut [MaybeUninit<u8>]`, and only exposes initialized
/// bytes via [`Self::assume_init_prefix`] after the OS syscall reports how
/// many bytes were written (#896). On drop, trims any oversized capacity back
/// to `READ_SCRATCH_RETAIN_CAP` (#625).
pub struct UninitReadScratchGuard<'a> {
    scratch: &'a mut ProcessReadScratch,
    capacity_len: usize,
}

impl<'a> UninitReadScratchGuard<'a> {
    #[inline]
    pub fn acquire(scratch: &'a mut ProcessReadScratch, capacity_len: usize) -> Self {
        scratch.buf.clear();
        if scratch.buf.capacity() < capacity_len {
            scratch.buf.reserve_exact(capacity_len);
        }
        scratch.record_peak_capacity();
        Self {
            scratch,
            capacity_len,
        }
    }

    #[inline]
    pub fn capacity_len(&self) -> usize {
        self.capacity_len
    }

    #[inline]
    pub fn uninit_slice_mut(&mut self) -> &mut [std::mem::MaybeUninit<u8>] {
        &mut self.scratch.buf.spare_capacity_mut()[..self.capacity_len]
    }

    /// View the first `written` bytes as an initialized slice.
    ///
    /// # Safety
    /// The caller must guarantee that the OS or writer initialized the first
    /// `written` bytes of [`Self::uninit_slice_mut`] and `written <= self.capacity_len()`.
    #[inline]
    pub unsafe fn assume_init_prefix(&self, written: usize) -> &[u8] {
        assert!(
            written <= self.capacity_len,
            "assume_init_prefix written ({written}) exceeds capacity_len ({})",
            self.capacity_len
        );
        // SAFETY: caller guarantees the first `written` bytes are initialized
        // and `written <= self.capacity_len <= self.scratch.buf.capacity()`.
        unsafe { std::slice::from_raw_parts(self.scratch.buf.as_ptr(), written) }
    }
}

impl Drop for UninitReadScratchGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.scratch.buf.clear();
        if self.scratch.buf.capacity() > READ_SCRATCH_RETAIN_CAP {
            self.scratch.buf.shrink_to(READ_SCRATCH_RETAIN_CAP);
        }
    }
}

impl ProcessManager {
    /// Read the Lisp-visible status at one of the enumerated holes, without
    /// GNU's recording having been made here, and without exposing the
    /// process reference.
    ///
    /// The `site` argument is not used at run time; it exists so the call
    /// cannot be written without naming which hole it is.
    #[doc(hidden)]
    pub fn read_public_status_without_recording(
        &self,
        site: UnrecordedStatusRead,
        id: ProcessId,
    ) -> Option<Value> {
        let _ = site;
        self.get_any(id).map(process_public_status_symbol)
    }

    /// Get a mutable process by id from either live or stale process tables.
    pub fn get_any_mut(&mut self, id: ProcessId) -> Option<&mut Process> {
        if self.processes.contains_key(&id) {
            self.processes.get_mut(&id)
        } else {
            self.deleted_processes.get_mut(&id)
        }
    }

    /// List all process ids.
    pub fn list_processes(&self) -> Vec<ProcessId> {
        // GNU `process-list` is `(mapcar #'cdr Vprocess_alist)`, and a new
        // process is consed to the FRONT of `Vprocess_alist` (process.c:953), so
        // the list is newest-first. `ProcessId` is a monotonic counter, so
        // sorting by descending id reproduces GNU's order exactly (a deleted
        // process is removed from both the alist and the map).
        let mut ids: Vec<ProcessId> = self.processes.keys().copied().collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids
    }

    /// Return IDs of processes with output or lifecycle work the wait loop can service.
    ///
    /// Child status observation is deliberately independent of readable I/O:
    /// a stopped child does not admit output, but GNU continues including it
    /// in `waitpid(WUNTRACED | WCONTINUED)` scans so a later `SIGCONT` can
    /// publish the `run` transition.
    ///
    /// The order is GNU's, and it is Lisp-visible.  This list drives the
    /// service pass that both drains output and publishes status, which is
    /// `status_notify`'s `FOR_EACH_PROCESS` walk (src/process.c:7885) -- over
    /// `Vprocess_alist`, onto whose FRONT `make_process` conses each new
    /// process (:953).  So the walk is NEWEST-FIRST, and two children that
    /// exited together run their sentinels in reverse creation order.  A
    /// `HashMap` iteration order made that a coin flip instead; sorting on
    /// descending `ProcessId` is the same identity `list_processes` uses to
    /// reproduce `process-list`.
    /// The read lock of live process ID; a missing process is unlocked.
    #[inline]
    pub fn read_lock(&self, id: ProcessId) -> ProcessReadLock {
        self.processes
            .get(&id)
            .map_or(ProcessReadLock::Unlocked, |proc| proc.read_lock)
    }

    /// Whether ID's read interest is withheld for a lock (see
    /// [`ProcessIdState::lock_withheld_reads`]).
    #[inline]
    pub fn read_withheld_for_lock(&self, id: ProcessId) -> bool {
        self.ids.lock_withheld_reads.contains(&id)
    }

    /// Record that ID's read interest leaves the poller for its lock.
    /// Returns false when it already had.
    pub fn withhold_read_for_lock(&mut self, id: ProcessId) -> bool {
        if self.read_withheld_for_lock(id) {
            return false;
        }
        self.ids.lock_withheld_reads.push(id);
        true
    }

    /// Stop withholding ID's read; true when it was withheld.
    pub fn release_withheld_read(&mut self, id: ProcessId) -> bool {
        let before = self.ids.lock_withheld_reads.len();
        self.ids
            .lock_withheld_reads
            .retain(|withheld| *withheld != id);
        self.ids.lock_withheld_reads.len() != before
    }

    /// Remove and return the withheld processes a wait of READER may read
    /// again (their lock admits READER, was cleared, or they are gone).
    pub fn take_withheld_reads_admitting(&mut self, reader: u64) -> Vec<ProcessId> {
        if self.ids.lock_withheld_reads.is_empty() {
            return Vec::new();
        }
        let processes = &self.processes;
        let mut admitted = Vec::new();
        self.ids.lock_withheld_reads.retain(|id| {
            let keep = processes
                .get(id)
                .is_some_and(|proc| !proc.read_lock.admits(reader));
            if !keep {
                admitted.push(*id);
            }
            keep
        });
        admitted
    }

    /// Snapshot all live processes and their read locks for `FdWaitTable`
    /// claim-before-poll registration (`PARALLEL-IN-HOSTED-r6` §3.3).
    pub fn fd_wait_lock_snapshot(&self) -> Vec<(ProcessId, super::super::green::FdOwnerLock)> {
        self.processes
            .iter()
            .map(|(&id, proc)| (id, proc.read_lock.to_fd_owner_lock()))
            .collect()
    }

    /// GNU `update_processes_for_thread_death` (src/process.c:969-989): every
    /// process whose Lisp-visible thread is DYING loses both its thread and
    /// its descriptor lock.  The test is the Lisp slot, as in GNU, so an
    /// accepted client whose slot names the accepting thread is unlocked when
    /// that thread ends even though its descriptor was locked to the server's.
    /// A withheld read is re-armed by the next wait that the cleared lock
    /// admits. Returns the list of process ids whose lock was cleared so
    /// `FdWaitTable` can wake strictly the newly-eligible parked waiter(s).
    pub fn release_locks_of_dying_thread(&mut self, dying: Value) -> Vec<ProcessId> {
        let mut unlocked = Vec::new();
        if dying.is_nil() {
            return unlocked;
        }
        for (&id, proc) in self.processes.iter_mut() {
            if proc.thread == dying {
                proc.thread = Value::NIL;
                proc.read_lock = ProcessReadLock::Unlocked;
                unlocked.push(id);
            }
        }
        unlocked
    }

    pub fn live_process_ids(&self) -> Vec<ProcessId> {
        let mut ids: Vec<ProcessId> = self
            .processes
            .iter()
            .filter(|(_, p)| {
                if p.status_notify_pending {
                    return true;
                }
                if p.live_io.pending_network_connect.is_some() {
                    return true;
                }
                if process_has_observable_child_status(p) {
                    return true;
                }
                if !process_has_readable_process_io(p) {
                    return false;
                }
                if p.live_io.network_socket.is_some() || p.live_io.tls_stream.is_some() {
                    return true;
                }
                // Standalone pipe processes (including a make-process
                // `:stderr` pipe) have no child of their own.  Their readable
                // endpoint is `child_stdout`, and they must be serviced so
                // output is drained and EOF retires them.
                if is_standalone_pipe_process(p) {
                    return true;
                }
                false
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids
    }

    /// Returns true if this id has been allocated at least once.
    pub fn was_issued_id(&self, id: ProcessId) -> bool {
        id > 0 && id < self.ids.next_id
    }

    /// Find a process by name.
    pub fn find_by_name(&self, name: &str) -> Option<ProcessId> {
        let wanted = process_name_value(name);
        self.processes
            .values()
            .find(|p| equal_value(&p.name, &wanted, 0))
            .map(|p| p.id)
    }

    /// Find the newest process associated with BUFFER-ID (matching GNU
    /// `Fget_buffer_process`, which walks `Vprocess_alist` newest-first).
    pub fn find_by_buffer_id(
        &self,
        buffer_id: neovm_value::value::buffer_vocab::BufferId,
    ) -> Option<ProcessId> {
        self.processes
            .values()
            .filter(|p| p.buffer.as_buffer_id() == Some(buffer_id))
            .map(|p| p.id)
            .max()
    }

    pub fn queue_input(&mut self, id: ProcessId, input: &LispString) -> Result<bool, Flow> {
        let Some(proc) = self.processes.get_mut(&id) else {
            return Ok(false);
        };
        proc.write_queue =
            write_queue_push(proc.write_queue, Value::heap_string(input.clone()), false);
        Ok(true)
    }

    pub fn write_queue_is_empty(&self, id: ProcessId) -> bool {
        self.processes
            .get(&id)
            .is_none_or(|proc| proc.write_queue.is_nil())
    }

    pub fn pop_process_write_queue(&mut self, id: ProcessId) -> Option<ProcessWriteQueueEntry> {
        let proc = self.processes.get_mut(&id)?;
        let (queue, entry) = write_queue_pop(proc.write_queue);
        proc.write_queue = queue;
        entry
    }

    pub fn push_process_write_queue_entry(
        &mut self,
        id: ProcessId,
        entry: ProcessWriteQueueEntry,
        front: bool,
    ) {
        if let Some(proc) = self.processes.get_mut(&id) {
            proc.write_queue = write_queue_push_entry(proc.write_queue, entry, front);
        }
    }

    /// Get an environment variable (checking overrides first, then OS).
    pub fn getenv(&self, name: &str) -> Option<LispString> {
        let key = LispString::from_utf8(name);
        if let Some(override_val) = self.env_overrides.get(&key) {
            return override_val.clone();
        }
        std::env::var_os(name)
            .as_ref()
            .map(|value| os_str_to_lisp_string(value.as_os_str()))
    }

    /// Set an environment variable override.  If value is None, unset it.
    pub fn setenv(&mut self, name: LispString, value: Option<LispString>) {
        self.env_overrides.insert(name, value);
    }

    pub fn record_status_change(&mut self, site: StatusChangeSite, id: ProcessId) {
        // GNU's `++process_tick` is a plain `EMACS_INT` increment.  `u64`
        // saturates rather than wraps so that a wrap could never make a
        // recorded change compare equal to a notified one; at one tick per
        // status change the bound is not reachable, and saying so is cheaper
        // than reasoning about it later.
        self.process_tick = self.process_tick.saturating_add(1);
        let tick = self.process_tick;
        if let Some(proc) = self.processes.get_mut(&id) {
            proc.status_ticks.record(tick);
        }
        tracing::trace!(
            gnu = site.gnu(),
            what = site.what(),
            tick,
            "p->tick = ++process_tick"
        );
    }
}

// Wait-queue/coding/status vocabulary (A3b-7).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessWriteQueueEntry {
    pub object: Value,
    pub offset: usize,
    pub len: usize,
}

impl ProcessWriteQueueEntry {
    pub fn bytes(self) -> Option<Vec<u8>> {
        let string = self.object.as_lisp_string()?;
        let bytes = string.as_bytes();
        let start = self.offset.min(bytes.len());
        let end = start.saturating_add(self.len).min(bytes.len());
        Some(bytes[start..end].to_vec())
    }

    pub fn advance(self, written: usize) -> Self {
        let written = written.min(self.len);
        Self {
            object: self.object,
            offset: self.offset.saturating_add(written),
            len: self.len.saturating_sub(written),
        }
    }
}

pub(crate) fn write_queue_push_entry(
    queue: Value,
    entry: ProcessWriteQueueEntry,
    front: bool,
) -> Value {
    let entry = Value::cons(
        entry.object,
        Value::cons(
            Value::fixnum(entry.offset as i64),
            Value::fixnum(entry.len as i64),
        ),
    );
    let mut entries = list_to_vec(&queue).unwrap_or_default();
    if front {
        entries.insert(0, entry);
    } else {
        entries.push(entry);
    }
    Value::list(entries)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn write_queue_push(queue: Value, input_obj: Value, front: bool) -> Value {
    let len = input_obj
        .as_lisp_string()
        .map(|string| string.sbytes())
        .unwrap_or(0);
    write_queue_push_entry(
        queue,
        ProcessWriteQueueEntry {
            object: input_obj,
            offset: 0,
            len,
        },
        front,
    )
}

/// The decode/encode coding systems an asynchronous subprocess is created with.
///
/// There is deliberately no `Default` and no field-wise constructor: GNU has
/// FIVE creation-time resolvers for this pair -- `Fcall_process`
/// (src/callproc.c:729-763), `Fmake_process` (src/process.c:1950-2008),
/// `Fmake_pipe_process` (:2517-2570), `Fmake_serial_process` (:3247-3275) and
/// `set_network_socket_coding_system` (:3291-3367) -- and they disagree about
/// the explicit override, about which operation symbol (if any) reaches
/// `process-coding-system-alist`, about whether a unibyte buffer short-circuits
/// the lookup, about WHICH buffer answers that question for each half, and
/// about whether `default-process-coding-system` applies at all.  A pair that
/// does not say which resolver produced it is a pair nobody can check, which is
/// exactly how `make-process` came to ship a coding system invented in Rust --
/// and how `make-pipe-process` and `make-serial-process` went on shipping one
/// after entry 131 fixed `make-process`.
///
/// It is a REQUIRED parameter of every process constructor, so there is no
/// signature left in which a process can come into existence without a caller
/// naming where its pair came from.
#[derive(Clone, Copy, Debug)]
pub struct ProcessCodingSystems {
    pub decode: Value,
    pub encode: Value,
}

pub const DEFAULT_PROCESS_SENTINEL_SYMBOL: &str = "internal-default-process-sentinel";

/// GNU's `p->tick = ++process_tick;` -- the assignment that puts a process
/// into `status_notify`'s visit set -- with **one variant per line in
/// `src/process.c` that spells it**.
///
/// `grep -n 'tick = ++process_tick' src/process.c` returns exactly eight lines
/// on GNU master since e381cf1fc97 (2025-08-15, "Allow child processes to
/// continue after EPIPE"), and they are the eight below.  The emacs-31.1
/// release (a360712c9d, 2026-08-24) predates that change on its branch and
/// still has a NINTH: `send_process`'s EPIPE arm at :6927, which synthesizes
/// `(exit . 256)` -- behavior 4d7e6e51dd4 introduced in 2012 and master no
/// longer has.  This port follows master's arm (see `write_process_input_once`),
/// so the ninth line is deliberately not a variant; the line numbers cited
/// on the eight variants are emacs-31.0.90's, identical in emacs-31.1
/// (master's are 1169, 1189, 6075, 6092, 6101, 6158, 7193, 7752, the same
/// eight sites renumbered).  **Seven of them have nothing to do with
/// SIGCHLD**, which is the fact this type exists to keep in front of the next
/// reader: the record that decides whom `status_notify` visits is not the
/// child-signal record.  GNU declares the counter and the reason for it at
/// :232-235:
///
/// ```c
/// /* Number of events of change of status of a process.  */
/// static EMACS_INT process_tick;
/// /* Number of events for which the user or sentinel has been notified.  */
/// static EMACS_INT update_tick;
/// ```
///
/// A ninth site cannot be added without a GNU citation, because
/// [`Self::gnu`], [`Self::what`] and [`Self::notifier`] are exhaustive matches
/// and [`Self::COUNT`] (derived from the last discriminant) is asserted in
/// `process_test.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum StatusChangeSite {
    /// `Fdelete_process`'s network/serial/pipe arm (:1128).
    DeleteProcessConnection = 0,
    /// `Fdelete_process`'s real-subprocess arm, `infd >= 0` (:1148).
    DeleteProcessChild,
    /// `read_process_output`'s PTY `EIO` arm for a `pid == -2` process
    /// (:6058), which becomes `Qfailed`.
    ///
    /// **Never constructed outside the table, and the compiler is right about
    /// that.**  It is GNU's line all the same, and the table is the eight lines
    /// rather than the seven this port reaches; `Self::recorder`'s `NoAnalogue`
    /// arm says why there is nothing to record here, and deleting the `allow`
    /// is how a future entry that grows the window announces itself.
    #[allow(dead_code)]
    PtyEioBeforeFork,
    /// `wait_reading_process_output`'s pipe-connection EOF arm (:6075).
    PipeConnectionReadEof,
    /// `wait_reading_process_output`'s non-EOF read failure arm (:6084),
    /// which becomes `(exit . 256)`.
    SubprocessReadFailure,
    /// `connect_network_socket`'s failed non-blocking connect (:6141), which
    /// becomes `(failed . ERRNO)`.
    NonBlockingConnectFailed,
    /// `send_process`'s EPIPE arm on the release lineage (:6927), which
    /// becomes `(exit . 256)` and deactivates the connection.  GNU master
    /// (e381cf1fc97) removed this bump; this port applies it only to network
    /// connections, which have no child whose real status must survive the
    /// write failure.  See `ProcessManager::write_process_input_once`.
    SendProcessEpipe,
    /// `process_send_signal` sent `SIGCONT` (:7178), which becomes `Qrun`.
    ProcessSendSignalSigcont,
    /// `handle_child_signal`'s `child_status_changed` (:7746) -- the only one
    /// of the eight that is the SIGCHLD record.
    HandleChildSignal,
}

/// Whether GNU consumes the bump on the spot or leaves it for the wait.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusChangeNotifier {
    SynchronouslyAtTheSite {
        gnu: &'static str,
        here: &'static str,
    },
    TheWaitsStatusNotify,
}

/// Where this port makes the record for a [`StatusChangeSite`], or why not.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusChangeRecorder {
    Here(&'static str),
    NoAnalogue { why: &'static str },
}

impl StatusChangeSite {
    /// Derived from the last discriminant, so a variant missing from
    /// [`Self::ALL`] is a compile error rather than a silent omission.
    #[cfg(any(test, feature = "test-support"))]
    pub const COUNT: usize = Self::HandleChildSignal as usize + 1;

    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; Self::COUNT] = [
        Self::DeleteProcessConnection,
        Self::DeleteProcessChild,
        Self::PtyEioBeforeFork,
        Self::PipeConnectionReadEof,
        Self::SubprocessReadFailure,
        Self::NonBlockingConnectFailed,
        Self::SendProcessEpipe,
        Self::ProcessSendSignalSigcont,
        Self::HandleChildSignal,
    ];

    /// `file:line` of the `p->tick = ++process_tick;` in the GNU tree.
    pub fn gnu(self) -> &'static str {
        match self {
            Self::DeleteProcessConnection => "src/process.c:1128",
            Self::DeleteProcessChild => "src/process.c:1148",
            Self::PtyEioBeforeFork => "src/process.c:6058",
            Self::PipeConnectionReadEof => "src/process.c:6075",
            Self::SubprocessReadFailure => "src/process.c:6084",
            Self::NonBlockingConnectFailed => "src/process.c:6141",
            Self::SendProcessEpipe => "src/process.c:6927",
            Self::ProcessSendSignalSigcont => "src/process.c:7178",
            Self::HandleChildSignal => "src/process.c:7746",
        }
    }

    /// The status GNU publishes at the site, so the table reads as a table.
    pub fn what(self) -> &'static str {
        match self {
            Self::DeleteProcessConnection => "(exit . 0) on a deleted connection",
            Self::DeleteProcessChild => "(signal . SIGKILL) on a deleted subprocess",
            Self::PtyEioBeforeFork => "failed, on EIO before the fork completed",
            Self::PipeConnectionReadEof => "(exit . 0) on a pipe connection's EOF",
            Self::SubprocessReadFailure => "(exit . 256) on a subprocess read failure",
            Self::NonBlockingConnectFailed => "(failed . ERRNO) on a failed connect",
            Self::SendProcessEpipe => "(exit . 256) on a network connection's EPIPE",
            Self::ProcessSendSignalSigcont => "run, on SIGCONT",
            Self::HandleChildSignal => "the raw wait status of a changed child",
        }
    }

    /// Where this port records the change, or why it has nothing to record.
    #[cfg(any(test, feature = "test-support"))]
    pub fn recorder(self) -> StatusChangeRecorder {
        match self {
            Self::DeleteProcessConnection | Self::DeleteProcessChild => {
                StatusChangeRecorder::Here("ProcessManager::stamp_process_for_delete")
            }
            Self::PipeConnectionReadEof => {
                StatusChangeRecorder::Here("ProcessManager::retire_pipe_process_at_read_eof")
            }
            Self::SubprocessReadFailure => {
                StatusChangeRecorder::Here("ProcessManager::retire_process_at_read_failure")
            }
            Self::NonBlockingConnectFailed => {
                StatusChangeRecorder::Here("ProcessManager::complete_pending_network_connect")
            }
            Self::SendProcessEpipe => {
                StatusChangeRecorder::Here("ProcessManager::write_process_input_once")
            }
            Self::ProcessSendSignalSigcont => {
                StatusChangeRecorder::Here("builtin_continue_process_impl")
            }
            Self::HandleChildSignal => {
                StatusChangeRecorder::Here("ProcessManager::set_child_status_pending")
            }
            // GNU's `p->pid == -2` is the window between `allocate_pty` and a
            // successful `fork` (src/process.c:6053-6060): the PTY master is
            // open and no child owns the slave yet, so an `EIO` on it means
            // the fork will never be reported by SIGCHLD.  This port has no
            // such window -- `spawn_child_with_environment` either returns a
            // child handle or reports the failure as a status in the same
            // call, so a process is never listed with a PTY and no child --
            // and `Fprocess_id` therefore has no `-2` to answer.
            Self::PtyEioBeforeFork => StatusChangeRecorder::NoAnalogue {
                why: "no pid == -2 window: the spawn publishes its own failure status",
            },
        }
    }

    /// Whether GNU consumes the bump on the spot or leaves it for the wait.
    #[cfg(any(test, feature = "test-support"))]
    pub fn notifier(self) -> StatusChangeNotifier {
        match self {
            Self::DeleteProcessConnection => StatusChangeNotifier::SynchronouslyAtTheSite {
                gnu: "src/process.c:1129, status_notify (p, NULL)",
                here: "Context::delete_process_running_its_sentinel",
            },
            Self::DeleteProcessChild => StatusChangeNotifier::SynchronouslyAtTheSite {
                gnu: "src/process.c:1149, status_notify (p, NULL)",
                here: "Context::delete_process_running_its_sentinel",
            },
            Self::NonBlockingConnectFailed => StatusChangeNotifier::SynchronouslyAtTheSite {
                // GNU has no `status_notify` here; its :6141 bump is picked up
                // by the wait it is already inside.  This port completes a
                // pending connect and runs the `failed` sentinel in the same
                // service pass, which is the same call, so the tick must be
                // consumed there or the sentinel runs twice.
                gnu: "src/process.c:6141, inside wait_reading_process_output's own pass",
                here: "Context::service_process_output_for_ids, \
                       PendingNetworkConnectCompletion::Failed",
            },
            Self::ProcessSendSignalSigcont => StatusChangeNotifier::SynchronouslyAtTheSite {
                gnu: "src/process.c:7181, status_notify (NULL, NULL)",
                here: "Context::builtin_continue_process -> notify_process_status_sentinel",
            },
            Self::PtyEioBeforeFork
            | Self::PipeConnectionReadEof
            | Self::SubprocessReadFailure
            | Self::SendProcessEpipe
            | Self::HandleChildSignal => StatusChangeNotifier::TheWaitsStatusNotify,
        }
    }
}

// Misc process-name/status helpers (A3b-8).

/// Record a process id -> name mapping for the printer.
pub(crate) fn register_process_print_name(id: ProcessId, name: &str) {
    PROCESS_NAME_REGISTRY.with(|slot| {
        slot.borrow_mut().insert(id, name.to_string());
    });
}

pub(crate) fn process_name_value(name: &str) -> Value {
    Value::heap_string(crate::emacs_core::builtins::plain_str_to_lisp_string(
        name, true,
    ))
}

pub(crate) fn process_name_lisp_value(name: &LispString) -> Value {
    Value::heap_string(name.clone())
}

pub fn process_name_runtime(name: Value) -> String {
    name.as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
        .unwrap_or_else(|| "<invalid-process-name>".to_string())
}

pub(crate) fn process_type_value(kind: &ProcessKind) -> Value {
    Value::symbol(kind.name())
}

pub(crate) fn make_process_command_lisp_value(
    kind: &ProcessKind,
    program: &LispString,
    args: &[LispString],
) -> Value {
    if *kind != ProcessKind::Real || program.is_empty() {
        return Value::NIL;
    }
    let mut items = Vec::with_capacity(args.len() + 1);
    items.push(Value::heap_string(program.clone()));
    items.extend(args.iter().cloned().map(Value::heap_string));
    Value::list(items)
}

pub fn os_str_to_lisp_string(value: &OsStr) -> LispString {
    #[cfg(unix)]
    {
        LispString::from_unibyte(value.as_bytes().to_vec())
    }

    #[cfg(not(unix))]
    {
        LispString::from_utf8(value.to_string_lossy().as_ref())
    }
}

pub fn update_process_mark(
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    proc: &mut Process,
) -> EvalResult {
    // Mirror GNU Emacs `update_process_mark` (src/process.c:1282-1291):
    //   if (BUFFERP (buffer) && XMARKER (p->mark)->buffer != XBUFFER (buffer))
    //     set_marker_both (p->mark, buffer, BUF_ZV (b), BUF_ZV_BYTE (b));
    let Some(buffer_id) = proc.buffer.as_buffer_id() else {
        return Ok(Value::NIL);
    };
    let Some(buffer) = buffers.get(buffer_id) else {
        // Killed buffer object: `BUFFERP (buffer)` is still true in GNU, and
        // `set_marker_both` unchains the marker when `!BUFFER_LIVE_P (b)`.
        return neovm_edit::emacs_core::marker::builtin_set_marker_in_view(
            buffers,
            &[proc.mark, Value::NIL],
        );
    };
    if proc
        .mark
        .as_marker_data()
        .and_then(|marker| marker.buffer_id())
        == Some(buffer_id)
    {
        return Ok(Value::NIL);
    }
    let position = Value::fixnum(buffer.point_max_lisp_char_pos().as_i64());
    neovm_edit::emacs_core::marker::builtin_set_marker_in_view(
        buffers,
        &[proc.mark, position, proc.buffer],
    )
}

pub fn process_status_run_value() -> Value {
    Value::symbol("run")
}

pub(crate) fn write_queue_pop(queue: Value) -> (Value, Option<ProcessWriteQueueEntry>) {
    if queue.is_nil() {
        return (Value::NIL, None);
    }
    let entries = list_to_vec(&queue).unwrap_or_default();
    let Some((entry, rest)) = entries.split_first() else {
        return (Value::NIL, None);
    };
    let object = entry.cons_car();
    let offset_len = entry.cons_cdr();
    let offset = offset_len.cons_car().as_fixnum().unwrap_or(0).max(0) as usize;
    let len = offset_len.cons_cdr().as_fixnum().unwrap_or(0).max(0) as usize;
    let rest = Value::list(rest.to_vec());
    (
        rest,
        Some(ProcessWriteQueueEntry {
            object,
            offset,
            len,
        }),
    )
}

pub fn is_standalone_pipe_process(proc: &Process) -> bool {
    proc.kind == ProcessKind::Pipe
        && proc.live_io.child_stdout.is_some()
        && !proc.live_io.child.has_child()
}

// Name registry and printer helper (A3b-9).

thread_local! {
    /// Name registry keyed by process id, used by the printer to render
    /// `#<process NAME>` without threading a `ProcessManager` into the
    /// stateless print path (mirrors the terminal handle registry).  A process
    /// name never changes after creation and survives `delete-process`, so
    /// entries are inserted once and never removed.
    pub static PROCESS_NAME_REGISTRY: std::cell::RefCell<rustc_hash::FxHashMap<ProcessId, String>> =
        std::cell::RefCell::new(rustc_hash::FxHashMap::default());
}

pub fn print_process_handle(value: &Value) -> Option<String> {
    let id = value.as_process_id()?;
    let name = PROCESS_NAME_REGISTRY.with(|slot| slot.borrow().get(&id).cloned());
    Some(match name {
        Some(name) => format!("#<process {name}>"),
        None => "#<process>".to_string(),
    })
}

pub(crate) fn default_process_tty_name() -> String {
    // Fallback TTY name when the actual PTY slave path is not available.
    "/dev/pts/0".to_string()
}

// Pure state impls of moved types (A3b-4).

impl std::fmt::Debug for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Process")
            .field("id", &self.id)
            .field("name", &process_name_runtime(self.name))
            .field("command", &self.command)
            .field("kind", &self.kind)
            .field("proc_type", &self.proc_type)
            .field("status", &self.status)
            .field("pending_status", &self.pending_status)
            .field("buffer", &self.buffer)
            .field("childp", &self.childp)
            .field(
                "pty_master",
                &self.live_io.pty_master.as_ref().map(|_| ".."),
            )
            .field("child", &self.live_io.child)
            .field(
                "pty_reader",
                &self.live_io.pty_reader.as_ref().map(|_| ".."),
            )
            .field(
                "pty_writer",
                &self.live_io.pty_writer.as_ref().map(|_| ".."),
            )
            .field(
                "network_socket",
                &self
                    .live_io
                    .network_socket
                    .as_ref()
                    .map(|socket| socket.kind_name()),
            )
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ProcessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessManager")
            .field("processes", &self.processes)
            .field("next_id", &self.ids.next_id)
            .finish()
    }
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessCodingState {
    /// GNU's `p->decoding_carryover` as the next read sees it.
    pub fn carryover_len(&self) -> usize {
        self.carryover.len()
    }

    /// GNU's `p->decoding_carryover = 0` (src/process.c:6312), which happens
    /// before the read decides anything: the tail is MOVED into the run that
    /// is about to be decoded, so a `:post-read-conversion` that re-enters this
    /// process through `accept-process-output` finds it at zero.
    pub fn take_carryover(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.carryover)
    }

    /// `read_process_output_set_last_coding_system`'s half of the write-back
    /// (src/process.c:6448-6457), which runs AFTER the decode.
    pub fn store_carryover(&mut self, carryover: Vec<u8>) {
        self.carryover = carryover;
    }

    /// GNU `coding->spec` as the next read must find it.
    ///
    /// GNU has no write-back here at all, because the decode ran through this
    /// very struct: an ISO-2022 designation is in `coding->spec.iso_2022` the
    /// instant the decoder records it.  This port hands a COPY to the decode
    /// and takes the copy back afterwards, which differs from GNU in exactly
    /// one case -- a `:post-read-conversion` that calls
    /// `accept-process-output` on the process it is decoding for would see the
    /// designations as of before its own run rather than after it.  The
    /// carryover has the same shape and GNU makes the same choice for it, by
    /// clearing `p->decoding_carryover` before the decode (:6312) and writing
    /// the new one after (:6448).
    pub fn store_decoder(&mut self, decoder: neovm_text::encoding::CodingDecoderState) {
        self.decoder = decoder;
    }

    /// The decoder state a run starts from.
    pub fn decoder(&self) -> neovm_text::encoding::CodingDecoderState {
        self.decoder.clone()
    }

    /// The three lines at src/process.c:6315-6321, as one answer.
    pub fn reach_last_block(&mut self) -> LastBlockArrival {
        match self.last_block {
            LastBlock::Reached => LastBlockArrival::AlreadyRaised,
            LastBlock::NotReached => {
                self.last_block = LastBlock::Reached;
                LastBlockArrival::JustRaised
            }
        }
    }

    /// Restart the descriptor as `setup_process_coding_systems` does, keeping
    /// `p->decoding_carryover`: those pending source bytes belong to the
    /// process, outside the coding system that setup replaces (process.c:8380).
    pub fn reset(&mut self) {
        self.last_block = LastBlock::default();
        self.decoder = neovm_text::encoding::CodingDecoderState::default();
    }
}

impl ProcessEncodingState {
    pub fn initialized(
        coding: neovm_text::encoding::RuntimeCodingSystem,
        systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        eol_conversion: neovm_text::emacs_core::coding::EolConversion,
    ) -> Result<Self, Flow> {
        use neovm_text::emacs_core::coding::{EolConversion, EolType};
        let metadata = coding.metadata(systems).ok_or_else(|| {
            signal(
                LispCondition::CodingSystemError,
                vec![Value::symbol(coding.symbol())],
            )
        })?;
        // setup_coding_system derives flags from effective EOL, hooks, and
        // runtime codec type (GNU coding.c:5681-5696, 5719-5870).
        let character_conversion = !matches!(
            neovm_value::intern::resolve_sym(metadata.coding_type()),
            "raw-text" | "undecided"
        );
        let eol_conversion_required = eol_conversion == EolConversion::Enabled
            && matches!(metadata.eol_type(), EolType::Dos | EolType::Mac);
        let eligibility = if character_conversion
            || metadata.pre_write_conversion().is_some()
            || eol_conversion_required
        {
            ProcessEncodingEligibility::Required
        } else {
            ProcessEncodingEligibility::Bypass
        };
        let raw = match metadata.eol_type() {
            EolType::Dos => "raw-text-dos",
            EolType::Mac => "raw-text-mac",
            EolType::Unix => "raw-text-unix",
            EolType::Undecided => "raw-text",
        };
        Ok(Self::Active(ProcessEncodingDescriptor {
            coding,
            raw_coding: neovm_text::encoding::RuntimeCodingSystem::from_symbol(
                neovm_value::intern::intern(raw),
            ),
            eligibility,
            encoder: neovm_text::encoding::CodingEncoderState::default(),
        }))
    }

    pub fn coding(&self) -> Option<neovm_text::encoding::RuntimeCodingSystem> {
        match self {
            Self::Uninitialized => None,
            Self::Active(descriptor) => Some(descriptor.coding),
        }
    }

    pub(crate) fn requires_encoding(&self) -> bool {
        matches!(
            self,
            Self::Active(ProcessEncodingDescriptor {
                eligibility: ProcessEncodingEligibility::Required,
                ..
            })
        )
    }

    /// Only send_process's input-mode transition selects another descriptor.
    /// Codec continuation access after callbacks must never reselect it.
    pub fn select_input(
        &mut self,
        systems: &neovm_text::emacs_core::coding::CodingSystemManager,
        configured: neovm_text::encoding::RuntimeCodingSystem,
        multibyte: bool,
        eol_conversion: neovm_text::emacs_core::coding::EolConversion,
    ) -> Result<neovm_text::encoding::RuntimeCodingSystem, Flow> {
        let Self::Active(descriptor) = self else {
            return Err(signal(
                "error",
                vec![Value::string("Process output coding is not initialized")],
            ));
        };
        let reported = descriptor.coding;
        if multibyte {
            if descriptor.coding != configured {
                *self = Self::initialized(configured, systems, eol_conversion)?;
            }
            Ok(configured)
        } else {
            if descriptor.eligibility == ProcessEncodingEligibility::Required {
                *self = Self::initialized(descriptor.raw_coding, systems, eol_conversion)?;
            }
            Ok(reported)
        }
    }

    pub(crate) fn encoder_mut(&mut self) -> Option<&mut neovm_text::encoding::CodingEncoderState> {
        match self {
            Self::Uninitialized => None,
            Self::Active(descriptor) => Some(&mut descriptor.encoder),
        }
    }
}

impl StatusChangeTicks {
    /// GNU `p->tick = ++process_tick;`
    pub fn record(&mut self, tick: u64) {
        self.changed = tick;
    }

    /// GNU `p->update_tick = p->tick;` (:7894, and again at :7935).
    pub fn mark_notified(&mut self) {
        self.notified = self.changed;
    }

    /// GNU `p->tick != p->update_tick` (:7892) -- `status_notify`'s membership
    /// test, and the only question this type answers.
    pub fn is_unnotified(self) -> bool {
        self.changed != self.notified
    }
}

impl PtyOutputReader {
    pub fn new(reader: Box<dyn Read + Send>) -> Self {
        Self {
            reader,
            interest: PtyReadInterest::Monitored,
        }
    }

    pub fn is_monitored(&self) -> bool {
        match self.interest {
            PtyReadInterest::Monitored => true,
            PtyReadInterest::DrainOnly => false,
        }
    }

    pub fn stop_monitoring(&mut self) {
        self.interest = PtyReadInterest::DrainOnly;
    }
}

impl Read for PtyOutputReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // portable-pty's reader calls libc::read directly. GNU emacs_read
        // (sysdep.c:2758-2789) never exposes EINTR as EOF or a permanent read
        // failure; finish that same interrupted operation before classifying it.
        loop {
            match self.reader.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

// LastBlockArrival (A3b-5).

/// What a zero-byte read found the latch in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastBlockArrival {
    /// This read raised the flag, so it falls THROUGH to the decode.
    JustRaised,
    /// The flag was already up: `return nbytes` with nothing decoded.
    AlreadyRaised,
}

impl Process {
    fn gc_fields(&self) -> [Value; 20] {
        [
            self.name,
            self.proc_type,
            self.buffer,
            self.mark,
            self.command,
            self.childp,
            self.status,
            self.pending_status,
            self.tty_name,
            self.write_queue,
            self.filter,
            self.sentinel,
            self.log,
            self.plist,
            self.stderrproc,
            self.datagram_address,
            self.coding_decode,
            self.coding_encode,
            self.thread,
            self.gnutls_boot_parameters,
        ]
    }
}

// GcTrace moved verbatim with the state type (peer ruling condition 3).

impl GcTrace for ProcessManager {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        for process in self.processes.values().chain(
            self.deleted_processes
                .iter()
                .filter(|(id, _)| !self.ids.armed_retired_processes.contains(id))
                .map(|(_, process)| process),
        ) {
            roots.extend(process.gc_fields());
        }
    }
}

// ProcessStatusSymbol impl (A3b-7).

struct ProcessStatusSymIds {
    run: SymId,
    stop: SymId,
    exit: SymId,
    signal: SymId,
    open: SymId,
    listen: SymId,
    closed: SymId,
    connect: SymId,
    failed: SymId,
}

#[inline]
fn process_status_sym_ids() -> &'static ProcessStatusSymIds {
    static IDS: OnceLock<ProcessStatusSymIds> = OnceLock::new();
    IDS.get_or_init(|| ProcessStatusSymIds {
        run: intern("run"),
        stop: intern("stop"),
        exit: intern("exit"),
        signal: intern("signal"),
        open: intern("open"),
        listen: intern("listen"),
        closed: intern("closed"),
        connect: intern("connect"),
        failed: intern("failed"),
    })
}

impl ProcessStatusSymbol {
    #[inline]
    pub fn from_symbol_value(value: Value) -> Option<Self> {
        let sym = value.as_bare_symbol_id()?;
        let ids = process_status_sym_ids();
        if sym == ids.run {
            Some(Self::Run)
        } else if sym == ids.stop {
            Some(Self::Stop)
        } else if sym == ids.exit {
            Some(Self::Exit)
        } else if sym == ids.signal {
            Some(Self::Signal)
        } else if sym == ids.open {
            Some(Self::Open)
        } else if sym == ids.listen {
            Some(Self::Listen)
        } else if sym == ids.closed {
            Some(Self::Closed)
        } else if sym == ids.connect {
            Some(Self::Connect)
        } else if sym == ids.failed {
            Some(Self::Failed)
        } else {
            None
        }
    }

    #[inline]
    pub fn from_status_value(status: Value) -> Option<Self> {
        Self::from_symbol_value(process_status_symbol_value(status))
    }

    #[inline]
    pub fn value(self) -> Value {
        let ids = process_status_sym_ids();
        let sym = match self {
            Self::Run => ids.run,
            Self::Stop => ids.stop,
            Self::Exit => ids.exit,
            Self::Signal => ids.signal,
            Self::Open => ids.open,
            Self::Listen => ids.listen,
            Self::Closed => ids.closed,
            Self::Connect => ids.connect,
            Self::Failed => ids.failed,
        };
        Value::from_sym_id(sym)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn gnu_public_domain() -> [Self; 9] {
        [
            Self::Run,
            Self::Stop,
            Self::Exit,
            Self::Signal,
            Self::Open,
            Self::Listen,
            Self::Closed,
            Self::Connect,
            Self::Failed,
        ]
    }
}

// Status symbol helper (A3b-8).

#[inline]
pub(crate) fn process_status_symbol_value(status: Value) -> Value {
    if !status.is_cons() {
        return status;
    }
    // Fast path for standard 1- and 2-element status lists (`(exit 0)`,
    // `(signal 9)`), with Floyd tortoise-and-hare cycle detection for longer
    // lists so a cyclic cons passed to `ProcessStatusSymbol::from_status_value`
    // returns `status` (yielding `None`) instead of looping forever.
    let mut slow = status.cons_cdr();
    if slow.is_nil() {
        return status.cons_car();
    }
    if !slow.is_cons() {
        return status;
    }
    let mut fast = slow.cons_cdr();
    if fast.is_nil() {
        return status.cons_car();
    }
    while fast.is_cons() {
        if fast == slow {
            return status;
        }
        fast = fast.cons_cdr();
        if !fast.is_cons() {
            break;
        }
        if fast == slow {
            return status;
        }
        fast = fast.cons_cdr();
        slow = slow.cons_cdr();
    }
    if fast.is_nil() {
        status.cons_car()
    } else {
        status
    }
}

// Debug impl moved with the type (A3d).

impl std::fmt::Debug for PtyOutputReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyOutputReader")
            .field("interest", &self.interest)
            .finish_non_exhaustive()
    }
}

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked. The Green runtime takes it at a park and restores it at the
/// next resume, so every Lisp thread sees one value, as in GNU. (N-mutator
/// mode needs shared storage instead: a recorded obligation.)
#[cold]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new(rustc_hash::FxHashMap::<ProcessId, String>::default())
}

#[cold]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<rustc_hash::FxHashMap<ProcessId, String>>()
        .expect("carried World state");
    PROCESS_NAME_REGISTRY.with(|names| std::mem::swap(&mut *names.borrow_mut(), slot));
}

pub fn make_network_process_subfeatures() -> Value {
    Value::list(
        NETWORK_PROCESS_CAPABILITIES
            .iter()
            .map(|capability| capability.value())
            .collect(),
    )
}

/// A Lisp-visible status read that this port CANNOT put the sweep in front
/// of, with the reason.
///
/// Every such read is a hole in the guarantee above, so the holes are a
/// finite type rather than a habit: adding one is adding a variant, which
/// forces a GNU citation and a written reason through the exhaustive
/// [`UnrecordedStatusRead::why`] match, and `COUNT` is asserted in
/// `process_test.rs` so a second hole cannot appear unremarked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
#[doc(hidden)]
pub enum UnrecordedStatusRead {
    /// The `%s` mode-line construct.  GNU's `decode_mode_spec` spells it
    /// `obj = Fsymbol_name (Fprocess_status (obj));` (src/xdisp.c:29717-
    /// 29725), so in GNU it IS one of `Fprocess_status`'s callers and does
    /// harvest.
    ///
    /// Here it cannot: `expand_mode_line_percent_in_state` (xdisp.rs:2644)
    /// takes `&ProcessManager`, and so does every frame of the recursive
    /// mode-line renderer above it.  Threading `&mut` through redisplay to
    /// reach one `%` spec is a change to redisplay, not to process status,
    /// and it is not measurable from `--batch`: `format-mode-line` answers
    /// `""` for EVERY spec there, `%b` included, in both editors.
    ModeLinePercentS = 0,
}

impl UnrecordedStatusRead {
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const COUNT: usize = Self::ModeLinePercentS as usize + 1;
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub const ALL: [Self; Self::COUNT] = [Self::ModeLinePercentS];

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn gnu(self) -> &'static str {
        match self {
            Self::ModeLinePercentS => "src/xdisp.c:29723",
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn why(self) -> &'static str {
        match self {
            Self::ModeLinePercentS => {
                "the recursive mode-line renderer holds &ProcessManager, not &mut"
            }
        }
    }
}

// --- Moved down from the upper process layer (stage-4 W5/E13): both impls
// belong to evaluator-owned types; the trait impls are orphan-legal only here.

impl From<Duration> for ProcessWaitDeadline {
    #[inline]
    fn from(timeout: Duration) -> Self {
        if timeout.is_zero() {
            Self::Poll
        } else {
            Instant::now()
                .checked_add(timeout)
                .map_or(Self::Forever, Self::Until)
        }
    }
}

impl std::fmt::Debug for ChildOwnership {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAChild => f.write_str("NotAChild"),
            Self::Unreaped(child) => write!(f, "Unreaped({})", child.pid),
            Self::Reaped => f.write_str("Reaped"),
            Self::Deferred => f.write_str("Deferred"),
        }
    }
}

impl ProcessWaitBackend {
    /// Whether this wait backend has a POSIX signal self-pipe read fd
    /// registered on its poller (so `SIGCHLD` wakes blocking waits immediately
    /// for stop, continue, and exit without a 100ms periodic clamp).
    pub fn has_signal_wake_pipe(&self) -> bool {
        #[cfg(unix)]
        {
            self.signal_fd.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

#[cfg(test)]
#[path = "tests/process_wait_backend_test.rs"]
mod process_wait_backend_tests;

/// `CancelIoEx` returns before the kernel has finished writing the overlapped
/// block. `wait` is `GetOverlappedResult(..., TRUE)`. It runs while `posted`
/// is still set, and `posted` is cleared only after `wait` returns.
#[cfg(any(windows, test))]
fn finish_cancelled_serial_read(posted: &mut bool, wait: impl FnOnce(&bool)) {
    if !*posted {
        return;
    }
    wait(posted);
    *posted = false;
}

#[cfg(test)]
mod serial_cancel_order {
    use super::finish_cancelled_serial_read;

    #[test]
    fn cancel_waits_before_clearing_posted() {
        let mut posted = true;
        let mut waited_while_posted = false;
        finish_cancelled_serial_read(&mut posted, |still_posted| {
            waited_while_posted = *still_posted;
        });
        assert!(waited_while_posted);
        assert!(!posted);
    }

    #[test]
    fn idle_serial_read_does_not_wait() {
        let mut posted = false;
        let mut waited = false;
        finish_cancelled_serial_read(&mut posted, |_still_posted| {
            waited = true;
        });
        assert!(!waited);
        assert!(!posted);
    }
}

#[cfg(test)]
mod read_scratch_guard_tests {
    use super::{
        ProcessReadScratch, READ_SCRATCH_RETAIN_CAP, ReadScratchGuard, UninitReadScratchGuard,
    };

    #[test]
    fn normal_reads_reuse_scratch_without_shrinking() {
        let mut scratch = ProcessReadScratch::new();
        let ptr = {
            let mut buf = ReadScratchGuard::acquire(&mut scratch, 64 * 1024);
            assert_eq!(buf.len(), 64 * 1024);
            buf[0] = b'a';
            buf.as_ptr()
        };
        let cap_after_first = scratch.capacity();
        assert!(cap_after_first >= 64 * 1024);
        assert!(cap_after_first <= READ_SCRATCH_RETAIN_CAP);
        assert_eq!(scratch.peak_capacity_for_test(), cap_after_first);

        let ptr_second = {
            let buf = ReadScratchGuard::acquire(&mut scratch, 4096);
            assert_eq!(buf.len(), 4096);
            buf.as_ptr()
        };
        assert_eq!(ptr_second, ptr);
        assert_eq!(scratch.capacity(), cap_after_first);
    }

    #[test]
    fn oversized_read_spike_shrinks_back_to_retain_cap_on_drop() {
        let mut scratch = ProcessReadScratch::new();
        let spike_len = READ_SCRATCH_RETAIN_CAP * 4;
        {
            let mut buf = ReadScratchGuard::acquire(&mut scratch, spike_len);
            assert_eq!(buf.len(), spike_len);
            buf[spike_len - 1] = b'z';
        }
        assert!(
            scratch.peak_capacity_for_test() >= spike_len,
            "peak_capacity must record the transient spike even after drop shrinks"
        );
        assert!(
            scratch.capacity() <= READ_SCRATCH_RETAIN_CAP,
            "expected capacity <= {}, got {}",
            READ_SCRATCH_RETAIN_CAP,
            scratch.capacity()
        );
        assert!(scratch.buf.len() <= READ_SCRATCH_RETAIN_CAP);

        // Subsequent normal read works cleanly on the retained buffer.
        let buf = ReadScratchGuard::acquire(&mut scratch, 64 * 1024);
        assert_eq!(buf.len(), 64 * 1024);
    }

    #[test]
    fn uninit_guard_skips_zero_fill_and_exposes_only_written_prefix() {
        let mut scratch = ProcessReadScratch {
            buf: vec![0xA5u8; 4096],
            peak_capacity: 4096,
        };
        let ptr_before = scratch.buf.as_ptr();
        {
            let mut guard = UninitReadScratchGuard::acquire(&mut scratch, 4096);
            assert_eq!(guard.capacity_len(), 4096);
            let slot = guard.uninit_slice_mut();
            assert_eq!(slot.len(), 4096);
            // Untouched tail must not have been zero-filled on acquire.
            // SAFETY: all 4096 bytes were initialized to 0xA5 above.
            assert_eq!(unsafe { slot[4095].assume_init() }, 0xA5);
            for (dst, &byte) in slot.iter_mut().zip(b"hello") {
                dst.write(byte);
            }
            // SAFETY: first 5 bytes were just written above.
            let prefix = unsafe { guard.assume_init_prefix(5) };
            assert_eq!(prefix, b"hello");
        }
        assert_eq!(scratch.buf.len(), 0);
        assert_eq!(scratch.buf.as_ptr(), ptr_before);
        assert_eq!(scratch.capacity(), 4096);
        assert_eq!(scratch.peak_capacity_for_test(), 4096);
    }

    #[test]
    fn uninit_guard_shrinks_oversized_spike_back_to_retain_cap_on_drop() {
        let mut scratch = ProcessReadScratch::new();
        let spike_len = READ_SCRATCH_RETAIN_CAP * 4;
        {
            let mut guard = UninitReadScratchGuard::acquire(&mut scratch, spike_len);
            assert_eq!(guard.capacity_len(), spike_len);
            guard.uninit_slice_mut()[0].write(b'q');
            // SAFETY: byte 0 was just initialized.
            assert_eq!(unsafe { guard.assume_init_prefix(1) }, b"q");
        }
        assert_eq!(scratch.buf.len(), 0);
        assert!(
            scratch.peak_capacity_for_test() >= spike_len,
            "peak_capacity must capture oversized transient allocations"
        );
        assert!(
            scratch.capacity() <= READ_SCRATCH_RETAIN_CAP,
            "expected capacity <= {}, got {}",
            READ_SCRATCH_RETAIN_CAP,
            scratch.capacity()
        );
    }
}
